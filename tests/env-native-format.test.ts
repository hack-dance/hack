import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

// HACK-2904: `hack env` works in a native-format project with the same
// layers, scopes and key handling as a Compose-format project. Service names
// come from the native file. A native project never falls back to the legacy
// `.hack/.env` or keychain path, which the native engine does not read.
const ENTRY = resolve(import.meta.dir, "../index.ts");
const IMAGE = `sha256:${"a".repeat(64)}`;
const CLI_TEST_TIMEOUT_MS = 240_000;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function nativeProject(
  file: "hack.config.json" | "hack.project.json" = "hack.config.json"
): Promise<string> {
  const parent = await realpath(
    await mkdtemp(join(tmpdir(), "hack-env-native-"))
  );
  roots.push(parent);
  const root = join(parent, "acme-web");
  await mkdir(join(root, ".hack"), { recursive: true, mode: 0o700 });
  await chmod(root, 0o700);
  await writeFile(
    join(root, ".hack", file),
    JSON.stringify({
      schema_version: 1,
      name: "acme-web",
      services: { web: { image: IMAGE }, api: { image: IMAGE } },
      jobs: { migrate: { image: IMAGE } },
    })
  );
  return root;
}

async function hack(
  root: string,
  argv: readonly string[],
  stdin?: string
): Promise<{ exit: number; stdout: string; stderr: string }> {
  const child = Bun.spawn([process.execPath, "--no-env-file", ENTRY, ...argv], {
    cwd: root,
    env: privateCliEnv({
      root,
      env: { HACK_NO_INTERACTIVE: "1", HACK_DAEMON_AUTOSTART_DISABLE: "1" },
    }),
    stdin: stdin === undefined ? "ignore" : new Blob([stdin]),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exit] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { exit, stdout, stderr };
}

const NATIVE_REFUSAL = "This command reads only the legacy format";

function expectOk(result: { exit: number; stdout: string; stderr: string }) {
  expect(`${result.stdout}${result.stderr}`).not.toContain(NATIVE_REFUSAL);
  expect(result.exit).toBe(0);
}

test(
  "set writes the default env layer (never .hack/.env), and get reads it, global and per service",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "FOO", "bar"]));
    expectOk(
      await hack(root, ["env", "set", "SVC", "web-only", "--service", "web"])
    );
    expect((await readdir(join(root, ".hack"))).sort()).toContain(
      "hack.env.default.yaml"
    );
    expect(await readdir(join(root, ".hack"))).not.toContain(".env");
    const global = await hack(root, ["env", "get", "FOO"]);
    expectOk(global);
    expect(global.stdout).toBe("bar");
    const scoped = await hack(root, ["env", "get", "SVC", "--service", "web"]);
    expectOk(scoped);
    expect(scoped.stdout).toBe("web-only");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "add is the same as set, including a worktree-local value",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "add", "A1", "v1"]));
    expectOk(await hack(root, ["env", "add", "A2", "v2", "--local"]));
    expect(await readdir(join(root, ".hack"))).toContain("hack.env.local.yaml");
    expect((await hack(root, ["env", "get", "A2"])).stdout).toBe("v2");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a secret from stdin is encrypted in the service layer with the project key",
  async () => {
    const root = await nativeProject();
    expectOk(
      await hack(
        root,
        [
          "env",
          "set",
          "PROBE_TOKEN",
          "--secret",
          "--service",
          "web",
          "--value-stdin",
        ],
        "s3cr3t"
      )
    );
    const layer = await Bun.file(
      join(root, ".hack/hack.env.default.yaml")
    ).text();
    expect(layer).toContain("PROBE_TOKEN");
    expect(layer).not.toContain("s3cr3t");
    const read = await hack(root, [
      "env",
      "get",
      "PROBE_TOKEN",
      "--service",
      "web",
    ]);
    expectOk(read);
    expect(read.stdout).toBe("s3cr3t");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "list uses the native file's services and jobs as the known scopes",
  async () => {
    const root = await nativeProject("hack.project.json");
    expectOk(await hack(root, ["env", "set", "W", "1", "--service", "web"]));
    expectOk(
      await hack(root, ["env", "set", "J", "1", "--service", "migrate"])
    );
    expectOk(await hack(root, ["env", "set", "N", "1", "--service", "nope"]));
    const listed = await hack(root, ["env", "list", "--json"]);
    expectOk(listed);
    const data = JSON.parse(listed.stdout) as {
      unknown_scopes: string[];
      scopes: string[];
    };
    expect(data.unknown_scopes).toEqual(["nope"]);
    expect(data.scopes).toEqual(
      expect.arrayContaining(["global", "web", "migrate"])
    );
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "explain describes a value without printing it",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "FOO", "hidden-value"]));
    const explained = await hack(root, ["env", "explain", "FOO"]);
    expectOk(explained);
    expect(explained.stdout).toContain("FOO");
    expect(explained.stdout).not.toContain("hidden-value");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "unset removes the value",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "FOO", "bar"]));
    expectOk(await hack(root, ["env", "unset", "FOO"]));
    expect((await hack(root, ["env", "get", "FOO"])).exit).not.toBe(0);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "protect lists plaintext keys in the layers",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "PLAIN", "x"]));
    const listed = await hack(root, ["env", "protect"]);
    expectOk(listed);
    expect(listed.stdout).toContain("PLAIN");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "hydrate imports into the machine-local layer",
  async () => {
    const root = await nativeProject();
    const input = join(root, "..", "values.env");
    await writeFile(input, "H1=hv\n", { mode: 0o600 });
    expectOk(
      await hack(root, ["env", "hydrate", "--format", "env", "--file", input])
    );
    expect((await hack(root, ["env", "get", "H1"])).stdout).toBe("hv");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "an overlay selected with --env gets its own layer",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "S1", "sv", "--env", "staging"]));
    expect(await readdir(join(root, ".hack"))).toContain(
      "hack.env.staging.yaml"
    );
    expect(
      (await hack(root, ["env", "get", "S1", "--env", "staging"])).stdout
    ).toBe("sv");
    const overlays = await hack(root, ["env", "overlay", "list", "--json"]);
    expectOk(overlays);
    expect(overlays.stdout).toContain("staging");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "exec injects the resolved global env into a host command",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "G1", "v1"]));
    const ran = await hack(root, ["env", "exec", "--", "printenv", "G1"]);
    expectOk(ran);
    expect(ran.stdout.trim()).toBe("v1");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "backend status reads the project's backend settings",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "backend", "status"]));
  },
  CLI_TEST_TIMEOUT_MS
);
