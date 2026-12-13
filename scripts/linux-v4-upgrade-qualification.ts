#!/usr/bin/env bun
/**
 * Hosted Linux x86_64 qualification for the published v4.3.0 / v4.3.1 -> v5
 * upgrade path (HACK-2205 item 7).
 *
 * Exercises both published v4.3.0 and v4.3.1 Linux x86_64 release archives
 * (pinned by official byte length and SHA-256), installs each via its
 * unmodified `install.sh` into a private HOME with global install declined,
 * runs an isolated Compose project (`alpine:3.20`, internal network, retained
 * volume marker) plus a v4-encrypted synthetic secret (`encrypted_file`
 * backend, keychain disabled), drives each published v4 binary's own
 * `hack update --tag v5.0.0` against an exact staged v5.0.0 archive built via
 * `scripts/build-release.ts --skip-tests --version=5.0.0`, verifies missing
 * companions and the compiled v5 ban on `bunfig.toml` preloads, verifies
 * installed v5 `hack upgrade check --json` refuses with `install-companions`,
 * runs the current-source CLI `--repair` twice against the staged digest,
 * verifies exact installed binary/manifest/schema bytes, and validates the
 * installed v5 binary on companion status, v4-encrypted secret readback
 * (in-process and child equality, never logged), env migration, and real
 * Compose `up` / `restart` / `down` with the retained volume marker.
 *
 * Usage:
 *   bun scripts/linux-v4-upgrade-qualification.ts \
 *     --scratch /abs/new/dir \
 *     [--staged-out /abs/stage/dir | --staged-dir /abs/existing/stage] \
 *     [--cache-dir /abs/v4-archive-cache] \
 *     [--versions 4.3.0,4.3.1] \
 *     [--keep]
 */
import { createHash, randomBytes } from "node:crypto";
import {
  chmod,
  copyFile,
  lstat,
  mkdir,
  readdir,
  readFile,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { isAbsolute, join, relative, resolve } from "node:path";
import { stripVTControlCharacters } from "node:util";
import { isRecord } from "../src/lib/guards.ts";
import { LIFECYCLE_SUPERVISOR_VERSION } from "../src/lib/lifecycle-supervisor-handshake.ts";
import { transferRelease } from "../src/lib/release-transfer.ts";
import {
  countJsonValues,
  groupWritableAncestors,
  pathWithoutHack,
  renderStepTable,
  type StepRecord,
} from "./linux-first-run-check.ts";

export type V4Version = "4.3.0" | "4.3.1";

export type OfficialArchivePin = {
  readonly version: V4Version;
  readonly filename: string;
  readonly url: string;
  readonly bytes: number;
  readonly sha256: string;
};

/** Exact official Linux x86_64 release pins from published GitHub metadata. */
export const OFFICIAL_LINUX_V4_PINS: Readonly<
  Record<V4Version, OfficialArchivePin>
> = {
  "4.3.0": {
    version: "4.3.0",
    filename: "hack-4.3.0-linux-x86_64.tar.gz",
    url: "https://github.com/hack-dance/hack/releases/download/v4.3.0/hack-4.3.0-linux-x86_64.tar.gz",
    bytes: 128_144_768,
    sha256: "a5df15bc84b93810d9de3f3795b5f66d082fb7c4e09bfc34f8e1160e4d743007",
  },
  "4.3.1": {
    version: "4.3.1",
    filename: "hack-4.3.1-linux-x86_64.tar.gz",
    url: "https://github.com/hack-dance/hack/releases/download/v4.3.1/hack-4.3.1-linux-x86_64.tar.gz",
    bytes: 128_144_847,
    sha256: "30821047f0f91a0480215ffd7c0dcc0b2ff21554f3c5f00028fbae7759442d09",
  },
};

export const STAGED_V5_VERSION = "5.0.0" as const;
export const STAGED_V5_ARCHIVE_NAME =
  `hack-${STAGED_V5_VERSION}-linux-x86_64.tar.gz` as const;

/**
 * PR paths that opt into the Linux x86_64 v4 upgrade step inside the existing
 * advisory `.github/workflows/linux-first-run.yml`. Must stay aligned with the
 * workflow's `v4_upgrade_gate` step.
 */
export const V4_UPGRADE_QUALIFICATION_PATH_PATTERNS: readonly RegExp[] = [
  /^scripts\/linux-v4-upgrade-qualification\.ts$/,
  /^tests\/linux-v4-upgrade-qualification\.test\.ts$/,
  /^docs\/qualification\/v4-upgrade\.md$/,
  /^\.github\/workflows\/linux-first-run\.yml$/,
  /^src\/commands\/update\.ts$/,
  /^src\/commands\/upgrade\.ts$/,
  /^src\/lib\/self-update\.ts$/,
  /^src\/lib\/release-.*\.ts$/,
  /^src\/lib\/install-companions\.ts$/,
  /^src\/lib\/upgrade-.*\.ts$/,
  /^scripts\/build-release\.ts$/,
  /^scripts\/build-config-compiler\.ts$/,
  /^scripts\/build-lifecycle-supervisor\.ts$/,
  /^scripts\/install/,
  /^scripts\/installer\//,
  /^install.*\.sh$/,
  /^tests\/v4-updater-compat\.test\.ts$/,
  /^tests\/upgrade-installer\.test\.ts$/,
];

export function shouldRunV4UpgradeQualification(
  changedPaths: readonly string[]
): boolean {
  return changedPaths.some((path) =>
    V4_UPGRADE_QUALIFICATION_PATH_PATTERNS.some((pattern) => pattern.test(path))
  );
}

export type QualificationOptions = {
  readonly scratch: string;
  readonly stagedOut: string | null;
  readonly stagedDir: string | null;
  readonly cacheDir: string | null;
  readonly versions: readonly V4Version[];
  readonly keep: boolean;
};

const USAGE =
  "Usage: bun scripts/linux-v4-upgrade-qualification.ts --scratch /abs/new/dir [--staged-out /abs/stage | --staged-dir /abs/existing/stage] [--cache-dir /abs/cache] [--versions 4.3.0,4.3.1] [--keep]";

export function parseQualificationArgs(
  argv: readonly string[]
): QualificationOptions {
  let scratch: string | null = null;
  let stagedOut: string | null = null;
  let stagedDir: string | null = null;
  let cacheDir: string | null = null;
  let versions: V4Version[] = ["4.3.0", "4.3.1"];
  let keep = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const next = argv[i + 1];
    switch (arg) {
      case "--scratch":
        scratch = next ?? null;
        i++;
        break;
      case "--staged-out":
        stagedOut = next ?? null;
        i++;
        break;
      case "--staged-dir":
        stagedDir = next ?? null;
        i++;
        break;
      case "--cache-dir":
        cacheDir = next ?? null;
        i++;
        break;
      case "--versions": {
        const parsed = (next ?? "")
          .split(",")
          .map((item) => item.trim())
          .filter(Boolean);
        if (
          parsed.length === 0 ||
          parsed.some((item) => item !== "4.3.0" && item !== "4.3.1")
        ) {
          throw new Error(
            `--versions must be a comma-separated subset of 4.3.0,4.3.1. ${USAGE}`
          );
        }
        versions = [...new Set(parsed)] as V4Version[];
        i++;
        break;
      }
      case "--keep":
        keep = true;
        break;
      default:
        throw new Error(`Unknown argument ${String(arg)}. ${USAGE}`);
    }
  }

  if (!(scratch && isAbsolute(scratch))) {
    throw new Error(`--scratch must be an absolute path. ${USAGE}`);
  }
  if (stagedOut !== null && stagedDir !== null) {
    throw new Error(`Use --staged-out or --staged-dir, not both. ${USAGE}`);
  }
  for (const [label, value] of [
    ["--staged-out", stagedOut],
    ["--staged-dir", stagedDir],
    ["--cache-dir", cacheDir],
  ] as const) {
    if (value !== null && !isAbsolute(value)) {
      throw new Error(`${label} must be an absolute path. ${USAGE}`);
    }
  }

  return {
    scratch,
    stagedOut,
    stagedDir,
    cacheDir,
    versions,
    keep,
  };
}

const ARCHIVE_ENTRY_NAME = /^[A-Za-z0-9._/-]+$/;

/**
 * Verifies tar archive entries fail closed against traversal, foreign roots,
 * symlinks, hardlinks, and special files (only regular files `-` and
 * directories `d` are permitted).
 */
