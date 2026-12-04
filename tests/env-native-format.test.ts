import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { resolveProjectEnvConfigForNativeSelection } from "../src/lib/project-env-config.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2904: `hack env` works in a native-format project with the same
// layers, scopes and key handling as a Compose-format project. Service names
// come from the native file. A native project never falls back to the legacy
// `.hack/.env` or keychain path, which the native engine does not read.
const ENTRY = resolve(import.meta.dir, "../index.ts");
const IMAGE = `sha256:${"a".repeat(64)}`;
const COMPILER = requireTestConfigCompiler();
const CLI_TEST_TIMEOUT_MS = 240_000;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function nativeProject(
  file: "hack.config.json" | "hack.project.json" = "hack.config.json",
  extra: Record<string, unknown> = {}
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
      ...extra,
    })
  );
  return root;
}

async function git(cwd: string, argv: readonly string[]): Promise<void> {
  const child = Bun.spawn(["git", ...argv], {
    cwd,
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      HOME: cwd,
      GIT_AUTHOR_NAME: "fixture",
      GIT_AUTHOR_EMAIL: "fixture@example.test",
      GIT_COMMITTER_NAME: "fixture",
      GIT_COMMITTER_EMAIL: "fixture@example.test",
    },
    stdout: "ignore",
    stderr: "pipe",
  });
  if ((await child.exited) !== 0) {
    throw new Error(
      `git ${argv[0]} failed: ${await new Response(child.stderr).text()}`
    );
  }
}

