import { constants, lstatSync } from "node:fs";
import {
  chmod,
  type FileHandle,
  lstat,
  mkdir,
  open,
  readdir,
  rename,
  unlink,
} from "node:fs/promises";
import { basename, dirname, join } from "node:path";

import { GLOBAL_DAEMON_SOCKET_PATH_RECORD_FILENAME } from "../constants.ts";
import {
  checkReplaceableChain,
  walkReplaceableChain,
} from "../lib/path-trust.ts";
import {
  type DaemonPaths,
  daemonRuntimeSocketDir,
  getDaemonSocketFallbackError,
  maxUnixSocketPathBytes,
} from "./paths.ts";

/**
 * hackd's local API is unauthenticated: whoever can connect to its Unix
 * sockets can list projects and run jobs as the daemon's user. The sockets
 * are created with the inherited umask, so a shared-group umask (`0002`)
 * would make them group-writable. hackd therefore keeps its daemon directory
 * owner-only (`0700`) before it binds anything: another user cannot reach a
 * socket inside it whatever the socket's mode (HACK-2052).
 *
 * The process umask is left alone on purpose: jobs and shells hackd starts
 * inherit it and write project files that must keep the user's normal
 * permissions.
 *
 * The directories above it matter too: whoever can write `~/.hack` can
 * rename `daemon/` and put their own socket in its place. Every directory
 * on the way to it (symlinks followed) must be owned by this user or root
 * and not writable by others; group/other write is removed inside the Hack
 * home (its parent), and anything else refuses.
 *
 * Nothing is changed before the directory is established as Hack's own
 * (HACK-2052): the chain is checked first, then the directory is opened
 * without following a link and must be a directory this user owns; only
 * that open directory is made owner-only. A `daemon` link planted by
 * another account, or one to a directory elsewhere, is refused unchanged.
 *
 * Throws when the directory still grants group or other access afterwards
 * (for example a filesystem that ignores chmod), a parent can be replaced,
 * or the directory is not this user's own, so hackd does not serve its API
 * from a shared place.
 */
export async function secureDaemonDirectory(opts: {
  readonly root: string;
}): Promise<void> {
  const uid = process.getuid?.() ?? -1;
  const chain = checkReplaceableChain({
    path: opts.root,
    uid,
    hackHome: dirname(opts.root),
  });
  if (chain !== null) {
    throw new Error(unsafeChainMessage({ root: opts.root, chain }));
  }
  let handle: FileHandle;
  try {
    handle = await open(
      opts.root,
      constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW
    );
  } catch (error: unknown) {
    throw new Error(
      describeUnopenableDirectory({ root: opts.root, uid, error })
    );
  }
  try {
    const info = await handle.stat();
    if (uid >= 0 && info.uid !== uid) {
      throw new Error(
        `hackd state directory ${opts.root} is owned by another user (uid ${info.uid}); remove or rename it and start hackd again`
      );
    }
    if ((info.mode & 0o077) !== 0) {
      try {
        await handle.chmod(0o700);
      } catch {
        // Checked below.
      }
    }
    const mode = (await handle.stat()).mode & 0o777;
    if ((mode & 0o077) !== 0) {
      throw new Error(
        `hackd state directory ${opts.root} is accessible to other users (mode ${mode.toString(8)}) and could not be made owner-only; fix its permissions (chmod 700) and start hackd again`
      );
    }
  } finally {
    await handle.close();
  }
  // Now that nobody else can add entries, what is already there must be
  // this user's own: a directory that was writable by others (and repaired
  // above) may hold a planted `hackd.log` link to another file, which the
  // log writer would append to or truncate (HACK-2142).
  const planted = await findPlantedEntry({ root: opts.root, uid });
  if (planted !== null) {
    throw new Error(
      `hackd state directory ${opts.root} holds ${planted}. Review and remove it, then start hackd again`
    );
  }
}

function unsafeChainMessage(opts: {
  readonly root: string;
  readonly chain: string;
}): string {
  return `hackd state directory ${opts.root} is not safe from other users: ${opts.chain}`;
}

