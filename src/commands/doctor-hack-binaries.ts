import { constants as fsConstants } from "node:fs";
import { access, lstat, open, realpath, stat } from "node:fs/promises";
import { delimiter, dirname, isAbsolute, join, resolve } from "node:path";
import { resolveExecutingCliPath } from "../daemon/executing-cli.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import { isRecord } from "../lib/guards.ts";
import { HACK_VERSION } from "../lib/hack-version.ts";
import { resolveUserHomeDir } from "../lib/home-dir.ts";
import { exec } from "../lib/shell.ts";

export type DiscoveredHackBinary = {
  readonly path: string;
  readonly realpath: string;
  readonly version: string | null;
  readonly older: boolean;
  readonly current: boolean;
};

export type HackHomeBinMismatch = {
  readonly path: string;
  readonly target: string | null;
  readonly version: string | null;
  readonly dangling: boolean;
};

export type HackBinariesReport = {
  readonly currentVersion: string;
  readonly pathBinaries: readonly DiscoveredHackBinary[];
  readonly olderCount: number;
  readonly hackHomeBinMismatch?: HackHomeBinMismatch;
};

export type McpConfigClient = "cursor" | "claude" | "claude-desktop" | "codex";

export type McpConfigEntryCheck = {
  readonly client: McpConfigClient;
  readonly scope: "user" | "project";
  readonly path: string;
  readonly command: string;
  readonly bare: boolean;
  readonly resolvedPath?: string;
  readonly resolvedVersion?: string | null;
  readonly older?: boolean;
  readonly missing?: boolean;
  readonly notExecutable?: boolean;
};

export type McpConfigReport = {
  readonly entries: readonly McpConfigEntryCheck[];
  readonly bareEntries: readonly string[];
  readonly olderEntries: readonly string[];
};

export type HackBinariesInspection = {
  readonly currentVersion: string;
  readonly currentCliRealpath: string | null;
  readonly userHome: string | null;
  readonly userHomeRealpath: string | null;
  readonly pathEnv: string;
  readonly pathBinaries: readonly (DiscoveredHackBinary & {
    readonly rawPath: string;
    readonly rawRealpath: string;
  })[];
  readonly versionByRealpath: ReadonlyMap<string, string | null>;
  readonly report: HackBinariesReport;
  readonly check: {
    readonly name: "hack binaries";
    readonly status: "ok" | "warn";
    readonly message: string;
    readonly hackBinaries: HackBinariesReport;
  };
};

export type McpConfigCheckResult = {
  readonly name: "mcp config";
  readonly status: "ok" | "warn";
  readonly message: string;
  readonly mcpConfig: McpConfigReport;
};

const VERSION_PROBE_TIMEOUT_MS = 2500;
const MAX_CONCURRENT_PROBES = 4;
const MAX_MCP_CONFIG_BYTES = 1024 * 1024;
const SEMVER_IN_OUTPUT =
  /\bv?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)\b/;
const UNPRINTABLE =
  /[\u0000-\u001f\u007f-\u009f\u2028\u2029\u202a-\u202e\u2066-\u2069]/g;

function sanitizeDisplay(value: string): string {
  return value.replace(
    UNPRINTABLE,
    (char) => `\\u{${(char.codePointAt(0) ?? 0).toString(16)}}`
  );
}

function safeUserHome(): string | null {
  try {
    return resolveUserHomeDir();
  } catch {
    return null;
  }
}

/**
 * Redact user home prefix (both raw and canonical realpath, e.g. macOS
 * `/var` -> `/private/var`) and escape control characters for safe display.
 */
export function formatDoctorBinaryPath(
  path: string,
  home: string | null = safeUserHome(),
  homeRealpath: string | null = null
): string {
  let formatted = path;
  const prefixes = [home, homeRealpath].filter(
    (prefix): prefix is string => Boolean(prefix) && prefix !== "/"
  );
  for (const prefix of prefixes) {
    if (path === prefix) {
      formatted = "~";
      break;
    }
    if (path.startsWith(`${prefix}/`)) {
      formatted = `~${path.slice(prefix.length)}`;
      break;
    }
  }
  return sanitizeDisplay(formatted);
}

/** Parse a semver version from `hack --version` output. */
export function parseHackVersionOutput(stdout: string): string | null {
  for (const rawLine of stdout.split("\n")) {
    const line = rawLine.trim();
    if (!line) {
      continue;
    }
    const match = SEMVER_IN_OUTPUT.exec(line);
    if (match?.[1] && isValidSemver(match[1])) {
      return match[1];
    }
  }
  return null;
}

const STRICT_SEMVER =
  /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;

function isValidSemver(version: string): boolean {
  if (!STRICT_SEMVER.test(version)) {
    return false;
  }
  try {
    return Bun.semver.order(version, version) === 0;
  } catch {
    return false;
  }
}

/** True when `candidate` is strictly older than `current` under semver ordering. */
export function isOlderHackVersion(
  candidate: string | null,
  current: string
): boolean {
  if (!(candidate && isValidSemver(candidate) && isValidSemver(current))) {
    return false;
  }
  return Bun.semver.order(candidate, current) < 0;
}

function cellarVersionFromPath(path: string): string | null {
  const marker = "/Cellar/hack/";
  const idx = path.indexOf(marker);
  if (idx === -1) {
    return null;
  }
  const candidate = path.slice(idx + marker.length).split("/")[0] ?? "";
  return candidate && isValidSemver(candidate) ? candidate : null;
}

