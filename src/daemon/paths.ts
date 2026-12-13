import { createHash } from "node:crypto";
import { lstatSync, readFileSync, realpathSync, statSync } from "node:fs";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";

import {
  DAEMON_LAUNCHD_PLIST_FILENAME,
  GLOBAL_DAEMON_DIR_NAME,
  GLOBAL_DAEMON_GATEWAY_INTERNAL_SOCKET_FILENAME,
  GLOBAL_DAEMON_INTERNAL_SOCKET_FILENAME,
  GLOBAL_DAEMON_LOG_FILENAME,
  GLOBAL_DAEMON_PID_FILENAME,
  GLOBAL_DAEMON_SOCKET_FILENAME,
  GLOBAL_DAEMON_SOCKET_PATH_RECORD_FILENAME,
  GLOBAL_HACK_DIR_NAME,
} from "../constants.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import { normalizeHomeDir, resolveUserHomeDir } from "../lib/home-dir.ts";
import { walkReplaceableChain } from "../lib/path-trust.ts";

/** Every Unix socket file hackd creates for one Hack home. */
export const DAEMON_SOCKET_FILENAMES = [
  GLOBAL_DAEMON_SOCKET_FILENAME,
  GLOBAL_DAEMON_INTERNAL_SOCKET_FILENAME,
  GLOBAL_DAEMON_GATEWAY_INTERNAL_SOCKET_FILENAME,
] as const;

const HOME_SOCKET_HASH_HEX_LENGTH = 24;
const MAX_SOCKET_RECORD_BYTES = 4096;

/**
 * Longest NUL-terminated `sockaddr_un.sun_path` in UTF-8 bytes accepted
 * without a kernel/runtime bind workaround: 103 bytes on Darwin/BSD
 * (`sizeof(sun_path) == 104`), 107 bytes on Linux (`sizeof(sun_path) == 108`).
 *
 * Beyond this limit, Bun falls back to `/proc/self/fd/<fd>/<name>` on Linux
 * and a relative bind on macOS, hiding the owning home's path from
 * `/proc/net/unix` and `lsof` and breaking standard Unix socket clients
 * (HACK-3077).
 */
export function maxUnixSocketPathBytes(
  platform: NodeJS.Platform = process.platform
): number {
  return platform === "darwin" ||
    platform === "freebsd" ||
    platform === "openbsd"
    ? 103
    : 107;
}

export interface DaemonPaths {
  readonly root: string;
  readonly socketPath: string;
  readonly daemonInternalSocketPath: string;
  readonly gatewayInternalSocketPath: string;
  /** Record file under `root` storing the redirected `hackd.sock` path. */
  readonly socketPathRecordPath: string;
  readonly pidPath: string;
  readonly logPath: string;
  readonly launchdPlistPath: string;
  readonly launchdStdoutPath: string;
  readonly launchdStderrPath: string;
}

const socketFallbackErrors = new WeakMap<DaemonPaths, string>();

/**
 * Short, per-user `0700` runtime directory used for any socket redirected out
 * of `paths.root`, or null when every daemon socket stays under `paths.root`.
 */
export function daemonRuntimeSocketDir(paths: DaemonPaths): string | null {
  for (const socketPath of [
    paths.socketPath,
    paths.daemonInternalSocketPath,
    paths.gatewayInternalSocketPath,
  ]) {
    const dir = dirname(socketPath);
    if (dir !== paths.root) {
      return dir;
    }
  }
  return null;
}

/**
 * Why no safe short runtime directory could be chosen when {@link resolveDaemonPaths}
 * needed one, or null otherwise.
 */
export function getDaemonSocketFallbackError(
  paths: DaemonPaths
): string | null {
  return socketFallbackErrors.get(paths) ?? null;
}