/**
 * The reason {@link secureDaemonDirectory} would refuse to start hackd, read
 * without changing anything, or null when it would proceed (HACK-2329).
 *
 * A detached `hack daemon start` discards hackd's output, and hackd refuses
 * before it opens its log, so this is the only way the starting CLI, `hack
 * daemon status` and `hack doctor` can name the cause and its fix. It covers
 * the refusals that need the user: a replaceable directory on the way to the
 * daemon directory (for example a home directory writable by others) and a
 * daemon directory that is a link or another user's. Group or other access on
 * the daemon directory itself is repaired by hackd at start, so it is not a
 * refusal here; neither is a directory that does not exist yet.
 *
 * Not diagnosed: planted entries inside the daemon directory (a `hackd.log`
 * link, another user's file, a directory under `gateway/`). Those still end
 * in the generic "did not report ready" hint, which names `--foreground`.
 */
export function diagnoseDaemonDirectory(opts: {
  readonly root: string;
}): string | null {
  const uid = process.getuid?.() ?? -1;
  const walk = walkReplaceableChain({
    path: opts.root,
    uid,
    hackHome: dirname(opts.root),
    allowMissing: true,
    stopAtLink: true,
    // Never repair while diagnosing: status and doctor only observe.
    observeOnly: true,
  });
  if ("error" in walk) {
    return unsafeChainMessage({ root: opts.root, chain: walk.error });
  }
  if (!walk.complete) {
    return null;
  }
  let info: ReturnType<typeof lstatSync>;
  try {
    info = lstatSync(opts.root);
  } catch {
    return null;
  }
  if (info.isSymbolicLink() || !info.isDirectory()) {
    return `hackd state directory ${opts.root} is not a plain directory; review it, remove or rename it, and start hackd again`;
  }
  if (uid >= 0 && info.uid !== uid) {
    return `hackd state directory ${opts.root} is owned by another user (uid ${info.uid}); remove or rename it and start hackd again`;
  }
  return null;
}

/**
 * Ensures a short per-user runtime socket directory (`<base>/hack-<uid>/<hash>`)
 * exists as a private (`0700`) directory owned by this user beneath a safe
 * runtime base, with no planted entries inside it (HACK-3077).
 */
export async function secureRuntimeSocketDirectory(opts: {
  readonly socketDir: string;
}): Promise<void> {
  const uid = process.getuid?.() ?? -1;
  const userDir = dirname(opts.socketDir);
  const baseDir = dirname(userDir);
  const chain = checkReplaceableChain({
    path: baseDir,
    uid,
    hackHome: null,
  });
  if (chain !== null) {
    throw new Error(
      `hackd runtime socket directory ${opts.socketDir} is not safe from other users: ${chain}`
    );
  }
  await createAndSecurePrivateDirectory({
    dir: userDir,
    label: "hackd runtime socket directory",
    uid,
  });
  await createAndSecurePrivateDirectory({
    dir: opts.socketDir,
    label: "hackd runtime socket directory",
    uid,
  });
  const planted = await findPlantedEntry({
    root: opts.socketDir,
    uid,
    depth: 0,
  });
  if (planted !== null) {
    throw new Error(
      `hackd runtime socket directory ${opts.socketDir} holds ${planted}. Review and remove it, then start hackd again`
    );
  }
}