export function inspectTarArchiveEntries(opts: {
  readonly namesText: string;
  readonly detailsText: string;
  readonly rootName: string;
}): { readonly ok: true } | { readonly ok: false; readonly reason: string } {
  const names = opts.namesText
    .trim()
    .split("\n")
    .filter((line) => line.length > 0);
  const details = opts.detailsText
    .trim()
    .split("\n")
    .filter((line) => line.length > 0);
  if (names.length === 0 || details.length === 0) {
    return { ok: false, reason: "archive is empty" };
  }
  for (const rawName of names) {
    const name = rawName.replace(/^\.\//, "");
    if (
      !(
        ARCHIVE_ENTRY_NAME.test(name) &&
        (name === opts.rootName || name.startsWith(`${opts.rootName}/`))
      )
    ) {
      return {
        ok: false,
        reason: `archive entry outside ${opts.rootName}: ${rawName}`,
      };
    }
    if (name.split("/").some((part) => part === ".." || part === ".")) {
      return { ok: false, reason: `unsafe archive path: ${rawName}` };
    }
  }
  for (const line of details) {
    const kind = line[0] ?? "";
    if (kind !== "-" && kind !== "d") {
      return {
        ok: false,
        reason: `non-regular archive entry type "${kind || "?"}"`,
      };
    }
  }
  return { ok: true };
}

/**
 * Renders the fail-closed test-local fetch seam for either the legacy v4
 * updater (no out-of-archive digest) or the source v5 repair CLI (with exact
 * staged SHA-256 digest). Any unexpected URL, method, or preconnect fails closed
 * and records an `unrecognized:` entry so the caller can assert zero leaks.
 */
export function renderMockReleasePreloadScript(opts: {
  readonly archiveName: string;
  readonly tag: string;
  readonly includeDigest: boolean;
}): string {
  const metadataUrl = `https://api.github.com/repos/hack-dance/hack/releases/tags/${opts.tag}`;
  const downloadUrl = `https://github.com/hack-dance/hack/releases/download/${opts.tag}/${opts.archiveName}`;
  const assetExpr = opts.includeDigest
    ? '{ name, browser_download_url: url, digest: "sha256:" + process.env.QUALIFICATION_DIGEST }'
    : "{ name, browser_download_url: url }";

  return [
    "// Test-local fail-closed release response seam for v4 -> v5 qualification.",
    'import { appendFileSync } from "node:fs";',
    'const eventsPath = process.env.QUALIFICATION_EVENTS ?? "fixture-events";',
    "const note = (event: string) => appendFileSync(eventsPath, `${event}\\n`);",
    'note("ready");',
    `const name = ${JSON.stringify(opts.archiveName)};`,
    `const metadata = ${JSON.stringify(metadataUrl)};`,
    `const url = ${JSON.stringify(downloadUrl)};`,
    "globalThis.fetch = Object.assign(",
    "  async (ref: string | URL | Request, init?: RequestInit) => {",
    '    const address = typeof ref === "string" ? ref : ref instanceof URL ? ref.href : ref.url;',
    '    const method = init?.method ?? (ref instanceof Request ? ref.method : "GET");',
    '    if (method !== "GET") {',
    "      note(`unrecognized-method:${method}`);",
    '      throw new Error("expected GET");',
    "    }",
    "    if (address === metadata) {",
    '      note("metadata");',
    `      return Response.json({ tag_name: ${JSON.stringify(opts.tag)}, assets: [${assetExpr}] });`,
    "    }",
    "    if (address === url && process.env.QUALIFICATION_ARCHIVE) {",
    '      note("asset");',
    "      const file = Bun.file(process.env.QUALIFICATION_ARCHIVE);",
    '      return new Response(file, { headers: { "content-length": String(file.size) } });',
    "    }",
    "    note(`unrecognized:${address}`);",
    '    throw new Error("unrecognized test request");',
    "  },",
    "  {",
    "    preconnect: () => {",
    '      note("unrecognized:preconnect");',
    '      throw new Error("unexpected preconnect");',
    "    },",
    "  }",
    ");",
    "",
  ].join("\n");
}

export function verifyUpgradeCheckCompanionsReport(opts: {
  readonly stdout: string;
  readonly expectedStatus: "blocker" | "ok";
}): { readonly ok: boolean; readonly note: string } {
  const parsed = safeJsonParse(opts.stdout);
  if (parsed === undefined) {
    return { ok: false, note: "upgrade check output is not valid JSON" };
  }
  const root = isRecord(parsed) && isRecord(parsed.data) ? parsed.data : parsed;
  if (!(isRecord(root) && Array.isArray(root.machine))) {
    return { ok: false, note: "upgrade check JSON missing machine findings" };
  }
  const finding = root.machine.find(
    (entry) => isRecord(entry) && entry.id === "install-companions"
  );
  if (!isRecord(finding)) {
    return { ok: false, note: "install-companions finding missing" };
  }
  if (finding.status !== opts.expectedStatus) {
    return {
      ok: false,
      note: `expected install-companions=${opts.expectedStatus}, got ${String(finding.status)}`,
    };
  }
  if (opts.expectedStatus === "blocker") {
    const args = finding.args;
    const namesRepair =
      Array.isArray(args) && args[0] === "update" && args[1] === "--repair";
    if (!namesRepair) {
      return {
        ok: false,
        note: "install-companions blocker did not recommend update --repair",
      };
    }
    return {
      ok: true,
      note: "install-companions blocker recommends update --repair",
    };
  }
  return { ok: true, note: "install-companions status=ok" };
}

const REDACTED = "[REDACTED]";
const SENSITIVE_ENV = /TOKEN|SECRET|KEY|PASSWORD/i;

export function redactText(text: string, values: ReadonlySet<string>): string {
  let safe = stripVTControlCharacters(text);
  for (const value of [...values].sort((a, b) => b.length - a.length)) {
    if (value.length === 0) {
      continue;
    }
    safe = safe.replaceAll(value, REDACTED);
  }
  return safe.replace(/\r\n?/g, "\n");
}

function safeJsonParse(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

function addSecret(values: Set<string>, value: string): void {
  const stripped = stripVTControlCharacters(value);
  if (stripped.length > 0) {
    values.add(stripped);
    values.add(JSON.stringify(stripped).slice(1, -1));
  }
}

function collectEnvironmentSecrets(env: NodeJS.ProcessEnv): Set<string> {
  const values = new Set<string>();
  for (const [name, value] of Object.entries(env)) {
    if (value && SENSITIVE_ENV.test(name)) {
      addSecret(values, value);
    }
  }
  return values;
}

type Ran = {
  readonly exit: number | null;
  readonly signal: NodeJS.Signals | number | null;
  readonly stdout: string;
  readonly stderr: string;
  readonly seconds: number;
  readonly killedAtLimitMs: number | null;
};

type StagedRelease = {
  readonly stageRoot: string;
  readonly releaseDir: string;
  readonly archivePath: string;
  readonly archiveSha256: string;
  readonly archiveBytes: number;
};

type TrialContext = {
  readonly run: QualificationRun;
  readonly pin: OfficialArchivePin;
  readonly tag: string;
  readonly slug: string;
  readonly projectName: string;
  readonly home: string;
  readonly hackHome: string;
  readonly binDir: string;
  readonly assetsDir: string;
  readonly homeTmp: string;
  readonly testDir: string;
  readonly projectDir: string;
  readonly projectHackDir: string;
  readonly binaryPath: string;
  readonly v4ReleaseDir: string;
  readonly staged: StagedRelease;
  readonly syntheticKey: string;
  readonly syntheticSecret: string;
  readonly expectedSecretSha: string;
  readonly marker: string;
  readonly trialEnv: (extra?: Record<string, string>) => Record<string, string>;
};

const activeGroups = new Set<number>();
let interrupted = false;

function signalGroup(pid: number, signal: NodeJS.Signals): boolean {
  try {
    process.kill(-pid, signal);
    return true;
  } catch {
    return false;
  }
}

function installSignalHandlers(): void {
  const onSignal = (signal: "SIGINT" | "SIGTERM") => {
    if (interrupted) {
      return;
    }
    interrupted = true;
    for (const pid of activeGroups) {
      signalGroup(pid, signal);
    }
    setTimeout(() => {
      for (const pid of activeGroups) {
        signalGroup(pid, "SIGKILL");
      }
      process.exit(signal === "SIGINT" ? 130 : 143);
    }, 1000);
  };
  process.on("SIGINT", () => onSignal("SIGINT"));
  process.on("SIGTERM", () => onSignal("SIGTERM"));
}

async function runBounded(opts: {
  readonly argv: readonly string[];
  readonly env: Record<string, string>;
  readonly cwd: string;
  readonly timeoutMs: number;
  readonly stdin?: string;
}): Promise<Ran> {
  if (interrupted) {
    throw new Error("qualification interrupted");
  }
  const started = performance.now();
  const proc = Bun.spawn([...opts.argv], {
    cwd: opts.cwd,
    env: opts.env,
    stdin:
      opts.stdin === undefined
        ? "ignore"
        : new TextEncoder().encode(opts.stdin),
    stdout: "pipe",
    stderr: "pipe",
    detached: true,
  });
  activeGroups.add(proc.pid);
  let killedAtLimitMs: number | null = null;
  const timer = setTimeout(() => {
    if (signalGroup(proc.pid, "SIGKILL")) {
      killedAtLimitMs = opts.timeoutMs;
    }
  }, opts.timeoutMs);
  try {
    const [stdout, stderr, exit] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
    return {
      exit,
      signal: proc.signalCode,
      stdout,
      stderr,
      seconds: (performance.now() - started) / 1000,
      killedAtLimitMs,
    };
  } finally {
    clearTimeout(timer);
    if (proc.exitCode === null && proc.signalCode === null) {
      signalGroup(proc.pid, "SIGKILL");
    }
    if (!interrupted) {
      activeGroups.delete(proc.pid);
    }
  }
}

function sha256Hex(bytes: string | Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

function prefixLines(text: string, prefix: string): string {
  return text
    .split("\n")
    .map((line) => `${prefix}${line}`)
    .join("\n");
}

class QualificationRun {
  readonly steps: StepRecord[] = [];
  readonly failures: string[] = [];
  readonly secrets = collectEnvironmentSecrets(process.env);
  readonly ownedComposeProjects: string[] = [];
  readonly repoRoot: string;
  readonly sanitizedPath: string;
  readonly opts: QualificationOptions;

  constructor(opts: QualificationOptions, repoRoot: string) {
    this.opts = opts;
    this.repoRoot = repoRoot;
    this.sanitizedPath = pathWithoutHack(
      process.env.PATH ?? "/usr/bin:/bin"
    ).path;
  }

  rememberSecret(value: string): void {
    addSecret(this.secrets, value);
  }

  record(
    step: Omit<StepRecord, "seconds"> & { readonly seconds?: number }
  ): void {
    const entry: StepRecord = {
      ...step,
      note: redactText(step.note, this.secrets)
        .replaceAll("\n", " ")
        .slice(0, 180),
      seconds: step.seconds ?? 0,
    };
    this.steps.push(entry);
    process.stderr.write(
      `${entry.result.toUpperCase()} ${entry.step} (exit ${entry.exit ?? "-"}, ${entry.seconds.toFixed(1)}s) ${entry.note}\n`
    );
  }

  recordProcess(opts: {
    readonly step: string;
    readonly command: string;
    readonly ran: Ran;
    readonly ok: boolean | "info";
    readonly note: string;
    readonly sensitiveStdout?: boolean;
  }): boolean {
    const abnormal =
      opts.ran.killedAtLimitMs !== null || opts.ran.signal !== null;
    const failed = abnormal || opts.ok === false;
    const result = failed ? "fail" : opts.ok === "info" ? "info" : "pass";
    const note = abnormal
      ? opts.ran.killedAtLimitMs !== null
        ? `killed at timeout (${opts.ran.killedAtLimitMs / 1000}s)`
        : `signal ${String(opts.ran.signal)}`
      : opts.note;
    if (failed) {
      const stdout = opts.sensitiveStdout
        ? "(withheld: may contain a synthetic secret)"
        : redactText(opts.ran.stdout, this.secrets);
      const stderr = redactText(opts.ran.stderr, this.secrets);
      const details = [
        `${opts.step} (${opts.command})`,
        `Exit: ${opts.ran.exit ?? "none"}`,
        "stdout:",
        stdout.slice(-4000) || "(empty)",
        "stderr:",
        stderr.slice(-4000) || "(empty)",
      ].join("\n");
      this.failures.push(details);
      process.stderr.write(`${prefixLines(details, "| ")}\n`);
    }
    this.record({
      step: opts.step,
      command: opts.command,
      exit: opts.ran.exit,
      seconds: opts.ran.seconds,
      result,
      note,
    });
    return !failed;
  }

  baseEnv(extra: Record<string, string> = {}): Record<string, string> {
    return {
      PATH: this.sanitizedPath,
      TMPDIR: join(this.opts.scratch, "tmp"),
      LANG: "C.UTF-8",
      NO_COLOR: "1",
      HACK_NO_INTERACTIVE: "1",
      HACK_SYSTEMD_DISABLE: "1",
      HACK_DAEMON_AUTOSTART_DISABLE: "1",
      HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
      HACK_RUNTIME_BACKEND: "compose",
      ...extra,
    };
  }

  async sh(
    argv: readonly string[],
    opts?: {
      readonly cwd?: string;
      readonly env?: Record<string, string>;
      readonly stdin?: string;
      readonly timeoutMs?: number;
    }
  ): Promise<Ran> {
    return await runBounded({
      argv,
      cwd: opts?.cwd ?? this.opts.scratch,
      env: opts?.env ?? this.baseEnv(),
      timeoutMs: opts?.timeoutMs ?? 120_000,
      stdin: opts?.stdin,
    });
  }
}

const REQUIRED_TOOLS = [
  "docker",
  "bash",
  "tar",
  "sha256sum",
  "stat",
  "git",
  "sh",
] as const;

async function preflight(run: QualificationRun): Promise<boolean> {
  if (process.platform !== "linux" || process.arch !== "x64") {
    run.record({
      step: "0 preflight platform",
      command: "uname -sm",
      exit: null,
      result: "fail",
      note: `requires linux/x64, got ${process.platform}/${process.arch}`,
    });
    return false;
  }
  const missing = REQUIRED_TOOLS.filter(
    (tool) => Bun.which(tool, { PATH: run.sanitizedPath }) === null
  );
  if (missing.length > 0) {
    run.record({
      step: "0 preflight tools",
      command: "which <tools>",
      exit: null,
      result: "fail",
      note: `missing required tools: ${missing.join(", ")}`,
    });
    return false;
  }
  const unsafe = groupWritableAncestors(run.opts.scratch);
  if (unsafe.length > 0) {
    run.record({
      step: "0 preflight scratch",
      command: "stat <scratch ancestors>",
      exit: null,
      result: "fail",
      note: `unsafe writable ancestor(s): ${unsafe.join(", ")}`,
    });
    return false;
  }
  const docker = await run.sh([
    "docker",
    "info",
    "--format",
    "{{.ServerVersion}}",
  ]);
  if (
    !run.recordProcess({
      step: "0 preflight docker",
      command: "docker info",
      ran: docker,
      ok: docker.exit === 0,
      note:
        docker.exit === 0 ? `Docker ${docker.stdout.trim()}` : "unreachable",
    })
  ) {
    return false;
  }
  const compose = await run.sh(["docker", "compose", "version", "--short"]);
  if (
    !run.recordProcess({
      step: "0 preflight compose",
      command: "docker compose version",
      ran: compose,
      ok: compose.exit === 0,
      note: compose.exit === 0 ? `Compose ${compose.stdout.trim()}` : "missing",
    })
  ) {
    return false;
  }
  const alpine = await run.sh([
    "docker",
    "image",
    "inspect",
    "alpine:3.20",
    "--format",
    "{{.Id}}",
  ]);
  return run.recordProcess({
    step: "0 preflight alpine:3.20",
    command: "docker image inspect alpine:3.20",
    ran: alpine,
    ok: alpine.exit === 0 && alpine.stdout.trim().length > 0,
    note:
      alpine.exit === 0
        ? "preloaded local alpine:3.20 ready (pull_policy=never)"
        : "alpine:3.20 image missing locally",
  });
}

async function independentSha256(
  run: QualificationRun,
  filePath: string
): Promise<string> {
  const ran = await run.sh(["sha256sum", filePath]);
  if (ran.exit !== 0) {
    throw new Error(`sha256sum failed for ${filePath}`);
  }
  const digest = ran.stdout.trim().split(/\s+/)[0] ?? "";
  if (!/^[0-9a-f]{64}$/.test(digest)) {
    throw new Error(`invalid sha256sum output for ${filePath}`);
  }
  return digest;
}

async function preparePublishedV4Archive(
  run: QualificationRun,
  pin: OfficialArchivePin
): Promise<{ readonly releaseDir: string; readonly archivePath: string }> {
  const archiveDir = join(run.opts.scratch, "published-v4");
  await mkdir(archiveDir, { recursive: true, mode: 0o700 });
  const archivePath = join(archiveDir, pin.filename);

  const cachedPath =
    run.opts.cacheDir === null ? null : join(run.opts.cacheDir, pin.filename);
  let reusedCache = false;
  if (cachedPath !== null) {
    const info = await stat(cachedPath).catch(() => null);
    if (
      info?.isFile() &&
      info.size === pin.bytes &&
      (await independentSha256(run, cachedPath)) === pin.sha256
    ) {
      await copyFile(cachedPath, archivePath);
      reusedCache = true;
    }
  }

  const started = performance.now();
  if (!reusedCache) {
    await transferRelease({
      url: pin.url,
      path: archivePath,
      sha256: pin.sha256,
      maxBytes: pin.bytes,
      timeoutMs: 300_000,
    });
  }
  const info = await stat(archivePath);
  const actualSha = await independentSha256(run, archivePath);
  const pinMatch = info.size === pin.bytes && actualSha === pin.sha256;
  run.record({
    step: `1 pin v${pin.version} archive`,
    command: reusedCache
      ? `verify cached ${pin.filename}`
      : `fetch ${pin.filename}`,
    exit: pinMatch ? 0 : 1,
    seconds: (performance.now() - started) / 1000,
    result: pinMatch ? "pass" : "fail",
    note: pinMatch
      ? `${pin.bytes} bytes, SHA-256 verified (${reusedCache ? "cache" : "official GitHub"})`
      : `mismatch: size=${info.size} sha=${actualSha}`,
  });
  if (!pinMatch) {
    throw new Error(
      `Official v${pin.version} archive pin verification failed.`
    );
  }

  const rootName = `hack-${pin.version}-release`;
  const [namesRan, detailsRan] = await Promise.all([
    run.sh(["tar", "-tzf", archivePath]),
    run.sh(["tar", "-tvzf", archivePath]),
  ]);
  const layout =
    namesRan.exit === 0 && detailsRan.exit === 0
      ? inspectTarArchiveEntries({
          namesText: namesRan.stdout,
          detailsText: detailsRan.stdout,
          rootName,
        })
      : { ok: false as const, reason: "tar inspection failed" };
  run.record({
    step: `1 inspect v${pin.version} tar layout`,
    command: `tar -t[v]zf ${pin.filename}`,
    exit: layout.ok ? 0 : 1,
    result: layout.ok ? "pass" : "fail",
    note: layout.ok
      ? `regular entries rooted under ${rootName}`
      : layout.reason,
  });
  if (!layout.ok) {
    throw new Error(`Unsafe v${pin.version} tar layout: ${layout.reason}`);
  }

  const extractRoot = join(archiveDir, `extracted-${pin.version}`);
  await mkdir(extractRoot, { recursive: true, mode: 0o700 });
  const extract = await run.sh([
    "tar",
    "--no-same-owner",
    "-xzf",
    archivePath,
    "-C",
    extractRoot,
  ]);
  if (
    !run.recordProcess({
      step: `1 extract v${pin.version}`,
      command: `tar --no-same-owner -xzf ${pin.filename}`,
      ran: extract,
      ok: extract.exit === 0,
      note: extract.exit === 0 ? "extracted" : "extraction failed",
    })
  ) {
    throw new Error(`Failed to extract v${pin.version}`);
  }

  const releaseDir = join(extractRoot, rootName);
  const sums = await run.sh(["sha256sum", "-c", "SHA256SUMS"], {
    cwd: releaseDir,
  });
  if (
    !run.recordProcess({
      step: `1 verify v${pin.version} SHA256SUMS`,
      command: "sha256sum -c SHA256SUMS",
      ran: sums,
      ok: sums.exit === 0,
      note: sums.exit === 0 ? "all archive checksums ok" : "checksum failure",
    })
  ) {
    throw new Error(`v${pin.version} SHA256SUMS verification failed`);
  }

  return { releaseDir, archivePath };
}

async function prepareStagedV5Release(
  run: QualificationRun
): Promise<StagedRelease> {
  const stageRoot =
    run.opts.stagedDir ??
    run.opts.stagedOut ??
    join(run.opts.scratch, "staged-v5");

  if (run.opts.stagedDir === null) {
    await mkdir(stageRoot, { recursive: true, mode: 0o700 });
    const buildEnv: Record<string, string> = {};
    for (const [key, value] of Object.entries(process.env)) {
      if (typeof value === "string") {
        buildEnv[key] = value;
      }
    }
    buildEnv.NO_COLOR = "1";
    const built = await runBounded({
      argv: [
        process.execPath,
        "scripts/build-release.ts",
        "--skip-tests",
        `--version=${STAGED_V5_VERSION}`,
        `--out=${stageRoot}`,
      ],
      cwd: run.repoRoot,
      env: buildEnv,
      timeoutMs: 600_000,
    });
    if (
      !run.recordProcess({
        step: "2 build staged v5.0.0 release",
        command: `bun scripts/build-release.ts --skip-tests --version=${STAGED_V5_VERSION} --out=<stage>`,
        ran: built,
        ok: built.exit === 0,
        note:
          built.exit === 0 ? "staged archive built" : "build-release failed",
      })
    ) {
      throw new Error("Staged v5.0.0 build failed");
    }
  }

  const releaseDir = join(stageRoot, `hack-${STAGED_V5_VERSION}-release`);
  const archivePath = join(stageRoot, STAGED_V5_ARCHIVE_NAME);
  const archiveInfo = await stat(archivePath);
  const archiveSha256 = await independentSha256(run, archivePath);
  const sums = await run.sh(["sha256sum", "-c", "SHA256SUMS"], {
    cwd: releaseDir,
  });
  if (
    !run.recordProcess({
      step: "2 verify staged v5.0.0 archive",
      command: "sha256sum -c SHA256SUMS + archive sha256sum",
      ran: sums,
      ok: sums.exit === 0 && archiveInfo.size > 0,
      note:
        sums.exit === 0
          ? `${archiveInfo.size} bytes, sha256=${archiveSha256.slice(0, 12)}...`
          : "staged checksum mismatch",
    })
  ) {
    throw new Error("Staged v5.0.0 archive verification failed");
  }

  return {
    stageRoot,
    releaseDir,
    archivePath,
    archiveSha256,
    archiveBytes: archiveInfo.size,
  };
}

async function listTreeSnapshot(rootDir: string): Promise<string> {
  const entries: string[] = [];
  const walk = async (dir: string) => {
    const names = (await readdir(dir)).sort();
    for (const name of names) {
      const full = join(dir, name);
      const info = await lstat(full);
      const rel = relative(rootDir, full);
      entries.push(`${rel}:${info.mode & 0o777}:${info.size}`);
      if (info.isDirectory()) {
        await walk(full);
      }
    }
  };
  await walk(rootDir);
  return sha256Hex(entries.join("\n"));
}

async function directoryContainsPlaintext(
  dir: string,
  needle: string
): Promise<string | null> {
  const names = await readdir(dir).catch(() => [] as string[]);
  for (const name of names) {
    const full = join(dir, name);
    const info = await lstat(full).catch(() => null);
    if (!info) {
      continue;
    }
    if (info.isDirectory()) {
      const nested = await directoryContainsPlaintext(full, needle);
      if (nested !== null) {
        return nested;
      }
    } else if (info.isFile()) {
      const text = await readFile(full, "utf8").catch(() => "");
      if (text.includes(needle)) {
        return full;
      }
    }
  }
  return null;
}

async function assertExactInstalledBinary(opts: {
  readonly installedPath: string;
  readonly stagedPath: string;
}): Promise<{
  readonly ok: boolean;
  readonly sha256: string;
  readonly note: string;
}> {
  const installedInfo = await lstat(opts.installedPath).catch(() => null);
  if (installedInfo === null) {
    return { ok: false, sha256: "", note: "missing" };
  }
  const [installedBytes, stagedBytes] = await Promise.all([
    readFile(opts.installedPath),
    readFile(opts.stagedPath),
  ]);
  const mode = installedInfo.mode & 0o777;
  const exactBytes = installedBytes.equals(stagedBytes);
  const ok =
    installedInfo.isFile() &&
    !installedInfo.isSymbolicLink() &&
    mode === 0o755 &&
    exactBytes;
  return {
    ok,
    sha256: sha256Hex(installedBytes),
    note: ok
      ? `mode=0755, exact bytes (${installedBytes.byteLength}B)`
      : `mode=${mode.toString(8)} regular=${installedInfo.isFile()} exact=${exactBytes}`,
  };
}

async function cleanupComposeProject(
  run: QualificationRun,
  projectName: string
): Promise<void> {
  const label = `label=com.docker.compose.project=${projectName}`;
  const containers = (
    await run.sh(["docker", "ps", "-aq", "--filter", label])
  ).stdout
    .split("\n")
    .filter(Boolean);
  if (containers.length > 0) {
    await run.sh(["docker", "rm", "-f", ...containers]);
  }
  for (const kind of ["volume", "network"] as const) {
    const items = (
      await run.sh(["docker", kind, "ls", "-q", "--filter", label])
    ).stdout
      .split("\n")
      .filter(Boolean);
    if (items.length > 0) {
      await run.sh(["docker", kind, "rm", ...items]);
    }
  }
}

async function installPublishedV4(ctx: TrialContext): Promise<boolean> {
  const installed = await ctx.run.sh(
    ["bash", join(ctx.v4ReleaseDir, "install.sh")],
    { cwd: ctx.home, env: ctx.trialEnv(), stdin: "n\nn\nn\nn\nn\n" }
  );
  const declinedGlobal = installed.stdout.includes("Next: hack global install");
  const exactBytes =
    installed.exit === 0 &&
    (await readFile(ctx.binaryPath).catch(() => Buffer.alloc(0))).equals(
      await readFile(join(ctx.v4ReleaseDir, "hack"))
    ) &&
    (await stat(join(ctx.assetsDir, "schemas", "hack.config.schema.json"))
      .then((info) => info.isFile())
      .catch(() => false));
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} install published archive (no global install)`,
      command: `printf 'n\\n' | bash hack-${ctx.pin.version}-release/install.sh`,
      ran: installed,
      ok: installed.exit === 0 && declinedGlobal && exactBytes,
      note:
        installed.exit === 0 && declinedGlobal && exactBytes
          ? "unmodified v4 binary + schemas installed; global install declined"
          : `declinedGlobal=${declinedGlobal} exactBytes=${exactBytes}`,
    })
  ) {
    return false;
  }

  const v4Version = await ctx.run.sh([ctx.binaryPath, "--version"], {
    cwd: ctx.home,
    env: ctx.trialEnv(),
  });
  return ctx.run.recordProcess({
    step: `${ctx.tag} verify installed v4 --version`,
    command: "hack --version",
    ran: v4Version,
    ok:
      v4Version.exit === 0 &&
      v4Version.stdout.trim() === `hack v${ctx.pin.version}`,
    note: v4Version.stdout.trim(),
  });
}

async function seedV4ProjectAndMarker(ctx: TrialContext): Promise<boolean> {
  const keyPath = join(ctx.hackHome, "secrets-file.key");
  const storePath = join(ctx.hackHome, "secrets.enc.json");
  await writeFile(keyPath, `${ctx.syntheticKey}\n`, { mode: 0o600 });
  const secretsConfig = {
    controlPlane: {
      secrets: {
        backend: "encrypted_file",
        encryptedFile: { path: storePath, keyPath },
      },
    },
  };
  await writeFile(
    join(ctx.hackHome, "hack.config.json"),
    `${JSON.stringify(secretsConfig, null, 2)}\n`,
    { mode: 0o600 }
  );
  await writeFile(
    join(ctx.projectHackDir, "hack.config.json"),
    `${JSON.stringify({ name: ctx.projectName, ...secretsConfig }, null, 2)}\n`,
    { mode: 0o600 }
  );
  await writeFile(
    join(ctx.projectHackDir, "docker-compose.yml"),
    [
      `name: ${ctx.projectName}`,
      "services:",
      "  app:",
      "    image: alpine:3.20",
      "    pull_policy: never",
      "    init: true",
      '    command: ["sh", "-c", "mkdir -p /data && trap \'exit 0\' TERM INT; while true; do sleep 1; done"]',
      "    volumes:",
      "      - app-data:/data",
      "networks:",
      "  default:",
      "    internal: true",
      "volumes:",
      "  app-data: {}",
      "",
    ].join("\n")
  );
  await writeFile(
    join(ctx.projectHackDir, "hack.env.json"),
    `${JSON.stringify(
      {
        version: 1,
        vars: [{ key: "QUAL_V4_SECRET", source: "keychain", required: true }],
      },
      null,
      2
    )}\n`
  );
  await writeFile(
    join(ctx.projectDir, "fixture-anchor"),
    "v4 qualification fixture\n"
  );
  for (const gitArgs of [
    ["init", "--quiet"],
    ["add", "fixture-anchor"],
    [
      "-c",
      "user.name=qualification-fixture",
      "-c",
      "user.email=fixture@example.invalid",
      "commit",
      "--quiet",
      "-m",
      "fixture anchor",
    ],
  ]) {
    const gitRan = await ctx.run.sh(["git", ...gitArgs], {
      cwd: ctx.projectDir,
      env: ctx.trialEnv(),
    });
    if (gitRan.exit !== 0) {
      return ctx.run.recordProcess({
        step: `${ctx.tag} git fixture setup`,
        command: `git ${gitArgs[0]}`,
        ran: gitRan,
        ok: false,
        note: "git setup failed",
      });
    }
  }

  const v4EnvSet = await ctx.run.sh(
    [
      ctx.binaryPath,
      "env",
      "set",
      "--secret",
      `QUAL_V4_SECRET=${ctx.syntheticSecret}`,
    ],
    { cwd: ctx.projectDir, env: ctx.trialEnv() }
  );
  const storeRaw = await readFile(storePath, "utf8").catch(() => "");
  const storeJson = safeJsonParse(storeRaw);
  const storeEncrypted =
    isRecord(storeJson) &&
    storeJson.version === 1 &&
    storeJson.algorithm === "aes-256-gcm" &&
    typeof storeJson.ciphertext === "string" &&
    !storeRaw.includes(ctx.syntheticSecret);
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} write v4-encrypted synthetic secret (keychain disabled)`,
      command: "hack env set --secret QUAL_V4_SECRET=<redacted>",
      ran: v4EnvSet,
      ok: v4EnvSet.exit === 0 && storeEncrypted,
      note: storeEncrypted
        ? "AES-256-GCM secrets.enc.json written; plaintext absent"
        : "encrypted store missing or malformed",
      sensitiveStdout: true,
    })
  ) {
    return false;
  }

  const v4Up = await ctx.run.sh([ctx.binaryPath, "up", "--detach"], {
    cwd: ctx.projectDir,
    env: ctx.trialEnv(),
    timeoutMs: 240_000,
  });
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} Compose up --detach (v4, no global install)`,
      command: "hack up --detach",
      ran: v4Up,
      ok: v4Up.exit === 0,
      note: v4Up.exit === 0 ? "v4 Compose container started" : "v4 up failed",
    })
  ) {
    return false;
  }

  const containerName = `${ctx.projectName}-app-1`;
  const writeMarker = await ctx.run.sh(
    [
      "docker",
      "exec",
      "-i",
      containerName,
      "sh",
      "-c",
      "mkdir -p /data && cat > /data/marker.txt && cat /data/marker.txt",
    ],
    { stdin: `${ctx.marker}\n`, env: ctx.trialEnv() }
  );
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} write retained volume marker under v4`,
      command: `docker exec -i ${containerName} sh -c <write /data/marker.txt>`,
      ran: writeMarker,
      ok: writeMarker.exit === 0 && writeMarker.stdout.trim() === ctx.marker,
      note:
        writeMarker.stdout.trim() === ctx.marker
          ? "marker written to app-data:/data/marker.txt"
          : "marker mismatch",
    })
  ) {
    return false;
  }

  const v4ContainerSecret = await ctx.run.sh(
    [
      "docker",
      "exec",
      containerName,
      "sh",
      "-c",
      'printf "%s" "$QUAL_V4_SECRET" | sha256sum',
    ],
    { env: ctx.trialEnv() }
  );
  const v4Digest = v4ContainerSecret.stdout.trim().split(/\s+/)[0] ?? "";
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} verify v4 container secret digest`,
      command: `docker exec ${containerName} sh -c <sha256sum QUAL_V4_SECRET>`,
      ran: v4ContainerSecret,
      ok: v4ContainerSecret.exit === 0 && v4Digest === ctx.expectedSecretSha,
      note:
        v4Digest === ctx.expectedSecretSha
          ? "v4 container env matches synthetic secret SHA-256"
          : "v4 container secret digest mismatch",
    })
  ) {
    return false;
  }

  const v4Down = await ctx.run.sh([ctx.binaryPath, "down"], {
    cwd: ctx.projectDir,
    env: ctx.trialEnv(),
    timeoutMs: 180_000,
  });
  const volumesAfterDown = (
    await ctx.run.sh([
      "docker",
      "volume",
      "ls",
      "-q",
      "--filter",
      `label=com.docker.compose.project=${ctx.projectName}`,
    ])
  ).stdout
    .split("\n")
    .filter(Boolean);
  return ctx.run.recordProcess({
    step: `${ctx.tag} Compose stop/down under v4 (volume retained)`,
    command: "hack down",
    ran: v4Down,
    ok: v4Down.exit === 0 && volumesAfterDown.length > 0,
    note: `v4 down ok; retained ${volumesAfterDown.length} volume(s)`,
  });
}

async function runPublishedV4Updater(ctx: TrialContext): Promise<boolean> {
  const v4EventsPath = join(ctx.testDir, "fixture-events");
  await writeFile(
    join(ctx.testDir, "bunfig.toml"),
    'preload = ["./fixture.ts"]\n'
  );
  await writeFile(
    join(ctx.testDir, "fixture.ts"),
    renderMockReleasePreloadScript({
      archiveName: STAGED_V5_ARCHIVE_NAME,
      tag: `v${STAGED_V5_VERSION}`,
      includeDigest: false,
    })
  );

  const checkRan = await ctx.run.sh(
    [
      ctx.binaryPath,
      "update",
      "--tag",
      `v${STAGED_V5_VERSION}`,
      "--check",
      "--json",
    ],
    {
      cwd: ctx.testDir,
      env: ctx.trialEnv({
        QUALIFICATION_ARCHIVE: ctx.staged.archivePath,
        QUALIFICATION_EVENTS: v4EventsPath,
      }),
    }
  );
  const checkJson = safeJsonParse(checkRan.stdout);
  const checkOk =
    checkRan.exit === 0 &&
    isRecord(checkJson) &&
    checkJson.ok === true &&
    checkJson.current === ctx.pin.version &&
    checkJson.latest === STAGED_V5_VERSION &&
    checkJson.installed === false;
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} published v4 update --check --tag v5.0.0`,
      command: "hack update --tag v5.0.0 --check --json",
      ran: checkRan,
      ok: checkOk,
      note: checkOk
        ? `${ctx.pin.version} -> 5.0.0 detected`
        : "unexpected check JSON",
    })
  ) {
    return false;
  }

  const applyRan = await ctx.run.sh(
    [
      ctx.binaryPath,
      "update",
      "--tag",
      `v${STAGED_V5_VERSION}`,
      "--yes",
      "--json",
    ],
    {
      cwd: ctx.testDir,
      env: ctx.trialEnv({
        QUALIFICATION_ARCHIVE: ctx.staged.archivePath,
        QUALIFICATION_EVENTS: v4EventsPath,
      }),
      timeoutMs: 180_000,
    }
  );
  const applyJson = safeJsonParse(applyRan.stdout);
  const v4Events = (await readFile(v4EventsPath, "utf8").catch(() => ""))
    .trim()
    .split("\n")
    .filter(Boolean);
  const assetFetches = v4Events.filter((line) => line === "asset").length;
  const unrecognized = v4Events.filter((line) =>
    line.startsWith("unrecognized")
  );
  const binaryReplaced = (await readFile(ctx.binaryPath)).equals(
    await readFile(join(ctx.staged.releaseDir, "hack"))
  );
  const compilerAbsent =
    (await lstat(join(ctx.binDir, "hack-config-compiler")).catch(
      () => null
    )) === null;
  const supervisorAbsent =
    (await lstat(join(ctx.binDir, "hack-lifecycle-supervisor")).catch(
      () => null
    )) === null;
  const applyOk =
    applyRan.exit === 0 &&
    isRecord(applyJson) &&
    applyJson.ok === true &&
    applyJson.installed === true &&
    applyJson.current === ctx.pin.version &&
    applyJson.latest === STAGED_V5_VERSION &&
    assetFetches === 1 &&
    unrecognized.length === 0 &&
    binaryReplaced &&
    compilerAbsent &&
    supervisorAbsent;
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} published v4 update --yes reproduces missing helpers`,
      command: "hack update --tag v5.0.0 --yes --json",
      ran: applyRan,
      ok: applyOk,
      note: applyOk
        ? "v5 CLI installed; both companions absent; 1 asset fetch, 0 unexpected"
        : `replaced=${binaryReplaced} missingHelpers=${compilerAbsent && supervisorAbsent} assetFetches=${assetFetches} unexpected=${unrecognized.length}`,
    })
  ) {
    return false;
  }

  // Compiled v5 keeps the ban on bunfig.toml auto-load intact and leaves
  // `--version` stderr empty and HOME unchanged.
  const eventsBeforeV5 = await readFile(v4EventsPath, "utf8");
  const v5InBunfigDir = await ctx.run.sh([ctx.binaryPath, "--version"], {
    cwd: ctx.testDir,
    env: ctx.trialEnv({ QUALIFICATION_EVENTS: v4EventsPath }),
  });
  const eventsAfterV5 = await readFile(v4EventsPath, "utf8");
  const homeBefore = await listTreeSnapshot(ctx.home);
  const v5InHome = await ctx.run.sh([ctx.binaryPath, "--version"], {
    cwd: ctx.home,
    env: ctx.trialEnv(),
  });
  const homeAfter = await listTreeSnapshot(ctx.home);
  const bunfigBanOk =
    v5InBunfigDir.exit === 0 &&
    v5InBunfigDir.stdout === `hack v${STAGED_V5_VERSION}\n` &&
    v5InBunfigDir.stderr === "" &&
    eventsBeforeV5 === eventsAfterV5 &&
    v5InHome.exit === 0 &&
    v5InHome.stdout === `hack v${STAGED_V5_VERSION}\n` &&
    v5InHome.stderr === "" &&
    homeBefore === homeAfter;
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} compiled v5 ignores bunfig preload and keeps --version pure`,
      command: "hack --version (in bunfig dir and HOME)",
      ran: v5InBunfigDir,
      ok: bunfigBanOk,
      note: bunfigBanOk
        ? "hack v5.0.0, 0 stderr, bunfig preload ignored, HOME unchanged"
        : `eventsUnchanged=${eventsBeforeV5 === eventsAfterV5} homeUnchanged=${homeBefore === homeAfter}`,
    })
  ) {
    return false;
  }

  const preRepairCheck = await ctx.run.sh(
    [ctx.binaryPath, "upgrade", "check", "--json"],
    { cwd: ctx.home, env: ctx.trialEnv() }
  );
  const preVerdict = verifyUpgradeCheckCompanionsReport({
    stdout: preRepairCheck.stdout,
    expectedStatus: "blocker",
  });
  return ctx.run.recordProcess({
    step: `${ctx.tag} installed v5 upgrade check refuses missing helpers`,
    command: "hack upgrade check --json",
    ran: preRepairCheck,
    ok: preRepairCheck.exit === 1 && preVerdict.ok,
    note: preVerdict.note,
  });
}