export function resolveDaemonPaths({
  home,
  platform = process.platform,
  env = process.env,
  uid = process.getuid?.() ?? -1,
  runtimeBaseDirs,
}: {
  readonly home?: string;
  readonly platform?: NodeJS.Platform;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly uid?: number;
  readonly runtimeBaseDirs?: readonly string[];
}): DaemonPaths {
  const explicitHome = resolveExplicitHome({ home });
  const hackDir = explicitHome
    ? resolve(explicitHome, GLOBAL_HACK_DIR_NAME)
    : resolveGlobalHackDir();
  const root = resolve(hackDir, GLOBAL_DAEMON_DIR_NAME);
  const socketPathRecordPath = resolve(
    root,
    GLOBAL_DAEMON_SOCKET_PATH_RECORD_FILENAME
  );
  const limit = maxUnixSocketPathBytes(platform);
  const directApi = resolve(root, GLOBAL_DAEMON_SOCKET_FILENAME);
  const directInternal = resolve(root, GLOBAL_DAEMON_INTERNAL_SOCKET_FILENAME);
  const directGateway = resolve(
    root,
    GLOBAL_DAEMON_GATEWAY_INTERNAL_SOCKET_FILENAME
  );
  const apiFits = Buffer.byteLength(directApi) <= limit;
  const internalFits = Buffer.byteLength(directInternal) <= limit;
  const gatewayFits = Buffer.byteLength(directGateway) <= limit;

  let runtimeSocketDir: string | null = null;
  let socketFallbackError: string | null = null;
  if (!(apiFits && internalFits && gatewayFits)) {
    const homeHash = daemonHomeSocketHash({ daemonRoot: root });
    const selected = selectRuntimeSocketDir({
      socketPathRecordPath,
      homeHash,
      uid,
      platform,
      env,
      runtimeBaseDirs,
      checkRecord: !apiFits,
    });
    runtimeSocketDir = selected.dir;
    socketFallbackError = selected.error;
  }

  const paths: DaemonPaths = {
    root,
    socketPath:
      apiFits || runtimeSocketDir === null
        ? directApi
        : resolve(runtimeSocketDir, GLOBAL_DAEMON_SOCKET_FILENAME),
    daemonInternalSocketPath:
      internalFits || runtimeSocketDir === null
        ? directInternal
        : resolve(runtimeSocketDir, GLOBAL_DAEMON_INTERNAL_SOCKET_FILENAME),
    gatewayInternalSocketPath:
      gatewayFits || runtimeSocketDir === null
        ? directGateway
        : resolve(
            runtimeSocketDir,
            GLOBAL_DAEMON_GATEWAY_INTERNAL_SOCKET_FILENAME
          ),
    socketPathRecordPath,
    pidPath: resolve(root, GLOBAL_DAEMON_PID_FILENAME),
    logPath: resolve(root, GLOBAL_DAEMON_LOG_FILENAME),
    // Resolved on access: daemon state only needs the hack dir (which an
    // absolute HACK_HOME supplies), so an unusable HOME must fail launchd
    // operations alone, not every daemon client.
    get launchdPlistPath() {
      const baseHome = explicitHome ?? resolveUserHomeDir();
      return resolve(
        baseHome,
        "Library",
        "LaunchAgents",
        DAEMON_LAUNCHD_PLIST_FILENAME
      );
    },
    launchdStdoutPath: resolve(root, "hackd.stdout.log"),
    launchdStderrPath: resolve(root, "hackd.stderr.log"),
  };
  if (socketFallbackError !== null) {
    socketFallbackErrors.set(paths, socketFallbackError);
  }
  return paths;
}

/**
 * Deterministic short directory name for a daemon state root, derived from its
 * canonicalized path so symlinked aliases (e.g. `/var` vs `/private/var`) map
 * to the same runtime socket directory.
 */
export function daemonHomeSocketHash(opts: {
  readonly daemonRoot: string;
}): string {
  const canonical = canonicalizeExistingPrefix(resolve(opts.daemonRoot));
  return createHash("sha256")
    .update(canonical)
    .digest("hex")
    .slice(0, HOME_SOCKET_HASH_HEX_LENGTH);
}

/**
 * Per-user parent directory name under a runtime base (`hack-<uid>`).
 */
export function daemonRuntimeUserDirName(uid: number): string {
  return uid >= 0 ? `hack-${uid}` : "hack";
}

/**
 * Directories whose daemon sockets prove ownership of `daemonRoot` for
 * `/proc/net/unix` (Linux) and `lsof` (macOS).
 *
 * Always includes `daemonRoot` (and its `realpath` if present). When any
 * daemon socket under `daemonRoot` would exceed the platform `sun_path` limit
 * (or a recorded socket path exists), also includes the trusted per-user
 * runtime socket directories bound to `daemonRoot`'s hash so another home's
 * daemon can never match.
 */