async function hack(
  root: string,
  argv: readonly string[],
  stdin?: string,
  extraEnv: Readonly<Record<string, string>> = {}
): Promise<{ exit: number; stdout: string; stderr: string }> {
  const child = Bun.spawn([process.execPath, "--no-env-file", ENTRY, ...argv], {
    cwd: root,
    env: privateCliEnv({
      root,
      env: {
        HACK_NO_INTERACTIVE: "1",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_CONFIG_COMPILER_BINARY: COMPILER,
        HACK_HOME: join(root, "..", "hack-home"),
        ...extraEnv,
      },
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

test(
  "with no layer yet, reads are empty: no legacy .env or keychain fallback, and no file is written",
  async () => {
    const root = await nativeProject();
    // A retained legacy contract and .env the native engine never reads.
    await writeFile(join(root, ".hack/.env"), "LEGACY_ONLY=from-dotenv\n");
    await writeFile(
      join(root, ".hack/hack.env.json"),
      JSON.stringify({
        version: 1,
        vars: [{ key: "LEGACY_ONLY", source: "plain_env" }],
      })
    );
    const before = (await readdir(join(root, ".hack"))).sort();
    const got = await hack(root, ["env", "get", "LEGACY_ONLY"]);
    expect(got.exit).not.toBe(0);
    expect(got.stdout).not.toContain("from-dotenv");
    const listed = await hack(root, ["env", "list", "--json"]);
    expectOk(listed);
    // The layered listing: no value comes from the retained .env
    // (`materialized_keys` only reports that compatibility file).
    const data = JSON.parse(listed.stdout) as {
      format: string;
      vars: unknown[];
    };
    expect(data.format).toBe("project_env_config_v1");
    expect(data.vars).toEqual([]);
    const ran = await hack(root, [
      "env",
      "exec",
      "--",
      "printenv",
      "LEGACY_ONLY",
    ]);
    expect(ran.stdout).not.toContain("from-dotenv");
    expect((await readdir(join(root, ".hack"))).sort()).toEqual(before);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "the default overlay is the start's: a checkout hack.local.json overrides the project's",
  async () => {
    const root = await nativeProject("hack.config.json", {
      environment: { default_overlay: "qa" },
    });
    expectOk(await hack(root, ["env", "set", "V", "qa-value", "--env", "qa"]));
    expectOk(
      await hack(root, ["env", "set", "V", "dev-value", "--env", "dev"])
    );
    expect((await hack(root, ["env", "get", "V"])).stdout).toBe("qa-value");
    await writeFile(
      join(root, ".hack/hack.local.json"),
      JSON.stringify({
        schema_version: 1,
        environment: { default_overlay: "dev" },
      })
    );
    expect((await hack(root, ["env", "get", "V"])).stdout).toBe("dev-value");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a linked worktree reads its layers and inherits the primary's local values, as the start does",
  async () => {
    const root = await nativeProject();
    await writeFile(
      join(root, ".gitignore"),
      ".hack/hack.env.local.yaml\n.hack/.hack.secret.key\n.hack.secret.key\n"
    );
    await git(root, ["init", "-q", "-b", "main"]);
    await git(root, ["add", "."]);
    await git(root, ["commit", "-q", "-m", "fixture"]);
    expectOk(await hack(root, ["env", "set", "SHARED", "s1"]));
    expectOk(
      await hack(root, ["env", "set", "PRIMARY_LOCAL", "p1", "--local"])
    );
    await git(root, ["add", "."]);
    await git(root, ["commit", "-q", "-m", "layers"]);
    const linked = join(root, "..", "linked");
    await git(root, ["worktree", "add", "-q", linked, "-b", "feature"]);
    await chmod(linked, 0o700);
    expect((await hack(linked, ["env", "get", "SHARED"])).stdout).toBe("s1");
    const inherited = await hack(linked, ["env", "get", "PRIMARY_LOCAL"]);
    expectOk(inherited);
    expect(inherited.stdout).toBe("p1");
    // The native start ignores HACK_WORKTREE_INHERIT_LOCAL, so env does too.
    const optOut = await hack(
      linked,
      ["env", "get", "PRIMARY_LOCAL"],
      undefined,
      {
        HACK_WORKTREE_INHERIT_LOCAL: "0",
      }
    );
    expect(optOut.stdout).toBe("p1");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "--project selects a registered native-format project",
  async () => {
    const root = await nativeProject();
    const home = join(root, "..", "hack-home");
    await mkdir(home, { recursive: true, mode: 0o700 });
    await writeFile(
      join(home, "projects.json"),
      `${JSON.stringify(
        {
          version: 1,
          projects: [
            {
              id: "acme-web-identity",
              name: "acme-web",
              repoRoot: root,
              projectDir: join(root, ".hack"),
              projectDirName: ".hack",
              createdAt: "2026-01-01T00:00:00Z",
            },
          ],
        },
        null,
        2
      )}\n`,
      { mode: 0o600 }
    );
    const elsewhere = join(root, "..");
    expectOk(await hack(root, ["env", "set", "REG", "r1"]));
    const read = await hack(
      elsewhere,
      ["env", "get", "REG", "--project", "acme-web"],
      undefined,
      { HACK_HOME: home }
    );
    if (read.exit !== 0) {
      throw new Error(`--project read failed: ${read.stdout}${read.stderr}`);
    }
    expectOk(read);
    expect(read.stdout).toBe("r1");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "two concurrent first writes keep both values",
  async () => {
    const root = await nativeProject();
    const [first, second] = await Promise.all([
      hack(root, ["env", "set", "ONE", "1"]),
      hack(root, ["env", "set", "TWO", "2"]),
    ]);
    expectOk(first);
    expectOk(second);
    expect((await hack(root, ["env", "get", "ONE"])).stdout).toBe("1");
    expect((await hack(root, ["env", "get", "TWO"])).stdout).toBe("2");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a linked layer is refused, as the native engine refuses it",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "FOO", "bar"]));
    const real = join(root, ".hack/real.yaml");
    await Bun.write(
      real,
      await Bun.file(join(root, ".hack/hack.env.default.yaml")).text()
    );
    await rm(join(root, ".hack/hack.env.default.yaml"));
    await symlink("real.yaml", join(root, ".hack/hack.env.default.yaml"));
    const got = await hack(root, ["env", "get", "FOO"]);
    expect(got.exit).not.toBe(0);
    expect(got.stdout).not.toContain("bar");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "what env get reads is what the native start resolves, per service and global",
  async () => {
    const root = await nativeProject();
    expectOk(await hack(root, ["env", "set", "SHARED", "g"]));
    expectOk(await hack(root, ["env", "set", "SVC", "w", "--service", "web"]));
    const cli = {
      shared: (await hack(root, ["env", "get", "SHARED"])).stdout,
      svc: (await hack(root, ["env", "get", "SVC", "--service", "web"])).stdout,
    };
    const native = await resolveProjectEnvConfigForNativeSelection({
      projectRoot: root,
      overlay: null,
      inheritLocal: true,
      declaredWorkloadNames: ["api", "migrate", "web"],
    });
    expect(native.globalEnv.SHARED).toBe(cli.shared);
    expect(native.workloadEnv.web?.SVC).toBe(cli.svc);
    expect(native.workloadEnv.api?.SVC).toBeUndefined();
  },
  CLI_TEST_TIMEOUT_MS
);
