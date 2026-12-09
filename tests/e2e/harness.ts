import { createHash } from "node:crypto";
import type { Dirent } from "node:fs";
import {
  chmodSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import {
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  stat,
} from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  DAEMON_LAUNCHD_LABEL,
  DAEMON_LAUNCHD_PLIST_FILENAME,
} from "../../src/constants.ts";
import {
  LAUNCHD_ALLOW_ISOLATED_ENV,
  LAUNCHD_DISABLE_ENV,
} from "../../src/daemon/launchd.ts";
import { fixtureGitEnv } from "../helpers/fixture-git.ts";
import { privateTmux } from "../helpers/private-tmux.ts";

import {
  type ComposeResource,
  type DockerRunner,
  describeResources,
  listOwnedNetworks,
  ownedFixtureNames,
  runDocker,
  type SweepResult,
  sweepComplete,
  sweepOwnedComposeResources,
} from "./docker-ownership.ts";

/**
 * Core end-to-end harness for the hack CLI.
 *
 * Every scenario drives the actual working-tree CLI by spawning
 * `bun <repoRoot>/index.ts <args>`, or the compiled binary selected by
 * `HACK_E2E_CLI_BIN`, against disposable fixture repos.
 *
 * Isolation model: every CLI invocation runs with `HACK_HOME=<tempdir>` so
 * global state (projects registry, global config) never touches the real
 * `~/.hack`. The CLI must honor `HACK_HOME`; `runIsolationCanary` verifies
 * that before any scenario runs and the whole suite aborts if it does not.
 */

/** Absolute path to the repo root (tests/e2e/harness.ts → ../..). */
export const REPO_ROOT = resolve(import.meta.dir, "..", "..");

/** CLI entrypoint spawned for every scenario command. */
export const CLI_ENTRYPOINT = resolve(REPO_ROOT, "index.ts");

/** Resolve the source or compiled CLI command used by the E2E harness. */
export function resolveCliSpawnArgs(args: readonly string[]): string[] {
  const binary = process.env.HACK_E2E_CLI_BIN?.trim();
  return binary ? [resolve(binary), ...args] : ["bun", CLI_ENTRYPOINT, ...args];
}

const DEFAULT_COMMAND_TIMEOUT_MS = 120_000;
const REGISTRY_SCAN_MAX_DEPTH = 6;
const OUTPUT_EXCERPT_LIMIT = 2000;

/** Environment keys forwarded from the parent process into CLI invocations. */
const PASSTHROUGH_ENV_KEYS = [
  "PATH",
  "HOME",
  "TMPDIR",
  "TMUX_TMPDIR",
  "USER",
  "SHELL",
  "LANG",
  "LC_ALL",
  "DOCKER_HOST",
  "DOCKER_CONFIG",
  "HACK_CONFIG_COMPILER_BINARY",
] as const;

export type CliResult = {
  readonly command: string;
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
  /** stdout followed by stderr, for loose content assertions. */
  readonly combined: string;
  readonly timedOut: boolean;
  readonly durationMs: number;
};

export type CliInvocation = {
  readonly args: readonly string[];
  readonly cwd: string;
  /** Extra env entries layered on top of the isolated base env. */
  readonly env?: Readonly<Record<string, string>>;
  readonly timeoutMs?: number;
  /** Observe live stderr while retaining regular-file CLI capture. */
  readonly onStderrChunk?: (chunk: string) => void;
};

export type ScenarioTier = "local" | "docker" | "host-ingress";

export type ScenarioContext = {
  readonly repoRoot: string;
  /** Per-scenario isolated HACK_HOME directory. */
  readonly hackHome: string;
  /** Per-scenario temp root for fixtures; removed after the scenario. */
  readonly tempRoot: string;
  /** Run the working-tree CLI with the isolated env. */
  readonly cli: (invocation: CliInvocation) => Promise<CliResult>;
  /** Structured progress log line (plain text, no colors). */
  readonly log: (message: string) => void;
  /** Preserve both owned roots for incomplete cleanup; this can never become a passing scenario. */
  readonly retainFixtures: (reason: string) => void;
  /** Abort the scenario as skipped (does not fail the suite). */
  readonly skip: (reason: string) => never;
};

export type Scenario = {
  readonly name: string;
  readonly tier: ScenarioTier;
  readonly summary: string;
  /** Retain disposable source and isolated-home evidence after failed ownership cleanup. */
  readonly preserveFixtureOnFailure?: boolean;
  /** Recovery controls that intentionally retain uncertain state require explicit selection. */
  readonly requiresExplicitSelection?: boolean;
  readonly run: (ctx: ScenarioContext) => Promise<void>;
};

export type ScenarioOutcome = {
  readonly name: string;
  readonly tier: ScenarioTier;
  readonly status: "pass" | "fail" | "skip";
  readonly durationMs: number;
  readonly reason: string | null;
};

