import { constants as fsConstants } from "node:fs";
import { lstat, open, realpath, stat } from "node:fs/promises";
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

/** Redact user home prefix and escape control characters for safe display. */
export function formatDoctorBinaryPath(
  path: string,
  home: string | null = safeUserHome()
): string {
  let formatted = path;
  if (home && home !== "/") {
    if (path === home) {
      formatted = "~";
    } else if (path.startsWith(`${home}/`)) {
      formatted = `~${path.slice(home.length)}`;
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
}): Promise<string | null> {
  if (opts.currentCliRealpath && opts.realpath === opts.currentCliRealpath) {
    opts.cache.set(opts.realpath, opts.currentVersion);
    return opts.currentVersion;
  }
  if (opts.cache.has(opts.realpath)) {
    return opts.cache.get(opts.realpath) ?? null;
  }
  const probed = await opts.probe({ path: opts.path, realpath: opts.realpath });
  opts.cache.set(opts.realpath, probed);
  return probed;
}

function formatBinarySummary(entry: {
  readonly path: string;
  readonly version: string | null;
}): string {
  return `${entry.path} (${entry.version ?? "version unknown"})`;
}

async function inspectHackHomeBin(opts: {
  readonly hackHome: string;
  readonly userHome: string | null;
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
  const displayBinPath = formatDoctorBinaryPath(hackHomeBinPath, opts.userHome);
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
      target: formatDoctorBinaryPath(resolved, opts.userHome),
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
  const targetDisplay = formatDoctorBinaryPath(resolved, opts.userHome);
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
  readonly currentCliRealpath: string | null;
  readonly currentVersion: string;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<DiscoveredPathHackBinary[]> {
  const directories = opts.pathEnv.split(delimiter).filter(isAbsolute);
  const seenRealpaths = new Set<string>();
  const pathBinaries: DiscoveredPathHackBinary[] = [];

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
    pathBinaries.push({
      rawPath: candidate,
      rawRealpath: resolved,
      path: formatDoctorBinaryPath(candidate, opts.userHome),
      realpath: formatDoctorBinaryPath(resolved, opts.userHome),
      version,
      older,
      current,
    });
  }
  return pathBinaries;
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
    currentCliRealpath,
    currentVersion,
    cache,
    probe,
  });

  const hackHomeBinMismatch = await inspectHackHomeBin({
    hackHome,
    userHome,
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
      },
      {
        client: "claude",
        scope: "user",
        format: "json",
        path: resolve(opts.userHome, ".claude.json"),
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
      },
      {
        client: "codex",
        scope: "user",
        format: "toml",
        path: resolve(opts.userHome, ".codex", "config.toml"),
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
      },
      {
        client: "claude",
        scope: "project",
        format: "json",
        path: resolve(opts.projectRoot, ".mcp.json"),
      },
      {
        client: "codex",
        scope: "project",
        format: "toml",
        path: resolve(opts.projectRoot, ".codex", "config.toml"),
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
};

function resolveEnvWrappedCommand(args: unknown): string | null {
  if (!Array.isArray(args)) {
    return null;
  }
  let skipNext = false;
  for (const raw of args) {
    if (typeof raw !== "string") {
      return null;
    }
    if (skipNext) {
      skipNext = false;
      continue;
    }
    if (raw === "--") {
      continue;
    }
    if (raw === "-u" || raw === "-C" || raw === "-S") {
      skipNext = true;
      continue;
    }
    if (raw.startsWith("-") || raw.includes("=")) {
      continue;
    }
    const trimmed = raw.trim();
    return trimmed.length > 0 ? trimmed : null;
  }
  return null;
}

function extractCommandFromServerEntry(
  entry: unknown
): ExtractedMcpCommand | null {
  if (!isRecord(entry)) {
    return null;
  }
  // `hack mcp install --bundle` invokes an adapter binary and pins the CLI in env.HACK_MCP_COMMAND.
  if (isRecord(entry.env) && typeof entry.env.HACK_MCP_COMMAND === "string") {
    const pinned = entry.env.HACK_MCP_COMMAND.trim();
    if (pinned.length > 0) {
      return { command: pinned, bare: pinned === "hack" };
    }
  }
  if (typeof entry.command !== "string") {
    return null;
  }
  const command = entry.command.trim();
  if (command.length === 0) {
    return null;
  }
  if (command === "hack") {
    return { command: "hack", bare: true };
  }
  if (command === "env" || command.endsWith("/env")) {
    const wrapped = resolveEnvWrappedCommand(entry.args);
    if (wrapped) {
      return { command: wrapped, bare: wrapped === "hack" };
    }
  }
  return { command, bare: false };
}

function extractHackMcpCommand(opts: {
  readonly format: "json" | "toml";
  readonly text: string;
}): ExtractedMcpCommand | null {
  try {
    if (opts.format === "json") {
      const parsed: unknown = JSON.parse(opts.text);
      if (!(isRecord(parsed) && isRecord(parsed.mcpServers))) {
        return null;
      }
      return extractCommandFromServerEntry(parsed.mcpServers.hack);
    }
    const parsed: unknown = Bun.TOML.parse(opts.text);
    if (!(isRecord(parsed) && isRecord(parsed.mcp_servers))) {
      return null;
    }
    return extractCommandFromServerEntry(parsed.mcp_servers.hack);
  } catch {
    return null;
  }
}

function expandHomePrefix(command: string, userHome: string | null): string {
  if (userHome && command.startsWith("~/")) {
    return resolve(userHome, command.slice(2));
  }
  return command;
}

async function inspectMcpConfigTarget(opts: {
  readonly target: McpConfigTarget;
  readonly binaries: HackBinariesInspection;
  readonly cache: Map<string, string | null>;
  readonly probe: HackVersionProber;
}): Promise<McpConfigEntryCheck | null> {
  const text = await readBoundedTextFile(opts.target.path);
  if (!text) {
    return null;
  }
  const extracted = extractHackMcpCommand({ format: opts.target.format, text });
  if (!extracted) {
    return null;
  }
  const userHome = opts.binaries.userHome;
  const displayConfigPath = formatDoctorBinaryPath(opts.target.path, userHome);
  const firstPathBinary = opts.binaries.pathBinaries[0];
  if (extracted.bare) {
    return {
      client: opts.target.client,
      scope: opts.target.scope,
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
    };
  }
  const expanded = expandHomePrefix(extracted.command, userHome);
  if (!isAbsolute(expanded)) {
    return {
      client: opts.target.client,
      scope: opts.target.scope,
      path: displayConfigPath,
      command: sanitizeDisplay(extracted.command),
      bare: false,
    };
  }
  const resolved = await realpath(expanded).catch(() => null);
  if (!resolved) {
    return {
      client: opts.target.client,
      scope: opts.target.scope,
      path: displayConfigPath,
      command: formatDoctorBinaryPath(expanded, userHome),
      bare: false,
      missing: true,
    };
  }
  const version = await resolveBinaryVersion({
    path: expanded,
    realpath: resolved,
    currentCliRealpath: opts.binaries.currentCliRealpath,
    currentVersion: opts.binaries.currentVersion,
    cache: opts.cache,
    probe: opts.probe,
  });
  return {
    client: opts.target.client,
    scope: opts.target.scope,
    path: displayConfigPath,
    command: formatDoctorBinaryPath(expanded, userHome),
    bare: false,
    resolvedPath: formatDoctorBinaryPath(resolved, userHome),
    resolvedVersion: version,
    older: isOlderHackVersion(version, opts.binaries.currentVersion),
  };
}

function formatMcpConfigCheckOutcome(opts: {
  readonly entries: readonly McpConfigEntryCheck[];
  readonly binaries: HackBinariesInspection;
}): McpConfigCheckResult {
  const bareEntries = opts.entries
    .filter((entry) => entry.bare)
    .map((entry) => entry.path);
  const olderEntries = opts.entries
    .filter((entry) => entry.older === true)
    .map((entry) => entry.path);
  const missingEntries = opts.entries.filter((entry) => entry.missing === true);

  const report: McpConfigReport = {
    entries: opts.entries,
    bareEntries,
    olderEntries,
  };

  if (opts.entries.length === 0) {
    return {
      name: "mcp config",
      status: "ok",
      message: "No known MCP configs define a hack server.",
      mcpConfig: report,
    };
  }

  const warnings: string[] = [];
  const explicitOlder = opts.entries.filter(
    (entry) => !entry.bare && entry.older === true
  );
  if (explicitOlder.length > 0) {
    const desc = explicitOlder
      .map(
        (entry) =>
          `${entry.path} -> ${entry.command} (${entry.resolvedVersion ?? "version unknown"})`
      )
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

  const firstPathBinary = opts.binaries.pathBinaries[0];
  const bareAtRisk =
    bareEntries.length > 0 &&
    (opts.binaries.report.olderCount > 0 ||
      opts.binaries.report.pathBinaries.length !== 1 ||
      opts.binaries.report.hackHomeBinMismatch !== undefined ||
      (firstPathBinary !== undefined &&
        !firstPathBinary.current &&
        firstPathBinary.version !== opts.binaries.currentVersion));

  if (bareAtRisk) {
    const olderNote =
      opts.binaries.report.olderCount > 0
        ? ` Older hack on PATH: ${opts.binaries.report.pathBinaries
            .filter((item) => item.older)
            .map(formatBinarySummary)
            .join(", ")} (current is ${opts.binaries.currentVersion}).`
        : "";
    warnings.push(
      `MCP config uses bare 'hack' (${bareEntries.join(", ")}), which depends on the client's PATH and may launch the wrong binary.${olderNote} Pin an absolute hack path in the MCP config or remove older hack binaries.`
    );
  }

  if (warnings.length > 0) {
    return {
      name: "mcp config",
      status: "warn",
      message: warnings.join(" "),
      mcpConfig: report,
    };
  }

  const summary = opts.entries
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
  const targets = knownMcpConfigTargets({
    userHome: opts.binaries.userHome,
    projectRoot: opts.projectRoot ?? null,
    platform: opts.platform ?? process.platform,
  });
  const cache = new Map(opts.binaries.versionByRealpath);
  const probe: HackVersionProber =
    opts.probeVersion ??
    ((probeOpts) =>
      defaultProbeHackVersion({
        ...probeOpts,
        pathEnv: opts.binaries.pathEnv,
        userHome: opts.binaries.userHome,
      }));

  const entries: McpConfigEntryCheck[] = [];
  for (const target of targets) {
    const entry = await inspectMcpConfigTarget({
      target,
      binaries: opts.binaries,
      cache,
      probe,
    });
    if (entry) {
      entries.push(entry);
    }
  }
  return formatMcpConfigCheckOutcome({ entries, binaries: opts.binaries });
}
