import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  expect,
  setDefaultTimeout,
  test,
} from "bun:test";
import { existsSync } from "node:fs";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  readlink,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { YAML } from "bun";

import {
  GLOBAL_DAEMON_DIR_NAME,
  GLOBAL_DAEMON_PID_FILENAME,
  GLOBAL_HACK_DIR_NAME,
} from "../src/constants.ts";
import {
  renderComposeEnvReferenceOverride,
  renderManagedComposeEnvOverride,
} from "../src/lib/compose-managed-env.ts";
import { resetNoInteractiveFlagForTests } from "../src/lib/interactivity.ts";
import { restoreEnv } from "./helpers/env.ts";
import { runFixtureGit } from "./helpers/fixture-git.ts";
import { registerScopedModuleMock } from "./helpers/scoped-module-mock.ts";

/**
 * Verifies `hack doctor --fix` under `HACK_NO_INTERACTIVE=1`:
 * - safe remediations (stale daemon pid/socket cleanup) apply automatically
 *   without prompting,
 * - destructive/system-level remediations (macOS System keychain repair)
 *   are skipped with a printed note instead of hanging on a prompt.
 *
 * Follows the module-mock pattern from tests/global-command.macos.test.ts.
 */

/**
 * Bun timeout for every case and hook here that sets none of its own, the
 * same 30 s most cases below already name. The cases wait on no timer: each
 * runs `hack doctor --fix` in process against a fixture project, with Docker
 * mocked, so its wall time is the doctor's file-system work and real `git`
 * probes, which grows with host load. The HACK-1695 contract migration case
 * takes 1.05 s alone on a 16-CPU Mac; with 12 test files running at once it
 * passed at up to 4.94 s and timed out at Bun's 5 s default in several runs,
 * while its assertions held. The timed-out case kept running after its
 * fixture was removed and failed the next case with an ENOENT from its
 * ingress-generation rename (HACK-2727). A hang guard, not a speed assertion;
 * `setDefaultTimeout` is scoped to this file.
 */
const DOCTOR_CASE_BUDGET_MS = 30_000;
setDefaultTimeout(DOCTOR_CASE_BUDGET_MS);

const runCalls: string[][] = [];
const runEnvs: (Record<string, string> | undefined)[] = [];
const execCalls: string[][] = [];
const noteCalls: string[] = [];
/**
 * Paths the mocked `git ls-files` reports as tracked generated files. Empty by
 * default, so the untrack step stays idle unless a test sets it.
 */
let trackedGeneratedPaths: string[] = [];
/** Exit code of the mocked `docker info`; 0 (reachable) unless a test sets it. */
let dockerInfoExitCode = 0;
/** A test's own `exec` answer, checked first; null falls through. */
let execOverride:
  | ((
      cmd: readonly string[]
    ) => { exitCode: number; stdout: string; stderr: string } | null)
  | null = null;
/** The `timeoutMs` each `docker compose version` run was given. */
const composeVersionTimeouts: (number | undefined)[] = [];

const dnsMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "node:dns/promises",
  overrides: {
    lookup: async () => {
      // Exercise missing-DNS remediation without depending on host resolvers.
      throw new Error("Fixture DNS is not configured");
    },
  },
});

const clackMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "@clack/prompts",
  overrides: {
    confirm: async () => {
      throw new Error(
        "confirm() must not be called under HACK_NO_INTERACTIVE=1"
      );
    },
    isCancel: () => false,
    note: (message: string) => {
      noteCalls.push(message);
    },
    spinner: () => ({
      start: () => {},
      stop: () => {},
    }),
  },
});

const shellMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/shell.ts",
  overrides: {
    exec: async (
      cmd: readonly string[],
      opts?: { readonly timeoutMs?: number }
    ) => {
      execCalls.push([...cmd]);
      const custom = execOverride?.(cmd) ?? null;
      if (custom !== null) {
        return custom;
      }
      if (cmd[0] === "docker" && cmd[1] === "info") {
        return { exitCode: dockerInfoExitCode, stdout: "", stderr: "" };
      }
      // Doctor runs the Compose plugin, not just a PATH lookup (HACK-2673).
      if (cmd[0] === "docker" && cmd[1] === "compose" && cmd[2] === "version") {
        composeVersionTimeouts.push(opts?.timeoutMs);
        return { exitCode: 0, stdout: "2.40.3\n", stderr: "" };
      }
      if (cmd[0] === "docker" && cmd[1] === "network" && cmd[2] === "inspect") {
        return { exitCode: 0, stdout: "[]", stderr: "" };
      }
      // The fixture project root counts as a git work tree for the
      // `.hack/.gitignore` doctor step (probed from the root, so a symlinked
      // `.hack` is not followed); every other git probe stays absent.
      if (
        cmd[0] === "git" &&
        cmd.at(-1) === "--is-inside-work-tree" &&
        typeof cmd[2] === "string" &&
        cmd[2].endsWith("/project")
      ) {
        return { exitCode: 0, stdout: "true\n", stderr: "" };
      }
      if (cmd[0] === "git" && cmd[3] === "ls-files") {
        return {
          exitCode: 0,
          stdout: trackedGeneratedPaths.map((path) => `${path}\0`).join(""),
          stderr: "",
        };
      }
      if (cmd[0] === "git" && cmd[3] === "rm" && cmd[4] === "--cached") {
        return { exitCode: 0, stdout: "", stderr: "" };
      }
      return { exitCode: 1, stdout: "", stderr: "" };
    },
    execOrThrow: async () => ({ exitCode: 0, stdout: "", stderr: "" }),
    run: async (
      cmd: readonly string[],
      opts?: { readonly env?: Record<string, string> }
    ) => {
      runCalls.push([...cmd]);
      runEnvs.push(opts?.env);
      return 0;
    },
    findExecutableInPath: (name?: string) => {
      if (name === "hack" || name === "bun" || name === "docker") {
        return `/usr/local/bin/${name}`;
      }
      return null;
    },
    CommandError: class CommandError extends Error {},
  },
});

const osMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/os.ts",
  overrides: {
    isMac: () => true,
    isLinux: () => false,
    openUrl: async () => 0,
  },
});

let tempDir: string | null = null;
let originalHome: string | undefined;
let originalNoInteractive: string | undefined;
let originalMutagenPath: string | undefined;
let originalLogger: string | undefined;
let originalDaemonAutostartDisable: string | undefined;

beforeAll(() => {
  dnsMock.activate();
  clackMock.activate();
  shellMock.activate();
  osMock.activate();
});