async function createAndSecurePrivateDirectory(opts: {
  readonly dir: string;
  readonly label: string;
  readonly uid: number;
}): Promise<void> {
  try {
    await mkdir(opts.dir, { mode: 0o700 });
  } catch (error: unknown) {
    if ((error as NodeJS.ErrnoException).code !== "EEXIST") {
      const detail = error instanceof Error ? error.message : String(error);
      throw new Error(
        `${opts.label} ${opts.dir} could not be created (${detail})`
      );
    }
  }
  let handle: FileHandle;
  try {
    handle = await open(
      opts.dir,
      constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW
    );
  } catch (error: unknown) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(
      `${opts.label} ${opts.dir} is not a plain directory (${detail}); remove or rename it and start hackd again`
    );
  }
  try {
    const info = await handle.stat();
    if (opts.uid >= 0 && info.uid !== opts.uid) {
      throw new Error(
        `${opts.label} ${opts.dir} is owned by another user (uid ${info.uid}); remove or rename it and start hackd again`
      );
    }
    if ((info.mode & 0o077) !== 0) {
      try {
        await handle.chmod(0o700);
      } catch {
        // Checked below.
      }
    }
    const mode = (await handle.stat()).mode & 0o777;
    if ((mode & 0o077) !== 0) {
      throw new Error(
        `${opts.label} ${opts.dir} is accessible to other users (mode ${mode.toString(8)}) and could not be made owner-only; fix its permissions (chmod 700 ${opts.dir}) and start hackd again`
      );
    }
  } finally {
    await handle.close();
  }
}

/**
 * Atomically records the redirected API socket path under the owner-only
 * daemon directory with mode `0600`, so later CLI commands in environments
 * with different or unset `XDG_RUNTIME_DIR` still locate the running socket.
 */
export async function writeSocketPathRecord(opts: {
  readonly recordPath: string;
  readonly socketPath: string;
}): Promise<void> {
  const tempPath = `${opts.recordPath}.${process.pid}.${Date.now()}.tmp`;
  let handle: FileHandle | null = null;
  try {
    handle = await open(
      tempPath,
      constants.O_WRONLY |
        constants.O_CREAT |
        constants.O_EXCL |
        constants.O_NOFOLLOW,
      0o600
    );
    await handle.writeFile(`${opts.socketPath}\n`, "utf8");
    await handle.chmod(0o600);
    await handle.close();
    handle = null;
    await rename(tempPath, opts.recordPath);
  } catch (error: unknown) {
    if (handle !== null) {
      await handle.close().catch(() => undefined);
    }
    await unlink(tempPath).catch(() => undefined);
    throw error;
  }
}

/**
 * Checks whether every Unix socket hackd creates fits within the OS
 * `sockaddr_un.sun_path` byte limit (107 on Linux, 103 on macOS).
 *
 * Returns a plain-language refusal naming the exact byte limit when any
 * socket path cannot fit (for example when no safe short runtime directory
 * was available for a long `HACK_HOME`), or null when all paths fit.
 */
export function diagnoseDaemonSocketPathLengths(opts: {
  readonly paths: DaemonPaths;
  readonly platform?: NodeJS.Platform;
}): string | null {
  const platform = opts.platform ?? process.platform;
  const limit = maxUnixSocketPathBytes(platform);
  let platformLabel: string = platform;
  if (platform === "darwin") {
    platformLabel = "macOS";
  } else if (platform === "linux") {
    platformLabel = "Linux";
  }
  const candidates = [
    opts.paths.socketPath,
    opts.paths.daemonInternalSocketPath,
    opts.paths.gatewayInternalSocketPath,
  ];
  let longestPath: string | null = null;
  let longestBytes = limit;
  for (const candidate of candidates) {
    const bytes = Buffer.byteLength(candidate);
    if (bytes > longestBytes) {
      longestPath = candidate;
      longestBytes = bytes;
    }
  }
  if (longestPath === null) {
    return null;
  }
  const fallbackError = getDaemonSocketFallbackError(opts.paths);
  const fallbackNote = fallbackError
    ? ` Short runtime socket directory could not be used (${fallbackError}).`
    : "";
  return `hackd Unix socket path ${longestPath} is ${longestBytes} bytes, exceeding the ${limit}-byte ${platformLabel} limit.${fallbackNote} Use a shorter HACK_HOME or set XDG_RUNTIME_DIR to a short private (0700) directory.`;
}