/** Thrown by ctx.skip to mark a scenario as skipped instead of failed. */
export class ScenarioSkip extends Error {
  constructor(reason: string) {
    super(reason);
    this.name = "ScenarioSkip";
  }
}

/** Thrown by assertion helpers with enough context to debug from the summary. */
export class ScenarioAssertionError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ScenarioAssertionError";
  }
}

/**
 * Assert a condition inside a scenario, failing with a plain-text message.
 */
export function expect(opts: {
  readonly that: boolean;
  readonly message: string;
  readonly result?: CliResult;
}): void {
  if (opts.that) {
    return;
  }
  const details = opts.result ? `\n${formatCliResult(opts.result)}` : "";
  throw new ScenarioAssertionError(`${opts.message}${details}`);
}

/**
 * Assert a CLI invocation exited with one of the accepted codes.
 */
export function expectExit(opts: {
  readonly result: CliResult;
  readonly codes: readonly number[];
  readonly message: string;
}): void {
  expect({
    that: !opts.result.timedOut && opts.codes.includes(opts.result.exitCode),
    message: `${opts.message} (expected exit ${opts.codes.join("|")}, got ${
      opts.result.timedOut ? "timeout" : opts.result.exitCode
    })`,
    result: opts.result,
  });
}

/**
 * Extract the first parseable JSON object from CLI stdout. Tolerates notice
 * lines around the payload (the CLI logs notices to stderr, but stay lenient).
 */
export function extractJsonObject<T = Record<string, unknown>>(opts: {
  readonly text: string;
}): T | null {
  const trimmed = opts.text.trim();
  const direct = tryParseJson<T>({ text: trimmed });
  if (direct !== null) {
    return direct;
  }
  const start = trimmed.indexOf("{");
  const end = trimmed.lastIndexOf("}");
  if (start < 0 || end <= start) {
    return null;
  }
  return tryParseJson<T>({ text: trimmed.slice(start, end + 1) });
}

function tryParseJson<T>(opts: { readonly text: string }): T | null {
  try {
    return JSON.parse(opts.text) as T;
  } catch {
    return null;
  }
}

function formatCliResult(result: CliResult): string {
  return [
    `command: ${result.command}`,
    `exit: ${result.timedOut ? "timeout" : result.exitCode}`,
    `stdout:\n${truncate({ text: result.stdout })}`,
    `stderr:\n${truncate({ text: result.stderr })}`,
  ].join("\n");
}

function truncate(opts: { readonly text: string }): string {
  const trimmed = opts.text.trimEnd();
  if (trimmed.length <= OUTPUT_EXCERPT_LIMIT) {
    return trimmed;
  }
  return `${trimmed.slice(0, OUTPUT_EXCERPT_LIMIT)}\n... [truncated]`;
}

/**
 * Build the isolated environment for a CLI invocation.
 *
 * Only a small allowlist of parent env vars is forwarded; everything hack
 * reads globally is redirected through HACK_HOME. Interactive and color
 * surfaces are disabled so output is stable for assertions.
 */
export function buildCliEnv(opts: {
  readonly hackHome: string;
  readonly extra?: Readonly<Record<string, string>>;
}): Record<string, string> {
  const env: Record<string, string> = {};
  for (const key of PASSTHROUGH_ENV_KEYS) {
    const value = process.env[key];
    if (typeof value === "string" && value.length > 0) {
      env[key] = value;
    }
  }
  env.HACK_HOME = opts.hackHome;
  env.HACK_NO_INTERACTIVE = "1";
  // `doctor --fix` runs `hack daemon start` without a TTY, and nothing stops
  // that daemon with the scenario (HACK-1696). Unlike the launchd guard below,
  // a scenario that stops its own daemon may opt in through `extra`.
  env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  // The hackd systemd user unit belongs to the real user, as launchd does.
  env.HACK_SYSTEMD_DISABLE = "1";
  env.NO_COLOR = "1";
  env.CLICOLOR = "0";
  env.TERM = "dumb";
  return applyLaunchdGuard({ ...env, ...(opts.extra ?? {}) });
}

/**
 * The hackd launchd service and its plist belong to the real user (HOME stays
 * real in this harness). Every CLI invocation therefore gets two guards that
 * a scenario's `env` cannot remove (HACK-1313):
 *
 * - `HACK_LAUNCHD_DISABLE=1`, which the CLI honors before any plist access or
 *   launchctl call, with the isolated-home opt-in removed;
 * - a `launchctl` shim first on PATH that refuses (exit 1) and records any
 *   call naming the hackd service. Other launchctl calls pass through to
 *   `/bin/launchctl` unchanged. The CLI's launchd module now runs
 *   `/bin/launchctl` by absolute path (HACK-2216), so the shim no longer
 *   sees its calls; for those, the hard deny above, which the CLI checks
 *   before any spawn, is the guard. The shim still covers launchctl calls
 *   made by name elsewhere.
 *
 * The plist write itself is caught after the fact by
 * {@link fingerprintLaunchAgentPlist}, which `run.ts` compares around the run.
 */
