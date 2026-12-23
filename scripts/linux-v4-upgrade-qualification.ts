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
 *     [--staged-dir /abs/existing/stage] \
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
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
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
  /^scripts\/build-rust-cli\.ts$/,
  /^packages\/hack-cli\//,
  /^src\/lib\/cli-executable\.ts$/,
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
  readonly stagedDir: string | null;
  readonly cacheDir: string | null;
  readonly versions: readonly V4Version[];
  readonly keep: boolean;
};

const USAGE =
  "Usage: bun scripts/linux-v4-upgrade-qualification.ts --scratch /abs/new/dir [--staged-dir /abs/existing/stage] [--cache-dir /abs/cache] [--versions 4.3.0,4.3.1] [--keep]";

export function parseQualificationArgs(
  argv: readonly string[]
): QualificationOptions {
  let scratch: string | null = null;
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
  for (const [label, value] of [
    ["--staged-dir", stagedDir],
    ["--cache-dir", cacheDir],
  ] as const) {
    if (value !== null && !isAbsolute(value)) {
      throw new Error(`${label} must be an absolute path. ${USAGE}`);
    }
  }

  return {
    scratch,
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

const SAFE_UNRECOGNIZED_EVENT_PATTERN =
  /^unrecognized:stage=(?:check|apply|repair-version|repair-check|repair-1|repair-2|other),method=(?:GET|POST|HEAD|other),endpoint=(?:github-api-release|github-download|localhost-status|localhost-other|loopback-other|data-wasm|data-other|other-https|other-http|other-scheme|preconnect),socket=(?:none|trial-daemon-sock|other-unix)$/;

/**
 * Summarizes unrecognized fetch events using ONLY validated closed-enum tokens.
 * Any unexpected/malformed line collapses to `unrecognized:invalid` so arbitrary
 * URLs, paths, or values can never leak into logs or reports.
 */
export function summarizeSafeUnrecognizedEvents(
  events: readonly string[]
): string {
  const counts = new Map<string, number>();
  for (const raw of events) {
    if (!raw.startsWith("unrecognized")) {
      continue;
    }
    const token = SAFE_UNRECOGNIZED_EVENT_PATTERN.test(raw)
      ? raw
      : "unrecognized:invalid";
    counts.set(token, (counts.get(token) ?? 0) + 1);
  }
  return [...counts.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([token, count]) => `${token} (x${count})`)
    .join("; ");
}

/**
 * Renders the fail-closed test-local fetch seam for either the legacy v4
 * updater (no out-of-archive digest) or the source v5 repair CLI (with exact
 * staged SHA-256 digest). Records ONLY safe finite closed-enum categories for
 * stage, method kind, endpoint kind, and socket kind (never URLs, paths,
 * values, or arbitrary events) and fails closed on every unrecognized request.
 *
 * When `allowEmbeddedWasmDataUri` is enabled (legacy v4 updater only), the
 * in-memory `data:application/octet-stream;base64,AGFzbQ...` WASM data URI
 * fetched at startup by `v4.3.x`'s bundled `@opentui/core` / `yoga-layout`
 * Emscripten loader (proven on `v4.3.1:bun.lock` and installed v4 binary) is
 * still denied without touching network so Emscripten uses its sync base64
 * fallback, and is accounted for separately as `embedded-wasm-data-uri`.
 */
export function renderMockReleasePreloadScript(opts: {
  readonly archiveName: string;
  readonly tag: string;
  readonly includeDigest: boolean;
  readonly allowEmbeddedWasmDataUri?: boolean;
}): string {
  const metadataUrl = `https://api.github.com/repos/hack-dance/hack/releases/tags/${opts.tag}`;
  const downloadUrl = `https://github.com/hack-dance/hack/releases/download/${opts.tag}/${opts.archiveName}`;
  const assetExpr = opts.includeDigest
    ? '{ name, browser_download_url: url, digest: "sha256:" + process.env.QUALIFICATION_DIGEST }'
    : "{ name, browser_download_url: url }";
  const embeddedWasmCheck = opts.allowEmbeddedWasmDataUri
    ? [
        '    if (sKind === "none" && address.startsWith("data:application/octet-stream;base64,AGFzbQ")) {',
        '      note("embedded-wasm-data-uri");',
        '      throw new Error("embedded wasm data uri denied");',
        "    }",
      ]
    : [];

  return [
    "// Test-local fail-closed release response seam for v4 -> v5 qualification.",
    'import { appendFileSync } from "node:fs";',
    'const eventsPath = process.env.QUALIFICATION_EVENTS ?? "fixture-events";',
    "const note = (event: string) => appendFileSync(eventsPath, `${event}\\n`);",
    "const stageKind = (): string => {",
    "  switch (process.env.QUALIFICATION_STAGE) {",
    '    case "check":',
    '    case "apply":',
    '    case "repair-version":',
    '    case "repair-check":',
    '    case "repair-1":',
    '    case "repair-2":',
    "      return process.env.QUALIFICATION_STAGE;",
    "    default:",
    '      return "other";',
    "  }",
    "};",
    "const methodKind = (raw: string): string => {",
    "  const upper = raw.toUpperCase();",
    '  if (upper === "GET" || upper === "POST" || upper === "HEAD") {',
    "    return upper;",
    "  }",
    '  return "other";',
    "};",
    "const socketKind = (init?: RequestInit): string => {",
    '  const unix = init && typeof init === "object" && "unix" in init && typeof (init as { unix?: unknown }).unix === "string" ? (init as { unix: string }).unix : null;',
    "  if (unix === null) {",
    '    return "none";',
    "  }",
    "  return process.env.QUALIFICATION_DAEMON_SOCK && unix === process.env.QUALIFICATION_DAEMON_SOCK",
    '    ? "trial-daemon-sock"',
    '    : "other-unix";',
    "};",
    "const endpointKind = (rawUrl: string): string => {",
    "  try {",
    "    const parsed = new URL(rawUrl);",
    '    if (parsed.protocol === "https:") {',
    '      if (parsed.hostname === "api.github.com" && parsed.pathname.startsWith("/repos/hack-dance/hack/releases")) {',
    '        return "github-api-release";',
    "      }",
    '      if (parsed.hostname === "github.com" || parsed.hostname === "objects.githubusercontent.com" || parsed.hostname === "release-assets.githubusercontent.com") {',
    '        return "github-download";',
    "      }",
    '      if (parsed.hostname === "127.0.0.1" || parsed.hostname === "::1" || parsed.hostname === "[::1]") {',
    '        return "loopback-other";',
    "      }",
    '      return "other-https";',
    "    }",
    '    if (parsed.protocol === "http:") {',
    '      if (parsed.hostname === "localhost") {',
    '        return parsed.pathname === "/v1/status" ? "localhost-status" : "localhost-other";',
    "      }",
    '      if (parsed.hostname === "127.0.0.1" || parsed.hostname === "::1" || parsed.hostname === "[::1]") {',
    '        return "loopback-other";',
    "      }",
    '      return "other-http";',
    "    }",
    '    if (parsed.protocol === "data:") {',
    '      return rawUrl.startsWith("data:application/octet-stream;base64,AGFzbQ") ? "data-wasm" : "data-other";',
    "    }",
    '    return "other-scheme";',
    "  } catch {",
    '    return "other-scheme";',
    "  }",
    "};",
    'note("ready");',
    `const name = ${JSON.stringify(opts.archiveName)};`,
    `const metadata = ${JSON.stringify(metadataUrl)};`,
    `const url = ${JSON.stringify(downloadUrl)};`,
    "globalThis.fetch = Object.assign(",
    "  async (ref: string | URL | Request, init?: RequestInit) => {",
    '    const address = typeof ref === "string" ? ref : ref instanceof URL ? ref.href : ref.url;',
    '    const method = init?.method ?? (ref instanceof Request ? ref.method : "GET");',
    "    const mKind = methodKind(method);",
    "    const sKind = socketKind(init);",
    '    if (mKind !== "GET") {',
    "      note(`unrecognized:stage=${stageKind()},method=${mKind},endpoint=${endpointKind(address)},socket=${sKind}`);",
    '      throw new Error("expected GET");',
    "    }",
    '    if (address === metadata && sKind === "none") {',
    '      note("metadata");',
    `      return Response.json({ tag_name: ${JSON.stringify(opts.tag)}, assets: [${assetExpr}] });`,
    "    }",
    '    if (address === url && sKind === "none" && process.env.QUALIFICATION_ARCHIVE) {',
    '      note("asset");',
    "      const file = Bun.file(process.env.QUALIFICATION_ARCHIVE);",
    '      return new Response(file, { headers: { "content-length": String(file.size) } });',
    "    }",
    ...embeddedWasmCheck,
    "    note(`unrecognized:stage=${stageKind()},method=${mKind},endpoint=${endpointKind(address)},socket=${sKind}`);",
    '    throw new Error("unrecognized test request");',
    "  },",
    "  {",
    "    preconnect: () => {",
    "      note(`unrecognized:stage=${stageKind()},method=other,endpoint=preconnect,socket=none`);",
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
    // Match short values only as standalone tokens so a 1-3 character env value
    // (such as KEYTIMEOUT=1) does not corrupt unrelated report words/digits.
    safe =
      value.length < 8
        ? safe.replace(
            new RegExp(
              `(?<![A-Za-z0-9_])${value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![A-Za-z0-9_])`,
              "g"
            ),
            REDACTED
          )
        : safe.replaceAll(value, REDACTED);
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
      step: redactText(step.step, this.secrets),
      command: redactText(step.command, this.secrets),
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
      const safeStep = redactText(opts.step, this.secrets);
      const safeCommand = redactText(opts.command, this.secrets);
      const details = [
        `${safeStep} (${safeCommand})`,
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
  const unsafeScratch = groupWritableAncestors(run.opts.scratch);
  if (unsafeScratch.length > 0) {
    run.record({
      step: "0 preflight scratch",
      command: "stat <scratch ancestors>",
      exit: null,
      result: "fail",
      note: `unsafe writable ancestor(s): ${unsafeScratch.join(", ")}`,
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

const DIST_BINARIES = [
  "hack",
  "hack-cli-compat",
  "hack-config-compiler",
  "hack-lifecycle-supervisor",
] as const;

export type ScratchIdentity = {
  readonly path: string;
  readonly dev: number;
  readonly ino: number;
  readonly uid: number;
};

async function verifyScratchIdentity(
  identity: ScratchIdentity
): Promise<boolean> {
  const info = await lstat(identity.path).catch(() => null);
  return (
    info?.isDirectory() === true &&
    !info.isSymbolicLink() &&
    info.dev === identity.dev &&
    info.ino === identity.ino &&
    info.uid === identity.uid &&
    (info.mode & 0o777) === 0o700
  );
}

/**
 * Atomically creates a brand-new private (0700) scratch leaf without
 * `recursive: true`. Refuses any pre-existing directory, regular file, or
 * symlink before touching, chmodding, writing, or cleaning up anything, so
 * outside paths and symlink targets are always preserved.
 */
export async function createExclusivePrivateScratch(
  dir: string
): Promise<ScratchIdentity> {
  if (!isAbsolute(dir) || dirname(dir) === dir) {
    throw new Error(`--scratch must be an absolute non-root path: ${dir}`);
  }
  const parent = dirname(dir);
  const parentInfo = await stat(parent).catch(() => null);
  if (!parentInfo?.isDirectory()) {
    throw new Error(`--scratch parent directory does not exist: ${parent}`);
  }
  const unsafe = groupWritableAncestors(parent);
  if (unsafe.length > 0) {
    throw new Error(
      `--scratch has unsafe writable ancestor(s): ${unsafe.join(", ")}`
    );
  }
  try {
    await mkdir(dir, { recursive: false, mode: 0o700 });
  } catch (error: unknown) {
    const code =
      error instanceof Error && "code" in error
        ? String((error as { code?: unknown }).code)
        : "";
    if (code === "EEXIST") {
      throw new Error(
        `--scratch must be a new path (already exists, left untouched): ${dir}`
      );
    }
    throw error;
  }
  const created = await lstat(dir);
  const expectedUid =
    typeof process.getuid === "function" ? process.getuid() : created.uid;
  if (
    !created.isDirectory() ||
    created.isSymbolicLink() ||
    created.uid !== expectedUid
  ) {
    throw new Error(`--scratch failed private ownership check: ${dir}`);
  }
  await chmod(dir, 0o700);
  const verified = await lstat(dir);
  if (
    !verified.isDirectory() ||
    verified.isSymbolicLink() ||
    verified.dev !== created.dev ||
    verified.ino !== created.ino ||
    verified.uid !== expectedUid ||
    (verified.mode & 0o777) !== 0o700
  ) {
    throw new Error(`--scratch identity changed during setup: ${dir}`);
  }
  return {
    path: dir,
    dev: verified.dev,
    ino: verified.ino,
    uid: verified.uid,
  };
}

/**
 * Cleans children inside a newly created scratch leaf ONLY after re-verifying
 * its `(dev, ino, uid, 0700, !symlink)` identity before each removal.
 */
export async function cleanupOwnedScratch(opts: {
  readonly identity: ScratchIdentity;
  readonly keepReport?: boolean;
}): Promise<
  { readonly ok: true } | { readonly ok: false; readonly reason: string }
> {
  if (!(await verifyScratchIdentity(opts.identity))) {
    return {
      ok: false,
      reason: "scratch identity mismatch; refusing cleanup",
    };
  }
  const entries = await readdir(opts.identity.path);
  for (const entry of entries) {
    if (opts.keepReport && entry === "report.md") {
      continue;
    }
    if (!(await verifyScratchIdentity(opts.identity))) {
      return {
        ok: false,
        reason: "scratch identity changed during cleanup; stopped",
      };
    }
    await rm(join(opts.identity.path, entry), {
      recursive: true,
      force: true,
    });
  }
  return { ok: true };
}

/**
 * Classifies a `docker ps`/`volume ls`/`network ls` listing fail-closed:
 * any non-zero exit, signal, or timeout is reported as unknown rather than
 * empty/clean.
 */
export function classifyDockerListResult(
  ran: Pick<Ran, "exit" | "signal" | "killedAtLimitMs" | "stdout">
):
  | { readonly ok: true; readonly items: readonly string[] }
  | { readonly ok: false; readonly reason: string } {
  if (ran.killedAtLimitMs !== null) {
    return { ok: false, reason: `timed out at ${ran.killedAtLimitMs / 1000}s` };
  }
  if (ran.signal !== null) {
    return { ok: false, reason: `signal ${String(ran.signal)}` };
  }
  if (ran.exit !== 0) {
    return { ok: false, reason: `exit ${ran.exit ?? "none"}` };
  }
  return {
    ok: true,
    items: ran.stdout
      .split("\n")
      .map((line) => line.trim())
      .filter(Boolean),
  };
}

/**
 * Computes the overall qualification verdict fail-closed: requires preflight
 * success, at least one recorded step, zero failed steps, and every requested
 * v4 version completed.
 */
export function evaluateQualificationOutcome(opts: {
  readonly steps: readonly StepRecord[];
  readonly requestedVersions: readonly V4Version[];
  readonly completedVersions: ReadonlySet<V4Version>;
  readonly passedPreflight: boolean;
}): {
  readonly ok: boolean;
  readonly failedSteps: number;
  readonly missingVersions: readonly V4Version[];
  readonly reason: string;
} {
  const failedSteps = opts.steps.filter(
    (step) => step.result === "fail"
  ).length;
  const missingVersions = opts.requestedVersions.filter(
    (version) => !opts.completedVersions.has(version)
  );
  if (!opts.passedPreflight) {
    return {
      ok: false,
      failedSteps,
      missingVersions,
      reason: "preflight did not pass",
    };
  }
  if (opts.steps.length === 0) {
    return {
      ok: false,
      failedSteps,
      missingVersions,
      reason: "no qualification steps recorded",
    };
  }
  if (failedSteps > 0) {
    return {
      ok: false,
      failedSteps,
      missingVersions,
      reason: `${failedSteps} step(s) failed`,
    };
  }
  if (missingVersions.length > 0) {
    return {
      ok: false,
      failedSteps,
      missingVersions,
      reason: `incomplete version trial(s): ${missingVersions.join(", ")}`,
    };
  }
  return {
    ok: true,
    failedSteps: 0,
    missingVersions: [],
    reason: "all requested versions completed with zero failures",
  };
}

/**
 * Formats the report summary accurately from observed execution state so an
 * early return can never claim that source-CLI repair ran.
 */
export function formatQualificationSummary(opts: {
  readonly outcome: ReturnType<typeof evaluateQualificationOutcome>;
  readonly totalSteps: number;
  readonly requestedVersions: readonly V4Version[];
  readonly repairAttemptedVersions: ReadonlySet<V4Version>;
  readonly repairedVersions: ReadonlySet<V4Version>;
}): string {
  const status = opts.outcome.ok ? "PASS" : "FAIL";
  const prefix = `${status}: ${opts.totalSteps} steps, ${opts.outcome.failedSteps} failed (${opts.outcome.reason}).`;
  const notAttempted = opts.requestedVersions.filter(
    (version) => !opts.repairAttemptedVersions.has(version)
  );
  const attempted = opts.requestedVersions.filter((version) =>
    opts.repairAttemptedVersions.has(version)
  );
  const repaired = opts.requestedVersions.filter((version) =>
    opts.repairedVersions.has(version)
  );

  let repairNote: string;
  if (
    opts.outcome.ok &&
    repaired.length === opts.requestedVersions.length &&
    opts.requestedVersions.length > 0
  ) {
    repairNote = `Staged v5 repair ran via current-source CLI against local staged archive digest for ${repaired.join(", ")} (compiled v5 keeps bunfig autoload ban intact);`;
  } else if (attempted.length === 0) {
    repairNote = `Staged v5 source-CLI repair did not run (stopped before repair for ${opts.requestedVersions.join(", ")});`;
  } else {
    repairNote = `Staged v5 source-CLI repair attempted for [${attempted.join(", ")}] (completed for [${repaired.join(", ") || "none"}], did not run for [${notAttempted.join(", ") || "none"}]);`;
  }
  return `${prefix} ${repairNote} real published v5 channel and systemd --user remain outside this run.`;
}

/**
 * Snapshots any pre-existing `dist/{hack,hack-cli-compat,hack-config-compiler,hack-lifecycle-supervisor}`
 * files before running `scripts/build-release.ts` and restores them (or removes
 * newly created files that did not exist before) in `finally`, verifying exact
 * SHA-256 preservation.
 */
export async function preserveDistBinaries<T>(opts: {
  readonly distDir: string;
  readonly backupDir: string;
  readonly fn: () => Promise<T>;
}): Promise<{
  readonly result: T;
  readonly preserved: boolean;
  readonly restoredCount: number;
  readonly removedCount: number;
}> {
  await mkdir(opts.backupDir, { recursive: true, mode: 0o700 });
  type SavedEntry =
    | {
        readonly kind: "file";
        readonly mode: number;
        readonly sha256: string;
        readonly backupPath: string;
      }
    | { readonly kind: "absent" }
    | { readonly kind: "other" };
  const saved = new Map<string, SavedEntry>();
  for (const name of DIST_BINARIES) {
    const target = join(opts.distDir, name);
    const info = await lstat(target).catch(() => null);
    if (info === null) {
      saved.set(name, { kind: "absent" });
    } else if (info.isFile() && !info.isSymbolicLink()) {
      const bytes = await readFile(target);
      const backupPath = join(opts.backupDir, name);
      await writeFile(backupPath, bytes, { mode: info.mode & 0o777 });
      saved.set(name, {
        kind: "file",
        mode: info.mode & 0o777,
        sha256: sha256Hex(bytes),
        backupPath,
      });
    } else {
      saved.set(name, { kind: "other" });
    }
  }

  let restoredCount = 0;
  let removedCount = 0;
  let preserved = true;
  let result: T;
  try {
    result = await opts.fn();
  } finally {
    for (const [name, entry] of saved) {
      const target = join(opts.distDir, name);
      if (entry.kind === "file") {
        await rm(target, { force: true });
        await copyFile(entry.backupPath, target);
        await chmod(target, entry.mode);
        const restoredBytes = await readFile(target);
        if (sha256Hex(restoredBytes) !== entry.sha256) {
          preserved = false;
        }
        restoredCount++;
      } else if (entry.kind === "absent") {
        await rm(target, { force: true });
        if ((await lstat(target).catch(() => null)) !== null) {
          preserved = false;
        }
        removedCount++;
      }
    }
  }
  return { result, preserved, restoredCount, removedCount };
}

async function prepareStagedV5Release(
  run: QualificationRun
): Promise<StagedRelease> {
  const stageRoot = run.opts.stagedDir ?? join(run.opts.scratch, "staged-v5");

  if (run.opts.stagedDir === null) {
    await mkdir(stageRoot, { recursive: false, mode: 0o700 });
    const buildEnv: Record<string, string> = {};
    for (const [key, value] of Object.entries(process.env)) {
      if (typeof value === "string") {
        buildEnv[key] = value;
      }
    }
    buildEnv.NO_COLOR = "1";
    const {
      result: built,
      preserved,
      restoredCount,
      removedCount,
    } = await preserveDistBinaries({
      distDir: join(run.repoRoot, "dist"),
      backupDir: join(run.opts.scratch, "dist-backup"),
      fn: async () =>
        await runBounded({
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
        }),
    });
    run.record({
      step: "2 preserve dist/ binaries across staged build",
      command:
        "verify dist/{hack,hack-cli-compat,hack-config-compiler,hack-lifecycle-supervisor} sha256",
      exit: preserved ? 0 : 1,
      result: preserved ? "pass" : "fail",
      note: preserved
        ? `restored ${restoredCount} pre-existing, removed ${removedCount} newly built`
        : "dist/ binary restoration hash mismatch",
    });
    if (!preserved) {
      throw new Error("Failed to preserve pre-existing dist/ binaries");
    }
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
): Promise<{ readonly ok: boolean; readonly errors: readonly string[] }> {
  const label = `label=com.docker.compose.project=${projectName}`;
  const errors: string[] = [];

  const containers = classifyDockerListResult(
    await run.sh(["docker", "ps", "-aq", "--filter", label])
  );
  if (!containers.ok) {
    errors.push(`docker ps (${projectName}): ${containers.reason}`);
  } else if (containers.items.length > 0) {
    const removed = await run.sh(["docker", "rm", "-f", ...containers.items]);
    if (removed.exit !== 0) {
      errors.push(`docker rm (${projectName}): exit ${removed.exit ?? "none"}`);
    }
  }

  for (const kind of ["volume", "network"] as const) {
    const listed = classifyDockerListResult(
      await run.sh(["docker", kind, "ls", "-q", "--filter", label])
    );
    if (!listed.ok) {
      errors.push(`docker ${kind} ls (${projectName}): ${listed.reason}`);
    } else if (listed.items.length > 0) {
      const removed = await run.sh(["docker", kind, "rm", ...listed.items]);
      if (removed.exit !== 0) {
        errors.push(
          `docker ${kind} rm (${projectName}): exit ${removed.exit ?? "none"}`
        );
      }
    }
  }
  return { ok: errors.length === 0, errors };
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

  // Published v4.3.0/v4.3.1 `env set --secret` predates `--value-stdin` and
  // requires either an interactive TTY or `KEY=VALUE` argv. Only this
  // per-run disposable synthetic value (never logged, stdout withheld) is
  // passed via argv; all v5 readback paths avoid argv.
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
  const volumeList = classifyDockerListResult(
    await ctx.run.sh([
      "docker",
      "volume",
      "ls",
      "-q",
      "--filter",
      `label=com.docker.compose.project=${ctx.projectName}`,
    ])
  );
  const retainedOk = volumeList.ok && volumeList.items.length > 0;
  return ctx.run.recordProcess({
    step: `${ctx.tag} Compose stop/down under v4 (volume retained)`,
    command: "hack down",
    ran: v4Down,
    ok: v4Down.exit === 0 && retainedOk,
    note: volumeList.ok
      ? `v4 down ok; retained ${volumeList.items.length} volume(s)`
      : `docker volume ls failed (${volumeList.reason}); volume state unknown`,
  });
}

async function runPublishedV4Updater(ctx: TrialContext): Promise<boolean> {
  const v4EventsPath = join(ctx.testDir, "fixture-events");
  const daemonSocketPath = join(ctx.hackHome, "daemon", "hackd.sock");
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
      allowEmbeddedWasmDataUri: true,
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
        QUALIFICATION_DAEMON_SOCK: daemonSocketPath,
        QUALIFICATION_EVENTS: v4EventsPath,
        QUALIFICATION_STAGE: "check",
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
        QUALIFICATION_DAEMON_SOCK: daemonSocketPath,
        QUALIFICATION_EVENTS: v4EventsPath,
        QUALIFICATION_STAGE: "apply",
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
  const embeddedWasmDataUris = v4Events.filter(
    (line) => line === "embedded-wasm-data-uri"
  ).length;
  const unrecognized = v4Events.filter((line) =>
    line.startsWith("unrecognized")
  );
  const unrecognizedSummary = summarizeSafeUnrecognizedEvents(v4Events);
  const binaryReplaced = (await readFile(ctx.binaryPath)).equals(
    await readFile(join(ctx.staged.releaseDir, "hack"))
  );
  const compatAbsent =
    (await lstat(join(ctx.binDir, "hack-cli-compat")).catch(() => null)) ===
    null;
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
    compatAbsent &&
    compilerAbsent &&
    supervisorAbsent;
  if (
    !ctx.run.recordProcess({
      step: `${ctx.tag} published v4 update --yes reproduces missing helpers`,
      command: "hack update --tag v5.0.0 --yes --json",
      ran: applyRan,
      ok: applyOk,
      note: applyOk
        ? `v5 CLI installed; both companions absent; 1 asset fetch, ${embeddedWasmDataUris} embedded WASM data URI(s) denied, 0 unrecognized`
        : `replaced=${binaryReplaced} missingHelpers=${compilerAbsent && supervisorAbsent} assetFetches=${assetFetches} embeddedWasmDataUris=${embeddedWasmDataUris} unexpected=${unrecognized.length}${unrecognizedSummary ? ` [${unrecognizedSummary}]` : ""}`,
    })
  ) {
    return false;
  }

  // Compiled v5 keeps the ban on bunfig.toml auto-load intact and leaves
  // `--version` stderr empty and HOME unchanged across both runs.
  const eventsBeforeV5 = await readFile(v4EventsPath, "utf8");
  const homeBefore = await listTreeSnapshot(ctx.home);
  const v5InBunfigDir = await ctx.run.sh([ctx.binaryPath, "--version"], {
    cwd: ctx.testDir,
    env: ctx.trialEnv({ QUALIFICATION_EVENTS: v4EventsPath }),
  });
  const eventsAfterV5 = await readFile(v4EventsPath, "utf8");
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
    (
      [
        ["hack", "hack-rust"],
        ["hack-cli-compat", "hack"],
        ["hack-config-compiler", "hack-config-compiler"],
        ["hack-lifecycle-supervisor", "hack-lifecycle-supervisor"],
      ] as const
    ).map(async ([name, source]) => ({
      name,
      result: await assertExactInstalledBinary({
        installedPath: join(ctx.binDir, name),
        stagedPath: join(ctx.staged.releaseDir, source),
      }),
    }))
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
    manifest.installedCompatSha256 ===
      binChecks.find((c) => c.name === "hack-cli-compat")?.result.sha256 &&
    manifest.installedCompilerSha256 === compilerSha &&
    manifest.installedSupervisorSha256 === supervisorSha;
  const allBinsOk = binChecks.every((entry) => entry.result.ok);
  const ok = manifestValid && allBinsOk && schemasMatch;
  return {
    ok,
    note: ok
      ? `manifest=complete (0700/0600), 4/4 binaries + ${stagedSchemas.length} schemas exact`
      : `manifestValid=${manifestValid} allBinsOk=${allBinsOk} schemasMatch=${schemasMatch}`,
  };
}

async function runSourceV5Repair(ctx: TrialContext): Promise<boolean> {
  const daemonDir = join(ctx.hackHome, "daemon");
  const daemonSockets = [
    "hackd.sock",
    "hackd.internal.sock",
    "hackd.gateway-internal.sock",
  ];
  const presentSockets: string[] = [];
  for (const sockName of daemonSockets) {
    if ((await lstat(join(daemonDir, sockName)).catch(() => null)) !== null) {
      presentSockets.push(sockName);
    }
  }
  if (presentSockets.length > 0) {
    ctx.run.record({
      step: `${ctx.tag} [source CLI] verify no trial daemon socket present`,
      command: "lstat <trial daemon sockets>",
      exit: 1,
      result: "fail",
      note: `unexpected daemon socket(s) present: ${presentSockets.join(", ")}`,
    });
    return false;
  }

  const v5MockPath = join(ctx.home, "mock-v5.ts");
  const v5EventsPath = join(ctx.home, "mock-v5-events");
  const daemonSocketPath = join(daemonDir, "hackd.sock");
  await writeFile(
    v5MockPath,
    renderMockReleasePreloadScript({
      archiveName: STAGED_V5_ARCHIVE_NAME,
      tag: `v${STAGED_V5_VERSION}`,
      includeDigest: true,
    })
  );
  const runSourceCli = async (args: readonly string[], stage: string) =>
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
          QUALIFICATION_DAEMON_SOCK: daemonSocketPath,
          QUALIFICATION_DIGEST: ctx.staged.archiveSha256,
          QUALIFICATION_EVENTS: v5EventsPath,
          QUALIFICATION_STAGE: stage,
        }),
        timeoutMs: 180_000,
      }
    );

  const sourceVersion = await runSourceCli(["--version"], "repair-version");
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

  const sourceCheck = await runSourceCli(
    ["update", "--check", "--tag", `v${STAGED_V5_VERSION}`, "--json"],
    "repair-check"
  );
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
    const repairRan = await runSourceCli(
      ["update", "--repair", "--yes", "--json"],
      `repair-${attempt}`
    );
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
  const v5Summary = summarizeSafeUnrecognizedEvents(v5Events);
  ctx.run.record({
    step: `${ctx.tag} [source CLI] mock fetch fence audit`,
    command: "inspect mock-v5-events",
    exit: v5Unrecognized.length === 0 ? 0 : 1,
    result: v5Unrecognized.length === 0 ? "pass" : "fail",
    note:
      v5Unrecognized.length === 0
        ? `${v5Events.filter((line) => line === "asset").length} staged archive fetch(es), 0 unexpected`
        : `unexpected=${v5Unrecognized.length} [${v5Summary}]`,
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
      sensitiveStdout: true,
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

  const leakedFile =
    (await directoryContainsPlaintext(
      ctx.projectHackDir,
      ctx.syntheticSecret
    )) ??
    (await directoryContainsPlaintext(ctx.projectHackDir, ctx.syntheticKey));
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
  const leftovers = classifyDockerListResult(
    await ctx.run.sh([
      "docker",
      "ps",
      "-aq",
      "--filter",
      `label=com.docker.compose.project=${ctx.projectName}`,
    ])
  );
  const cleanZero = leftovers.ok && leftovers.items.length === 0;
  return ctx.run.recordProcess({
    step: `${ctx.tag} installed v5 Compose down --json`,
    command: "hack down --json",
    ran: v5Down,
    ok: v5Down.exit === 0 && countJsonValues(v5Down.stdout) === 1 && cleanZero,
    note: leftovers.ok
      ? leftovers.items.length === 0
        ? "one JSON value; 0 containers left"
        : `${leftovers.items.length} container(s) left`
      : `docker ps failed (${leftovers.reason}); container state unknown`,
  });
}

async function runSingleVersionTrial(opts: {
  readonly run: QualificationRun;
  readonly pin: OfficialArchivePin;
  readonly v4ReleaseDir: string;
  readonly staged: StagedRelease;
  readonly mutagenStub: string;
  readonly onRepairAttempted?: () => void;
  readonly onRepaired?: () => void;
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
  const homeRuntime = join(home, "runtime");
  const testDir = join(home, "test");
  const projectDir = join(run.opts.scratch, `project-${pin.version}`);
  const projectHackDir = join(projectDir, ".hack");

  for (const dir of [home, homeTmp, homeRuntime, testDir, projectHackDir]) {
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
        XDG_RUNTIME_DIR: homeRuntime,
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
  opts.onRepairAttempted?.();
  if (!(await runSourceV5Repair(ctx))) {
    return false;
  }
  opts.onRepaired?.();
  if (!(await verifyInstalledV5StatusAndSecret(ctx))) {
    return false;
  }
  return await verifyInstalledV5ComposeLifecycle(ctx);
}

async function writeReport(
  run: QualificationRun,
  scratchIdentity: ScratchIdentity,
  outcome: ReturnType<typeof evaluateQualificationOutcome>,
  repairAttemptedVersions: ReadonlySet<V4Version>,
  repairedVersions: ReadonlySet<V4Version>
): Promise<number> {
  const table = redactText(renderStepTable(run.steps), run.secrets);
  const summary = redactText(
    formatQualificationSummary({
      outcome,
      totalSteps: run.steps.length,
      requestedVersions: run.opts.versions,
      repairAttemptedVersions,
      repairedVersions,
    }),
    run.secrets
  );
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
          prefixLines(
            redactText(run.failures.join("\n\n"), run.secrets),
            "    "
          ),
          "",
          "</details>",
          "",
        ].join("\n");
  const report = redactText(
    [
      "# Linux x86_64 v4 -> v5 Upgrade Qualification",
      "",
      summary,
      "",
      table,
      appendix,
    ].join("\n"),
    run.secrets
  );
  if (await verifyScratchIdentity(scratchIdentity)) {
    await writeFile(join(run.opts.scratch, "report.md"), report, {
      mode: 0o600,
    });
  } else {
    process.stderr.write(
      "v4-upgrade-qualification: scratch identity mismatch; skipped writing report.md\n"
    );
  }
  process.stdout.write(`${table}\n\n${summary}\n`);
  return outcome.ok ? 0 : 1;
}

export async function main(argv: readonly string[]): Promise<number> {
  const opts = parseQualificationArgs(argv);
  const repoRoot = resolve(import.meta.dir, "..");
  const scratchIdentity = await createExclusivePrivateScratch(opts.scratch);
  await mkdir(join(opts.scratch, "tmp"), { recursive: false, mode: 0o700 });
  const mutagenStub = join(opts.scratch, "tmp", "mutagen-stub");
  await writeFile(mutagenStub, "#!/bin/sh\nexit 0\n", { mode: 0o755 });

  const run = new QualificationRun(opts, repoRoot);
  let passedPreflight = false;
  const completedVersions = new Set<V4Version>();
  const repairAttemptedVersions = new Set<V4Version>();
  const repairedVersions = new Set<V4Version>();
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
      const staged = await prepareStagedV5Release(run);
      for (const version of opts.versions) {
        const v4 = preparedV4.get(version);
        if (!v4) {
          throw new Error(`Missing prepared v${version} release directory`);
        }
        const failsBefore = run.steps.filter(
          (step) => step.result === "fail"
        ).length;
        const trialOk = await runSingleVersionTrial({
          run,
          pin: OFFICIAL_LINUX_V4_PINS[version],
          v4ReleaseDir: v4.releaseDir,
          staged,
          mutagenStub,
          onRepairAttempted: () => {
            repairAttemptedVersions.add(version);
          },
          onRepaired: () => {
            repairedVersions.add(version);
          },
        });
        if (trialOk) {
          completedVersions.add(version);
        } else if (
          run.steps.filter((step) => step.result === "fail").length ===
          failsBefore
        ) {
          run.record({
            step: `v${version} trial incomplete`,
            command: "runSingleVersionTrial",
            exit: 1,
            result: "fail",
            note: `v${version} trial returned false without recording a failed step`,
          });
        }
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
      const cleaned = await cleanupComposeProject(run, projectName).catch(
        (error: unknown) => ({
          ok: false,
          errors: [error instanceof Error ? error.message : String(error)],
        })
      );
      if (!cleaned.ok) {
        run.record({
          step: `9 cleanup Compose project ${projectName}`,
          command: `docker cleanup ${projectName}`,
          exit: 1,
          result: "fail",
          note: cleaned.errors.join("; "),
        });
      }
    }
    if (!opts.keep) {
      const scratchClean = await cleanupOwnedScratch({
        identity: scratchIdentity,
        keepReport: true,
      }).catch((error: unknown) => ({
        ok: false as const,
        reason: error instanceof Error ? error.message : String(error),
      }));
      if (!scratchClean.ok) {
        run.record({
          step: "9 cleanup private scratch",
          command: "cleanupOwnedScratch",
          exit: 1,
          result: "fail",
          note: scratchClean.reason,
        });
      }
    }
  }

  const outcome = evaluateQualificationOutcome({
    steps: run.steps,
    requestedVersions: opts.versions,
    completedVersions,
    passedPreflight,
  });
  return await writeReport(
    run,
    scratchIdentity,
    outcome,
    repairAttemptedVersions,
    repairedVersions
  );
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