function diagnoseRuntimeSocketDirectory(opts: {
  readonly socketDir: string;
}): string | null {
  const uid = process.getuid?.() ?? -1;
  const userDir = dirname(opts.socketDir);
  const baseDir = dirname(userDir);
  const walk = walkReplaceableChain({
    path: baseDir,
    uid,
    hackHome: null,
    observeOnly: true,
  });
  if ("error" in walk) {
    return `hackd runtime socket directory ${opts.socketDir} is not safe from other users: ${walk.error}`;
  }
  for (const dir of [userDir, opts.socketDir]) {
    let info: ReturnType<typeof lstatSync>;
    try {
      info = lstatSync(dir);
    } catch {
      continue;
    }
    if (info.isSymbolicLink() || !info.isDirectory()) {
      return `hackd runtime socket directory ${dir} is not a plain directory; review it, remove or rename it, and start hackd again`;
    }
    if (uid >= 0 && info.uid !== uid) {
      return `hackd runtime socket directory ${dir} is owned by another user (uid ${info.uid}); remove or rename it and start hackd again`;
    }
  }
  return null;
}

/**
 * Combined read-only preflight for `hack daemon start`, `hack daemon status`,
 * and `hack doctor`: checks state directory safety, Unix socket path byte
 * limits, and (when sockets are redirected for a long `HACK_HOME`) runtime
 * socket directory safety.
 */
export function diagnoseDaemonPaths(opts: {
  readonly paths: DaemonPaths;
  readonly platform?: NodeJS.Platform;
}): string | null {
  const runtimeSocketDir = daemonRuntimeSocketDir(opts.paths);
  return (
    diagnoseDaemonDirectory({ root: opts.paths.root }) ??
    diagnoseDaemonSocketPathLengths({
      paths: opts.paths,
      platform: opts.platform,
    }) ??
    (runtimeSocketDir === null
      ? null
      : diagnoseRuntimeSocketDirectory({
          socketDir: runtimeSocketDir,
        }))
  );
}

/**
 * An entry in the daemon directory hackd would not have created: another
 * account's, a symlink, or a regular file with other hard links (a link to
 * a file elsewhere). hackd also writes one level down (`gateway/`), so each
 * subdirectory is made owner-only the same way (opened without following a
 * link, this user's) and its entries get the same checks; Hack creates
 * nothing deeper, so a directory there is refused. Null when every entry is
 * plainly this user's.
 */
async function findPlantedEntry(opts: {
  readonly root: string;
  readonly uid: number;
  /** Subdirectories still to descend into (1 at the daemon directory). */
  readonly depth?: number;
}): Promise<string | null> {
  const depth = opts.depth ?? 1;
  for (const name of await readdir(opts.root)) {
    const path = join(opts.root, name);
    let info: Awaited<ReturnType<typeof lstat>>;
    try {
      info = await lstat(path);
    } catch {
      // Removed meanwhile: nothing to open.
      continue;
    }
    const problem =
      plantedProblem({ path, info, uid: opts.uid }) ??
      (info.isDirectory()
        ? await checkSubdirectory({ path, uid: opts.uid, depth })
        : await checkWritableFile({ path, info }));
    if (problem !== null) {
      return problem;
    }
  }
  return null;
}

function plantedProblem(opts: {
  readonly path: string;
  readonly info: Awaited<ReturnType<typeof lstat>>;
  readonly uid: number;
}): string | null {
  const { info, path } = opts;
  if (opts.uid >= 0 && info.uid !== opts.uid) {
    return `${path}, owned by another user (uid ${info.uid})`;
  }
  if (info.isSymbolicLink()) {
    return `${path}, a symbolic link`;
  }
  if (info.isFile() && info.nlink > 1) {
    return `${path}, a file with other hard links`;
  }
  return null;
}

/**
 * State files whose contents decide who may use hackd: one others could
 * write may already say what they chose (a write token's hash). The scan
 * leaves it as it is (a repair would bless those contents); its own reader
 * refuses it, so only that feature stays off and hackd still starts
 * (HACK-2142).
 */
const TRUSTED_CONTENT_FILES = new Set([join("gateway", "tokens.json")]);