export type HackVersionProber = (opts: {
  readonly path: string;
  readonly realpath: string;
  readonly pathEnv?: string;
}) => Promise<string | null>;

async function isSafeToProbeBinary(
  binaryPath: string,
  real: string
): Promise<boolean> {
  const fileInfo = await stat(real).catch(() => null);
  if (!fileInfo?.isFile() || (fileInfo.mode & 0o111) === 0) {
    return false;
  }
  // Never execute a world-writable binary.
  if ((fileInfo.mode & 0o002) !== 0) {
    return false;
  }
  // Refuse binaries living directly inside a non-sticky world-writable directory.
  for (const dir of new Set([dirname(binaryPath), dirname(real)])) {
    const dirInfo = await stat(dir).catch(() => null);
    if (!dirInfo?.isDirectory()) {
      return false;
    }
    if ((dirInfo.mode & 0o002) !== 0 && (dirInfo.mode & 0o1000) === 0) {
      return false;
    }
  }
  return true;
}

async function defaultProbeHackVersion(opts: {
  readonly path: string;
  readonly realpath: string;
  readonly pathEnv: string;
  readonly userHome: string | null;
}): Promise<string | null> {
  if (!(await isSafeToProbeBinary(opts.path, opts.realpath))) {
    return cellarVersionFromPath(opts.realpath);
  }
  // Every Hack release exits early on `--version` before touching HACK_HOME or
  // starting migrations; HACK_DAEMON_AUTOSTART_DISABLE=1 also guards autostart.
  // Execute the vetted original path (not the resolved realpath) so
  // version-manager shims (mise, asdf, Volta) preserve argv[0] and dispatch to
  // `hack` instead of printing the dispatcher's own version.
  const env: Record<string, string> = {
    PATH: opts.pathEnv,
    HACK_DAEMON_AUTOSTART_DISABLE: "1",
    NO_COLOR: "1",
    LC_ALL: "C",
  };
  if (opts.userHome) {
    env.HOME = opts.userHome;
  }
  const result = await exec([opts.path, "--version"], {
    stdin: "ignore",
    env,
    timeoutMs: VERSION_PROBE_TIMEOUT_MS,
  }).catch(() => null);
  if (result && result.exitCode === 0) {
    const parsed = parseHackVersionOutput(result.stdout);
    if (parsed) {
      return parsed;
    }
  }
  return cellarVersionFromPath(opts.realpath);
}

async function resolveBinaryVersion(opts: {
  readonly path: string;
  readonly realpath: string;
  readonly currentCliRealpath: string | null;
  readonly currentVersion: string;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
  readonly pathEnv?: string;
  readonly defaultPathEnv?: string;
}): Promise<string | null> {
  const hasDistinctPath =
    opts.pathEnv !== undefined && opts.pathEnv !== opts.defaultPathEnv;
  const cacheKey = hasDistinctPath
    ? `${opts.realpath}\0PATH=${opts.pathEnv}`
    : opts.realpath;
  if (
    !hasDistinctPath &&
    opts.currentCliRealpath &&
    opts.realpath === opts.currentCliRealpath
  ) {
    opts.cache.set(cacheKey, opts.currentVersion);
    return opts.currentVersion;
  }
  if (opts.cache.has(cacheKey)) {
    return opts.cache.get(cacheKey) ?? null;
  }
  const probed = await opts.probe({
    path: opts.path,
    realpath: opts.realpath,
    ...(opts.pathEnv !== undefined ? { pathEnv: opts.pathEnv } : {}),
  });
  opts.cache.set(cacheKey, probed);
  return probed;
}

function formatBinarySummary(entry: {
  readonly path: string;
  readonly version: string | null;
}): string {
  return `${entry.path} (${entry.version ?? "version unknown"})`;
}

async function mapWithConcurrency<T, R>(
  items: readonly T[],
  limit: number,
  worker: (item: T) => Promise<R>
): Promise<R[]> {
  const results = new Array<R>(items.length);
  let nextIndex = 0;
  const runWorker = async () => {
    while (nextIndex < items.length) {
      const idx = nextIndex;
      nextIndex += 1;
      const item = items[idx];
      if (item !== undefined) {
        results[idx] = await worker(item);
      }
    }
  };
  const count = Math.min(Math.max(1, limit), items.length);
  await Promise.all(Array.from({ length: count }, () => runWorker()));
  return results;
}