function applyLaunchdGuard(
  env: Record<string, string>
): Record<string, string> {
  const guard = ensureLaunchctlGuard();
  const guarded: Record<string, string> = { ...env };
  Reflect.deleteProperty(guarded, LAUNCHD_ALLOW_ISOLATED_ENV);
  guarded[LAUNCHD_DISABLE_ENV] = "1";
  guarded.PATH = guarded.PATH ? `${guard.dir}:${guarded.PATH}` : guard.dir;
  return guarded;
}

type LaunchctlGuard = {
  readonly dir: string;
  readonly logPath: string;
  readonly removeOnExit: () => void;
};
let launchctlGuard: LaunchctlGuard | null = null;

function ensureLaunchctlGuard(): LaunchctlGuard {
  if (launchctlGuard) {
    return launchctlGuard;
  }
  const dir = mkdtempSync(join(tmpdir(), "hack-e2e-launchctl-guard-"));
  const logPath = join(dir, "blocked.log");
  const shim = join(dir, "launchctl");
  // Only the verb is recorded, never arguments.
  writeFileSync(
    shim,
    [
      "#!/bin/sh",
      'case "$*" in',
      `  *${DAEMON_LAUNCHD_LABEL}*)`,
      `    printf '%s\\n' "$1" >> '${logPath}'`,
      "    echo 'hack e2e: launchctl access to the hackd service is blocked' >&2",
      "    exit 1",
      "    ;;",
      "esac",
      'exec /bin/launchctl "$@"',
      "",
    ].join("\n")
  );
  chmodSync(shim, 0o755);
  const removeOnExit = () => {
    rmSync(dir, { recursive: true, force: true });
  };
  process.once("exit", removeOnExit);
  launchctlGuard = { dir, logPath, removeOnExit };
  return launchctlGuard;
}

/**
 * Removes the launchctl guard shim and its process `exit` listener now. The
 * e2e runner keeps one shim for its whole process; a `bun test` file that
 * builds CLI env calls this in `afterEach`, because every test file shares
 * one Bun process and a leftover listener would leak into later files. The
 * next `buildCliEnv` call creates a fresh shim.
 */
export function releaseLaunchctlGuard(): void {
  if (!launchctlGuard) {
    return;
  }
  const { removeOnExit } = launchctlGuard;
  launchctlGuard = null;
  process.removeListener("exit", removeOnExit);
  removeOnExit();
}

/**
 * launchctl verbs the guard shim refused during this process, in call order.
 * Any entry means a CLI invocation tried to manage the real hackd service.
 */
export function blockedLaunchctlCalls(): readonly string[] {
  if (!launchctlGuard) {
    return [];
  }
  try {
    return readFileSync(launchctlGuard.logPath, "utf8")
      .split("\n")
      .filter((line) => line.length > 0);
  } catch {
    return [];
  }
}

/** The real user's hackd LaunchAgent plist (HOME is not isolated here). */
export function realHackdLaunchAgentPath(): string {
  return resolve(
    process.env.HOME ?? homedir(),
    "Library",
    "LaunchAgents",
    DAEMON_LAUNCHD_PLIST_FILENAME
  );
}

export type LaunchAgentFingerprint =
  | { readonly present: false }
  | {
      readonly present: true;
      readonly sha256: string;
      readonly mtimeMs: number;
    };

/**
 * Hash and mtime of a file, for the before/after LaunchAgents canary. The
 * bytes are hashed and dropped: neither they nor the path's contents are
 * ever printed.
 */
export async function fingerprintLaunchAgentPlist(opts: {
  readonly path: string;
}): Promise<LaunchAgentFingerprint> {
  try {
    const info = await stat(opts.path);
    const sha256 = createHash("sha256")
      .update(await readFile(opts.path))
      .digest("hex");
    return { present: true, sha256, mtimeMs: info.mtimeMs };
  } catch {
    return { present: false };
  }
}

/**
 * Null when the fingerprints match; otherwise a one-line description that
 * names only presence, hashes and mtimes.
 */
export function describeLaunchAgentChange(opts: {
  readonly before: LaunchAgentFingerprint;
  readonly after: LaunchAgentFingerprint;
}): string | null {
  const render = (fingerprint: LaunchAgentFingerprint): string =>
    fingerprint.present
      ? `sha256=${fingerprint.sha256} mtimeMs=${fingerprint.mtimeMs}`
      : "absent";
  const before = render(opts.before);
  const after = render(opts.after);
  return before === after ? null : `${before} -> ${after}`;
}

/**
 * Seed a fresh isolated HACK_HOME:
 * - `controlPlane.daemon.autoStart=false` so read commands never spawn a
 *   hackd daemon against the throwaway home (a daemon grandchild would also
 *   outlive the scenario).
 * - an `e2e_probe` sentinel equal to the HACK_HOME path, which the isolation
 *   canary reads back via `hack config get --global e2e_probe`.
 */