beforeEach(async () => {
  originalHome = process.env.HOME;
  originalNoInteractive = process.env.HACK_NO_INTERACTIVE;
  originalMutagenPath = process.env.HACK_MUTAGEN_PATH;
  originalLogger = process.env.HACK_LOGGER;
  originalDaemonAutostartDisable = process.env.HACK_DAEMON_AUTOSTART_DISABLE;
  // This fixture exercises daemon repair through a mocked shell. Its own
  // policy must be independent of the outer suite's daemon safety setting.
  Reflect.deleteProperty(process.env, "HACK_DAEMON_AUTOSTART_DISABLE");
  tempDir = await realpath(await mkdtemp(join(tmpdir(), "hack-doctor-fix-")));
  process.env.HOME = tempDir;
  process.env.HACK_NO_INTERACTIVE = "1";
  // Short-circuit mutagen path resolution so the fix flow never attempts a
  // real network install.
  process.env.HACK_MUTAGEN_PATH = "/usr/local/bin/mutagen";
  process.env.HACK_LOGGER = "console";
  runCalls.length = 0;
  runEnvs.length = 0;
  execCalls.length = 0;
  noteCalls.length = 0;
  trackedGeneratedPaths = [];
  dockerInfoExitCode = 0;
  execOverride = null;
  composeVersionTimeouts.length = 0;
});

afterEach(async () => {
  resetNoInteractiveFlagForTests();
  if (tempDir) {
    await rm(tempDir, { recursive: true, force: true });
    tempDir = null;
  }
  restoreEnv("HOME", originalHome);
  if (originalNoInteractive === undefined) {
    Reflect.deleteProperty(process.env, "HACK_NO_INTERACTIVE");
  } else {
    restoreEnv("HACK_NO_INTERACTIVE", originalNoInteractive);
  }
  if (originalMutagenPath === undefined) {
    Reflect.deleteProperty(process.env, "HACK_MUTAGEN_PATH");
  } else {
    restoreEnv("HACK_MUTAGEN_PATH", originalMutagenPath);
  }
  restoreEnv("HACK_LOGGER", originalLogger);
  restoreEnv("HACK_DAEMON_AUTOSTART_DISABLE", originalDaemonAutostartDisable);
});

afterAll(() => {
  dnsMock.deactivate();
  clackMock.deactivate();
  shellMock.deactivate();
  osMock.deactivate();
});

async function createProjectWithStaleDaemonPid(): Promise<string> {
  if (!tempDir) {
    throw new Error("tempDir not set");
  }
  const projectRoot = resolve(tempDir, "project");
  await mkdir(resolve(projectRoot, ".hack"), { recursive: true });
  await writeFile(
    resolve(projectRoot, ".hack", "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.19\n    env_file:\n      - path: .env\n        required: false\n"
  );

  // Outside supported Linux/macOS PID ranges, with no socket, so the status
  // resolves "stale" without ever identifying an unrelated live process.
  const daemonDir = resolve(
    tempDir,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_DAEMON_DIR_NAME
  );
  await mkdir(daemonDir, { recursive: true });
  await writeFile(
    resolve(daemonDir, GLOBAL_DAEMON_PID_FILENAME),
    "2147483647\n"
  );

  return projectRoot;
}

test("doctor --fix under HACK_NO_INTERACTIVE clears a stale daemon pid without prompting", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli([
    "doctor",
    "--fix",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);

  expect(code).toBe(0);
  // Safe remediation applied automatically: `hack daemon clear` was invoked
  // to clean up the stale pid/socket state.
  expect(runCalls).toEqual(
    expect.arrayContaining([expect.arrayContaining(["daemon", "clear"])])
  );
  // HACK-2052 owner decision: without a TTY the hackd repair may start the
  // daemon but never writes or reloads the systemd unit.
  const daemonEnvs = runCalls.flatMap((cmd, index) =>
    cmd.includes("daemon") ? [runEnvs[index]] : []
  );
  expect(daemonEnvs.length).toBeGreaterThan(0);
  for (const env of daemonEnvs) {
    expect(env?.HACK_DAEMON_SERVICE_READ_ONLY).toBe("1");
  }
}, 30_000);

test("doctor --fix under HACK_NO_INTERACTIVE skips macOS keychain repair and reports it", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli([
    "doctor",
    "--fix",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);

  expect(code).toBe(0);
  // Host TLS repair is safe to run non-interactively: it delegates to
  // `hack global trust`, which preflights sudo and skips only the System
  // keychain step while still writing the host trust env. It must NOT be
  // in the skipped-steps summary.
  const skippedNote = noteCalls.find((message) =>
    message.includes("Skipped (non-interactive")
  );
  if (skippedNote !== undefined) {
    expect(skippedNote).not.toContain("Repair macOS host TLS trust");
  }
}, 30_000);

test("doctor --fix never calls the raw clack confirm prompt under HACK_NO_INTERACTIVE", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli([
    "doctor",
    "--fix",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);

  // The clack `confirm` mock throws if invoked; reaching a normal exit code
  // proves every prompt site in the --fix path routed through confirmSafe's
  // non-interactive branch instead of the raw clack prompt.
  expect(code).toBe(0);
}, 30_000);

/** Fails the proxy's `docker compose -f <caddy> up` with this stderr. */
function failCaddyComposeUp(stderr: string): void {
  execOverride = (cmd) =>
    cmd[0] === "docker" &&
    cmd[1] === "compose" &&
    cmd[2] === "-f" &&
    cmd.includes("up")
      ? { exitCode: 1, stdout: "", stderr }
      : null;
}

async function runDoctorFix(projectRoot: string): Promise<number> {
  const { runCli } = await import("../src/cli/run.ts");
  return await runCli([
    "doctor",
    "--fix",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);
}

test("doctor --fix keeps the port hint when Compose reports a port Docker could not publish (HACK-2673)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  failCaddyComposeUp(
    "Error response from daemon: driver failed programming external connectivity on endpoint hack-dev-proxy-caddy-1: Bind for 0.0.0.0:443 failed: port is already allocated\n"
  );

  await runDoctorFix(projectRoot);

  const notes = noteCalls.join("\n");
  expect(notes).toContain("port is already allocated");
  expect(notes).toContain("could not start on ports 80 and 443");
  expect(notes).toContain("proxy.bind_address");
  expect(notes).not.toContain("did not report a problem with ports");
}, 30_000);

test("doctor --fix does not blame ports 80/443 when Compose's error names no port (HACK-2673)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  failCaddyComposeUp(
    "Error response from daemon: pull access denied for caddy, repository does not exist or may require 'docker login'\n"
  );

  await runDoctorFix(projectRoot);

  const notes = noteCalls.join("\n");
  expect(notes).toContain("pull access denied");
  expect(notes).toContain("did not report a problem with ports 80 or 443");
  expect(notes).not.toContain("could not start on ports");
}, 30_000);