async function verifyRepairedInstallation(opts: {
  readonly ctx: TrialContext;
  readonly repairJson: unknown;
}): Promise<{ readonly ok: boolean; readonly note: string }> {
  const { ctx, repairJson } = opts;
  if (
    !(
      isRecord(repairJson) &&
      repairJson.ok === true &&
      repairJson.installed === true &&
      repairJson.repaired === true &&
      typeof repairJson.backupManifest === "string" &&
      repairJson.backupManifest.startsWith(`${ctx.hackHome}/`)
    )
  ) {
    return { ok: false, note: "repair JSON missing expected fields" };
  }
  const manifestPath = repairJson.backupManifest;
  const [manifestInfo, backupDirInfo, manifestRaw] = await Promise.all([
    lstat(manifestPath),
    lstat(join(manifestPath, "..")),
    readFile(manifestPath, "utf8"),
  ]);
  const manifest = safeJsonParse(manifestRaw);
  const binChecks = await Promise.all(
    ["hack", "hack-config-compiler", "hack-lifecycle-supervisor"].map(
      async (name) => ({
        name,
        result: await assertExactInstalledBinary({
          installedPath: join(ctx.binDir, name),
          stagedPath: join(ctx.staged.releaseDir, name),
        }),
      })
    )
  );
  const stagedSchemas = (
    await readdir(join(ctx.staged.releaseDir, "assets", "schemas"))
  ).sort();
  let schemasMatch = stagedSchemas.length > 0;
  for (const schemaName of stagedSchemas) {
    const [a, b] = await Promise.all([
      readFile(join(ctx.assetsDir, "schemas", schemaName)).catch(() =>
        Buffer.alloc(0)
      ),
      readFile(join(ctx.staged.releaseDir, "assets", "schemas", schemaName)),
    ]);
    if (!a.equals(b)) {
      schemasMatch = false;
    }
  }
  const hackSha = binChecks.find((c) => c.name === "hack")?.result.sha256;
  const compilerSha = binChecks.find((c) => c.name === "hack-config-compiler")
    ?.result.sha256;
  const supervisorSha = binChecks.find(
    (c) => c.name === "hack-lifecycle-supervisor"
  )?.result.sha256;
  const manifestValid =
    (manifestInfo.mode & 0o777) === 0o600 &&
    (backupDirInfo.mode & 0o777) === 0o700 &&
    isRecord(manifest) &&
    manifest.status === "complete" &&
    manifest.version === STAGED_V5_VERSION &&
    manifest.installedSha256 === hackSha &&
    manifest.installedCompilerSha256 === compilerSha &&
    manifest.installedSupervisorSha256 === supervisorSha;
  const allBinsOk = binChecks.every((entry) => entry.result.ok);
  const ok = manifestValid && allBinsOk && schemasMatch;
  return {
    ok,
    note: ok
      ? `manifest=complete (0700/0600), 3/3 binaries + ${stagedSchemas.length} schemas exact`
      : `manifestValid=${manifestValid} allBinsOk=${allBinsOk} schemasMatch=${schemasMatch}`,
  };
}

