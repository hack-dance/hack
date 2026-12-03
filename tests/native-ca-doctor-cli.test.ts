import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

const CLI = join(import.meta.dir, "..", "index.ts");

async function fixtureRoot(): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "native-ca-cli-")));
  roots.push(root);
  return root;
}

/** Runs the source CLI from `cwd` (default: a fresh directory outside any project). */
async function invoke(
  args: string[],
  cwd?: string,
  pool?: { graph_runs: number; pool_idle: boolean; live_runs: string[] },
  brew?: "present" | "absent"
) {
  const root = await fixtureRoot();
  if (brew === "present") {
    await writeFile(join(root, "brew"), `#!/bin/sh\nprintf '%s\\n' "$PWD"\n`, {
      mode: 0o700,
    });
  }
  const binary = pool ? join(root, "hack-native") : "/nonexistent/hack-native";
  const home = pool ? join(root, "native home") : "/nonexistent/native-home";
  if (pool) {
    await mkdir(home, { mode: 0o700 });
    await writeFile(
      binary,
      `#!/bin/sh
shift 2
if [ "$*" = "runtime status --json" ]; then
  printf '%s\\n' '${JSON.stringify({ phase: "running", process_alive: true, ...pool })}'
  exit 0
fi
exit 1
`,
      { mode: 0o700 }
    );
  }
  const child = Bun.spawn([process.execPath, CLI, ...args], {
    cwd: cwd ?? root,
    env: privateCliEnv({
      root,
      env: {
        ...(brew ? { PATH: `${root}:/usr/bin:/bin` } : {}),
        HACK_HOME: join(root, "home"),
        HACK_RUNTIME_BACKEND: "native",
        HACK_NATIVE_BINARY: binary,
        HACK_NATIVE_HOME: home,
        HACK_NO_INTERACTIVE: "1",
      },
    }),
    stdout: "pipe",
    stderr: "pipe",
    timeout: 5000,
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { stdout, stderr, code, binary, home };
}

function nativeChecks(envelope: unknown): unknown[] {
  if (typeof envelope !== "object" || envelope === null) {
    return [];
  }
  const data: unknown = Reflect.get(envelope, "data");
  if (typeof data !== "object" || data === null) {
    return [];
  }
  const checks: unknown = Reflect.get(data, "checks");
  if (!Array.isArray(checks)) {
    return [];
  }
  return checks.filter((check: unknown) => {
    if (typeof check !== "object" || check === null) {
      return false;
    }
    const id: unknown = Reflect.get(check, "id");
    return typeof id === "string" && id.startsWith("native ");
  });
}

test("native Doctor reports unknown owner without consulting Docker-era CA state", async () => {
  const result = await invoke(
    ["doctor", "--json"],
    undefined,
    undefined,
    "present"
  );
  expect(result.code).toBe(0);
  const envelope: unknown = JSON.parse(result.stdout);
  const checks: Record<string, unknown>[] = [
    { id: "native runtime setup", status: "warn", scope: "machine" },
    { id: "native https owner", status: "warn" },
    { id: "native root trust", status: "warn" },
  ];
  if (process.platform === "darwin") {
    // The hack.local route check refuses before reading any host DNS file.
    checks.push({
      id: "native hack.local route",
      status: "warn",
      hackLocalRoute: { status: "refused", reason: "relay-not-verified" },
    });
  }
  checks.push({
    id: "native pool idle",
    status: "warn",
    detail:
      "Native runtime status unavailable; pool idleness could not be checked.",
    scope: "machine",
    nativePool: { state: "unknown", graphRuns: null },
  });
  if (process.platform === "darwin") {
    checks.push({
      id: "native temporary aliases",
      status: "warn",
      detail: "Temporary alias scan unavailable · hack native temp-aliases",
      scope: "machine",
    });
  }
  expect(envelope).toMatchObject({ ok: true });
  // Doctor also reports machine-wide install and project registry checks.
  // This test owns the native rows: their exact set, order and content.
  expect(nativeChecks(envelope)).toMatchObject(checks);
  expect(result.stdout).not.toContain("caddy local ca");
  expect(result.stdout).not.toContain("docker daemon");
});

test.skipIf(process.platform !== "darwin")(
  "native doctor omits Homebrew DNS on a Mac without brew or a repair receipt",
  async () => {
    const result = await invoke(
      ["doctor", "--json"],
      undefined,
      undefined,
      "absent"
    );
    expect(result.code).toBe(0);
    const checks = JSON.parse(result.stdout).data.checks;
    expect(
      checks.some((row: { id: string }) => row.id === "native pool idle")
    ).toBe(true);
    expect(
      checks.some((row: { id: string }) => row.id === "native hack.local route")
    ).toBe(false);
    expect(result.stdout + result.stderr).not.toContain("brew --prefix");
  }
);

test("plain native doctor prints the exact pool-stop action once after down, and omits it for a live project", async () => {
  for (const [graph_runs, live_runs] of [
    [1, []],
    [0, []],
    [1, ["live-project"]],
  ] as const) {
    const result = await invoke(["doctor"], undefined, {
      graph_runs,
      pool_idle: graph_runs === 0,
      live_runs: [...live_runs],
    });
    expect(result.code).toBe(0);
    const lines = result.stdout
      .split("\n")
      .filter((line) => line.includes("runtime down --json"));
    if (live_runs.length) {
      expect(lines).toEqual([]);
    } else {
      expect(lines).toHaveLength(1);
      expect(lines[0]).toContain(
        `${result.binary} --candidate-root '${result.home}' runtime down --json`
      );
    }
  }
}, 30_000);

test("native global trust refuses the stale Docker export path", async () => {
  const result = await invoke(["global", "trust"]);
  expect(result.code).toBe(1);
  expect(result.stdout + result.stderr).toContain(
    "hack doctor --fix --browser-url"
  );
  expect(result.stdout + result.stderr).toContain(
    "No Docker-era CA was installed"
  );
});

test("native Doctor audits the project env key value-free, including nested public copies", async () => {
  const project = await fixtureRoot();
  await mkdir(join(project, ".hack"));
  await writeFile(
    join(project, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: busybox\n"
  );
  const weakKey = "synthetic-weak-key";
  await writeFile(join(project, ".hack.secret.key"), `${weakKey}\n`, {
    mode: 0o600,
  });
  await chmod(join(project, ".hack.secret.key"), 0o600);
  await mkdir(join(project, "apps", "web", "public"), { recursive: true });
  await writeFile(
    join(project, "apps", "web", "public", ".hack.secret.key"),
    `${weakKey}\n`
  );

  const result = await invoke(["doctor", "--json"], project);

  expect(result.code).toBe(1);
  const envelope: unknown = JSON.parse(result.stdout);
  expect(envelope).toMatchObject({
    data: {
      checks: expect.arrayContaining([
        expect.objectContaining({
          id: "env key",
          status: "error",
          envKey: expect.objectContaining({
            findings: expect.arrayContaining([
              expect.objectContaining({
                code: "env-key-public-path",
                subject: "apps/web/public/.hack.secret.key",
              }),
              expect.objectContaining({ code: "env-key-wrong-length" }),
            ]),
          }),
        }),
      ]),
    },
  });
  const output = result.stdout + result.stderr;
  expect(output).not.toContain(weakKey);
  expect(output).not.toContain(project);
});

test("negative control: native Doctor outside a project adds no env key check", async () => {
  const result = await invoke(["doctor", "--json"]);
  expect(result.code).toBe(0);
  expect(result.stdout).not.toContain('"env key"');
});
