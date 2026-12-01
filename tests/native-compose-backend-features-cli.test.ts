import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";
import { nativeBuildsDisabledRefusal } from "../src/backends/native-project-builds.ts";
import { NATIVE_CONFIGURATION_REFUSAL } from "../src/backends/native-project-start.ts";
import { PROJECT_ENV_KEY_FILENAME } from "../src/constants.ts";
import { quoteShellWord } from "../src/lib/logs.ts";
import { foreignComposeNetworkNames } from "../src/lib/native-hack-compose-conventions.ts";
import { setProjectEnvValue } from "../src/lib/project-env-config.ts";
import { nativeSetupShellReply } from "./helpers/native-setup-inspection.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-1291: a real Compose project that uses an external network, a reserved
 * ownership label, an advanced build or a non-arm64 platform stays on the
 * Compose backend. Native `up` and `restart` refuse each one through the real
 * CLI with one closed `E_NATIVE_PROJECT_UNSUPPORTED` line that names the
 * feature and the Compose selection, before any runtime request or write.
 *
 * The stub runtime records every request and answers only the scripted
 * `runtime check-project-share` reply, so a refusal that came after a runtime
 * request or a write would show up in `calls` or in the file tree. Nothing
 * here starts a real runtime, Docker or a VM.
 */

const roots: string[] = [];
const entrypoint = resolve("index.ts");
const STACK_FRAME = /^\s+at /m;
const SPAWN_TIMEOUT_MS = 60_000;
const IMAGE = `sha256:${"e".repeat(64)}`;
const ADMITTED_START_REQUESTS = [
  "project plan",
  "project plan",
  "runtime check-project-share",
  "runtime up",
];
/**
 * The refusal's next step: the refused command through the launcher (`hack`
 * here), selecting the same project so it works from any directory.
 */
const selection = (project: string, command = "hack up") =>
  `this project runs on the Compose backend. To run it there: HACK_RUNTIME_BACKEND=compose ${command} --path ${quoteShellWord(project)}. Nothing was started or stopped.`;

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function fixture(compose: Record<string, unknown>) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-compose-backend-cli-"))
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
    JSON.stringify({ name: "backend-fixture" })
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
    join(stub, "project-plan.out"),
    JSON.stringify({
      plan_id: "f".repeat(64),
      start_refusals: [],
      plan: {
        namespace: "c".repeat(64),
        compose_sha256: createHash("sha256")
          .update(JSON.stringify(compose))
          .digest("hex"),
        enrollment_compatible: true,
        services: Object.fromEntries(
          Object.keys(compose.services ?? {}).map((name) => [
            name,
            { active: true },
          ])
        ),
      },
    })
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
  return { root, project, calls, env };
}

type Fixture = Awaited<ReturnType<typeof fixture>>;