export async function seedIsolatedHackHome(opts: {
  readonly hackHome: string;
}): Promise<void> {
  const config = {
    $schema: "https://schemas.hack/hack.config.schema.json",
    e2e_probe: opts.hackHome,
    controlPlane: {
      daemon: { autoStart: false },
    },
  };
  await mkdir(opts.hackHome, { recursive: true });
  await Bun.write(
    join(opts.hackHome, "hack.config.json"),
    `${JSON.stringify(config, null, 2)}\n`
  );
}

let outputCaptureCounter = 0;

/**
 * Spawn the selected working-tree CLI with stdin closed so any
 * unexpected prompt fails fast instead of hanging. stdout/stderr are captured
 * via temp files (not pipes) so a spawned grandchild (e.g. a daemon) can
 * never hold the capture open past the CLI's own exit.
 */
export async function runCli(opts: {
  readonly invocation: CliInvocation;
  readonly hackHome: string;
}): Promise<CliResult> {
  const env = buildCliEnv({
    hackHome: opts.hackHome,
    extra: opts.invocation.env,
  });
  const command = `hack ${opts.invocation.args.join(" ")}`;
  const timeoutMs = opts.invocation.timeoutMs ?? DEFAULT_COMMAND_TIMEOUT_MS;
  const startedAt = Date.now();

  const captureId = ++outputCaptureCounter;
  const captureDir = join(opts.hackHome, ".e2e-capture");
  await mkdir(captureDir, { recursive: true });
  const stdoutPath = join(captureDir, `${captureId}.out`);
  const stderrPath = join(captureDir, `${captureId}.err`);

  const proc = Bun.spawn(resolveCliSpawnArgs(opts.invocation.args), {
    cwd: opts.invocation.cwd,
    env,
    stdin: "ignore",
    stdout: Bun.file(stdoutPath),
    stderr: Bun.file(stderrPath),
  });

  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    proc.kill();
  }, timeoutMs);
  let exited = false;
  let observationError: unknown;
  const observation = opts.invocation.onStderrChunk
    ? observeCapture({
        path: stderrPath,
        onChunk: opts.invocation.onStderrChunk,
        isDone: () => exited,
      }).catch((error: unknown) => {
        observationError = error;
      })
    : Promise.resolve();
  const exitCode = await proc.exited;
  exited = true;
  clearTimeout(timer);
  await observation;
  if (observationError !== undefined) {
    throw observationError;
  }

  const stdout = await readCapture({ path: stdoutPath });
  const stderr = await readCapture({ path: stderrPath });

  return {
    command,
    exitCode,
    stdout,
    stderr,
    combined: `${stdout}\n${stderr}`,
    timedOut,
    durationMs: Date.now() - startedAt,
  };
}

/** Tail regular-file capture without allowing descendants to hold a pipe open. */
async function observeCapture(opts: {
  readonly path: string;
  readonly onChunk: (chunk: string) => void;
  readonly isDone: () => boolean;
}): Promise<void> {
  let offset = 0;
  const decoder = new TextDecoder();
  while (true) {
    const done = opts.isDone();
    const file = Bun.file(opts.path);
    if (await file.exists()) {
      const bytes = new Uint8Array(await file.slice(offset).arrayBuffer());
      offset += bytes.byteLength;
      const chunk = decoder.decode(bytes, { stream: true });
      if (chunk) {
        opts.onChunk(chunk);
      }
    }
    if (done) {
      const tail = decoder.decode();
      if (tail) {
        opts.onChunk(tail);
      }
      return;
    }
    await Bun.sleep(25);
  }
}

async function readCapture(opts: { readonly path: string }): Promise<string> {
  try {
    const file = Bun.file(opts.path);
    if (!(await file.exists())) {
      return "";
    }
    return await file.text();
  } catch {
    return "";
  }
}

/**
 * Run a plain shell command (git, docker, ...) inside the harness.
 */
export async function runCommand(opts: {
  readonly argv: readonly string[];
  readonly cwd: string;
  /** Laid over the harness environment. Ignored when `exactEnv` is set. */
  readonly env?: Readonly<Record<string, string>>;
  /**
   * The child's complete environment, with nothing from the harness. Fixture
   * `git` passes `fixtureGitEnv()` here (tests/helpers/fixture-git.ts).
   */
  readonly exactEnv?: Readonly<Record<string, string>>;
  readonly timeoutMs?: number;
  readonly onStderrChunk?: (chunk: string) => void;
}): Promise<CliResult> {
  const proc = Bun.spawn([...opts.argv], {
    cwd: opts.cwd,
    env: opts.exactEnv ?? { ...process.env, ...(opts.env ?? {}) },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const startedAt = Date.now();
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    proc.kill();
  }, opts.timeoutMs ?? DEFAULT_COMMAND_TIMEOUT_MS);
  let observationError: unknown;
  const stderrCapture = async () => {
    const decoder = new TextDecoder();
    let captured = "";
    const reader = proc.stderr.getReader();
    while (true) {
      const { value: bytes, done } = await reader.read();
      if (done) {
        break;
      }
      const chunk = decoder.decode(bytes, { stream: true });
      captured += chunk;
      try {
        opts.onStderrChunk?.(chunk);
      } catch (error) {
        observationError = error;
      }
    }
    reader.releaseLock();
    const tail = decoder.decode();
    captured += tail;
    if (tail) {
      try {
        opts.onStderrChunk?.(tail);
      } catch (error) {
        observationError = error;
      }
    }
    return captured;
  };
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    stderrCapture(),
    proc.exited,
  ]);
  clearTimeout(timer);
  if (observationError !== undefined) {
    throw observationError;
  }
  return {
    command: opts.argv.join(" "),
    exitCode,
    stdout,
    stderr,
    combined: `${stdout}\n${stderr}`,
    timedOut,
    durationMs: Date.now() - startedAt,
  };
}