test("doctor runs docker compose version within its check deadline (HACK-2673)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();

  await runDoctorFix(projectRoot);

  // The check's own deadline is 10s: the run inside it must end first, so
  // a hung plugin reports the coded hung-command result.
  expect(composeVersionTimeouts.length).toBeGreaterThan(0);
  for (const timeoutMs of composeVersionTimeouts) {
    expect(timeoutMs).toBeDefined();
    expect(timeoutMs ?? Number.POSITIVE_INFINITY).toBeLessThan(10_000);
  }
}, 30_000);

test("doctor --fix creates a missing .hack/.gitignore and keeps user lines on a repair (HACK-1278)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const gitignore = resolve(projectRoot, ".hack", ".gitignore");
  expect(await lstat(gitignore).catch(() => null)).toBeNull();

  const { runCli } = await import("../src/cli/run.ts");
  const fix = () =>
    runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot]);
  expect(await fix()).toBe(0);
  const created = await readFile(gitignore, "utf8");
  expect(created).toContain(".internal/\n");
  expect(created).toContain("# end managed by hack");
  expect(noteCalls.join("\n")).toContain("Created .hack/.gitignore.");

  await writeFile(gitignore, "my-own-entry\n");
  noteCalls.length = 0;
  expect(await fix()).toBe(0);
  const repaired = await readFile(gitignore, "utf8");
  expect(repaired.startsWith("my-own-entry\n")).toBe(true);
  expect(repaired).toContain(".internal/\n");
  expect(noteCalls.join("\n")).toContain("Updated .hack/.gitignore.");
}, 30_000);

test("doctor --fix leaves a read-only .hack/.gitignore without the managed block unchanged (HACK-1363)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const gitignore = resolve(projectRoot, ".hack", ".gitignore");
  await writeFile(gitignore, "my-own-entry\n");
  await chmod(gitignore, 0o444);
  try {
    const { runCli } = await import("../src/cli/run.ts");
    expect(
      await runCli([
        "doctor",
        "--fix",
        "--no-interactive",
        "--path",
        projectRoot,
      ])
    ).toBe(0);
    expect(await readFile(gitignore, "utf8")).toBe("my-own-entry\n");
    expect((await lstat(gitignore)).mode & 0o777).toBe(0o444);
    expect(noteCalls.join("\n")).not.toContain("Updated .hack/.gitignore.");
  } finally {
    await chmod(gitignore, 0o644);
  }
}, 30_000);

test("doctor --fix untracks generated files but leaves a read-only outdated .hack/.gitignore alone (HACK-1363)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const gitignore = resolve(projectRoot, ".hack", ".gitignore");
  await writeFile(gitignore, "my-own-entry\n");
  await chmod(gitignore, 0o444);
  trackedGeneratedPaths = [".hack/.env"];
  try {
    const { runCli } = await import("../src/cli/run.ts");
    const { HACK_DIR_GITIGNORE_READ_ONLY_WARNING } = await import(
      "../src/lib/project-env-config.ts"
    );
    expect(
      await runCli([
        "doctor",
        "--fix",
        "--no-interactive",
        "--path",
        projectRoot,
      ])
    ).toBe(0);
    expect(
      execCalls.some((cmd) => cmd[3] === "rm" && cmd.at(-1) === ".hack/.env")
    ).toBe(true);
    expect(await readFile(gitignore, "utf8")).toBe("my-own-entry\n");
    expect((await lstat(gitignore)).mode & 0o777).toBe(0o444);
    const notes = noteCalls.join("\n");
    expect(notes).toContain(
      "Removed 1 path(s) from the git index; .hack/.gitignore was left alone."
    );
    expect(notes).toContain(HACK_DIR_GITIGNORE_READ_ONLY_WARNING);
    expect(notes).not.toContain("and ensured .hack/.gitignore");
  } finally {
    await chmod(gitignore, 0o644);
  }
}, 30_000);

const OUTSIDE_IGNORE_TEXT = "outside-file-must-not-change\n";

test("doctor --fix never writes through a symlinked .hack/.gitignore", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  if (!tempDir) {
    throw new Error("tempDir not set");
  }
  const outside = resolve(tempDir, "outside-ignore");
  await writeFile(outside, OUTSIDE_IGNORE_TEXT);
  const gitignore = resolve(projectRoot, ".hack", ".gitignore");
  await symlink(outside, gitignore);

  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot])
  ).toBe(0);

  expect(await readFile(outside, "utf8")).toBe(OUTSIDE_IGNORE_TEXT);
  expect((await lstat(gitignore)).isSymbolicLink()).toBe(true);
  expect(await readlink(gitignore)).toBe(outside);
}, 30_000);

test("doctor --fix refuses an outside .hack without writing .gitignore (HACK-1685)", async () => {
  if (!tempDir) {
    throw new Error("tempDir not set");
  }
  const projectRoot = resolve(tempDir, "project");
  const outsideDir = resolve(tempDir, "outside-hack");
  await mkdir(projectRoot, { recursive: true });
  await mkdir(outsideDir);
  await writeFile(
    resolve(outsideDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.19\n"
  );
  const hackDir = resolve(projectRoot, ".hack");
  await symlink(outsideDir, hackDir);

  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot])
  ).toBe(1);

  expect(await readdir(outsideDir)).toEqual(["docker-compose.yml"]);
  expect(
    await readFile(resolve(outsideDir, "docker-compose.yml"), "utf8")
  ).toBe("services:\n  api:\n    image: alpine:3.19\n");
  expect((await lstat(hackDir)).isSymbolicLink()).toBe(true);
  expect(await readlink(hackDir)).toBe(outsideDir);
}, 30_000);

test("doctor --fix removes a literal Compose env override and keeps a reference-only one (HACK-1273)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const canary = "doctor-fix-synthetic-canary";
  const projection = {
    targetServices: ["api"],
    globalEnv: {},
    serviceEnv: { api: { TOKEN: canary } },
  };
  const internal = resolve(projectRoot, ".hack", ".internal");
  const path = resolve(internal, "compose.env.override.yml");
  await mkdir(internal, { recursive: true });
  await writeFile(path, renderManagedComposeEnvOverride(projection) ?? "", {
    mode: 0o600,
  });

  const { runCli } = await import("../src/cli/run.ts");
  const fix = () =>
    runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot]);
  expect(await fix()).toBe(0);
  expect(await lstat(path).catch(() => null)).toBeNull();
  expect(noteCalls.join("\n")).toContain(
    "Removed .hack/.internal/compose.env.override.yml (values omitted)."
  );

  const references = renderComposeEnvReferenceOverride(projection)?.text ?? "";
  await writeFile(path, references, { mode: 0o600 });
  noteCalls.length = 0;
  expect(await fix()).toBe(0);
  expect(await readFile(path, "utf8")).toBe(references);
  for (const message of noteCalls) {
    expect(message).not.toContain(canary);
  }
  // Two full doctor --fix runs; the default 5 s budget is too tight on CI.
}, 30_000);