async function cli(
  f: Fixture,
  args: readonly string[],
  env: Record<string, string> = { HACK_NATIVE_SHARED_SOURCE: "1" }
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

/** Native builds turned off with the only off switch, plus the shared-source grant. */
const BUILDS_OFF_ENV = {
  HACK_NATIVE_SHARED_SOURCE: "1",
  HACK_NATIVE_BUILDS: "0",
} as const;

/** The activity log every lifecycle command appends to, refused ones too. */
const ACTIVITY_ENTRIES = new Set([
  join("user-home", ".hack"),
  join("user-home", ".hack", "activity.jsonl"),
]);

/**
 * Every file under the fixture except the stub's own request log, Bun's
 * transpiler cache, which the spawned source CLI writes under its HOME, and
 * the activity log (HACK-2218), which records the refused action by name
 * only. Any other write to the Hack home still shows.
 */
async function tree(root: string): Promise<string[]> {
  const entries = await readdir(root, { recursive: true });
  return entries
    .map((entry) => relative(root, join(root, entry)))
    .filter(
      (entry) =>
        !(
          entry.startsWith("stub") ||
          entry.startsWith(join("user-home", "Library")) ||
          ACTIVITY_ENTRIES.has(entry)
        )
    )
    .sort();
}

function expectOneClosedLine(
  result: Awaited<ReturnType<typeof cli>>,
  line: string
): void {
  expect(result.code).toBe(1);
  const errors = result.output
    .split("\n")
    .filter((text) => text.startsWith("ERROR:"));
  expect(errors).toEqual([`ERROR: ${line}`]);
  expect(result.output).not.toMatch(STACK_FRAME);
  expect(result.output).not.toContain("Error: ");
  expect(result.output).not.toContain("hack <command> [options]");
}

/** Refused with the Compose-backend line, and nothing was requested or written. */
async function expectComposeBackendRefusal(opts: {
  readonly compose: Record<string, unknown>;
  readonly phrase: string;
  readonly args?: readonly string[];
  readonly env?: Record<string, string>;
  readonly command?: string;
  /** Authored values that must not appear in the output. */
  readonly secrets?: readonly string[];
}): Promise<void> {
  const f = await fixture(opts.compose);
  const names = foreignComposeNetworkNames(opts.compose);
  const networkDetail = names.length
    ? ` Foreign external networks: ${names.join(", ")}.`
    : "";
  // Building the child env creates the private HOME and Docker client config.
  f.env({});
  const before = await tree(f.root);
  const result = await cli(f, opts.args ?? ["up"], opts.env);
  expectOneClosedLine(
    result,
    `E_NATIVE_PROJECT_UNSUPPORTED: Native \`${opts.command ?? "hack up"}\` does not support ${opts.phrase}; ${selection(f.project, opts.command)}${networkDetail}`
  );
  for (const secret of opts.secrets ?? []) {
    expect(result.output).not.toContain(secret);
  }
  expect(await f.calls()).toEqual([]);
  expect(await tree(f.root)).toEqual(before);
}

test(
  "an external Compose network refuses native up before any request or write",
  async () => {
    await expectComposeBackendRefusal({
      compose: {
        services: { web: { image: IMAGE, networks: ["shared-dev-net"] } },
        networks: { "shared-dev-net": { external: true } },
      },
      phrase: "an external Compose network",
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "generated ownership labels pass admission without exposing or borrowing their values",
  async () => {
    for (const key of [
      "io.hack-local.owner",
      "io.hack.storage-witness.owner",
      "com.docker.compose.project",
    ]) {
      const f = await fixture({
        services: {
          web: { image: IMAGE, labels: { [key]: "borrowed-owner-token" } },
        },
      });
      const result = await cli(f, ["up"]);
      expect(result.output).not.toContain("borrowed-owner-token");
      expect(result.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
      expect(await f.calls()).toEqual(ADMITTED_START_REQUESTS);
    }
  },
  SPAWN_TIMEOUT_MS
);

test(
  "two aliases of one Hack network refuse before a request or write",
  async () => {
    await expectComposeBackendRefusal({
      compose: {
        services: { web: { image: IMAGE, networks: ["hack-dev"] } },
        networks: {
          "hack-dev": { external: true },
          edge: { external: { name: "hack-dev" } },
        },
      },
      phrase: "multiple logical aliases of one Hack shared network",
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "an external Compose volume refuses native up before any request or write",
  async () => {
    await expectComposeBackendRefusal({
      compose: {
        services: { web: { image: IMAGE, volumes: ["shared-data:/data"] } },
        volumes: { "shared-data": { external: true } },
      },
      phrase: "an external Compose volume",
      secrets: ["shared-data"],
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "with HACK_NATIVE_BUILDS=0, a build outside the basic form refuses native up before any request or write",
  async () => {
    await expectComposeBackendRefusal({
      compose: {
        services: {
          web: { build: { context: "..", args: { TOKEN_NAME: "build-arg" } } },
        },
      },
      env: BUILDS_OFF_ENV,
      phrase:
        "a Compose build outside the basic context, dockerfile and target form",
      secrets: ["TOKEN_NAME", "build-arg"],
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a non-arm64 service platform refuses native up before any request or write",
  async () => {
    await expectComposeBackendRefusal({
      compose: {
        services: { web: { image: IMAGE, platform: "linux/amd64" } },
      },
      phrase: "a service platform other than linux/arm64",
      secrets: ["linux/amd64"],
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "all features are named in one line, ahead of the shared-source grant",
  async () => {
    await expectComposeBackendRefusal({
      compose: {
        services: {
          web: {
            image: IMAGE,
            platform: "linux/amd64",
            labels: ["com.docker.compose.project=other"],
          },
          api: { image: IMAGE, build: ".." },
        },
        networks: { edge: { external: { name: "edge" } } },
        volumes: { cache: { external: true } },
      },
      env: { HACK_NATIVE_BUILDS: "0" },
      phrase:
        "an external Compose network, an external Compose volume, a Compose build outside the basic context, dockerfile and target form and a service platform other than linux/arm64",
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "native restart refuses the same features before any stop",
  async () => {
    await expectComposeBackendRefusal({
      compose: {
        services: { web: { image: IMAGE, networks: ["edge"] } },
        networks: { edge: { external: true } },
      },
      args: ["restart"],
      command: "hack restart",
      phrase: "an external Compose network",
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "plain metadata labels and a local logging block pass the check and reach native start",
  async () => {
    // Neither reaches the engine: the native review reports them as warnings.
    for (const service of [
      {
        image: IMAGE,
        labels: {
          "com.example.team": "web",
          "org.opencontainers.image.source": "synthetic",
        },
      },
      { image: IMAGE, labels: ["com.example.team=web"] },
      { image: IMAGE, labels: { "hack.custom": "x" } },
      { image: IMAGE, logging: { driver: "json-file" } },
      { image: IMAGE, logging: { options: { "max-size": "10m" } } },
      { image: IMAGE, logging: { driver: "none" } },
    ]) {
      const f = await fixture({ services: { web: service } });
      const result = await cli(f, ["up"]);
      expect(result.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
      const calls = await f.calls();
      expect(calls).toEqual(ADMITTED_START_REQUESTS);
      expect(calls.length).toBeGreaterThan(1);
    }
  },
  SPAWN_TIMEOUT_MS
);

test(
  "control: router and runtime labels, external log drivers and a basic build keep today's native refusal",
  async () => {
    for (const [service, refusal] of [
      [
        { image: IMAGE, labels: { "traefik.enable": "true" } },
        NATIVE_CONFIGURATION_REFUSAL,
      ],
      [
        { image: IMAGE, labels: { "caddy.handle": "x" } },
        NATIVE_CONFIGURATION_REFUSAL,
      ],
      [
        { image: IMAGE, logging: { driver: "syslog" } },
        NATIVE_CONFIGURATION_REFUSAL,
      ],
      [{ image: IMAGE, logging: "json-file" }, NATIVE_CONFIGURATION_REFUSAL],
      // A basic build stays refused while HACK_NATIVE_BUILDS=0 turns builds off.
      [{ build: ".." }, nativeBuildsDisabledRefusal("web")],
    ] as const) {
      const f = await fixture({ services: { web: service } });
      const result = await cli(f, ["up"], BUILDS_OFF_ENV);
      const label =
        typeof service === "object" && "labels" in service
          ? Object.keys(service.labels)[0]
          : undefined;
      const expected = label
        ? `Native service labels are unsupported: ${label}. Remove the unsupported router directive; run hack doctor --native-preflight for every blocker. Label values were omitted; nothing was started.`
        : refusal;
      expectOneClosedLine(result, `E_NATIVE_PROJECT_UNSUPPORTED: ${expected}`);
      expect(result.output).not.toContain("HACK_RUNTIME_BACKEND=compose");
      // Static input admission refuses before the provider share check.
      expect(await f.calls()).toEqual([]);
    }
  },
  SPAWN_TIMEOUT_MS
);

/** Native builds on by default (HACK-2532): no switch, the usual shared-source grant. */
const BUILDS_ENV = { HACK_NATIVE_SHARED_SOURCE: "1" };

test(
  "with native builds on by default, build args pass the check and reach native start",
  async () => {
    // HACK-1925: args are a native builds field, so the Compose-backend check
    // passes and native start goes on to its own source preflight and runtime.
    const f = await fixture({
      services: {
        web: {
          build: { context: "../app", args: { GREETING: "synthetic" } },
        },
      },
    });
    const result = await cli(f, ["up"], BUILDS_ENV);
    expect(result.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(result.output).not.toContain("HACK_RUNTIME_BACKEND=compose");
    expect(result.output).toMatch(RUNTIME_REQUEST_LINE);
    const calls = await f.calls();
    expect(calls).toEqual(ADMITTED_START_REQUESTS);
    expect(calls.length).toBeGreaterThan(0);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "with native builds on by default, a build arg equal to a managed secret refuses by name only",
  async () => {
    const secret = "synthetic-dummy-managed-value-1925";
    const f = await fixture({
      services: {
        web: { build: { context: "../app", args: { GREETING: secret } } },
      },
    });
    await writeFile(
      join(f.project, PROJECT_ENV_KEY_FILENAME),
      "synthetic-project-key"
    );
    await setProjectEnvValue({
      projectRoot: f.project,
      projectDir: join(f.project, ".hack"),
      envName: null,
      scope: "global",
      key: "FIXTURE_TOKEN",
      value: secret,
      secret: true,
    });
    const result = await cli(f, ["up"], BUILDS_ENV);
    expectOneClosedLine(
      result,
      "E_NATIVE_PROJECT_UNSUPPORTED: Native foreground up cannot build service web: build arg GREETING equals a hack env secret value. Build args are not secrets (images record them); pass secrets with BuildKit build secrets instead, which native builds do not support yet. Values were omitted; no hook, VM or build was started."
    );
    expect(result.output).not.toContain(secret);
    // The Compose backend would record the value in the image history too.
    expect(result.output).not.toContain("HACK_RUNTIME_BACKEND=compose");
    expect(await f.calls()).toEqual([]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "with native builds on by default, a build field native builds lack names the service and field in three lines",
  async () => {
    const f = await fixture({
      services: {
        web: { build: { context: "../app", ssh: ["synthetic-ssh-canary"] } },
      },
    });
    f.env({});
    const before = await tree(f.root);
    const result = await cli(f, ["up"], BUILDS_ENV);
    expect(result.output).toContain(
      [
        "! build  web uses build.ssh (SSH agent forwarding into a native build is not supported)",
        "  remove build.ssh for native builds, or run this project on the Compose backend. run:",
        `  HACK_RUNTIME_BACKEND=compose hack up --path ${f.project}`,
      ].join("\n")
    );
    expect(result.output).not.toContain("synthetic-ssh-canary");
    expect(await f.calls()).toEqual([]);
    expect(await tree(f.root)).toEqual(before);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "control: a reviewed isolated network replacement and arm64 platform pass the check",
  async () => {
    const f = await fixture({
      services: {
        web: {
          image: IMAGE,
          platform: "linux/arm64",
          labels: { "com.example.team": "web" },
          networks: ["edge"],
        },
      },
      networks: { edge: { external: true, "x-hack-isolated": true } },
    });
    const result = await cli(f, ["up"]);
    expect(result.output).not.toContain("HACK_RUNTIME_BACKEND=compose");
    // The metadata label no longer stops native start after the share check.
    expect(result.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
    const calls = await f.calls();
    expect(calls).toEqual(ADMITTED_START_REQUESTS);
  },
  SPAWN_TIMEOUT_MS
);

/** The documented `isolatedNetworks` adaptation for an external `foreign-dev`. */
const HACK_DEV_COMPOSE = {
  services: { web: { image: IMAGE, networks: ["foreign-dev"] } },
  networks: { "foreign-dev": { external: true } },
};

async function adaptation(f: Fixture, selection: unknown): Promise<string> {
  const path = join(f.root, "native-adaptation.json");
  await writeFile(path, JSON.stringify(selection));
  return path;
}

/**
 * A runtime request that the stub refused, or, on a heavily loaded host, one
 * that timed out or whose reply the client could not read. Each is only
 * reachable after the Compose-backend check passed.
 */
const RUNTIME_REQUEST_LINE =
  /^ERROR: Native runtime (request failed \(runtime_not_running\)|request timed out); inspect owned state before retrying\.$|^ERROR: Native runtime returned an invalid control response\.$/m;

test(
  "the documented isolatedNetworks adaptation keeps an external network on native up",
  async () => {
    const f = await fixture(HACK_DEV_COMPOSE);
    const path = await adaptation(f, {
      version: 1,
      isolatedNetworks: ["foreign-dev"],
    });
    const result = await cli(f, ["up"], {
      HACK_NATIVE_SHARED_SOURCE: "1",
      HACK_NATIVE_ADAPTATION: path,
    });
    expect(result.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(result.output).not.toContain("HACK_RUNTIME_BACKEND=compose");
    // The check passed: native start went on to its source preflight and,
    // after applying the adaptation in native review, to `runtime up`.
    expect(result.output).toMatch(RUNTIME_REQUEST_LINE);
    const calls = await f.calls();
    expect(calls).toEqual(ADMITTED_START_REQUESTS);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "the same adaptation lets native restart reach its own preflight",
  async () => {
    const f = await fixture(HACK_DEV_COMPOSE);
    const path = await adaptation(f, {
      version: 1,
      isolatedNetworks: ["foreign-dev"],
    });
    const result = await cli(f, ["restart"], {
      HACK_NATIVE_SHARED_SOURCE: "1",
      HACK_NATIVE_ADAPTATION: path,
    });
    // Restart preflight refuses a project with no run, after the check.
    expectOneClosedLine(
      result,
      "Native restart has no existing run; use hack up for initial startup."
    );
    expect(await f.calls()).toEqual([]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "an adaptation that isolates a different network still refuses the external one",
  async () => {
    const f = await fixture(HACK_DEV_COMPOSE);
    f.env({});
    const path = await adaptation(f, {
      version: 1,
      isolatedNetworks: ["other-net"],
    });
    const before = await tree(f.root);
    const result = await cli(f, ["up"], {
      HACK_NATIVE_SHARED_SOURCE: "1",
      HACK_NATIVE_ADAPTATION: path,
    });
    expectOneClosedLine(
      result,
      `E_NATIVE_PROJECT_UNSUPPORTED: Native \`hack up\` does not support an external Compose network; ${selection(f.project)} Foreign external networks: foreign-dev.`
    );
    expect(await f.calls()).toEqual([]);
    expect(await tree(f.root)).toEqual(before);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "an invalid adaptation refuses with native start's closed line before any request",
  async () => {
    const f = await fixture(HACK_DEV_COMPOSE);
    f.env({});
    const path = await adaptation(f, {
      version: 2,
      isolatedNetworks: ["foreign-dev"],
    });
    const before = await tree(f.root);
    const result = await cli(f, ["up"], {
      HACK_NATIVE_SHARED_SOURCE: "1",
      HACK_NATIVE_ADAPTATION: path,
    });
    expectOneClosedLine(
      result,
      "E_CONFIG_INVALID: Native project adaptation is invalid or conflicts with declared configuration; values omitted."
    );
    expect(await f.calls()).toEqual([]);
    expect(await tree(f.root)).toEqual(before);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "native doctor applies the same adaptation before reporting",
  async () => {
    const f = await fixture(HACK_DEV_COMPOSE);
    const path = await adaptation(f, {
      version: 1,
      isolatedNetworks: ["foreign-dev"],
    });
    const result = await cli(f, ["doctor", "--json"], {
      HACK_NATIVE_ADAPTATION: path,
    });
    const envelope: unknown = JSON.parse(
      result.output.slice(result.output.indexOf("{"))
    );
    expect(envelope).toMatchObject({
      data: {
        checks: expect.arrayContaining([
          expect.objectContaining({
            id: "compose backend features",
            status: "ok",
            composeBackend: { features: [] },
          }),
        ]),
      },
    });
  },
  SPAWN_TIMEOUT_MS
);

test(
  "native doctor reports the same features for the current project, value-free",
  async () => {
    const f = await fixture({
      services: { web: { image: IMAGE, platform: "linux/amd64" } },
      networks: { "shared-dev-net": { external: true } },
      volumes: { "shared-dev-data": { external: true } },
    });
    const result = await cli(f, ["doctor", "--json"], {});
    const envelope: unknown = JSON.parse(
      result.output.slice(result.output.indexOf("{"))
    );
    expect(envelope).toMatchObject({
      ok: true,
      data: {
        checks: expect.arrayContaining([
          expect.objectContaining({
            id: "compose backend features",
            status: "warn",
            composeBackend: {
              features: [
                "external_network",
                "external_volume",
                "foreign_platform",
              ],
            },
          }),
        ]),
      },
    });
    expect(result.output).toContain("HACK_RUNTIME_BACKEND=compose");
    expect(result.output).toContain("an external Compose volume");
    expect(result.output).not.toContain("shared-dev-net");
    expect(result.output).not.toContain("shared-dev-data");
    expect(result.output).not.toContain("linux/amd64");
  },
  SPAWN_TIMEOUT_MS
);

test(
  "with HACK_NATIVE_BUILDS=0, native doctor warns for a basic build that native up refuses",
  async () => {
    const f = await fixture({ services: { web: { build: ".." } } });
    const result = await cli(f, ["doctor", "--json"], {
      HACK_NATIVE_BUILDS: "0",
    });
    const envelope: unknown = JSON.parse(
      result.output.slice(result.output.indexOf("{"))
    );
    expect(envelope).toMatchObject({
      data: {
        checks: expect.arrayContaining([
          expect.objectContaining({
            id: "compose backend features",
            status: "warn",
            composeBackend: {
              features: [],
              nativeUpRefusals: ["basic_build"],
            },
          }),
        ]),
      },
    });
    expect(result.output).toContain("hack config import --dry-run");
  },
  SPAWN_TIMEOUT_MS
);

test(
  "by default, native doctor reports no refusal for a basic build that native up builds",
  async () => {
    // HACK-2532: native builds are on unless HACK_NATIVE_BUILDS=0.
    const f = await fixture({ services: { web: { build: ".." } } });
    const result = await cli(f, ["doctor", "--json"], {});
    const envelope: unknown = JSON.parse(
      result.output.slice(result.output.indexOf("{"))
    );
    expect(envelope).toMatchObject({
      data: {
        checks: expect.arrayContaining([
          expect.objectContaining({
            id: "compose backend features",
            status: "ok",
            composeBackend: { features: [] },
          }),
        ]),
      },
    });
    expect(result.output).not.toContain("basic_build");
    expect(result.output).not.toContain("HACK_NATIVE_BUILDS");
  },
  SPAWN_TIMEOUT_MS
);

test(
  "native up --detach reports the background owner's refusal before VM work as one closed line",
  async () => {
    const f = await fixture({ services: { web: { image: IMAGE } } });
    const result = await cli(f, ["up", "--detach"], {});
    // HACK-2339: the owner refuses before VM work (no project share), and
    // that refusal, not "not confirmed", is the detached result.
    expectOneClosedLine(
      result,
      `E_PERMISSION: Native up requires HACK_NATIVE_SHARED_SOURCE=1 or a project share grant. Set "sharedSource": true and include this checkout's absolute path in "projectRoots" in "${join(f.root, "user-home/.config/hack/native/backend-fixture/settings.json")}" (version 1, file mode 0600, directory mode 0700). For one command, set HACK_NATIVE_SHARED_SOURCE=1. The share includes ignored files.`
    );
    expect(await f.calls()).toEqual([]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a null service platform is unset, as in native review, and passes the check",
  async () => {
    const f = await fixture({
      services: { web: { image: IMAGE, platform: null } },
    });
    const result = await cli(f, ["up"]);
    expect(result.output).not.toContain("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(result.output).not.toContain("HACK_RUNTIME_BACKEND=compose");
    // The check passed and native review admitted the null platform: native
    // start reached its source preflight and then `runtime up`.
    expect(result.output).toMatch(RUNTIME_REQUEST_LINE);
    const calls = await f.calls();
    expect(calls).toEqual(ADMITTED_START_REQUESTS);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "control: the check does not follow extends or include into another file",
  async () => {
    for (const compose of [
      {
        services: {
          web: {
            image: IMAGE,
            extends: { file: "base.yml", service: "amd64" },
          },
        },
      },
      { include: ["base.yml"], services: { web: { image: IMAGE } } },
    ]) {
      const f = await fixture(compose);
      await writeFile(
        join(f.project, ".hack", "base.yml"),
        JSON.stringify({
          services: { amd64: { image: IMAGE, platform: "linux/amd64" } },
          networks: { edge: { external: true } },
          volumes: { data: { external: true } },
        })
      );
      const result = await cli(f, ["up"]);
      // Only `.hack/docker-compose.yml` is classified, as native start reads
      // it; the native runtime's own review owns `extends` and `include`.
      expect(result.output).not.toContain("HACK_RUNTIME_BACKEND=compose");
      expect(result.output).toMatch(RUNTIME_REQUEST_LINE);
      const calls = await f.calls();
      expect(calls).toEqual(ADMITTED_START_REQUESTS);
    }
  },
  SPAWN_TIMEOUT_MS
);
