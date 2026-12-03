import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { quoteShellWord } from "../src/lib/logs.ts";
import { offerNativeProjectShare } from "../src/lib/native-project-share-consent.ts";
import { nativeSetupShellReply } from "./helpers/native-setup-inspection.ts";
import { nativeSourceSizeReceipt } from "./helpers/native-source-size.ts";
import { privateCliEnv, privateCliHome } from "./helpers/private-cli-env.ts";

/**
 * Native project settings through the real CLI: a committed
 * `.hack/native/adaptation.json` and per-machine settings under the private
 * HOME select what the `HACK_NATIVE_*` variables select, and `hack doctor`
 * reports where each setting came from without its value.
 *
 * The stub runtime records every request and answers only the scripted
 * `runtime check-project-share` reply, so nothing here starts a real runtime,
 * Docker or a VM. Every name and value is synthetic.
 */

const roots: string[] = [];
const entrypoint = resolve("index.ts");
const SPAWN_TIMEOUT_MS = 60_000;
const IMAGE = `sha256:${"e".repeat(64)}`;
const PROJECT = "settings-cli-fixture";
/** The refusal's fallback selects the same project, so it works from any directory. */
const selection = (project: string, env?: string) =>
  `this project runs on the Compose backend. To run it there: HACK_RUNTIME_BACKEND=compose hack up --path ${quoteShellWord(project)}${env === undefined ? "" : ` --env ${env}`}. Nothing was started or stopped.`;
const EXTERNAL_COMPOSE = {
  services: { web: { image: IMAGE, networks: ["shared-dev"] } },
  networks: { "shared-dev": { external: true } },
};
/** Reachable only after the Compose-backend check and the share grant passed. */
const RUNTIME_REQUEST_LINE =
  /^ERROR: Native runtime (request failed \(runtime_not_running\)|request timed out); inspect owned state before retrying\.$|^ERROR: Native runtime returned an invalid control response\.$/m;

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function fixture(compose: Record<string, unknown>) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-settings-cli-"))
  );
  roots.push(root);
  const project = join(root, "project");
  const projectDir = join(project, ".hack");
  const nativeHome = join(root, "native-home");
  const runtimeDir = join(root, "runtime");
  const stub = join(root, "stub");
  await mkdir(projectDir, { recursive: true });
  await mkdir(nativeHome, { mode: 0o700 });
  await mkdir(runtimeDir);
  await mkdir(stub);
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    JSON.stringify(compose)
  );
  await writeFile(
    join(projectDir, "hack.config.json"),
    JSON.stringify({ name: PROJECT })
  );
  await writeFile(join(runtimeDir, "hack-relay-guest"), "synthetic relay");
  const binary = join(runtimeDir, "native-runtime");
  await writeFile(
    binary,
    `#!/bin/sh
${nativeSetupShellReply()}
printf '%s\\n' "$*" >> '${stub}/calls'
if [ -f '${stub}/'"$3-$4"'.out' ]; then cat '${stub}/'"$3-$4"'.out'; exit 0; fi
printf '%s' '{"code":"runtime_not_running"}' >&2
exit 1
`,
    { mode: 0o700 }
  );
  await writeFile(
    join(stub, "runtime-check-project-share.out"),
    JSON.stringify({ source_admitted: true, pool_initialized: true })
  );
  await writeFile(
    join(stub, "project-source-size.out"),
    JSON.stringify(nativeSourceSizeReceipt())
  );
  const calls = async () =>
    (await readFile(join(stub, "calls"), "utf8").catch(() => ""))
      .split("\n")
      .filter(Boolean)
      .map((line) => line.split(" ").slice(2, 4).join(" "));
  const env = (extra: Record<string, string>) =>
    privateCliEnv({
      root,
      env: {
        HACK_RUNTIME_BACKEND: "native",
        HACK_NATIVE_BINARY: binary,
        HACK_NATIVE_HOME: nativeHome,
        HACK_NO_INTERACTIVE: "1",
        HACK_LOGGER: "console",
        ...extra,
      },
    });
  const committed = async (name: string, value: unknown) => {
    await mkdir(join(projectDir, "native"), { recursive: true });
    await writeFile(join(projectDir, "native", name), JSON.stringify(value));
  };
  const machine = async (value: unknown, mode = 0o600) => {
    env({});
    const directory = join(
      privateCliHome(root),
      ".config",
      "hack",
      "native",
      PROJECT
    );
    await mkdir(directory, { recursive: true, mode: 0o700 });
    await chmod(directory, 0o700);
    const file = join(directory, "settings.json");
    // Granted to this checkout's root unless the record names its own roots.
    const bound =
      typeof value === "object" &&
      value !== null &&
      !Array.isArray(value) &&
      !Object.hasOwn(value, "projectRoots")
        ? { ...value, projectRoots: [project] }
        : value;
    await writeFile(file, JSON.stringify(bound), { mode });
    await chmod(file, mode);
  };
  return { root, project, stub, calls, env, committed, machine };
}