test("doctor --fix removes a literal Compose env override from a native-format project and leaves its file alone (HACK-2923)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  // The same checkout as native-format: its own file, no Compose inputs.
  await rm(resolve(projectRoot, ".hack", "docker-compose.yml"));
  const nativeFile = resolve(projectRoot, ".hack", "hack.config.json");
  const native = JSON.stringify({
    schema_version: 1,
    name: "native-fix",
    services: { api: { image: `sha256:${"a".repeat(64)}` } },
  });
  await writeFile(nativeFile, native);
  const internal = resolve(projectRoot, ".hack", ".internal");
  const path = resolve(internal, "compose.env.override.yml");
  await mkdir(internal, { recursive: true });
  await writeFile(
    path,
    renderManagedComposeEnvOverride({
      targetServices: ["api"],
      globalEnv: {},
      serviceEnv: { api: { TOKEN: "native-fix-canary" } },
    }) ?? "",
    { mode: 0o600 }
  );
  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot])
  ).toBe(0);
  expect(await lstat(path).catch(() => null)).toBeNull();
  expect(noteCalls.join("\n")).toContain(
    "Removed .hack/.internal/compose.env.override.yml (values omitted)."
  );
  expect(await readFile(nativeFile, "utf8")).toBe(native);
}, 30_000);

test("doctor --fix leaves a file behind a symlinked .hack/.internal untouched (HACK-1316)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  if (!tempDir) {
    throw new Error("tempDir not set");
  }
  const canary = "doctor-fix-outside-canary";
  // An outside directory that happens to hold a file named like the override,
  // which is not a Compose override Hack can verify (the reported case).
  const outside = resolve(tempDir, "outside");
  await mkdir(outside);
  const override = resolve(outside, "compose.env.override.yml");
  await writeFile(override, `${canary}\n`);
  const internal = resolve(projectRoot, ".hack", ".internal");
  await symlink(outside, internal);

  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot])
  ).toBe(0);
  expect(await readFile(override, "utf8")).toBe(`${canary}\n`);
  expect(await readdir(outside)).toEqual(["compose.env.override.yml"]);
  expect((await lstat(internal)).isSymbolicLink()).toBe(true);
  const notes = noteCalls.join("\n");
  // Neither planned nor performed.
  expect(notes).not.toContain(".hack/.internal/compose.env.override.yml");
  expect(notes).not.toContain(canary);
  expect(notes).not.toContain(outside);
}, 30_000);

/*
 * HACK-1368: a candidate run (`hack-next`, or the bundled `hack-v5` entrypoint,
 * which also sets HACK_DAEMON_AUTOSTART_DISABLE=1) must not start hackd from
 * `doctor --fix`. Every hackd repair step runs `hack daemon ...` through the
 * first `hack` on PATH, which for a candidate is the stable CLI. The mocked
 * `run` records each step instead of executing it.
 */
const HACKD_REPAIR_CASES = [
  {
    label: "a hack-v5 entrypoint run",
    env: {
      HACK_CANDIDATE_ENTRYPOINT: "hack-v5",
      HACK_DAEMON_AUTOSTART_DISABLE: "1",
    },
    reason: "HACK_DAEMON_AUTOSTART_DISABLE=1",
  },
  {
    label: "a hack-next run",
    env: { HACK_CANDIDATE_ENTRYPOINT: "hack-next" },
    reason: "disabled for a candidate run",
  },
  {
    label: "the opt-out alone",
    env: { HACK_DAEMON_AUTOSTART_DISABLE: "1" },
    reason: "HACK_DAEMON_AUTOSTART_DISABLE=1",
  },
  {
    // Positive control: the same harness does clear and start hackd.
    label: "positive control: a stable run",
    env: {},
    reason: null,
  },
] as const;

const HACKD_REPAIR_ENV_KEYS = [
  "HACK_CANDIDATE_ENTRYPOINT",
  "HACK_DAEMON_AUTOSTART_DISABLE",
] as const;

for (const repairCase of HACKD_REPAIR_CASES) {
  test(`doctor --fix --no-interactive hackd repair: ${repairCase.label} (HACK-1368)`, async () => {
    const projectRoot = await createProjectWithStaleDaemonPid();
    const saved = HACKD_REPAIR_ENV_KEYS.map(
      (key) => [key, process.env[key]] as const
    );
    for (const key of HACKD_REPAIR_ENV_KEYS) {
      Reflect.deleteProperty(process.env, key);
    }
    Object.assign(process.env, repairCase.env);
    try {
      const { runCli } = await import("../src/cli/run.ts");
      expect(
        await runCli([
          "doctor",
          "--fix",
          "--no-interactive",
          "--path",
          projectRoot,
        ])
      ).toBe(0);
    } finally {
      for (const [key, value] of saved) {
        restoreEnv(key, value);
      }
    }

    const daemonSteps = runCalls
      .filter((cmd) => cmd.includes("daemon"))
      .map((cmd) => cmd.slice(cmd.indexOf("daemon")).join(" "));
    const skipNote = noteCalls.find((message) =>
      message.startsWith("Skipped hackd repair")
    );
    if (repairCase.reason === null) {
      expect(daemonSteps).toEqual(["daemon clear", "daemon start"]);
      expect(skipNote).toBeUndefined();
      return;
    }
    expect(daemonSteps).toEqual([]);
    expect(skipNote).toContain("(hackd is stale)");
    expect(skipNote).toContain(repairCase.reason);
    if ("HACK_CANDIDATE_ENTRYPOINT" in repairCase.env) {
      expect(skipNote).toContain("optional for candidate Compose workflows");
      expect(skipNote).not.toContain("hack daemon");
    } else {
      expect(skipNote).toContain(
        "To repair it yourself, run: hack daemon clear && hack daemon start"
      );
    }
  }, 30_000);
}