/**
 * A regular file group or others could write. hackd's own logs and pid
 * file are created with the process umask (`0664` under `0002`); their
 * contents decide nothing (a pid is proven before any signal), so write
 * access is removed through a handle that does not follow a link. A file
 * in {@link TRUSTED_CONTENT_FILES} (or the socket-path record file) is left
 * alone for its reader to refuse. Null when fine.
 */
async function checkWritableFile(opts: {
  readonly path: string;
  readonly info: Awaited<ReturnType<typeof lstat>>;
}): Promise<string | null> {
  if (!opts.info.isFile() || (Number(opts.info.mode) & 0o022) === 0) {
    return null;
  }
  const baseName = basename(opts.path);
  const relativePath = join(basename(dirname(opts.path)), baseName);
  if (
    TRUSTED_CONTENT_FILES.has(relativePath) ||
    baseName === GLOBAL_DAEMON_SOCKET_PATH_RECORD_FILENAME
  ) {
    return null;
  }
  let handle: FileHandle;
  try {
    handle = await open(opts.path, constants.O_RDONLY | constants.O_NOFOLLOW);
  } catch (error: unknown) {
    return `${opts.path}, a file that could not be opened (${error instanceof Error ? error.message : String(error)})`;
  }
  try {
    const mode = Number((await handle.stat()).mode);
    await handle.chmod(mode & 0o7755).catch(() => undefined);
    if ((Number((await handle.stat()).mode) & 0o022) !== 0) {
      return `${opts.path}, a file other users can write that could not be made owner-writable`;
    }
  } finally {
    await handle.close();
  }
  return null;
}

/** A subdirectory: made owner-only, then its own entries checked. */
async function checkSubdirectory(opts: {
  readonly path: string;
  readonly uid: number;
  readonly depth: number;
}): Promise<string | null> {
  if (opts.depth < 1) {
    return `${opts.path}, a nested directory`;
  }
  let handle: FileHandle;
  try {
    handle = await open(
      opts.path,
      constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW
    );
  } catch (error: unknown) {
    return `${opts.path}, a directory that could not be opened (${error instanceof Error ? error.message : String(error)})`;
  }
  try {
    const info = await handle.stat();
    if (opts.uid >= 0 && info.uid !== opts.uid) {
      return `${opts.path}, owned by another user (uid ${info.uid})`;
    }
    if ((info.mode & 0o077) !== 0) {
      await handle.chmod(0o700).catch(() => undefined);
      if (((await handle.stat()).mode & 0o077) !== 0) {
        return `${opts.path}, a directory other users can reach that could not be made owner-only`;
      }
    }
  } finally {
    await handle.close();
  }
  return await findPlantedEntry({
    root: opts.path,
    uid: opts.uid,
    depth: opts.depth - 1,
  });
}

/**
 * Why the daemon directory could not be opened: one of this user's own
 * directories without read permission gets the `chmod` to run; anything
 * else (a link, another account's entry, not a directory) is not Hack's.
 */
function describeUnopenableDirectory(opts: {
  readonly root: string;
  readonly uid: number;
  readonly error: unknown;
}): string {
  const detail =
    opts.error instanceof Error ? opts.error.message : String(opts.error);
  try {
    const info = lstatSync(opts.root);
    if (info.isDirectory() && (opts.uid < 0 || info.uid === opts.uid)) {
      return `hackd state directory ${opts.root} could not be opened (${detail}); fix its permissions (chmod 700 ${opts.root}) and start hackd again`;
    }
  } catch {
    // Described below.
  }
  return `hackd state directory ${opts.root} is not a directory of its own (${detail}); remove or rename it and start hackd again`;
}

/**
 * Makes a bound Unix socket owner-only (`0600`). Best effort: the directory
 * permissions from {@link secureDaemonDirectory} already keep other users
 * out.
 */
export async function restrictSocketMode(opts: {
  readonly path: string;
}): Promise<void> {
  try {
    await chmod(opts.path, 0o600);
  } catch {
    // The owner-only directory is the boundary.
  }
}