/** Create a fresh temp directory for a scenario or the canary. */
export async function makeTempDir(opts: {
  readonly prefix: string;
}): Promise<string> {
  return await realpath(await mkdtemp(join(tmpdir(), `${opts.prefix}-`)));
}

/**
 * Recursively find files with a given basename under a root (bounded depth).
 * Used to locate the projects registry regardless of the exact layout the
 * CLI chooses under HACK_HOME.
 */
export async function findFilesByName(opts: {
  readonly root: string;
  readonly basename: string;
  readonly maxDepth?: number;
}): Promise<string[]> {
  const found: string[] = [];
  const maxDepth = opts.maxDepth ?? REGISTRY_SCAN_MAX_DEPTH;

  async function listDir(dir: string): Promise<Dirent[]> {
    try {
      return await readdir(dir, { withFileTypes: true });
    } catch {
      return [];
    }
  }

  async function walk(dir: string, depth: number): Promise<void> {
    if (depth > maxDepth) {
      return;
    }
    for (const entry of await listDir(dir)) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) {
        await walk(path, depth + 1);
      } else if (entry.name === opts.basename) {
        found.push(path);
      }
    }
  }

  await walk(opts.root, 0);
  return found;
}

export type IsolationCanaryResult =
  | { readonly ok: true; readonly registryPath: string }
  | { readonly ok: false; readonly message: string };

/**
 * Fail-fast isolation canary. Runs before any scenario.
 *
 * Probe A (read-only): the isolated HACK_HOME is seeded with a global config
 * containing an `e2e_probe` sentinel whose value is the HACK_HOME path;
 * `hack config get --global e2e_probe` must echo it back. If the CLI instead
 * reads the real ~/.hack config the sentinel is absent and we abort without
 * ever having written anything outside the temp dirs.
 *
 * Probe B (write, only after A passes): register a throwaway canary project
 * via `hack projects --json` and assert (1) the canary name does NOT appear
 * in the real ~/.hack/projects.json (targeted removal + abort if it does)
 * and (2) a projects.json containing the canary appeared under HACK_HOME.
 */
export async function runIsolationCanary(): Promise<IsolationCanaryResult> {
  const hackHome = await makeTempDir({ prefix: "hack-e2e-canary-home" });
  const workDir = await makeTempDir({ prefix: "hack-e2e-canary-work" });
  await seedIsolatedHackHome({ hackHome });

  try {
    const probeA = await runCli({
      hackHome,
      invocation: {
        args: ["config", "get", "--global", "e2e_probe"],
        cwd: workDir,
      },
    });
    if (probeA.timedOut) {
      return {
        ok: false,
        message: `Isolation canary timed out running 'hack config get --global e2e_probe'.\n${formatCliResult(probeA)}`,
      };
    }
    if (probeA.exitCode !== 0 || !probeA.combined.includes(hackHome)) {
      return {
        ok: false,
        message: [
          "HACK_HOME isolation is NOT honored by the CLI.",
          `Probe: 'hack config get --global e2e_probe' with HACK_HOME=${hackHome}`,
          "Expected the CLI to read the seeded global config under HACK_HOME and echo the sentinel value.",
          "This suite refuses to run because scenarios would read/write the real ~/.hack (projects registry pollution).",
          "Fix: land the HACK_HOME override in src/lib/config-paths.ts + src/lib/projects-registry.ts (worktree-ax-overhaul Phase 5), then re-run.",
          formatCliResult(probeA),
        ].join("\n"),
      };
    }

    return await runRegistryWriteProbe({ hackHome, workDir });
  } finally {
    await rm(hackHome, { recursive: true, force: true });
    await rm(workDir, { recursive: true, force: true });
  }
}