test("doctor --fix refuses an outside .hack and preserves its override (HACK-1316, HACK-1685)", async () => {
  if (!tempDir) {
    throw new Error("tempDir not set");
  }
  // The whole `.hack` is a link to an outside directory that holds a Compose
  // project and a file named like the override, which Hack cannot verify.
  const canary = "doctor-fix-outside-hack-canary";
  const projectRoot = resolve(tempDir, "project");
  const outside = resolve(tempDir, "outside-hack");
  await mkdir(projectRoot, { recursive: true });
  await mkdir(resolve(outside, ".internal"), { recursive: true });
  await writeFile(
    resolve(outside, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.19\n"
  );
  const override = resolve(outside, ".internal", "compose.env.override.yml");
  await writeFile(override, `${canary}\n`);
  const hackDir = resolve(projectRoot, ".hack");
  await symlink(outside, hackDir);

  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot])
  ).toBe(1);
  expect(await readFile(override, "utf8")).toBe(`${canary}\n`);
  expect(await readdir(resolve(outside, ".internal"))).toEqual([
    "compose.env.override.yml",
  ]);
  expect((await readdir(outside)).sort()).toEqual([
    ".internal",
    "docker-compose.yml",
  ]);
  expect((await lstat(hackDir)).isSymbolicLink()).toBe(true);
  expect(await readlink(hackDir)).toBe(outside);
  expect(await readFile(resolve(outside, "docker-compose.yml"), "utf8")).toBe(
    "services:\n  api:\n    image: alpine:3.19\n"
  );
  const notes = noteCalls.join("\n");
  // Neither planned nor performed.
  expect(notes).not.toContain(".hack/.internal/compose.env.override.yml");
  expect(notes).not.toContain(canary);
  expect(notes).not.toContain(outside);
}, 30_000);

for (const docker of [
  { label: "reachable", exitCode: 0 },
  { label: "unreachable", exitCode: 1 },
] as const) {
  test(`doctor --migrate-env-config migrates a project with only .hack/.env while Docker is ${docker.label} (HACK-1370)`, async () => {
    const projectRoot = await createProjectWithStaleDaemonPid();
    const projectDir = resolve(projectRoot, ".hack");
    const value = ["synthetic", "doctor", "migrate", "4c2d"].join("-");
    await writeFile(resolve(projectDir, ".env"), `LEGACY_SETTING=${value}\n`);
    dockerInfoExitCode = docker.exitCode;

    const { runCli } = await import("../src/cli/run.ts");
    const code = await runCli([
      "doctor",
      "--migrate-env-config",
      "--no-interactive",
      "--path",
      projectRoot,
    ]);
    // An unreachable Docker is still reported as a failed check (exit 1), but
    // the requested migration, which needs no Docker, has run.
    expect(code).toBe(docker.exitCode === 0 ? 0 : 1);

    // The gitignored value lands in the machine-local layer; the tracked
    // default layer only switches the format.
    const localPath = resolve(projectDir, "hack.env.local.yaml");
    const layerPath = resolve(projectDir, "hack.env.default.yaml");
    expect(YAML.parse(await readFile(localPath, "utf8"))).toMatchObject({
      environment: "default",
      values: { global: { LEGACY_SETTING: value } },
    });
    expect(YAML.parse(await readFile(layerPath, "utf8"))).toMatchObject({
      environment: "default",
      values: { global: {} },
    });
    expect(await readFile(layerPath, "utf8")).not.toContain(value);
    const notes = noteCalls.join("\n");
    expect(notes).toContain(
      "Legacy files were kept for a separate cleanup step."
    );
    expect(await readFile(resolve(projectDir, ".env"), "utf8")).toBe(
      `LEGACY_SETTING=${value}\n`
    );
    expect(notes).toContain("Plaintext env keys remain (values omitted)");
    expect(notes).toContain("hack env protect <KEY> [KEY...]");
    expect(notes).toContain("LEGACY_SETTING");
    expect(notes).not.toContain(value);
    expect(notes.includes("Docker is not reachable")).toBe(
      docker.exitCode !== 0
    );
  }, 30_000);
}

test("doctor keeps completed repairs when the optional plaintext inventory is unreadable", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  await writeFile(
    resolve(projectDir, "hack.env.default.yaml"),
    "version: 1\nsecretsprovider: project_key\nvalues:\n  global: {}\n"
  );
  const sentinel = "synthetic-malformed-protection-hint";
  await writeFile(
    resolve(projectDir, "hack.env.qa.yaml"),
    `broken: [${sentinel}`
  );
  const { runCli } = await import("../src/cli/run.ts");
  // Everything doctor prints, so no output can echo the malformed file.
  const printed: string[] = [];
  const capture =
    (write: typeof process.stdout.write) =>
    (chunk: unknown, ...rest: unknown[]): boolean => {
      printed.push(String(chunk));
      return (write as (...args: unknown[]) => boolean)(chunk, ...rest);
    };
  const stdoutWrite = process.stdout.write.bind(process.stdout);
  const stderrWrite = process.stderr.write.bind(process.stderr);
  process.stdout.write = capture(stdoutWrite) as typeof process.stdout.write;
  process.stderr.write = capture(stderrWrite) as typeof process.stderr.write;
  let code: number;
  try {
    code = await runCli([
      "doctor",
      "--migrate-env-config",
      "--no-interactive",
      "--path",
      projectRoot,
    ]);
  } finally {
    process.stdout.write = stdoutWrite;
    process.stderr.write = stderrWrite;
  }
  // A layer the runtime refuses is a failing check (HACK-2169): doctor
  // exits non-zero, while the completed repairs are kept and the optional
  // plaintext inventory still says it could not inspect names.
  expect(code).not.toBe(0);
  const notes = noteCalls.join("\n");
  expect(notes).toContain("Could not inspect plaintext env names");
  // The repairs completed before the failing check are kept.
  expect(
    await readFile(resolve(projectDir, "docker-compose.yml"), "utf8")
  ).not.toContain("env_file");
  expect(await readFile(resolve(projectDir, ".gitignore"), "utf8")).not.toBe(
    ""
  );
  const output = printed.join("");
  expect(output).toContain("secret integrity");
  expect(output).toContain(".hack/hack.env.qa.yaml exists but could not");
  for (const text of [notes, output]) {
    expect(text).not.toContain(sentinel);
  }
}, 30_000);

test("doctor --migrate-env-config refuses a symlinked overlay with undelivered values and never writes through it (HACK-1370)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  const owned = ["synthetic", "owned", "77d1"].join("-");
  const legacy = ["synthetic", "legacy", "b9e0"].join("-");
  await writeFile(resolve(projectDir, ".env"), `OWNED=${legacy}\n`);
  await writeFile(resolve(projectDir, ".env.staging"), `OWNED=${legacy}-s\n`);
  const target = resolve(projectRoot, "linked-staging.yaml");
  const targetText = `version: 1\nenvironment: staging\nsecretsprovider: project_key\nvalues:\n  global:\n    OWNED: ${owned}\n`;
  await writeFile(target, targetText);
  const link = resolve(projectDir, "hack.env.staging.yaml");
  await symlink(target, link);

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli([
    "doctor",
    "--migrate-env-config",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);
  expect(code).not.toBe(0);
  expect(noteCalls.join("\n")).not.toContain(
    "Project already uses the new env config files."
  );
  // The link and its target are untouched; nothing was migrated or cleaned.
  expect(await readlink(link)).toBe(target);
  expect(await readFile(target, "utf8")).toBe(targetText);
  expect(await readFile(resolve(projectDir, ".env"), "utf8")).toContain(legacy);
  expect(await readFile(resolve(projectDir, ".env.staging"), "utf8")).toContain(
    legacy
  );
  for (const name of ["hack.env.default.yaml", "hack.env.local.yaml"]) {
    expect(await lstat(resolve(projectDir, name)).catch(() => null)).toBeNull();
  }
}, 30_000);