async function runSourceV5Repair(ctx: TrialContext): Promise<boolean> {
  const v5MockPath = join(ctx.home, "mock-v5.ts");
  const v5EventsPath = join(ctx.home, "mock-v5-events");
  await writeFile(
    v5MockPath,
    renderMockReleasePreloadScript({
      archiveName: STAGED_V5_ARCHIVE_NAME,
      tag: `v${STAGED_V5_VERSION}`,
      includeDigest: true,
    })
  );
  const runSourceCli = async (args: readonly string[]) =>
    await ctx.run.sh(
      [
        process.execPath,
        "--no-env-file",
        "--define",
        `__HACK_BUILD_VERSION__=${JSON.stringify(STAGED_V5_VERSION)}`,
        "--preload",
        v5MockPath,
        join(ctx.run.repoRoot, "index.ts"),
        ...args,
      ],
      {
        cwd: ctx.home,
        env: ctx.trialEnv({
          QUALIFICATION_ARCHIVE: ctx.staged.archivePath,
          QUALIFICATION_DIGEST: ctx.staged.archiveSha256,
          QUALIFICATION_EVENTS: v5EventsPath,
        }),
        timeoutMs: 180_000,
      }
    );

  const sourceVersion = await runSourceCli(["--version"]);
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} [source CLI] verify repair runner version`,
      command: "bun --no-env-file --preload mock-v5.ts index.ts --version",
      ran: sourceVersion,
      ok:
        sourceVersion.exit === 0 &&
        sourceVersion.stdout.trim() === `hack v${STAGED_V5_VERSION}`,
      note: sourceVersion.stdout.trim(),
    })
  ) {
    return false;
  }

  const sourceCheck = await runSourceCli([
    "update",
    "--check",
    "--tag",
    `v${STAGED_V5_VERSION}`,
    "--json",
  ]);
  const sourceCheckJson = safeJsonParse(sourceCheck.stdout);
  const missingList =
    isRecord(sourceCheckJson) &&
    Array.isArray(sourceCheckJson.missingCompanions)
      ? sourceCheckJson.missingCompanions
      : [];
  const sourceCheckOk =
    sourceCheck.exit === 0 &&
    isRecord(sourceCheckJson) &&
    sourceCheckJson.ok === true &&
    sourceCheckJson.repairNeeded === true &&
    missingList.includes("hack-config-compiler") &&
    missingList.includes("hack-lifecycle-supervisor");
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} [source CLI] update --check reports both missing helpers`,
      command: "source-cli update --check --tag v5.0.0 --json",
      ran: sourceCheck,
      ok: sourceCheckOk,
      note: sourceCheckOk
        ? `repairNeeded=true (${missingList.join(", ")})`
        : "missing helpers not reported",
    })
  ) {
    return false;
  }

  for (const attempt of [1, 2] as const) {
    const repairRan = await runSourceCli([
      "update",
      "--repair",
      "--yes",
      "--json",
    ]);
    const verdict =
      repairRan.exit === 0
        ? await verifyRepairedInstallation({
            ctx,
            repairJson: safeJsonParse(repairRan.stdout),
          })
        : { ok: false, note: "repair exited non-zero" };
    if (
      !ctx.run.recordProcess({
        step: `${ctx.tag} [source CLI] update --repair pass ${attempt}/2`,
        command: "source-cli update --repair --yes --json",
        ran: repairRan,
        ok: repairRan.exit === 0 && verdict.ok,
        note: verdict.note,
      })
    ) {
      return false;
    }
  }

  const v5Events = (await readFile(v5EventsPath, "utf8").catch(() => ""))
    .trim()
    .split("\n")
    .filter(Boolean);
  const v5Unrecognized = v5Events.filter((line) =>
    line.startsWith("unrecognized")
  );
  ctx.run.record({
    step: `${ctx.tag} [source CLI] mock fetch fence audit`,
    command: "inspect mock-v5-events",
    exit: v5Unrecognized.length === 0 ? 0 : 1,
    result: v5Unrecognized.length === 0 ? "pass" : "fail",
    note:
      v5Unrecognized.length === 0
        ? `${v5Events.filter((line) => line === "asset").length} staged archive fetch(es), 0 unexpected`
        : `unexpected fetches: ${v5Unrecognized.join(", ")}`,
  });
  return v5Unrecognized.length === 0;
}