async function runRegistryWriteProbe(opts: {
  readonly hackHome: string;
  readonly workDir: string;
}): Promise<IsolationCanaryResult> {
  const realRegistryPath = resolve(
    process.env.HOME ?? homedir(),
    ".hack",
    "projects.json"
  );

  const canaryName = `hack-e2e-canary-${randomHex()}`;
  const projectRoot = join(opts.workDir, canaryName);
  await writeCanaryProject({ projectRoot, name: canaryName });

  const probeB = await runCli({
    hackHome: opts.hackHome,
    invocation: { args: ["projects", "--json"], cwd: projectRoot },
  });

  // Precise leak check: the canary name appearing in the REAL registry is
  // the pollution signal. (Whole-content comparison would race with
  // legitimate concurrent hack usage on a live dev machine.)
  const after = await readTextIfExists({ path: realRegistryPath });
  if (after?.includes(canaryName) === true) {
    await removeRegistryEntriesByName({
      registryPath: realRegistryPath,
      name: canaryName,
    });
    return {
      ok: false,
      message: [
        "HACK_HOME isolation leak: the canary project was registered in the REAL ~/.hack/projects.json while HACK_HOME was set.",
        `Canary project: ${projectRoot}`,
        "The canary entry was removed best-effort. Aborting the run.",
        formatCliResult(probeB),
      ].join("\n"),
    };
  }

  const registries = await findFilesByName({
    root: opts.hackHome,
    basename: "projects.json",
  });
  const registryPath = await findRegistryContaining({
    paths: registries,
    needle: canaryName,
  });
  if (registryPath === null) {
    return {
      ok: false,
      message: [
        "HACK_HOME isolation is incomplete: the canary project registration never appeared under HACK_HOME.",
        `Searched for projects.json under ${opts.hackHome} containing "${canaryName}".`,
        "The registry write path (src/lib/projects-registry.ts) likely does not honor HACK_HOME yet.",
        formatCliResult(probeB),
      ].join("\n"),
    };
  }

  return { ok: true, registryPath };
}

/**
 * Targeted cleanup for a detected leak: drop registry entries with the given
 * name while preserving everything else (no whole-file snapshot restore, so
 * concurrent legitimate writes are never clobbered).
 */
async function removeRegistryEntriesByName(opts: {
  readonly registryPath: string;
  readonly name: string;
}): Promise<void> {
  try {
    const text = await readTextIfExists({ path: opts.registryPath });
    if (text === null) {
      return;
    }
    const parsed = JSON.parse(text) as {
      projects?: { name?: string }[];
    } & Record<string, unknown>;
    if (!Array.isArray(parsed.projects)) {
      return;
    }
    parsed.projects = parsed.projects.filter(
      (entry) => entry?.name !== opts.name
    );
    await Bun.write(opts.registryPath, `${JSON.stringify(parsed, null, 2)}\n`);
  } catch {
    // best-effort cleanup; the run is aborting anyway
  }
}

async function findRegistryContaining(opts: {
  readonly paths: readonly string[];
  readonly needle: string;
}): Promise<string | null> {
  for (const path of opts.paths) {
    const text = await readTextIfExists({ path });
    if (text?.includes(opts.needle)) {
      return path;
    }
  }
  return null;
}

async function writeCanaryProject(opts: {
  readonly projectRoot: string;
  readonly name: string;
}): Promise<void> {
  const hackDir = join(opts.projectRoot, ".hack");
  await mkdir(hackDir, { recursive: true });
  const config = {
    $schema: "https://schemas.hack/hack.config.schema.json",
    name: opts.name,
    dev_host: `${opts.name}.hack`,
  };
  await Bun.write(
    join(hackDir, "hack.config.json"),
    `${JSON.stringify(config, null, 2)}\n`
  );
  await Bun.write(
    join(hackDir, "docker-compose.yml"),
    ["services: {}", ""].join("\n")
  );
  await runCommand({
    exactEnv: fixtureGitEnv(),
    argv: ["git", "init", "-q", "-b", "main"],
    cwd: opts.projectRoot,
  });
}

async function readTextIfExists(opts: {
  readonly path: string;
}): Promise<string | null> {
  try {
    const file = Bun.file(opts.path);
    if (!(await file.exists())) {
      return null;
    }
    return await file.text();
  } catch {
    return null;
  }
}

function randomHex(): string {
  return Math.random().toString(16).slice(2, 10);
}

export type RunScenariosOptions = {
  readonly scenarios: readonly Scenario[];
  readonly dockerEnabled: boolean;
  readonly only?: readonly string[];
  readonly keepTempDirs?: boolean;
  /** Docker CLI used for the network leak check (tests inject a fake). */
  readonly docker?: DockerRunner;
};

/** Host ingress qualification requires explicit selection; Docker enablement is insufficient. */
export function selectScenarios(opts: {
  readonly scenarios: readonly Scenario[];
  readonly only?: readonly string[];
}): readonly Scenario[] {
  return opts.scenarios.filter((scenario) =>
    opts.only && opts.only.length > 0
      ? opts.only.includes(scenario.name)
      : scenario.tier !== "host-ingress" && !scenario.requiresExplicitSelection
  );
}