test("doctor --migrate-env-config refuses a .env no service lists, and keeps it (HACK-1370)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  const legacy = ["synthetic", "legacy", "4c2e"].join("-");
  await writeFile(
    resolve(projectDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.19\n"
  );
  await writeFile(resolve(projectDir, ".env"), `OWNED=${legacy}\n`);

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli([
    "doctor",
    "--migrate-env-config",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);
  expect(code).not.toBe(0);
  expect(await readFile(resolve(projectDir, ".env"), "utf8")).toContain(legacy);
  expect(
    await lstat(resolve(projectDir, "hack.env.local.yaml")).catch(() => null)
  ).toBeNull();
}, 30_000);

test("doctor --migrate-env-config moves a checkout's own .env that Compose still lists, after a teammate's layers landed (HACK-1370)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  const legacy = ["synthetic", "legacy", "71ab"].join("-");
  await writeFile(
    resolve(projectDir, "hack.env.default.yaml"),
    "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n"
  );
  await writeFile(resolve(projectDir, ".env"), `OWNED=${legacy}\n`);

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli([
    "doctor",
    "--migrate-env-config",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);
  expect(code).toBe(0);
  expect(noteCalls.join("\n")).not.toContain(legacy);
  expect(
    await readFile(resolve(projectDir, "hack.env.local.yaml"), "utf8")
  ).toContain(legacy);
}, 30_000);

test("doctor --migrate-env-config refuses a dangling default layer with E_PATH_CONFLICT and keeps it (HACK-1370)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  const legacy = ["synthetic", "legacy", "0a6f"].join("-");
  await writeFile(resolve(projectDir, ".env"), `OWNED=${legacy}\n`);
  const link = resolve(projectDir, "hack.env.default.yaml");
  const missing = resolve(projectDir, "missing-layer.yaml");
  await symlink(missing, link);

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli([
    "doctor",
    "--migrate-env-config",
    "--no-interactive",
    "--path",
    projectRoot,
  ]);
  expect(code).toBe(1);
  // Still the same dangling link; the legacy file is kept and nothing else
  // was written.
  expect((await lstat(link)).isSymbolicLink()).toBe(true);
  expect(await readlink(link)).toBe(missing);
  expect(await readFile(resolve(projectDir, ".env"), "utf8")).toContain(legacy);
  expect(
    await lstat(resolve(projectDir, "hack.env.local.yaml")).catch(() => null)
  ).toBeNull();
  expect(noteCalls.join("\n")).not.toContain(legacy);
}, 30_000);

test("doctor offers files compose still references for cleanup only after the compose repair removed them (HACK-1370)", async () => {
  const { doctorEnvCleanupCandidates } = await import(
    "../src/commands/doctor.ts"
  );
  const migrated = {
    cleanupCandidates: ["/p/.hack/.env.staging"],
    blockedCleanupCandidates: ["/p/.hack/.env"],
  };
  expect(
    doctorEnvCleanupCandidates({ migrated, composeRepaired: false })
  ).toEqual(["/p/.hack/.env.staging"]);
  expect(
    doctorEnvCleanupCandidates({ migrated, composeRepaired: true })
  ).toEqual(["/p/.hack/.env", "/p/.hack/.env.staging"]);
});

test("doctor contract migration keeps base and untracked overlays with undelivered entries (HACK-1695)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  await writeFile(
    resolve(projectDir, "hack.env.json"),
    JSON.stringify({
      version: 1,
      vars: [{ key: "A", source: "plain_env" }],
    })
  );
  const files = {
    ".env": "A=synthetic-delivered\nUNDECLARED=synthetic-base-only\n",
    ".env.bak": "A=synthetic-backup\nBACKUP_ONLY=synthetic-backup-only\n",
    ".env.example":
      "A=synthetic-example\nEXAMPLE_ONLY=synthetic-example-only\n",
    ".env.qa": "A=synthetic-qa\n",
    ".env.same": "A=synthetic-delivered\n",
    ".env.empty": "A=\n",
  };
  for (const [name, text] of Object.entries(files)) {
    await writeFile(resolve(projectDir, name), text);
  }
  // Compose lists only the base: a listed overlay that a default launch doesn't
  // select refuses instead (HACK-1682, the next test).
  await writeFile(
    resolve(projectDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.19\n    env_file: [./.env]\n"
  );
  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli([
      "doctor",
      "--migrate-env-config",
      "--no-interactive",
      "--path",
      projectRoot,
    ])
  ).toBe(0);
  const notes = noteCalls.join("\n");
  for (const name of [
    ".env",
    ".env.bak",
    ".env.example",
    ".env.empty",
  ] as const) {
    expect(await readFile(resolve(projectDir, name), "utf8")).toBe(files[name]);
  }
  expect(notes).toContain(
    "Legacy files were kept for a separate cleanup step."
  );
  for (const text of Object.values(files)) {
    for (const line of text.trim().split("\n")) {
      const value = line.split("=")[1];
      if (value) {
        expect(notes).not.toContain(value);
      }
    }
  }
  expect(await readFile(resolve(projectDir, ".env.qa"), "utf8")).toBe(
    files[".env.qa"]
  );
  expect(await readFile(resolve(projectDir, ".env.same"), "utf8")).toBe(
    files[".env.same"]
  );
  expect(
    await readFile(resolve(projectDir, "hack.env.local.yaml"), "utf8")
  ).toContain("synthetic-delivered");
  expect(
    await readFile(resolve(projectDir, "hack.env.bak.local.yaml"), "utf8")
  ).toContain("synthetic-backup");
  expect(
    await readFile(resolve(projectDir, "hack.env.example.local.yaml"), "utf8")
  ).toContain("synthetic-example");
});