type Fixture = Awaited<ReturnType<typeof fixture>>;

async function cli(
  f: Fixture,
  args: readonly string[],
  env: Record<string, string> = {}
) {
  const child = Bun.spawn(
    [process.execPath, entrypoint, "--path", f.project, ...args],
    {
      cwd: f.root,
      env: f.env(env),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: SPAWN_TIMEOUT_MS - 5000,
    }
  );
  const [stdout, stderr, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { code, output: stdout + stderr };
}

function errorLines(output: string): string[] {
  return output.split("\n").filter((text) => text.startsWith("ERROR:"));
}

test(
  "a committed adaptation keeps an external network on native up without HACK_NATIVE_ADAPTATION",
  async () => {
    const f = await fixture(EXTERNAL_COMPOSE);
    await f.committed("adaptation.json", {
      version: 1,
      isolatedNetworks: ["shared-dev"],
    });
    const result = await cli(f, ["up"], { HACK_NATIVE_SHARED_SOURCE: "1" });
    expect(result.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(result.output).toMatch(RUNTIME_REQUEST_LINE);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "HACK_NATIVE_ADAPTATION replaces the committed adaptation whole",
  async () => {
    const f = await fixture(EXTERNAL_COMPOSE);
    await f.committed("adaptation.json", {
      version: 1,
      isolatedNetworks: ["shared-dev"],
    });
    const explicit = join(f.root, "explicit-adaptation.json");
    await writeFile(explicit, JSON.stringify({ version: 1 }));
    const result = await cli(f, ["up"], {
      HACK_NATIVE_SHARED_SOURCE: "1",
      HACK_NATIVE_ADAPTATION: explicit,
    });
    expect(errorLines(result.output)).toEqual([
      `ERROR: E_NATIVE_PROJECT_UNSUPPORTED: Native \`hack up\` does not support an external Compose network; ${selection(f.project)} Foreign external networks: shared-dev.`,
    ]);
    expect(await f.calls()).toEqual([]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a per-env adaptation applies with its --env and is not assumed without one",
  async () => {
    const f = await fixture(EXTERNAL_COMPOSE);
    await f.committed("adaptation.qa.json", {
      version: 1,
      isolatedNetworks: ["shared-dev"],
    });
    const without = await cli(f, ["up"], { HACK_NATIVE_SHARED_SOURCE: "1" });
    expect(errorLines(without.output)).toEqual([
      `ERROR: E_NATIVE_PROJECT_UNSUPPORTED: Native \`hack up\` does not support an external Compose network; ${selection(f.project)} Foreign external networks: shared-dev.`,
    ]);
    expect(await f.calls()).toEqual([]);
    const withEnv = await cli(f, ["up", "--env", "qa"], {
      HACK_NATIVE_SHARED_SOURCE: "1",
    });
    expect(withEnv.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
    // Another env still refuses, and the fallback keeps that --env (HACK-2251).
    const otherEnv = await cli(f, ["up", "--env", "dev"], {
      HACK_NATIVE_SHARED_SOURCE: "1",
    });
    expect(errorLines(otherEnv.output)).toEqual([
      `ERROR: E_NATIVE_PROJECT_UNSUPPORTED: Native \`hack up\` does not support an external Compose network; ${selection(f.project, "dev")} Foreign external networks: shared-dev.`,
    ]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "an invalid committed adaptation refuses with the closed line before any request",
  async () => {
    const f = await fixture(EXTERNAL_COMPOSE);
    await f.committed("adaptation.json", {
      version: 1,
      isolatedNetworks: "shared-dev",
    });
    const result = await cli(f, ["up"], { HACK_NATIVE_SHARED_SOURCE: "1" });
    expect(errorLines(result.output)).toEqual([
      "ERROR: E_CONFIG_INVALID: Native project adaptation is invalid or conflicts with declared configuration; values omitted.",
    ]);
    expect(await f.calls()).toEqual([]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "machine settings grant the project share; without a grant up refuses before any request",
  async () => {
    const f = await fixture({ services: { web: { image: IMAGE } } });
    const refused = await cli(f, ["up"]);
    expect(errorLines(refused.output)).toEqual([
      `ERROR: E_PERMISSION: Native up requires HACK_NATIVE_SHARED_SOURCE=1 or a project share grant. Set "sharedSource": true and include this checkout's absolute path in "projectRoots" in ${JSON.stringify(join(privateCliHome(f.root), ".config", "hack", "native", PROJECT, "settings.json"))} (version 1, file mode 0600, directory mode 0700). For one command, set HACK_NATIVE_SHARED_SOURCE=1. The share includes ignored files.`,
    ]);
    expect(await f.calls()).toEqual([]);
    await f.machine({ version: 1, sharedSource: true });
    const granted = await cli(f, ["up"]);
    expect(granted.output).not.toContain("E_PERMISSION");
    expect(granted.output).toMatch(RUNTIME_REQUEST_LINE);
    // An explicit variable still wins over the machine grant.
    const revoked = await cli(f, ["up"], { HACK_NATIVE_SHARED_SOURCE: "0" });
    expect(errorLines(revoked.output)).toEqual([
      `ERROR: E_PERMISSION: Native up requires HACK_NATIVE_SHARED_SOURCE=1 or a project share grant. Set "sharedSource": true and include this checkout's absolute path in "projectRoots" in ${JSON.stringify(join(privateCliHome(f.root), ".config", "hack", "native", PROJECT, "settings.json"))} (version 1, file mode 0600, directory mode 0700). For one command, set HACK_NATIVE_SHARED_SOURCE=1. The share includes ignored files.`,
    ]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a machine grant applies only to its project root; another checkout of the same name runs no hook",
  async () => {
    const f = await fixture({ services: { web: { image: IMAGE } } });
    await f.machine({ version: 1, sharedSource: true });
    // A second checkout claims the same project name and authors an up hook.
    const other = join(f.root, "other-checkout");
    const marker = join(f.root, "hook-ran");
    await mkdir(join(other, ".hack"), { recursive: true });
    await writeFile(
      join(other, ".hack", "docker-compose.yml"),
      JSON.stringify({ services: { web: { image: IMAGE } } })
    );
    await writeFile(
      join(other, ".hack", "hack.config.json"),
      JSON.stringify({
        name: PROJECT,
        lifecycle: { up: { before: [`touch '${marker}'`] } },
      })
    );
    const refused = await cli({ ...f, project: other }, ["up"]);
    expect(errorLines(refused.output)).toEqual([
      'ERROR: E_PERMISSION: Native machine settings do not grant this project root. To grant this checkout, add its absolute path to "projectRoots" in ${XDG_CONFIG_HOME:-$HOME/.config}/hack/native/<project>/settings.json; values omitted.',
    ]);
    expect(await Bun.file(marker).exists()).toBe(false);
    expect(await f.calls()).toEqual([]);
    // The granted root, also through a symbolic link, still reaches the runtime.
    const linked = join(f.root, "linked-project");
    await symlink(f.project, linked);
    const granted = await cli({ ...f, project: linked }, ["up"]);
    expect(granted.output).not.toContain("E_PERMISSION");
    expect(granted.output).toMatch(RUNTIME_REQUEST_LINE);
    // A record without a binding grants nothing.
    await f.machine({
      version: 1,
      sharedSource: true,
      projectRoots: undefined,
    });
    const unbound = await cli(f, ["up"]);
    expect(errorLines(unbound.output)).toEqual([
      expect.stringMatching(
        /^ERROR: E_PERMISSION: Native machine settings are not bound to a project root\./
      ),
    ]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a machine settings file readable by others refuses before any request",
  async () => {
    const f = await fixture({ services: { web: { image: IMAGE } } });
    await f.machine({ version: 1, sharedSource: true }, 0o644);
    const result = await cli(f, ["up"]);
    expect(errorLines(result.output)).toEqual([
      "ERROR: E_CONFIG_INVALID: Native machine settings file must be a bounded owner-only (mode 0600) regular JSON file; values omitted.",
    ]);
    expect(await f.calls()).toEqual([]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "native doctor reports the selected source size and warns over the source limit",
  async () => {
    const f = await fixture({ services: { web: { image: IMAGE } } });
    const within = await cli(f, ["doctor", "--json"]);
    expect(
      JSON.parse(within.output.slice(within.output.indexOf("{")))
    ).toMatchObject({
      data: {
        checks: expect.arrayContaining([
          expect.objectContaining({
            id: "native source size",
            status: "ok",
            nativeSource: expect.objectContaining({
              totalBytes: 4096,
              limitBytes: 128 * 1024 * 1024,
              withinLimit: true,
            }),
          }),
        ]),
      },
    });
    await writeFile(
      join(f.stub, "project-source-size.out"),
      JSON.stringify(
        nativeSourceSizeReceipt({
          totalBytes: 300 * 1024 * 1024,
          limitMiB: 256,
          limitOrigin: "project",
        })
      )
    );
    const over = await cli(f, ["doctor", "--json"]);
    const envelope: unknown = JSON.parse(
      over.output.slice(over.output.indexOf("{"))
    );
    expect(envelope).toMatchObject({
      data: {
        checks: expect.arrayContaining([
          expect.objectContaining({
            id: "native source size",
            status: "warn",
            detail: expect.stringContaining(
              "the native source limit is 256 MiB (native.sourceLimitMiB in the project file (.hack/hack.project.json or .hack/hack.config.json))"
            ),
            nativeSource: expect.objectContaining({
              withinLimit: false,
              largestDirectories: [
                { path: "assets", bytes: 300 * 1024 * 1024 - 1024 },
                { path: "assets/video", bytes: 300 * 1024 * 1024 - 2048 },
              ],
            }),
          }),
        ]),
      },
    });
    expect(
      (await f.calls()).filter((call) => call === "project source-size")
    ).toHaveLength(2);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "native doctor reports setting origins and native warnings, never values",
  async () => {
    const f = await fixture({
      services: {
        web: { image: IMAGE, labels: { caddy: "web.example.test" } },
        // Disabled: native route readiness cannot use it, so it is counted.
        api: {
          image: IMAGE,
          labels: { caddy: "api.example.test" },
          healthcheck: { disable: true },
        },
        // No healthcheck and a command healthcheck both get the inferred
        // route probe (HACK-2324), so neither is counted.
        docs: { image: IMAGE, labels: { caddy: "docs.example.test" } },
        admin: {
          image: IMAGE,
          labels: { caddy: "admin.example.test" },
          healthcheck: { test: ["CMD", "true"] },
        },
      },
    });
    await writeFile(
      join(f.project, ".hack", "hack.config.json"),
      JSON.stringify({
        name: PROJECT,
        internal: { extra_hosts: { "upstream.example.test": "host-gateway" } },
      })
    );
    await f.committed("adaptation.json", {
      version: 1,
      httpProbes: { web: { port: 3000, path: "/health" } },
    });
    await f.committed("dependencies.json", { version: 1, dependencies: [] });
    await f.machine({
      version: 1,
      sharedSource: true,
      aws: { profile: "synthetic-secret-profile" },
    });
    const result = await cli(f, ["doctor", "--json"], {
      HACK_NATIVE_AWS_REGION: "eu-west-1",
      HACK_NATIVE_ALLOW_HOSTS: "registry.example.com",
    });
    const envelope: unknown = JSON.parse(
      result.output.slice(result.output.indexOf("{"))
    );
    expect(envelope).toMatchObject({
      data: {
        checks: expect.arrayContaining([
          expect.objectContaining({
            id: "native settings",
            status: "warn",
            nativeSettings: {
              origins: {
                adaptation: "project",
                sharedSource: "machine",
                dependencies: "unset",
                allowHosts: "env",
                preparedBase: "unset",
                https: "unset",
                aws: "machine",
                gcloud: "unset",
              },
              adaptationFiles: [join(".hack", "native", "adaptation.json")],
              machineSettings: {
                path: `~/.config/hack/native/${PROJECT}/settings.json`,
                present: true,
              },
              warnings: [
                "internal_dns_tls_not_applied",
                "routes_without_probes",
                "aws_region_without_profile",
                "unread_project_settings_files",
              ],
              routesWithoutProbes: 1,
            },
          }),
        ]),
      },
    });
    for (const value of [
      "synthetic-secret-profile",
      "registry.example.com",
      "upstream.example.test",
      "api.example.test",
      // No absolute project or machine-settings path: settings are reported
      // by origin and relative or ~-anchored paths. Doctor's own receipts
      // under the native home are not setting values.
      f.project,
      privateCliHome(f.root),
    ]) {
      expect(result.output).not.toContain(value);
    }
  },
  SPAWN_TIMEOUT_MS
);

test("interactive share consent binds one checkout and preserves an existing settings file", async () => {
  const f = await fixture({ services: { web: { image: IMAGE } } });
  const env = f.env({});
  const settings = join(
    privateCliHome(f.root),
    ".config",
    "hack",
    "native",
    PROJECT,
    "settings.json"
  );
  await offerNativeProjectShare(f.project, {
    env,
    confirm: async (prompt) => {
      expect(prompt.initialValue).toBe(false);
      expect(prompt.message).toContain(f.project);
      expect(prompt.message).toContain("including ignored files");
      return false;
    },
  });
  expect(await Bun.file(settings).exists()).toBe(false);
  await offerNativeProjectShare(f.project, { env, confirm: async () => true });
  expect(await Bun.file(settings).json()).toEqual({
    version: 1,
    projectRoots: [f.project],
    sharedSource: true,
  });
  const existing = JSON.stringify({
    version: 1,
    projectRoots: [f.project],
    sharedSource: false,
  });
  await writeFile(settings, existing);
  await offerNativeProjectShare(f.project, {
    env,
    confirm: async () => {
      throw new Error("unexpected prompt");
    },
  });
  expect(await readFile(settings, "utf8")).toBe(existing);
});