async function cleanupScenarioRoots(opts: {
  readonly keep: boolean;
  readonly retained: boolean;
  readonly tempRoot: string;
  readonly hackHome: string;
  readonly log: (message: string) => void;
}): Promise<void> {
  if (!(opts.keep || opts.retained)) {
    await rm(opts.tempRoot, { recursive: true, force: true });
    await rm(opts.hackHome, { recursive: true, force: true });
  }
  if (opts.retained) {
    opts.log(
      `Owned fixture cleanup incomplete; retained recovery roots: ${opts.tempRoot} and ${opts.hackHome}`
    );
  }
}

export type ScenarioDockerLeakCheck = {
  /** Owned networks still present after the scenario's own cleanup. */
  readonly leaked: readonly ComposeResource[];
  /** The harness sweep that removed the scenario's owned resources. */
  readonly sweep: SweepResult;
  /** Owned networks still present after the sweep (should be empty). */
  readonly remaining: readonly ComposeResource[];
};

/**
 * After a docker scenario's own cleanup: record which owned networks it left
 * behind, then remove every container, network and volume it owns and
 * verify the networks are gone. Returns null when docker cannot be queried.
 */
export async function checkScenarioDockerLeaks(opts: {
  readonly docker: DockerRunner;
  readonly names: ReadonlySet<string>;
}): Promise<ScenarioDockerLeakCheck | null> {
  if (opts.names.size === 0) {
    return {
      leaked: [],
      sweep: { removed: [], failed: [], unlisted: [] },
      remaining: [],
    };
  }
  const leaked = await listOwnedNetworks(opts);
  if (leaked === null) {
    return null;
  }
  const sweep = await sweepOwnedComposeResources(opts);
  const remaining = (await listOwnedNetworks(opts)) ?? leaked;
  return { leaked, sweep, remaining };
}

/** Failure text for a leak check, or null when the scenario left nothing. */
export function describeDockerLeak(
  check: ScenarioDockerLeakCheck
): string | null {
  if (check.leaked.length === 0 && sweepComplete(check.sweep)) {
    return null;
  }
  const lines: string[] = [];
  if (check.leaked.length > 0) {
    lines.push(
      `scenario left ${check.leaked.length} Docker network(s) after its cleanup: ${describeResources(check.leaked)}`
    );
  }
  if (check.sweep.removed.length > 0) {
    lines.push(
      `harness sweep removed: ${describeResources(check.sweep.removed)}`
    );
  }
  for (const failure of check.sweep.failed) {
    lines.push(
      `harness sweep could not remove ${describeResources([failure.resource])}: ${failure.error}`
    );
  }
  if (check.sweep.unlisted.length > 0) {
    lines.push(
      `harness sweep could not list: ${check.sweep.unlisted.join(", ")}`
    );
  }
  if (check.remaining.length > 0) {
    lines.push(
      `still present after sweep: ${describeResources(check.remaining)}`
    );
  }
  return lines.join("\n");
}

function newNames(opts: {
  readonly before: ReadonlySet<string>;
  readonly after: ReadonlySet<string>;
}): Set<string> {
  return new Set([...opts.after].filter((name) => !opts.before.has(name)));
}

/**
 * Run scenarios sequentially, printing a plain-text progress log and a final
 * summary table. Returns the outcomes; the caller decides the exit code.
 */
export async function runScenarios(
  opts: RunScenariosOptions
): Promise<ScenarioOutcome[]> {
  const mux = privateTmux();
  try {
    return await runIsolatedScenarios(opts);
  } finally {
    mux.close();
  }
}