test("doctor contract migration refuses a Compose-listed overlay a default launch wouldn't select (HACK-1682)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  await writeFile(
    resolve(projectDir, "hack.env.json"),
    JSON.stringify({
      version: 1,
      vars: [{ key: "A", source: "plain_env" }],
    })
  );
  const files = {
    ".env": "A=synthetic-delivered\n",
    // Only an undeclared key differs: the Compose repair would still drop it.
    ".env.bak": "A=synthetic-delivered\nBACKUP_ONLY=synthetic-backup-only\n",
  };
  for (const [name, text] of Object.entries(files)) {
    await writeFile(resolve(projectDir, name), text);
  }
  const compose =
    "services:\n  api:\n    image: alpine:3.19\n    env_file: [./.env, ./.env.bak]\n";
  await writeFile(resolve(projectDir, "docker-compose.yml"), compose);
  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli([
      "doctor",
      "--migrate-env-config",
      "--no-interactive",
      "--path",
      projectRoot,
    ])
  ).toBe(1);
  for (const [name, text] of Object.entries(files)) {
    expect(await readFile(resolve(projectDir, name), "utf8")).toBe(text);
  }
  expect(
    await readFile(resolve(projectDir, "docker-compose.yml"), "utf8")
  ).toBe(compose);
  for (const layer of [
    "hack.env.default.yaml",
    "hack.env.local.yaml",
    "hack.env.bak.local.yaml",
  ]) {
    expect(
      await lstat(resolve(projectDir, layer)).catch(() => null)
    ).toBeNull();
  }
  expect(noteCalls.join("\n")).not.toContain("synthetic-backup-only");
});

test("doctor migration refusal leaves a missing .hack/.gitignore unwritten (HACK-1695)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  await writeFile(
    resolve(projectDir, "hack.env.json"),
    JSON.stringify({
      version: 1,
      vars: [{ key: "TOKEN", source: "keychain" }],
    })
  );
  await mkdir(resolve(projectRoot, ".hack.secret.key"));
  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli([
      "doctor",
      "--migrate-env-config",
      "--no-interactive",
      "--path",
      projectRoot,
    ])
  ).toBe(1);
  expect(
    await lstat(resolve(projectDir, ".gitignore")).catch(() => null)
  ).toBeNull();
  expect(
    await lstat(resolve(projectDir, "hack.env.default.yaml")).catch(() => null)
  ).toBeNull();
});

test("doctor refuses a default overlay that would overwrite the migrated base (HACK-1695)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  await writeFile(
    resolve(projectDir, "hack.env.json"),
    JSON.stringify({
      version: 1,
      vars: [{ key: "A", source: "plain_env" }],
    })
  );
  const base = "A=synthetic-collision-base\n";
  const overlay = "A=synthetic-collision-overlay\n";
  await writeFile(resolve(projectDir, ".env"), base);
  await writeFile(resolve(projectDir, ".env.default"), overlay);
  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli([
      "doctor",
      "--migrate-env-config",
      "--no-interactive",
      "--path",
      projectRoot,
    ])
  ).toBe(1);
  expect(await readFile(resolve(projectDir, ".env"), "utf8")).toBe(base);
  expect(await readFile(resolve(projectDir, ".env.default"), "utf8")).toBe(
    overlay
  );
  expect(
    await lstat(resolve(projectDir, "hack.env.default.yaml")).catch(() => null)
  ).toBeNull();
  expect(
    await lstat(resolve(projectDir, ".gitignore")).catch(() => null)
  ).toBeNull();
  expect(
    await lstat(resolve(projectDir, "hack.env.json")).catch(() => null)
  ).not.toBeNull();
  expect(noteCalls.join("\n")).not.toContain("synthetic-collision-base");
  expect(noteCalls.join("\n")).not.toContain("synthetic-collision-overlay");
});

for (const filename of [".env", ".env.bak"]) {
  test.skipIf(process.getuid?.() === 0)(
    `doctor refuses cleanup when ${filename} cannot be read (HACK-1695)`,
    async () => {
      const projectRoot = await createProjectWithStaleDaemonPid();
      const projectDir = resolve(projectRoot, ".hack");
      await writeFile(
        resolve(projectDir, "hack.env.json"),
        JSON.stringify({
          version: 1,
          vars: [{ key: "A", source: "plain_env" }],
        })
      );
      const file = resolve(projectDir, filename);
      const text =
        "A=synthetic-unreadable-declared\nUNREADABLE_ONLY=synthetic-unreadable-only\n";
      await writeFile(file, text);
      await chmod(file, 0o000);
      try {
        const { runCli } = await import("../src/cli/run.ts");
        expect(
          await runCli([
            "doctor",
            "--migrate-env-config",
            "--no-interactive",
            "--path",
            projectRoot,
          ])
        ).toBe(1);
        expect(await lstat(file).catch(() => null)).not.toBeNull();
        expect(
          await lstat(resolve(projectDir, "hack.env.json")).catch(() => null)
        ).not.toBeNull();
        expect(noteCalls.join("\n")).not.toContain("can now be removed");
        expect(noteCalls.join("\n")).not.toContain(
          "synthetic-unreadable-declared"
        );
        expect(noteCalls.join("\n")).not.toContain("synthetic-unreadable-only");
      } finally {
        await chmod(file, 0o600);
      }
      expect(await readFile(file, "utf8")).toBe(text);
    }
  );
}

test("doctor keeps an encrypted store with an undeclared entry and its key file, naming only keys (HACK-1715)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const projectDir = resolve(projectRoot, ".hack");
  const saved = {
    fileKey: process.env.HACK_SECRETS_FILE_KEY,
    fallback: process.env.HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK,
  };
  Reflect.deleteProperty(process.env, "HACK_SECRETS_FILE_KEY");
  // No keychain is read or written: the key comes from the project key file.
  process.env.HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK = "1";
  try {
    await writeFile(
      resolve(projectDir, "hack.config.json"),
      JSON.stringify({
        name: "store-retention",
        controlPlane: {
          secrets: {
            backend: "encrypted_file",
            encryptedFile: { path: "secrets.enc.json", keyPath: "store.key" },
          },
        },
      })
    );
    await writeFile(
      resolve(projectDir, "hack.env.json"),
      JSON.stringify({
        version: 1,
        vars: [{ key: "SEC", source: "keychain" }],
      })
    );
    const storePath = resolve(projectRoot, "secrets.enc.json");
    const keyPath = resolve(projectRoot, "store.key");
    const keyText = `${["synthetic", "store", "key", "51ab"].join("-")}\n`;
    await writeFile(keyPath, keyText, { mode: 0o600 });
    // Private, as Hack writes it: a key others can read is refused.
    await chmod(keyPath, 0o600);
    const declared = ["synthetic", "declared", "51ab"].join("-");
    const undeclared = ["synthetic", "undeclared", "51ab"].join("-");
    const { resolveSecretStore } = await import("../src/lib/secret-store.ts");
    const store = await resolveSecretStore({
      projectName: "store-retention",
      projectDir,
    });
    await store.set({ key: "SEC", value: declared });
    await store.set({ key: "UNDECL", value: undeclared });
    const storeText = await readFile(storePath, "utf8");

    const { runCli } = await import("../src/cli/run.ts");
    expect(
      await runCli([
        "doctor",
        "--migrate-env-config",
        "--no-interactive",
        "--accept-tracked-env-changes",
        "--path",
        projectRoot,
      ])
    ).toBe(0);

    expect(await readFile(storePath, "utf8")).toBe(storeText);
    expect(await readFile(keyPath, "utf8")).toBe(keyText);
    const notes = noteCalls.join("\n");
    expect(notes).toContain(
      "Legacy files were kept for a separate cleanup step."
    );
    for (const value of [declared, undeclared, keyText.trim()]) {
      expect(notes).not.toContain(value);
    }
    // The declared value now lives in the tracked layer, encrypted.
    const layer = await readFile(
      resolve(projectDir, "hack.env.default.yaml"),
      "utf8"
    );
    expect(layer).toContain("SEC");
    expect(layer).not.toContain(declared);

    // Option C: the kept store keeps its pointer, so the undeclared entry is
    // still read through the secret store without hand edits.
    const configPath = resolve(projectDir, "hack.config.json");
    const config = JSON.parse(await readFile(configPath, "utf8")) as {
      readonly controlPlane?: { readonly secrets?: unknown };
    };
    expect(config.controlPlane?.secrets).toEqual({
      backend: "encrypted_file",
      encryptedFile: { path: "secrets.enc.json", keyPath: "store.key" },
    });
    const after = await resolveSecretStore({
      projectName: "store-retention",
      projectDir,
    });
    expect(await after.get({ key: "UNDECL" })).toBe(undeclared);

    // A second run changes nothing.
    const snapshot = await Promise.all(
      [
        configPath,
        storePath,
        keyPath,
        resolve(projectDir, "hack.env.default.yaml"),
      ].map(async (path) => await readFile(path, "utf8"))
    );
    expect(
      await runCli([
        "doctor",
        "--migrate-env-config",
        "--no-interactive",
        "--accept-tracked-env-changes",
        "--path",
        projectRoot,
      ])
    ).toBe(0);
    expect(
      await Promise.all(
        [
          configPath,
          storePath,
          keyPath,
          resolve(projectDir, "hack.env.default.yaml"),
        ].map(async (path) => await readFile(path, "utf8"))
      )
    ).toEqual(snapshot);
  } finally {
    restoreEnv("HACK_SECRETS_FILE_KEY", saved.fileKey);
    restoreEnv("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK", saved.fallback);
  }
}, 30_000);