async function verifyInstalledV5StatusAndSecret(
  ctx: TrialContext
): Promise<boolean> {
  const postRepairCheck = await ctx.run.sh(
    [ctx.binaryPath, "upgrade", "check", "--json"],
    { cwd: ctx.home, env: ctx.trialEnv() }
  );
  const postVerdict = verifyUpgradeCheckCompanionsReport({
    stdout: postRepairCheck.stdout,
    expectedStatus: "ok",
  });
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} installed v5 upgrade check companion status`,
      command: "hack upgrade check --json",
      ran: postRepairCheck,
      ok: postVerdict.ok,
      note: `${postVerdict.note} (overall exit=${postRepairCheck.exit ?? "none"} with no global install)`,
    })
  ) {
    return false;
  }

  const [compilerProto, supervisorVer] = await Promise.all([
    ctx.run.sh([join(ctx.binDir, "hack-config-compiler"), "--protocol"], {
      cwd: ctx.home,
      env: {},
    }),
    ctx.run.sh([join(ctx.binDir, "hack-lifecycle-supervisor"), "--version"], {
      cwd: ctx.home,
      env: {},
    }),
  ]);
  const protoJson = safeJsonParse(compilerProto.stdout);
  const handshakesOk =
    compilerProto.exit === 0 &&
    isRecord(protoJson) &&
    protoJson.transport_version === 1 &&
    supervisorVer.exit === 0 &&
    supervisorVer.stdout.trim() === LIFECYCLE_SUPERVISOR_VERSION;
  ctx.run.record({
    step: `${ctx.tag} installed v5 companion handshakes`,
    command:
      "hack-config-compiler --protocol && hack-lifecycle-supervisor --version",
    exit: handshakesOk ? 0 : 1,
    result: handshakesOk ? "pass" : "fail",
    note: handshakesOk
      ? "compiler transport_version=1, supervisor version exact"
      : "companion handshake mismatch",
  });
  if (!handshakesOk) {
    return false;
  }

  const preMigrateGet = await ctx.run.sh(
    [ctx.binaryPath, "env", "get", "QUAL_V4_SECRET", "--path", ctx.projectDir],
    { cwd: ctx.projectDir, env: ctx.trialEnv() }
  );
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} installed v5 in-process readback (pre-migration v4 store)`,
      command: "hack env get QUAL_V4_SECRET",
      ran: preMigrateGet,
      ok:
        preMigrateGet.exit === 0 &&
        preMigrateGet.stdout === ctx.syntheticSecret,
      note:
        preMigrateGet.stdout === ctx.syntheticSecret
          ? "exact in-process equality (value withheld)"
          : "in-process secret mismatch",
      sensitiveStdout: true,
    })
  ) {
    return false;
  }

  const migratePreview = await ctx.run.sh(
    [ctx.binaryPath, "env", "migrate", "--path", ctx.projectDir, "--json"],
    { cwd: ctx.projectDir, env: ctx.trialEnv() }
  );
  const previewJson = safeJsonParse(migratePreview.stdout);
  const previewOk =
    migratePreview.exit === 0 &&
    isRecord(previewJson) &&
    isRecord(previewJson.data) &&
    previewJson.data.status === "ready";
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} installed v5 env migrate preview`,
      command: "hack env migrate --json",
      ran: migratePreview,
      ok: previewOk,
      note: previewOk ? "status=ready" : "unexpected preview response",
    })
  ) {
    return false;
  }

  const migrateApply = await ctx.run.sh(
    [
      ctx.binaryPath,
      "env",
      "migrate",
      "--path",
      ctx.projectDir,
      "--apply",
      "--json",
    ],
    { cwd: ctx.projectDir, env: ctx.trialEnv() }
  );
  const migrateJson = safeJsonParse(migrateApply.stdout);
  const migrateOk =
    migrateApply.exit === 0 &&
    isRecord(migrateJson) &&
    isRecord(migrateJson.data) &&
    migrateJson.data.status === "applied";
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} installed v5 env migrate --apply`,
      command: "hack env migrate --apply --json",
      ran: migrateApply,
      ok: migrateOk,
      note: migrateOk
        ? "migrated v4 encrypted store to v5 layers"
        : "migration failed",
    })
  ) {
    return false;
  }

  const postMigrateGet = await ctx.run.sh(
    [ctx.binaryPath, "env", "get", "QUAL_V4_SECRET", "--path", ctx.projectDir],
    { cwd: ctx.projectDir, env: ctx.trialEnv() }
  );
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} installed v5 in-process readback (post-migration)`,
      command: "hack env get QUAL_V4_SECRET",
      ran: postMigrateGet,
      ok:
        postMigrateGet.exit === 0 &&
        postMigrateGet.stdout === ctx.syntheticSecret,
      note:
        postMigrateGet.stdout === ctx.syntheticSecret
          ? "exact in-process equality (value withheld)"
          : "post-migration secret mismatch",
      sensitiveStdout: true,
    })
  ) {
    return false;
  }

  const expectedFile = join(ctx.homeTmp, `expected-secret-${ctx.slug}`);
  await writeFile(expectedFile, ctx.syntheticSecret, { mode: 0o600 });
  try {
    const childEq = await ctx.run.sh(
      [
        ctx.binaryPath,
        "env",
        "exec",
        "--path",
        ctx.projectDir,
        "--target",
        "host",
        "--",
        "sh",
        "-c",
        `[ "$QUAL_V4_SECRET" = "$(cat '${expectedFile}')" ] && echo child-secret-match`,
      ],
      { cwd: ctx.projectDir, env: ctx.trialEnv() }
    );
    return ctx.run.recordProcess({
      step: `${ctx.tag} installed v5 child-process secret equality`,
      command: "hack env exec --target host -- sh -c <compare>",
      ran: childEq,
      ok: childEq.exit === 0 && childEq.stdout.includes("child-secret-match"),
      note: "child-process equality verified (value never logged)",
    });
  } finally {
    await rm(expectedFile, { force: true });
  }
}

async function verifyInstalledV5ComposeLifecycle(
  ctx: TrialContext
): Promise<boolean> {
  const v5Up = await ctx.run.sh([ctx.binaryPath, "up", "-d", "--json"], {
    cwd: ctx.projectDir,
    env: ctx.trialEnv(),
    timeoutMs: 240_000,
  });
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} installed v5 Compose up -d --json`,
      command: "hack up -d --json",
      ran: v5Up,
      ok: v5Up.exit === 0 && countJsonValues(v5Up.stdout) === 1,
      note: "one JSON value; v5 Compose started",
    })
  ) {
    return false;
  }

  const leakedFile = await directoryContainsPlaintext(
    ctx.projectHackDir,
    ctx.syntheticSecret
  );
  ctx.run.record({
    step: `${ctx.tag} no plaintext secret in .hack/ after v5 up`,
    command: "scan .hack/ for synthetic secret",
    exit: leakedFile === null ? 0 : 1,
    result: leakedFile === null ? "pass" : "fail",
    note:
      leakedFile === null
        ? "0 plaintext occurrences (layers + scrubbed override)"
        : `plaintext found in ${relative(ctx.projectDir, leakedFile)}`,
  });
  if (leakedFile !== null) {
    return false;
  }

  for (const phase of ["up", "restart"] as const) {
    if (phase === "restart") {
      const v5Restart = await ctx.run.sh(
        [ctx.binaryPath, "restart", "--json"],
        {
          cwd: ctx.projectDir,
          env: ctx.trialEnv(),
          timeoutMs: 240_000,
        }
      );
      if (
        !ctx.run.recordProcess({
          step: `${ctx.tag} installed v5 Compose restart --json`,
          command: "hack restart --json",
          ran: v5Restart,
          ok: v5Restart.exit === 0 && countJsonValues(v5Restart.stdout) === 1,
          note: "one JSON value; Compose restarted",
        })
      ) {
        return false;
      }
    }

    const markerRead = await ctx.run.sh(
      [ctx.binaryPath, "exec", "app", "cat", "/data/marker.txt"],
      { cwd: ctx.projectDir, env: ctx.trialEnv() }
    );
    if (
      !ctx.run.recordProcess({
        step: `${ctx.tag} retained volume marker after v5 ${phase}`,
        command: "hack exec app cat /data/marker.txt",
        ran: markerRead,
        ok: markerRead.exit === 0 && markerRead.stdout.trim() === ctx.marker,
        note:
          markerRead.stdout.trim() === ctx.marker
            ? "v4 application marker retained"
            : "retained marker mismatch",
      })
    ) {
      return false;
    }

    const containerSecret = await ctx.run.sh(
      [
        ctx.binaryPath,
        "exec",
        "app",
        "sh",
        "-c",
        'printf "%s" "$QUAL_V4_SECRET" | sha256sum',
      ],
      { cwd: ctx.projectDir, env: ctx.trialEnv() }
    );
    const digest = containerSecret.stdout.trim().split(/\s+/)[0] ?? "";
    if (
      !ctx.run.recordProcess({
        step: `${ctx.tag} v5 container secret digest after ${phase}`,
        command: "hack exec app sh -c <sha256sum QUAL_V4_SECRET>",
        ran: containerSecret,
        ok: containerSecret.exit === 0 && digest === ctx.expectedSecretSha,
        note:
          digest === ctx.expectedSecretSha
            ? "container env matches v4 synthetic secret SHA-256"
            : "container secret digest mismatch",
      })
    ) {
      return false;
    }
  }

  const v5Down = await ctx.run.sh([ctx.binaryPath, "down", "--json"], {
    cwd: ctx.projectDir,
    env: ctx.trialEnv(),
    timeoutMs: 180_000,
  });
  const leftoverContainers = (
    await ctx.run.sh([
      "docker",
      "ps",
      "-aq",
      "--filter",
      `label=com.docker.compose.project=${ctx.projectName}`,
    ])
  ).stdout
    .split("\n")
    .filter(Boolean);
  return ctx.run.recordProcess({
    step: `${ctx.tag} installed v5 Compose down --json`,
    command: "hack down --json",
    ran: v5Down,
    ok:
      v5Down.exit === 0 &&
      countJsonValues(v5Down.stdout) === 1 &&
      leftoverContainers.length === 0,
    note:
      leftoverContainers.length === 0
        ? "one JSON value; 0 containers left"
        : `${leftoverContainers.length} container(s) left`,
  });
}