async function inspectHackHomeBin(opts: {
  readonly hackHome: string;
  readonly userHome: string | null;
  readonly userHomeRealpath: string | null;
  readonly currentCliRealpath: string | null;
  readonly currentVersion: string;
  readonly firstPathBinary:
    | {
        readonly rawRealpath: string;
        readonly version: string | null;
      }
    | undefined;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<HackHomeBinMismatch | undefined> {
  const hackHomeBinPath = join(opts.hackHome, "bin", "hack");
  const lstatInfo = await lstat(hackHomeBinPath).catch(() => null);
  if (!lstatInfo) {
    return undefined;
  }
  const displayBinPath = formatDoctorBinaryPath(
    hackHomeBinPath,
    opts.userHome,
    opts.userHomeRealpath
  );
  const resolved = await realpath(hackHomeBinPath).catch(() => null);
  if (!resolved) {
    return {
      path: displayBinPath,
      target: null,
      version: null,
      dangling: true,
    };
  }
  const statInfo = await stat(resolved).catch(() => null);
  if (!statInfo?.isFile() || (statInfo.mode & 0o111) === 0) {
    return {
      path: displayBinPath,
      target: formatDoctorBinaryPath(
        resolved,
        opts.userHome,
        opts.userHomeRealpath
      ),
      version: null,
      dangling: false,
    };
  }
  const version = await resolveBinaryVersion({
    path: hackHomeBinPath,
    realpath: resolved,
    currentCliRealpath: opts.currentCliRealpath,
    currentVersion: opts.currentVersion,
    cache: opts.cache,
    probe: opts.probe,
  });
  const targetDisplay = formatDoctorBinaryPath(
    resolved,
    opts.userHome,
    opts.userHomeRealpath
  );
  if (opts.currentCliRealpath !== null) {
    if (resolved !== opts.currentCliRealpath) {
      return {
        path: displayBinPath,
        target: targetDisplay,
        version,
        dangling: false,
      };
    }
    return undefined;
  }
  // Source invocation (`bun index.ts`): compare against the first PATH binary
  // when it matches the current version, or flag any version mismatch.
  const versionMismatch = version !== null && version !== opts.currentVersion;
  const targetDiffersFromCurrentPath =
    opts.firstPathBinary !== undefined &&
    opts.firstPathBinary.version === opts.currentVersion &&
    resolved !== opts.firstPathBinary.rawRealpath;
  if (versionMismatch || targetDiffersFromCurrentPath) {
    return {
      path: displayBinPath,
      target: targetDisplay,
      version,
      dangling: false,
    };
  }
  return undefined;
}

type DiscoveredPathHackBinary = DiscoveredHackBinary & {
  readonly rawPath: string;
  readonly rawRealpath: string;
};

async function discoverPathHackBinaries(opts: {
  readonly pathEnv: string;
  readonly userHome: string | null;
  readonly userHomeRealpath: string | null;
  readonly currentCliRealpath: string | null;
  readonly currentVersion: string;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<DiscoveredPathHackBinary[]> {
  const directories = opts.pathEnv.split(delimiter).filter(isAbsolute);
  const seenRealpaths = new Set<string>();
  const candidates: {
    readonly candidate: string;
    readonly resolved: string;
  }[] = [];

  // Deduplicating and caching by realpath assumes every discovered entry here
  // is invoked under the `hack` basename (so symlinks pointing at the same
  // version-manager dispatcher all dispatch to `hack`).
  for (const dir of directories) {
    const candidate = join(dir, "hack");
    const info = await stat(candidate).catch(() => null);
    if (!info?.isFile() || (info.mode & 0o111) === 0) {
      continue;
    }
    const resolved = await realpath(candidate).catch(() => null);
    if (!resolved || seenRealpaths.has(resolved)) {
      continue;
    }
    seenRealpaths.add(resolved);
    candidates.push({ candidate, resolved });
  }

  return await mapWithConcurrency(
    candidates,
    MAX_CONCURRENT_PROBES,
    async ({ candidate, resolved }) => {
      const version = await resolveBinaryVersion({
        path: candidate,
        realpath: resolved,
        currentCliRealpath: opts.currentCliRealpath,
        currentVersion: opts.currentVersion,
        cache: opts.cache,
        probe: opts.probe,
      });
      const older = isOlderHackVersion(version, opts.currentVersion);
      const current =
        opts.currentCliRealpath !== null
          ? resolved === opts.currentCliRealpath
          : version === opts.currentVersion;
      return {
        rawPath: candidate,
        rawRealpath: resolved,
        path: formatDoctorBinaryPath(
          candidate,
          opts.userHome,
          opts.userHomeRealpath
        ),
        realpath: formatDoctorBinaryPath(
          resolved,
          opts.userHome,
          opts.userHomeRealpath
        ),
        version,
        older,
        current,
      };
    }
  );
}

function buildHackBinariesCheckOutcome(opts: {
  readonly currentVersion: string;
  readonly pathBinaries: readonly DiscoveredPathHackBinary[];
  readonly hackHomeBinMismatch: HackHomeBinMismatch | undefined;
}): {
  readonly report: HackBinariesReport;
  readonly check: HackBinariesInspection["check"];
} {
  const olderBinaries = opts.pathBinaries.filter((item) => item.older);
  const firstBinary = opts.pathBinaries[0];
  const firstShadowedDifferent =
    firstBinary !== undefined &&
    !firstBinary.current &&
    firstBinary.version !== null &&
    firstBinary.version !== opts.currentVersion;

  const publicPathBinaries: readonly DiscoveredHackBinary[] =
    opts.pathBinaries.map(
      ({ path, realpath: real, version, older, current }) => ({
        path,
        realpath: real,
        version,
        older,
        current,
      })
    );

  const report: HackBinariesReport = {
    currentVersion: opts.currentVersion,
    pathBinaries: publicPathBinaries,
    olderCount: olderBinaries.length,
    ...(opts.hackHomeBinMismatch
      ? { hackHomeBinMismatch: opts.hackHomeBinMismatch }
      : {}),
  };

  const inventory =
    publicPathBinaries.length > 0
      ? publicPathBinaries.map(formatBinarySummary).join(", ")
      : "none";

  const warnings: string[] = [];
  if (olderBinaries.length > 0) {
    const olderList = olderBinaries.map(formatBinarySummary).join(", ");
    warnings.push(
      `Older hack ${olderBinaries.length === 1 ? "binary" : "binaries"} on PATH: ${olderList} (current is ${opts.currentVersion}). Remove or unlink older installs so shells and MCP clients cannot run them.`
    );
  } else if (firstShadowedDifferent && firstBinary) {
    warnings.push(
      `First hack on PATH is ${formatBinarySummary(firstBinary)}, which differs from running Hack ${opts.currentVersion}.`
    );
  }
  if (opts.hackHomeBinMismatch) {
    if (opts.hackHomeBinMismatch.dangling) {
      warnings.push(
        `${opts.hackHomeBinMismatch.path} is a dangling symlink (does not point to the running Hack ${opts.currentVersion} install).`
      );
    } else {
      const targetVersion = opts.hackHomeBinMismatch.version
        ? ` (${opts.hackHomeBinMismatch.version})`
        : "";
      warnings.push(
        `${opts.hackHomeBinMismatch.path} points to ${opts.hackHomeBinMismatch.target}${targetVersion} instead of the running Hack ${opts.currentVersion} install.`
      );
    }
  }

  const problem = warnings.length > 0;
  const message = problem
    ? `${warnings.join(" ")} PATH: ${inventory}.`
    : `Hack ${opts.currentVersion}; PATH: ${inventory}.`;

  return {
    report,
    check: {
      name: "hack binaries",
      status: problem ? "warn" : "ok",
      message,
      hackBinaries: report,
    },
  };
}

/**
 * Inspect every `hack` binary on `PATH` (in PATH order, collapsing symlinks to
 * the same realpath) plus `<hack-home>/bin/hack`, probing versions and flagging
 * older binaries or a hack-home `bin/hack` pointing to a different install
 * (HACK-3246).
 *
 * Unlike `installPathCheck` (used by `--install-checks`), this check probes
 * vetted non-world-writable binaries on `PATH` by running `<realpath> --version`
 * with a short timeout and `HACK_DAEMON_AUTOSTART_DISABLE=1`.
 */
export async function inspectHackBinaries(
  opts: {
    readonly path?: string;
    readonly hackHome?: string;
    readonly userHome?: string | null;
    readonly currentVersion?: string;
    readonly currentCliPath?: string | null;
    readonly probeVersion?: HackVersionProber;
  } = {}
): Promise<HackBinariesInspection> {
  const pathEnv = opts.path ?? process.env.PATH ?? "";
  const userHome = opts.userHome === undefined ? safeUserHome() : opts.userHome;
  const userHomeRealpath = userHome
    ? await realpath(userHome).catch(() => null)
    : null;
  const hackHome = opts.hackHome ?? resolveGlobalHackDir();
  const currentVersion = opts.currentVersion ?? HACK_VERSION;
  const rawCurrentCli =
    opts.currentCliPath === undefined
      ? resolveExecutingCliPath()
      : opts.currentCliPath;
  const currentCliRealpath = rawCurrentCli
    ? await realpath(rawCurrentCli).catch(() => resolve(rawCurrentCli))
    : null;
  const probe: HackVersionProber =
    opts.probeVersion ??
    ((probeOpts) =>
      defaultProbeHackVersion({
        ...probeOpts,
        pathEnv,
        userHome,
      }));
  const cache = new Map<string, string | null>();
  if (currentCliRealpath) {
    cache.set(currentCliRealpath, currentVersion);
  }

  const pathBinaries = await discoverPathHackBinaries({
    pathEnv,
    userHome,
    userHomeRealpath,
    currentCliRealpath,
    currentVersion,
    cache,
    probe,
  });

  const hackHomeBinMismatch = await inspectHackHomeBin({
    hackHome,
    userHome,
    userHomeRealpath,
    currentCliRealpath,
    currentVersion,
    firstPathBinary: pathBinaries[0],
    cache,
    probe,
  });

  const { report, check } = buildHackBinariesCheckOutcome({
    currentVersion,
    pathBinaries,
    hackHomeBinMismatch,
  });

  return {
    currentVersion,
    currentCliRealpath,
    userHome,
    userHomeRealpath,
    pathEnv,
    pathBinaries,
    versionByRealpath: cache,
    report,
    check,
  };
}

type McpConfigTarget = {
  readonly client: McpConfigClient;
  readonly scope: "user" | "project";
  readonly format: "json" | "toml";
  readonly path: string;
  /** False for repository-controlled files so `hack doctor` never executes repo-supplied commands. */
  readonly allowProbe: boolean;
  /** Inspect Claude Code's per-project `projects["<abs path>"].mcpServers` map in `~/.claude.json`. */
  readonly claudeProjects?: boolean;
};

function knownMcpConfigTargets(opts: {
  readonly userHome: string | null;
  readonly projectRoot: string | null;
  readonly platform: NodeJS.Platform;
}): readonly McpConfigTarget[] {
  const targets: McpConfigTarget[] = [];
  if (opts.userHome) {
    targets.push(
      {
        client: "cursor",
        scope: "user",
        format: "json",
        path: resolve(opts.userHome, ".cursor", "mcp.json"),
        allowProbe: true,
      },
      {
        client: "claude",
        scope: "user",
        format: "json",
        path: resolve(opts.userHome, ".claude.json"),
        allowProbe: true,
        claudeProjects: true,
      },
      {
        client: "claude-desktop",
        scope: "user",
        format: "json",
        path:
          opts.platform === "darwin"
            ? resolve(
                opts.userHome,
                "Library",
                "Application Support",
                "Claude",
                "claude_desktop_config.json"
              )
            : resolve(
                opts.userHome,
                ".config",
                "Claude",
                "claude_desktop_config.json"
              ),
        allowProbe: true,
      },
      {
        client: "codex",
        scope: "user",
        format: "toml",
        path: resolve(opts.userHome, ".codex", "config.toml"),
        allowProbe: true,
      }
    );
  }
  if (opts.projectRoot) {
    targets.push(
      {
        client: "cursor",
        scope: "project",
        format: "json",
        path: resolve(opts.projectRoot, ".cursor", "mcp.json"),
        allowProbe: false,
      },
      {
        client: "claude",
        scope: "project",
        format: "json",
        path: resolve(opts.projectRoot, ".mcp.json"),
        allowProbe: false,
      },
      {
        client: "codex",
        scope: "project",
        format: "toml",
        path: resolve(opts.projectRoot, ".codex", "config.toml"),
        allowProbe: false,
      }
    );
  }
  return targets;
}

async function readBoundedTextFile(path: string): Promise<string | null> {
  const flags = fsConstants.O_RDONLY | (fsConstants.O_NONBLOCK ?? 0);
  let handle: Awaited<ReturnType<typeof open>> | null = null;
  try {
    handle = await open(path, flags);
    const info = await handle.stat();
    if (!info.isFile() || info.size > MAX_MCP_CONFIG_BYTES) {
      return null;
    }
    const chunks: Buffer[] = [];
    let total = 0;
    const chunk = Buffer.alloc(16_384);
    for (;;) {
      const { bytesRead } = await handle.read(chunk, 0, chunk.length, null);
      if (bytesRead === 0) {
        break;
      }
      total += bytesRead;
      if (total > MAX_MCP_CONFIG_BYTES) {
        return null;
      }
      chunks.push(Buffer.from(chunk.subarray(0, bytesRead)));
    }
    if (total === 0) {
      return null;
    }
    return Buffer.concat(chunks, total).toString("utf8");
  } catch {
    return null;
  } finally {
    await handle?.close().catch(() => undefined);
  }
}

type ExtractedMcpCommand = {
  readonly command: string;
  readonly bare: boolean;
  readonly pathOverride?: string;
};

type ExtractedScopedMcpCommand = ExtractedMcpCommand & {
  readonly scope: "user" | "project";
  readonly pathSuffix?: string;
};

function buildExtractedMcpCommand(
  command: string,
  pathOverride: string | undefined
): ExtractedMcpCommand {
  return {
    command,
    bare: command === "hack",
    ...(pathOverride !== undefined ? { pathOverride } : {}),
  };
}

function isEnvOptionWithArg(arg: string): boolean {
  return arg === "-u" || arg === "-C" || arg === "-S";
}

function resolveEnvWrappedCommand(args: unknown): {
  readonly command: string;
  readonly pathOverride?: string;
} | null {
  if (!Array.isArray(args)) {
    return null;
  }
  let skipNext = false;
  let pathOverride: string | undefined;
  for (const raw of args) {
    if (typeof raw !== "string") {
      return null;
    }
    if (skipNext) {
      skipNext = false;
      continue;
    }
    if (isEnvOptionWithArg(raw)) {
      skipNext = true;
      continue;
    }
    if (raw === "--" || raw.startsWith("-")) {
      continue;
    }
    if (raw.includes("=")) {
      pathOverride = raw.startsWith("PATH=")
        ? raw.slice("PATH=".length)
        : pathOverride;
      continue;
    }
    const trimmed = raw.trim();
    return trimmed.length > 0
      ? {
          command: trimmed,
          ...(pathOverride !== undefined ? { pathOverride } : {}),
        }
      : null;
  }
  return null;
}

function readServerEnvString(
  entry: Record<string, unknown>,
  key: string
): string | undefined {
  if (!isRecord(entry.env)) {
    return undefined;
  }
  const value = entry.env[key];
  return typeof value === "string" ? value : undefined;
}

function extractCommandFromServerEntry(
  entry: unknown
): ExtractedMcpCommand | null {
  if (!isRecord(entry)) {
    return null;
  }
  const envPath = readServerEnvString(entry, "PATH");
  // `hack mcp install --bundle` invokes an adapter binary and pins the CLI in env.HACK_MCP_COMMAND.
  const pinned = readServerEnvString(entry, "HACK_MCP_COMMAND")?.trim();
  if (pinned) {
    return buildExtractedMcpCommand(pinned, envPath);
  }
  if (typeof entry.command !== "string") {
    return null;
  }
  const command = entry.command.trim();
  if (command.length === 0) {
    return null;
  }
  if (command === "hack") {
    return buildExtractedMcpCommand("hack", envPath);
  }
  if (command === "env" || command.endsWith("/env")) {
    const wrapped = resolveEnvWrappedCommand(entry.args);
    if (wrapped) {
      return buildExtractedMcpCommand(
        wrapped.command,
        wrapped.pathOverride ?? envPath
      );
    }
  }
  return buildExtractedMcpCommand(command, envPath);
}

function extractClaudeProjectCommand(opts: {
  readonly parsed: Record<string, unknown>;
  readonly projectRootKeys: readonly string[];
}): ExtractedScopedMcpCommand | null {
  if (!isRecord(opts.parsed.projects)) {
    return null;
  }
  for (const key of opts.projectRootKeys) {
    const projectEntry = opts.parsed.projects[key];
    if (!(isRecord(projectEntry) && isRecord(projectEntry.mcpServers))) {
      continue;
    }
    const found = extractCommandFromServerEntry(projectEntry.mcpServers.hack);
    if (found) {
      return { ...found, scope: "project", pathSuffix: " (project)" };
    }
  }
  return null;
}

function extractHackMcpCommands(opts: {
  readonly target: McpConfigTarget;
  readonly text: string;
  readonly projectRootKeys: readonly string[];
}): readonly ExtractedScopedMcpCommand[] {
  try {
    if (opts.target.format === "json") {
      const parsed: unknown = JSON.parse(opts.text);
      if (!isRecord(parsed)) {
        return [];
      }
      const results: ExtractedScopedMcpCommand[] = [];
      if (isRecord(parsed.mcpServers)) {
        const topLevel = extractCommandFromServerEntry(parsed.mcpServers.hack);
        if (topLevel) {
          results.push({ ...topLevel, scope: opts.target.scope });
        }
      }
      if (opts.target.claudeProjects && opts.projectRootKeys.length > 0) {
        const projectLevel = extractClaudeProjectCommand({
          parsed,
          projectRootKeys: opts.projectRootKeys,
        });
        if (projectLevel) {
          results.push(projectLevel);
        }
      }
      return results;
    }
    const parsed: unknown = Bun.TOML.parse(opts.text);
    if (!(isRecord(parsed) && isRecord(parsed.mcp_servers))) {
      return [];
    }
    const found = extractCommandFromServerEntry(parsed.mcp_servers.hack);
    return found ? [{ ...found, scope: opts.target.scope }] : [];
  } catch {
    return [];
  }
}

function expandHomePrefix(command: string, userHome: string | null): string {
  if (userHome && command.startsWith("~/")) {
    return resolve(userHome, command.slice(2));
  }
  return command;
}

async function resolveMcpBinaryVersion(opts: {
  readonly allowProbe: boolean;
  readonly path: string;
  readonly resolved: string;
  readonly pathOverride?: string;
  readonly binaries: HackBinariesInspection;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<string | null> {
  // Never execute binaries specified by repository-controlled project configs;
  // reuse cached PATH/hack-home versions (only when PATH matches) or pure Cellar path parsing.
  if (opts.allowProbe) {
    return await resolveBinaryVersion({
      path: opts.path,
      realpath: opts.resolved,
      currentCliRealpath: opts.binaries.currentCliRealpath,
      currentVersion: opts.binaries.currentVersion,
      cache: opts.cache,
      probe: opts.probe,
      ...(opts.pathOverride !== undefined
        ? { pathEnv: opts.pathOverride }
        : {}),
      defaultPathEnv: opts.binaries.pathEnv,
    });
  }
  const hasDistinctPath =
    opts.pathOverride !== undefined &&
    opts.pathOverride !== opts.binaries.pathEnv;
  if (!hasDistinctPath && opts.cache.has(opts.resolved)) {
    return opts.cache.get(opts.resolved) ?? null;
  }
  return cellarVersionFromPath(opts.resolved);
}

async function isExecutableRegularFile(targetPath: string): Promise<boolean> {
  const info = await stat(targetPath).catch(() => null);
  if (!info?.isFile() || (info.mode & 0o111) === 0) {
    return false;
  }
  try {
    await access(targetPath, fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}

async function resolveFirstHackOnOverridePath(opts: {
  readonly pathOverride: string;
  readonly allowProbe: boolean;
  readonly binaries: HackBinariesInspection;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<{
  readonly resolvedPath: string;
  readonly resolvedVersion: string | null;
  readonly older: boolean;
} | null> {
  const { userHome, userHomeRealpath } = opts.binaries;
  const directories = opts.pathOverride.split(delimiter).filter(isAbsolute);
  for (const dir of directories) {
    const candidate = join(dir, "hack");
    if (!(await isExecutableRegularFile(candidate))) {
      continue;
    }
    const resolved = await realpath(candidate).catch(() => null);
    if (!resolved) {
      continue;
    }
    const version = await resolveMcpBinaryVersion({
      allowProbe: opts.allowProbe,
      path: candidate,
      resolved,
      pathOverride: opts.pathOverride,
      binaries: opts.binaries,
      cache: opts.cache,
      probe: opts.probe,
    });
    return {
      resolvedPath: formatDoctorBinaryPath(
        candidate,
        userHome,
        userHomeRealpath
      ),
      resolvedVersion: version,
      older: isOlderHackVersion(version, opts.binaries.currentVersion),
    };
  }
  return null;
}

type EvaluatedMcpCommandEntry = {
  readonly entry: McpConfigEntryCheck;
  readonly hasPathOverride: boolean;
};

async function evaluateMcpCommandEntry(opts: {
  readonly target: McpConfigTarget;
  readonly extracted: ExtractedScopedMcpCommand;
  readonly binaries: HackBinariesInspection;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<EvaluatedMcpCommandEntry> {
  const { userHome, userHomeRealpath } = opts.binaries;
  const displayConfigPath = `${formatDoctorBinaryPath(
    opts.target.path,
    userHome,
    userHomeRealpath
  )}${opts.extracted.pathSuffix ?? ""}`;
  const firstPathBinary = opts.binaries.pathBinaries[0];
  if (opts.extracted.bare) {
    if (opts.extracted.pathOverride !== undefined) {
      const overridden = await resolveFirstHackOnOverridePath({
        pathOverride: opts.extracted.pathOverride,
        allowProbe: opts.target.allowProbe,
        binaries: opts.binaries,
        cache: opts.cache,
        probe: opts.probe,
      });
      if (!overridden) {
        return {
          hasPathOverride: true,
          entry: {
            client: opts.target.client,
            scope: opts.extracted.scope,
            path: displayConfigPath,
            command: "hack",
            bare: true,
            missing: true,
          },
        };
      }
      return {
        hasPathOverride: true,
        entry: {
          client: opts.target.client,
          scope: opts.extracted.scope,
          path: displayConfigPath,
          command: "hack",
          bare: true,
          resolvedPath: overridden.resolvedPath,
          resolvedVersion: overridden.resolvedVersion,
          older: overridden.older,
        },
      };
    }
    return {
      hasPathOverride: false,
      entry: {
        client: opts.target.client,
        scope: opts.extracted.scope,
        path: displayConfigPath,
        command: "hack",
        bare: true,
        ...(firstPathBinary
          ? {
              resolvedPath: firstPathBinary.path,
              resolvedVersion: firstPathBinary.version,
              older: firstPathBinary.older,
            }
          : {}),
      },
    };
  }
  const expanded = expandHomePrefix(opts.extracted.command, userHome);
  if (!isAbsolute(expanded)) {
    return {
      hasPathOverride: false,
      entry: {
        client: opts.target.client,
        scope: opts.extracted.scope,
        path: displayConfigPath,
        command: sanitizeDisplay(opts.extracted.command),
        bare: false,
      },
    };
  }
  const resolved = await realpath(expanded).catch(() => null);
  if (!resolved) {
    return {
      hasPathOverride: false,
      entry: {
        client: opts.target.client,
        scope: opts.extracted.scope,
        path: displayConfigPath,
        command: formatDoctorBinaryPath(expanded, userHome, userHomeRealpath),
        bare: false,
        missing: true,
      },
    };
  }
  if (!(await isExecutableRegularFile(resolved))) {
    return {
      hasPathOverride: false,
      entry: {
        client: opts.target.client,
        scope: opts.extracted.scope,
        path: displayConfigPath,
        command: formatDoctorBinaryPath(expanded, userHome, userHomeRealpath),
        bare: false,
        resolvedPath: formatDoctorBinaryPath(
          resolved,
          userHome,
          userHomeRealpath
        ),
        notExecutable: true,
      },
    };
  }
  const version = await resolveMcpBinaryVersion({
    allowProbe: opts.target.allowProbe,
    path: expanded,
    resolved,
    ...(opts.extracted.pathOverride !== undefined
      ? { pathOverride: opts.extracted.pathOverride }
      : {}),
    binaries: opts.binaries,
    cache: opts.cache,
    probe: opts.probe,
  });
  return {
    hasPathOverride: false,
    entry: {
      client: opts.target.client,
      scope: opts.extracted.scope,
      path: displayConfigPath,
      command: formatDoctorBinaryPath(expanded, userHome, userHomeRealpath),
      bare: false,
      resolvedPath: formatDoctorBinaryPath(
        resolved,
        userHome,
        userHomeRealpath
      ),
      resolvedVersion: version,
      older: isOlderHackVersion(version, opts.binaries.currentVersion),
    },
  };
}

async function inspectMcpConfigTarget(opts: {
  readonly target: McpConfigTarget;
  readonly projectRootKeys: readonly string[];
  readonly binaries: HackBinariesInspection;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<EvaluatedMcpCommandEntry[]> {
  const text = await readBoundedTextFile(opts.target.path);
  if (!text) {
    return [];
  }
  const extractedList = extractHackMcpCommands({
    target: opts.target,
    text,
    projectRootKeys: opts.projectRootKeys,
  });
  const entries: EvaluatedMcpCommandEntry[] = [];
  for (const extracted of extractedList) {
    entries.push(
      await evaluateMcpCommandEntry({
        target: opts.target,
        extracted,
        binaries: opts.binaries,
        cache: opts.cache,
        probe: opts.probe,
      })
    );
  }
  return entries;
}

function formatMcpConfigCheckOutcome(opts: {
  readonly evaluatedEntries: readonly EvaluatedMcpCommandEntry[];
  readonly binaries: HackBinariesInspection;
}): McpConfigCheckResult {
  const entries = opts.evaluatedEntries.map((item) => item.entry);
  const bareEntries = entries
    .filter((entry) => entry.bare)
    .map((entry) => entry.path);
  const bareAmbientEntries = opts.evaluatedEntries
    .filter((item) => item.entry.bare && !item.hasPathOverride)
    .map((item) => item.entry.path);
  const olderEntries = entries
    .filter((entry) => entry.older === true)
    .map((entry) => entry.path);
  const missingEntries = entries.filter((entry) => entry.missing === true);
  const notExecutableEntries = entries.filter(
    (entry) => entry.notExecutable === true
  );

  const report: McpConfigReport = {
    entries,
    bareEntries,
    olderEntries,
  };

  if (entries.length === 0) {
    return {
      name: "mcp config",
      status: "ok",
      message: "No known MCP configs define a hack server.",
      mcpConfig: report,
    };
  }

  const warnings: string[] = [];
  const explicitOlder = opts.evaluatedEntries
    .filter(
      (item) =>
        item.entry.older === true && (!item.entry.bare || item.hasPathOverride)
    )
    .map((item) => item.entry);
  if (explicitOlder.length > 0) {
    const desc = explicitOlder
      .map((entry) => {
        const target = entry.bare
          ? (entry.resolvedPath ?? entry.command)
          : entry.command;
        return `${entry.path} -> ${target} (${entry.resolvedVersion ?? "version unknown"})`;
      })
      .join(", ");
    warnings.push(
      `MCP config points to older hack: ${desc} (current is ${opts.binaries.currentVersion}).`
    );
  }
  if (missingEntries.length > 0) {
    const desc = missingEntries
      .map((entry) => `${entry.path} -> ${entry.command}`)
      .join(", ");
    warnings.push(`MCP config points to a missing hack binary: ${desc}.`);
  }
  if (notExecutableEntries.length > 0) {
    const desc = notExecutableEntries
      .map((entry) => `${entry.path} -> ${entry.command}`)
      .join(", ");
    warnings.push(
      `MCP config points to a non-executable hack target: ${desc}.`
    );
  }

  const firstPathBinary = opts.binaries.pathBinaries[0];
  const bareAtRisk =
    bareAmbientEntries.length > 0 &&
    (opts.binaries.report.olderCount > 0 ||
      opts.binaries.report.pathBinaries.length !== 1 ||
      opts.binaries.report.hackHomeBinMismatch !== undefined ||
      (firstPathBinary !== undefined &&
        !firstPathBinary.current &&
        firstPathBinary.version !== opts.binaries.currentVersion));

  if (bareAtRisk) {
    if (opts.binaries.report.pathBinaries.length === 0) {
      warnings.push(
        `MCP config uses bare 'hack' (${bareAmbientEntries.join(", ")}), but no hack binary was found on PATH. Pin an absolute hack path in the MCP config or add hack to PATH.`
      );
    } else {
      const olderNote =
        opts.binaries.report.olderCount > 0
          ? ` Older hack on PATH: ${opts.binaries.report.pathBinaries
              .filter((item) => item.older)
              .map(formatBinarySummary)
              .join(", ")} (current is ${opts.binaries.currentVersion}).`
          : "";
      warnings.push(
        `MCP config uses bare 'hack' (${bareAmbientEntries.join(", ")}), which depends on the client's PATH and may launch the wrong binary.${olderNote} Pin an absolute hack path in the MCP config or remove older hack binaries.`
      );
    }
  }

  if (warnings.length > 0) {
    return {
      name: "mcp config",
      status: "warn",
      message: warnings.join(" "),
      mcpConfig: report,
    };
  }

  const summary = entries
    .map((entry) =>
      entry.bare
        ? `${entry.path} (bare 'hack' -> ${entry.resolvedPath ?? "PATH"}${entry.resolvedVersion ? ` ${entry.resolvedVersion}` : ""})`
        : `${entry.path} (${entry.command})`
    )
    .join(", ");
  return {
    name: "mcp config",
    status: "ok",
    message: `MCP configs checked: ${summary}.`,
    mcpConfig: report,
  };
}

/**
 * Inspect known MCP client configs (Cursor, Claude Code, Claude Desktop, Codex)
 * for bare `hack` launches or explicit paths pointing to an older or missing
 * `hack` binary (HACK-3246).
 */
export async function checkMcpHackConfigs(opts: {
  readonly binaries: HackBinariesInspection;
  readonly projectRoot?: string | null;
  readonly platform?: NodeJS.Platform;
  readonly probeVersion?: HackVersionProber;
}): Promise<McpConfigCheckResult> {
  const projectRoot = opts.projectRoot ?? null;
  const projectRootKeys: string[] = [];
  if (projectRoot) {
    projectRootKeys.push(projectRoot);
    const projectRootReal = await realpath(projectRoot).catch(() => null);
    if (projectRootReal && projectRootReal !== projectRoot) {
      projectRootKeys.push(projectRootReal);
    }
  }

  const targets = knownMcpConfigTargets({
    userHome: opts.binaries.userHome,
    projectRoot,
    platform: opts.platform ?? process.platform,
  });
  const cache = new Map(opts.binaries.versionByRealpath);
  const probe: HackVersionProber =
    opts.probeVersion ??
    ((probeOpts) =>
      defaultProbeHackVersion({
        ...probeOpts,
        pathEnv: probeOpts.pathEnv ?? opts.binaries.pathEnv,
        userHome: opts.binaries.userHome,
      }));

  const grouped = await mapWithConcurrency(
    targets,
    MAX_CONCURRENT_PROBES,
    (target) =>
      inspectMcpConfigTarget({
        target,
        projectRootKeys,
        binaries: opts.binaries,
        cache,
        probe,
      })
  );
  const evaluatedEntries = grouped.flat();
  return formatMcpConfigCheckOutcome({
    evaluatedEntries,
    binaries: opts.binaries,
  });
}
