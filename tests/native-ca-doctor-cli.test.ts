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
  pool?: {
    graph_runs: number;
    pool_idle: boolean;
    live_runs: string[];
    phase?: string;
    process_alive?: boolean;
  },
  brew?: "present" | "absent",
  /** The stub's `runtime probe --profile development --json` reply. */
  probe?: unknown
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
${
  probe === undefined
    ? ""
    : `if [ "$*" = "runtime probe --profile development --json" ]; then
  printf '%s\\n' '${JSON.stringify(probe)}'
  exit 0
fi`
}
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
  // HACK-3001: with no runtime to ask, the start-capacity check says so.
  checks.push({
    id: "native start capacity",
    status: "warn",
    detail:
      "Hack could not check shared pool capacity. The runtime probe gave no answer.",
    scope: "machine",
    nativeStartCapacity: {
      state: "unknown",
      diskFreeBytes: null,
      diskRequiredBytes: null,
      firstStart: null,
      memoryAvailableBytes: null,
      memoryRequiredBytes: null,
      reasons: [],
    },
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

/**
 * HACK-3001: doctor asks the runtime the question a start would, and reports
 * the numbers a refused `hack up` prints, before the user tries one.
 */
const GIB = 1024 ** 3;
const STOPPED_POOL = {
  phase: "stopped",
  process_alive: false,
  graph_runs: 0,
  pool_idle: false,
  live_runs: [],
};
/** A `runtime probe --profile development --json` reply, as the runtime prints it. */
function probeReply(overrides: Record<string, unknown>) {
  return {
    profile: "development",
    host_supported: true,
    free_memory_bytes: 1 * GIB,
    minimum_free_memory_bytes: 10 * GIB,
    free_plus_file_cache_estimate_bytes: 24 * GIB,
    memory_budget_basis: "free-plus-file-cache-estimate",
    memory_pressure: "normal",
    memory_pressure_normal: true,
    disk_free_bytes: 200 * GIB,
    minimum_disk_free_bytes: 58 * GIB,
    disk_budget_basis: "new-pool-storage-overlay-host-reserve",
    one_minute_load: 2.5,
    load_ceiling: null,
    thermal_normal: true,
    swapouts: 0,
    admitted: true,
    reasons: [],
    ...overrides,
  };
}

function startCapacity(stdout: string): unknown {
  return nativeChecks(JSON.parse(stdout)).find(
    (check) =>
      typeof check === "object" &&
      check !== null &&
      Reflect.get(check, "id") === "native start capacity"
  );
}

test("native doctor limits the 58 GiB refusal to the shared pool in JSON and text", async () => {
  const probe = probeReply({
    disk_free_bytes: 55.5 * GIB,
    admitted: false,
    reasons: ["synthetic-secret-diagnostic"],
    refusal: {
      version: 1,
      reasons: [
        {
          kind: "disk",
          free_bytes: 55.5 * GIB,
          required_bytes: 58 * GIB,
          basis: "new-pool-storage-overlay-host-reserve",
          existing_pool_required_bytes: 16 * GIB,
        },
      ],
    },
  });
  const detail =
    "The shared pool cannot start now. This check does not cover Direct VMs. Free disk is 55.5 GiB. The first pool start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk space, then run hack up.";
  const json = await invoke(
    ["doctor", "--json"],
    undefined,
    STOPPED_POOL,
    undefined,
    probe
  );
  expect(json.code).toBe(0);
  expect(startCapacity(json.stdout)).toMatchObject({
    id: "native start capacity",
    status: "warn",
    area: "native",
    scope: "machine",
    detail,
    nativeStartCapacity: {
      state: "refused",
      diskFreeBytes: 55.5 * GIB,
      diskRequiredBytes: 58 * GIB,
      firstStart: true,
      memoryAvailableBytes: 24 * GIB,
      memoryRequiredBytes: 10 * GIB,
      reasons: [
        {
          kind: "disk",
          freeBytes: 55.5 * GIB,
          requiredBytes: 58 * GIB,
          basis: "new-pool-storage-overlay-host-reserve",
          existingPoolRequiredBytes: 16 * GIB,
        },
      ],
    },
  });
  expect(json.stdout).not.toContain("synthetic-secret-diagnostic");

  const plain = await invoke(
    ["doctor"],
    undefined,
    STOPPED_POOL,
    undefined,
    probe
  );
  expect(plain.code).toBe(0);
  const output = plain.stdout + plain.stderr;
  // The sentence is its own summary row, whole, however many other warnings
  // there are; the terminal may wrap it.
  const text = output.replace(/[│\s]+/g, " ");
  expect(text).toContain("The shared pool cannot start now.");
  expect(text).toContain("This check does not cover Direct VMs.");
  expect(text).not.toContain("native start would be refused");
  expect(text).toContain("Free disk is 55.5 GiB");
  expect(text).toContain("The first pool start needs 58 GiB free");
  expect(text).toContain("Free disk space, then run hack up.");
  expect(output).not.toContain("synthetic-secret-diagnostic");
}, 30_000);

test("native doctor reports room to start, and skips the probe while the VM runs", async () => {
  const admitted = await invoke(
    ["doctor", "--json"],
    undefined,
    STOPPED_POOL,
    undefined,
    probeReply({})
  );
  expect(admitted.code).toBe(0);
  expect(startCapacity(admitted.stdout)).toMatchObject({
    status: "ok",
    detail:
      "This Mac has room to start the shared pool. Free disk is 200 GiB (a first start needs 58 GiB). Available memory is 24 GiB (a start needs 10 GiB).",
    nativeStartCapacity: { state: "admitted", firstStart: true, reasons: [] },
  });

  // A running VM: a start joins it, so a refusing probe is never asked.
  const running = await invoke(
    ["doctor", "--json"],
    undefined,
    { graph_runs: 1, pool_idle: false, live_runs: ["live-project"] },
    undefined,
    probeReply({ admitted: false })
  );
  expect(running.code).toBe(0);
  expect(startCapacity(running.stdout)).toMatchObject({
    status: "ok",
    detail:
      "The shared pool is running. Projects that join it skip the pool startup check.",
    nativeStartCapacity: { state: "running", reasons: [] },
  });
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