async function runSingleVersionTrial(opts: {
  readonly run: QualificationRun;
  readonly pin: OfficialArchivePin;
  readonly v4ReleaseDir: string;
  readonly staged: StagedRelease;
  readonly mutagenStub: string;
}): Promise<boolean> {
  const { run, pin, v4ReleaseDir, staged, mutagenStub } = opts;
  const tag = `v${pin.version}`;
  const slug = pin.version.replaceAll(".", "");
  const runId = randomBytes(3).toString("hex");
  const projectName = `v4q-${slug}-${runId}`;
  run.ownedComposeProjects.push(projectName);

  const home = join(run.opts.scratch, `home-${pin.version}`);
  const hackHome = join(home, ".hack");
  const binDir = join(hackHome, "bin");
  const assetsDir = join(hackHome, "assets");
  const homeTmp = join(home, "tmp");
  const testDir = join(home, "test");
  const projectDir = join(run.opts.scratch, `project-${pin.version}`);
  const projectHackDir = join(projectDir, ".hack");

  for (const dir of [home, homeTmp, testDir, projectHackDir]) {
    await mkdir(dir, { recursive: true, mode: 0o700 });
  }
  await chmod(home, 0o700);

  const syntheticKey = randomBytes(32).toString("base64");
  const syntheticSecret = `v4qual-${randomBytes(12).toString("hex")}`;
  run.rememberSecret(syntheticKey);
  run.rememberSecret(syntheticSecret);

  const ctx: TrialContext = {
    run,
    pin,
    tag,
    slug,
    projectName,
    home,
    hackHome,
    binDir,
    assetsDir,
    homeTmp,
    testDir,
    projectDir,
    projectHackDir,
    binaryPath: join(binDir, "hack"),
    v4ReleaseDir,
    staged,
    syntheticKey,
    syntheticSecret,
    expectedSecretSha: sha256Hex(syntheticSecret),
    marker: `v4-retained-marker-${slug}-${runId}`,
    trialEnv: (extra = {}) =>
      run.baseEnv({
        HOME: home,
        HACK_HOME: hackHome,
        HACK_GLOBAL_CONFIG_PATH: join(hackHome, "hack.config.json"),
        HACK_ASSETS_DIR: assetsDir,
        HACK_INSTALL_BIN: binDir,
        HACK_INSTALL_ASSETS: assetsDir,
        HACK_MUTAGEN_PATH: mutagenStub,
        TMPDIR: homeTmp,
        PATH: `${binDir}:${run.sanitizedPath}`,
        ...extra,
      }),
  };

  if (!(await installPublishedV4(ctx))) {
    return false;
  }
  if (!(await seedV4ProjectAndMarker(ctx))) {
    return false;
  }
  if (!(await runPublishedV4Updater(ctx))) {
    return false;
  }
  if (!(await runSourceV5Repair(ctx))) {
    return false;
  }
  if (!(await verifyInstalledV5StatusAndSecret(ctx))) {
    return false;
  }
  return await verifyInstalledV5ComposeLifecycle(ctx);
}