export function resolveDaemonSocketDirsForOwnership(opts: {
  readonly daemonRoot: string;
  readonly platform?: NodeJS.Platform;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly uid?: number;
  readonly runtimeBaseDirs?: readonly string[];
}): ReadonlySet<string> {
  const platform = opts.platform ?? process.platform;
  const env = opts.env ?? process.env;
  const uid = opts.uid ?? process.getuid?.() ?? -1;
  const root = resolve(opts.daemonRoot);
  const dirs = new Set<string>([root]);
  const realRoot = tryRealpath(root);
  if (realRoot !== null) {
    dirs.add(realRoot);
  }
  const canonicalRoot = canonicalizeExistingPrefix(root);
  const recordPath = resolve(root, GLOBAL_DAEMON_SOCKET_PATH_RECORD_FILENAME);
  const needsRuntimeLookup =
    !(
      daemonSocketsFitInDir({ dir: root, platform }) &&
      daemonSocketsFitInDir({ dir: canonicalRoot, platform })
    ) || fileEntryExists(recordPath);
  if (!needsRuntimeLookup) {
    return dirs;
  }

  const homeHash = daemonHomeSocketHash({ daemonRoot: root });
  const recorded = readValidatedRecordedSocketDir({
    recordPath,
    homeHash,
    uid,
    platform,
  });
  if (recorded !== null) {
    addDirAndRealpath(dirs, recorded);
  }

  const bases = ownershipRuntimeBases({
    env,
    platform,
    uid,
    runtimeBaseDirs: opts.runtimeBaseDirs,
  });
  const userDirName = daemonRuntimeUserDirName(uid);
  for (const base of bases) {
    const inspected = inspectRuntimeBaseDir({ base, uid });
    if ("error" in inspected) {
      continue;
    }
    for (const baseVariant of new Set([
      resolve(base),
      inspected.resolvedBase,
    ])) {
      const userDir = resolve(baseVariant, userDirName);
      const candidateDir = resolve(userDir, homeHash);
      if (
        isMissingOrOwnedPlainDir({ path: userDir, uid }) &&
        isMissingOrOwnedPlainDir({ path: candidateDir, uid })
      ) {
        addDirAndRealpath(dirs, candidateDir);
      }
    }
  }
  return dirs;
}

/** True when all daemon sockets under `dir` fit within the platform limit. */
export function daemonSocketsFitInDir(opts: {
  readonly dir: string;
  readonly platform?: NodeJS.Platform;
}): boolean {
  const limit = maxUnixSocketPathBytes(opts.platform);
  return DAEMON_SOCKET_FILENAMES.every(
    (name) => Buffer.byteLength(resolve(opts.dir, name)) <= limit
  );
}

/**
 * Current API socket path for `paths`, refreshing from a validated
 * `<root>/hackd.socket-path` when `hackd.sock` is redirected out of `root`.
 * This lets callers waiting on a daemon started by systemd/launchd or after
 * stale-record cleanup pick up the runtime directory the daemon actually bound.
 */
export function resolveActiveDaemonSocketPath(opts: {
  readonly paths: DaemonPaths;
  readonly platform?: NodeJS.Platform;
  readonly uid?: number;
}): string {
  if (dirname(opts.paths.socketPath) === opts.paths.root) {
    return opts.paths.socketPath;
  }
  const recorded = readValidatedRecordedSocketDir({
    recordPath: opts.paths.socketPathRecordPath,
    homeHash: daemonHomeSocketHash({ daemonRoot: opts.paths.root }),
    uid: opts.uid ?? process.getuid?.() ?? -1,
    platform: opts.platform ?? process.platform,
  });
  return recorded === null
    ? opts.paths.socketPath
    : resolve(recorded, GLOBAL_DAEMON_SOCKET_FILENAME);
}