async function runIsolatedScenarios(
  opts: RunScenariosOptions
): Promise<ScenarioOutcome[]> {
  const outcomes: ScenarioOutcome[] = [];
  const selected = selectScenarios(opts);

  for (const scenario of selected) {
    const startedAt = Date.now();

    if (scenario.tier === "docker" && !opts.dockerEnabled) {
      outcomes.push({
        name: scenario.name,
        tier: scenario.tier,
        status: "skip",
        durationMs: 0,
        reason: "docker tier disabled (set HACK_E2E_DOCKER=1 to enable)",
      });
      printOutcome(outcomes.at(-1) as ScenarioOutcome);
      continue;
    }

    const hackHome = await makeTempDir({ prefix: "hack-e2e-home" });
    const tempRoot = await makeTempDir({ prefix: "hack-e2e-fixture" });
    await seedIsolatedHackHome({ hackHome });
    let retentionReason: string | null = null;
    const ctx: ScenarioContext = {
      repoRoot: REPO_ROOT,
      hackHome,
      tempRoot,
      cli: (invocation) => runCli({ invocation, hackHome }),
      log: (message) => {
        process.stdout.write(`  [${scenario.name}] ${message}\n`);
      },
      retainFixtures: (reason) => {
        retentionReason = reason;
      },
      skip: (reason) => {
        throw new ScenarioSkip(reason);
      },
    };

    process.stdout.write(`-- ${scenario.name} (${scenario.tier}) --\n`);
    const namesBefore = ownedFixtureNames();
    let outcome: ScenarioOutcome;
    let preserveFailedFixture = false;
    try {
      expect({
        that: scenario.tier !== "host-ingress" || opts.dockerEnabled,
        message: "Host ingress qualification requires HACK_E2E_DOCKER=1",
      });
      await scenario.run(ctx);
      expect({
        that: retentionReason === null,
        message:
          "Scenario cleanup is incomplete; owned fixtures are retained for recovery",
      });
      outcome = {
        name: scenario.name,
        tier: scenario.tier,
        status: "pass",
        durationMs: Date.now() - startedAt,
        reason: null,
      };
    } catch (error: unknown) {
      outcome =
        error instanceof ScenarioSkip &&
        scenario.tier !== "host-ingress" &&
        retentionReason === null
          ? {
              name: scenario.name,
              tier: scenario.tier,
              status: "skip",
              durationMs: Date.now() - startedAt,
              reason: error.message,
            }
          : {
              name: scenario.name,
              tier: scenario.tier,
              status: "fail",
              durationMs: Date.now() - startedAt,
              reason: error instanceof Error ? error.message : String(error),
            };
      preserveFailedFixture = shouldPreserveFailedFixture(outcome, scenario);
    } finally {
      await cleanupScenarioRoots({
        keep: opts.keepTempDirs === true || preserveFailedFixture,
        retained: retentionReason !== null,
        tempRoot,
        hackHome,
        log: ctx.log,
      });
    }
    if (scenario.tier === "docker") {
      outcome = await applyDockerLeakCheck({
        outcome,
        docker: opts.docker ?? runDocker,
        names: newNames({ before: namesBefore, after: ownedFixtureNames() }),
        log: ctx.log,
      });
    }
    outcomes.push(outcome);
    printOutcome(outcome);
  }

  printSummary({ outcomes });
  return outcomes;
}

function shouldPreserveFailedFixture(
  outcome: ScenarioOutcome,
  scenario: Scenario
): boolean {
  return (
    outcome.status === "fail" && scenario.preserveFixtureOnFailure === true
  );
}

async function applyDockerLeakCheck(opts: {
  readonly outcome: ScenarioOutcome;
  readonly docker: DockerRunner;
  readonly names: ReadonlySet<string>;
  readonly log: (message: string) => void;
}): Promise<ScenarioOutcome> {
  const check = await checkScenarioDockerLeaks({
    docker: opts.docker,
    names: opts.names,
  });
  if (check === null) {
    opts.log("network leak check skipped: docker network ls failed");
    return opts.outcome;
  }
  const leak = describeDockerLeak(check);
  if (leak === null) {
    return opts.outcome;
  }
  if (opts.outcome.status === "fail") {
    return {
      ...opts.outcome,
      reason: `${opts.outcome.reason ?? ""}\n${leak}`,
    };
  }
  return { ...opts.outcome, status: "fail", reason: leak };
}

function printOutcome(outcome: ScenarioOutcome): void {
  const seconds = (outcome.durationMs / 1000).toFixed(1);
  const suffix = outcome.reason ? ` — ${firstLine(outcome.reason)}` : "";
  process.stdout.write(
    `${outcome.status.toUpperCase().padEnd(4)} ${outcome.name} (${seconds}s)${suffix}\n\n`
  );
}

function printSummary(opts: {
  readonly outcomes: readonly ScenarioOutcome[];
}): void {
  const nameWidth = Math.max(
    8,
    ...opts.outcomes.map((outcome) => outcome.name.length)
  );
  process.stdout.write("== hack e2e summary ==\n");
  process.stdout.write(
    `${"scenario".padEnd(nameWidth)}  tier    status  detail\n`
  );
  for (const outcome of opts.outcomes) {
    const detail =
      outcome.status === "pass"
        ? `${(outcome.durationMs / 1000).toFixed(1)}s`
        : firstLine(outcome.reason ?? "");
    process.stdout.write(
      `${outcome.name.padEnd(nameWidth)}  ${outcome.tier.padEnd(6)}  ${outcome.status.padEnd(6)}  ${detail}\n`
    );
  }
  const passed = opts.outcomes.filter((o) => o.status === "pass").length;
  const failed = opts.outcomes.filter((o) => o.status === "fail").length;
  const skipped = opts.outcomes.filter((o) => o.status === "skip").length;
  process.stdout.write(
    `\ntotal=${opts.outcomes.length} pass=${passed} fail=${failed} skip=${skipped}\n`
  );
  for (const outcome of opts.outcomes) {
    if (outcome.status === "fail" && outcome.reason) {
      process.stdout.write(`\n--- failure: ${outcome.name} ---\n`);
      process.stdout.write(`${outcome.reason}\n`);
    }
  }
}

function firstLine(text: string): string {
  return text.split("\n", 1)[0] ?? "";
}