async function writeReport(run: QualificationRun): Promise<number> {
  const table = renderStepTable(run.steps);
  const failed = run.steps.filter((step) => step.result === "fail").length;
  const summary = `${failed === 0 ? "PASS" : "FAIL"}: ${run.steps.length} steps, ${failed} failed. Staged v5 repair ran via current-source CLI against local staged archive digest (compiled v5 keeps bunfig autoload ban intact); real published v5 channel and systemd --user remain outside this run.`;
  const appendix =
    run.failures.length === 0
      ? ""
      : [
          "",
          "## Redacted failure details",
          "",
          "<details>",
          "<summary>Failure output</summary>",
          "",
          prefixLines(run.failures.join("\n\n"), "    "),
          "",
          "</details>",
          "",
        ].join("\n");
  const report = [
    "# Linux x86_64 v4 -> v5 Upgrade Qualification",
    "",
    summary,
    "",
    table,
    appendix,
  ].join("\n");
  await writeFile(join(run.opts.scratch, "report.md"), report, { mode: 0o600 });
  process.stdout.write(`${table}\n\n${summary}\n`);
  return failed === 0 ? 0 : 1;
}

export async function main(argv: readonly string[]): Promise<number> {
  const opts = parseQualificationArgs(argv);
  const repoRoot = resolve(import.meta.dir, "..");
  await mkdir(opts.scratch, { recursive: true, mode: 0o700 });
  await chmod(opts.scratch, 0o700);
  if ((await readdir(opts.scratch)).length > 0) {
    throw new Error(
      `--scratch must be a new or empty directory: ${opts.scratch}`
    );
  }
  await mkdir(join(opts.scratch, "tmp"), { recursive: true, mode: 0o700 });
  const mutagenStub = join(opts.scratch, "tmp", "mutagen-stub");
  await writeFile(mutagenStub, "#!/bin/sh\nexit 0\n", { mode: 0o755 });

  const run = new QualificationRun(opts, repoRoot);
  let passedPreflight = false;
  let builtStagedOut: string | null = null;
  try {
    passedPreflight = await preflight(run);
    if (passedPreflight) {
      const preparedV4 = new Map<V4Version, { readonly releaseDir: string }>();
      for (const version of opts.versions) {
        const prepared = await preparePublishedV4Archive(
          run,
          OFFICIAL_LINUX_V4_PINS[version]
        );
        preparedV4.set(version, prepared);
      }
      if (opts.stagedDir === null && opts.stagedOut !== null) {
        builtStagedOut = opts.stagedOut;
      }
      const staged = await prepareStagedV5Release(run);
      for (const version of opts.versions) {
        const v4 = preparedV4.get(version);
        if (!v4) {
          throw new Error(`Missing prepared v${version} release directory`);
        }
        await runSingleVersionTrial({
          run,
          pin: OFFICIAL_LINUX_V4_PINS[version],
          v4ReleaseDir: v4.releaseDir,
          staged,
          mutagenStub,
        });
      }
    }
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : String(error);
    run.record({
      step: "9 unhandled qualification failure",
      command: "linux-v4-upgrade-qualification",
      exit: 1,
      result: "fail",
      note: redactText(message, run.secrets),
    });
  } finally {
    for (const projectName of run.ownedComposeProjects) {
      await cleanupComposeProject(run, projectName).catch(() => undefined);
    }
    if (!opts.keep && passedPreflight) {
      for (const entry of await readdir(opts.scratch).catch(
        () => [] as string[]
      )) {
        if (entry === "report.md") {
          continue;
        }
        await rm(join(opts.scratch, entry), {
          recursive: true,
          force: true,
        }).catch(() => undefined);
      }
      if (builtStagedOut !== null) {
        await rm(builtStagedOut, { recursive: true, force: true }).catch(
          () => undefined
        );
      }
    }
  }

  return await writeReport(run);
}

if (import.meta.main) {
  installSignalHandlers();
  try {
    const code = await main(Bun.argv.slice(2));
    if (!interrupted) {
      process.exit(code);
    }
  } catch (error: unknown) {
    if (!interrupted) {
      const message = error instanceof Error ? error.message : String(error);
      const safe = redactText(message, collectEnvironmentSecrets(process.env));
      process.stderr.write(
        `${prefixLines(safe, "v4-upgrade-qualification: ")}\n`
      );
      process.exit(2);
    }
  }
}