function selectRuntimeSocketDir(opts: {
  readonly socketPathRecordPath: string;
  readonly homeHash: string;
  readonly uid: number;
  readonly platform: NodeJS.Platform;
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly runtimeBaseDirs: readonly string[] | undefined;
  readonly checkRecord: boolean;
}): { readonly dir: string | null; readonly error: string | null } {
  if (opts.checkRecord) {
    const recorded = readValidatedRecordedSocketDir({
      recordPath: opts.socketPathRecordPath,
      homeHash: opts.homeHash,
      uid: opts.uid,
      platform: opts.platform,
    });
    if (recorded !== null) {
      return { dir: recorded, error: null };
    }
  }

  const limit = maxUnixSocketPathBytes(opts.platform);
  const userDirName = daemonRuntimeUserDirName(opts.uid);
  const reasons: string[] = [];
  const bases = candidateRuntimeBases({
    env: opts.env,
    runtimeBaseDirs: opts.runtimeBaseDirs,
    reasons,
  });

  for (const base of bases) {
    const inspected = inspectRuntimeBaseDir({ base, uid: opts.uid });
    if ("error" in inspected) {
      reasons.push(inspected.error);
      continue;
    }
    const userDir = resolve(inspected.resolvedBase, userDirName);
    const candidateDir = resolve(userDir, opts.homeHash);
    if (
      !daemonSocketsFitInDir({ dir: candidateDir, platform: opts.platform })
    ) {
      reasons.push(
        `${candidateDir} exceeds the ${limit}-byte Unix socket path limit`
      );
      continue;
    }
    const userDirError = checkExistingRuntimeSubdir({
      path: userDir,
      uid: opts.uid,
    });
    if (userDirError !== null) {
      reasons.push(userDirError);
      continue;
    }
    const candidateError = checkExistingRuntimeSubdir({
      path: candidateDir,
      uid: opts.uid,
    });
    if (candidateError !== null) {
      reasons.push(candidateError);
      continue;
    }
    return { dir: candidateDir, error: null };
  }

  return {
    dir: null,
    error:
      reasons.length > 0
        ? reasons.join("; ")
        : "no usable runtime socket directory is available",
  };
}

function candidateRuntimeBases(opts: {
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly runtimeBaseDirs: readonly string[] | undefined;
  readonly reasons: string[];
}): readonly string[] {
  if (opts.runtimeBaseDirs !== undefined) {
    return opts.runtimeBaseDirs;
  }
  const bases: string[] = [];
  const xdgRaw = (opts.env.XDG_RUNTIME_DIR ?? "").trim();
  if (xdgRaw.length > 0) {
    if (isAbsolute(xdgRaw)) {
      bases.push(xdgRaw);
    } else {
      opts.reasons.push(
        `XDG_RUNTIME_DIR is not an absolute path (${JSON.stringify(xdgRaw)})`
      );
    }
  }
  bases.push("/tmp");
  return bases;
}

function ownershipRuntimeBases(opts: {
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly platform: NodeJS.Platform;
  readonly uid: number;
  readonly runtimeBaseDirs: readonly string[] | undefined;
}): readonly string[] {
  if (opts.runtimeBaseDirs !== undefined) {
    return opts.runtimeBaseDirs;
  }
  const bases: string[] = [];
  const xdgRaw = (opts.env.XDG_RUNTIME_DIR ?? "").trim();
  if (xdgRaw.length > 0 && isAbsolute(xdgRaw)) {
    bases.push(xdgRaw);
  }
  // A daemon started in a login session with XDG_RUNTIME_DIR=/run/user/<uid>
  // must still be provable from a stripped environment that unsets it.
  if (opts.platform === "linux" && opts.uid >= 0) {
    bases.push(`/run/user/${opts.uid}`);
  }
  bases.push("/tmp");
  return bases;
}

function inspectRuntimeBaseDir(opts: {
  readonly base: string;
  readonly uid: number;
}): { readonly resolvedBase: string } | { readonly error: string } {
  if (!isAbsolute(opts.base)) {
    return { error: `${opts.base} is not an absolute path` };
  }
  const walk = walkReplaceableChain({
    path: opts.base,
    uid: opts.uid,
    hackHome: null,
    observeOnly: true,
  });
  if ("error" in walk) {
    return { error: walk.error };
  }
  let resolvedBase: string;
  try {
    resolvedBase = realpathSync(opts.base);
    if (!statSync(resolvedBase).isDirectory()) {
      return { error: `${opts.base} is not a directory` };
    }
  } catch (error: unknown) {
    return {
      error: `${opts.base} could not be accessed: ${error instanceof Error ? error.message : String(error)}`,
    };
  }
  return { resolvedBase };
}

function checkExistingRuntimeSubdir(opts: {
  readonly path: string;
  readonly uid: number;
}): string | null {
  let info: ReturnType<typeof lstatSync>;
  try {
    info = lstatSync(opts.path);
  } catch {
    return null;
  }
  if (info.isSymbolicLink() || !info.isDirectory()) {
    return `${opts.path} is not a plain directory`;
  }
  if (opts.uid >= 0 && info.uid !== opts.uid) {
    return `${opts.path} is owned by another user (uid ${info.uid})`;
  }
  return null;
}