for (const trackedStore of [false, true]) {
  test(`doctor retains a fully delivered encrypted store (${trackedStore ? "tracked store, untracked key" : "untracked"}), its key file and its pointer (HACK-1715)`, async () => {
    const projectRoot = await createProjectWithStaleDaemonPid();
    const projectDir = resolve(projectRoot, ".hack");
    const saved = {
      fileKey: process.env.HACK_SECRETS_FILE_KEY,
      fallback: process.env.HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK,
    };
    Reflect.deleteProperty(process.env, "HACK_SECRETS_FILE_KEY");
    process.env.HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK = "1";
    try {
      const configPath = resolve(projectDir, "hack.config.json");
      await writeFile(
        configPath,
        JSON.stringify({
          name: "store-delivered",
          controlPlane: {
            secrets: {
              backend: "encrypted_file",
              encryptedFile: { path: "secrets.enc.json", keyPath: "store.key" },
            },
          },
        })
      );
      await writeFile(
        resolve(projectDir, "hack.env.json"),
        JSON.stringify({
          version: 1,
          vars: [{ key: "SEC", source: "keychain" }],
        })
      );
      const storePath = resolve(projectRoot, "secrets.enc.json");
      const keyPath = resolve(projectRoot, "store.key");
      await writeFile(
        keyPath,
        `${["synthetic", "store", "key", "62cd"].join("-")}\n`,
        { mode: 0o600 }
      );
      // Private, as Hack writes it: a key others can read is refused.
      await chmod(keyPath, 0o600);
      const declared = ["synthetic", "declared", "62cd"].join("-");
      const { resolveSecretStore } = await import("../src/lib/secret-store.ts");
      const store = await resolveSecretStore({
        projectName: "store-delivered",
        projectDir,
      });
      await store.set({ key: "SEC", value: declared });

      if (trackedStore) {
        for (const args of [
          ["init", "--quiet"],
          ["add", "secrets.enc.json"],
          ["commit", "--quiet", "-m", "fixture"],
        ]) {
          const result = await runFixtureGit({ cwd: projectRoot, args });
          expect(result.exitCode, result.stderr).toBe(0);
        }
      }

      const { runCli } = await import("../src/cli/run.ts");
      expect(
        await runCli([
          "doctor",
          "--migrate-env-config",
          "--no-interactive",
          "--accept-tracked-env-changes",
          "--path",
          projectRoot,
        ])
      ).toBe(0);

      expect(existsSync(storePath)).toBe(true);
      expect(existsSync(keyPath)).toBe(true);
      const config = JSON.parse(await readFile(configPath, "utf8")) as {
        readonly controlPlane?: unknown;
      };
      expect(config.controlPlane).toEqual({
        secrets: {
          backend: "encrypted_file",
          encryptedFile: { path: "secrets.enc.json", keyPath: "store.key" },
        },
      });
      const notes = noteCalls.join("\n");
      expect(notes).toContain(
        "Legacy files were kept for a separate cleanup step."
      );
      expect(notes).not.toContain("Removed the encrypted secret store pointer");
      expect(notes).not.toContain(declared);
    } finally {
      restoreEnv("HACK_SECRETS_FILE_KEY", saved.fileKey);
      restoreEnv("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK", saved.fallback);
    }
  }, 30_000);
}

test("doctor flags a 0644 generated compose env override and --fix tightens only its mode (HACK-3259)", async () => {
  const projectRoot = await createProjectWithStaleDaemonPid();
  const internalDir = resolve(projectRoot, ".hack", ".internal");
  await mkdir(internalDir, { recursive: true });
  const overridePath = resolve(internalDir, "compose.env.override.yml");
  const overrideText =
    "# Generated by hack — do not read; use `hack env explain`.\nservices:\n  api:\n    environment:\n      TOKEN: ${HACK_ENV_000000000000_TOKEN}\n";
  await writeFile(overridePath, overrideText, { mode: 0o644 });
  await chmod(overridePath, 0o644);
  const unrelatedPath = resolve(internalDir, "notes.txt");
  await writeFile(unrelatedPath, "keep-mode\n", { mode: 0o644 });
  await chmod(unrelatedPath, 0o644);

  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli(["doctor", "--fix", "--no-interactive", "--path", projectRoot])
  ).toBe(0);

  expect((await lstat(overridePath)).mode & 0o777).toBe(0o600);
  expect(await readFile(overridePath, "utf8")).toBe(overrideText);
  expect((await lstat(unrelatedPath)).mode & 0o777).toBe(0o644);
  expect(noteCalls.join("\n")).toContain(
    ".hack/.internal/compose.env.override.yml"
  );
}, 30_000);