function isMissingOrOwnedPlainDir(opts: {
  readonly path: string;
  readonly uid: number;
}): boolean {
  return checkExistingRuntimeSubdir(opts) === null;
}

/**
 * Reads and strictly validates `<daemonRoot>/hackd.socket-path`.
 *
 * Returns the recorded socket directory only when the record file is this
 * user's plain non-group/other-writable file and its target is an existing
 * private (`0700`) directory owned by this user whose name matches `homeHash`
 * under `hack-<uid>` and whose sockets fit within the platform limit.
 */
function readValidatedRecordedSocketDir(opts: {
  readonly recordPath: string;
  readonly homeHash: string;
  readonly uid: number;
  readonly platform: NodeJS.Platform;
}): string | null {
  let recordInfo: ReturnType<typeof lstatSync>;
  try {
    recordInfo = lstatSync(opts.recordPath);
  } catch {
    return null;
  }
  if (
    recordInfo.isSymbolicLink() ||
    !recordInfo.isFile() ||
    recordInfo.nlink > 1 ||
    (opts.uid >= 0 && recordInfo.uid !== opts.uid) ||
    (Number(recordInfo.mode) & 0o022) !== 0 ||
    recordInfo.size > MAX_SOCKET_RECORD_BYTES
  ) {
    return null;
  }
  let raw: string;
  try {
    raw = readFileSync(opts.recordPath, "utf8").trim();
  } catch {
    return null;
  }
  if (
    raw.length === 0 ||
    raw.includes("\n") ||
    raw.includes("\r") ||
    !isAbsolute(raw) ||
    basename(raw) !== GLOBAL_DAEMON_SOCKET_FILENAME
  ) {
    return null;
  }
  const socketDir = dirname(raw);
  const userDir = dirname(socketDir);
  if (
    basename(socketDir) !== opts.homeHash ||
    basename(userDir) !== daemonRuntimeUserDirName(opts.uid) ||
    !daemonSocketsFitInDir({ dir: socketDir, platform: opts.platform })
  ) {
    return null;
  }
  if (
    !(
      isExistingPrivateOwnedDir({ path: userDir, uid: opts.uid }) &&
      isExistingPrivateOwnedDir({ path: socketDir, uid: opts.uid })
    )
  ) {
    return null;
  }
  const walk = walkReplaceableChain({
    path: socketDir,
    uid: opts.uid,
    hackHome: null,
    stopAtLink: true,
    observeOnly: true,
  });
  if ("error" in walk || !walk.complete) {
    return null;
  }
  return socketDir;
}

function isExistingPrivateOwnedDir(opts: {
  readonly path: string;
  readonly uid: number;
}): boolean {
  try {
    const info = lstatSync(opts.path);
    return (
      !info.isSymbolicLink() &&
      info.isDirectory() &&
      (opts.uid < 0 || info.uid === opts.uid) &&
      (Number(info.mode) & 0o077) === 0
    );
  } catch {
    return false;
  }
}

function canonicalizeExistingPrefix(absolutePath: string): string {
  let ancestor = absolutePath;
  const suffix: string[] = [];
  for (;;) {
    try {
      ancestor = realpathSync(ancestor);
      break;
    } catch {
      const parent = dirname(ancestor);
      if (parent === ancestor) {
        break;
      }
      suffix.unshift(basename(ancestor));
      ancestor = parent;
    }
  }
  return suffix.length === 0 ? ancestor : join(ancestor, ...suffix);
}

function tryRealpath(path: string): string | null {
  try {
    return realpathSync(path);
  } catch {
    return null;
  }
}

function addDirAndRealpath(dirs: Set<string>, dir: string): void {
  dirs.add(dir);
  const real = tryRealpath(dir);
  if (real !== null) {
    dirs.add(real);
  }
}

function fileEntryExists(path: string): boolean {
  try {
    lstatSync(path);
    return true;
  } catch {
    return false;
  }
}

function resolveExplicitHome({
  home,
}: {
  readonly home: string | undefined;
}): string | null {
  if (home === undefined || home.trim().length === 0) {
    return null;
  }
  const normalized = normalizeHomeDir(home);
  if (!normalized) {
    throw new Error(
      `Daemon home must be an absolute path (got ${JSON.stringify(home)}).`
    );
  }
  return normalized;
}
