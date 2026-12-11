import { createHash } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import {
  lstat,
  mkdir,
  open,
  readdir,
  realpath,
  unlink,
} from "node:fs/promises";
import { join, resolve } from "node:path";
import { resolveGlobalHackDir } from "./config-paths.ts";

/**
 * Read-time report of machine-local env files that other users can read
 * (HACK-2165, HACK-3250). Files created by Hack are private (0600) from
 * creation, and a write tightens an existing one; a file that predates that
 * rule, or was made by hand, stays loose until then. Commands that read env
 * layers report each loose file at most once per project per 24 hours, on
 * stderr, so `--json` output on stdout stays valid and repeated `host exec`
 * calls do not spam transcripts while newly exposed files still warn right
 * away.
 *
 * Only names and permission bits are inspected; no env file is opened.
 */

/** A machine-local env layer: `hack.env.local.yaml`, `hack.env.<overlay>.local.yaml`. */
export const MACHINE_LOCAL_LAYER_NAME = /^hack\.env(\.[^/]+)?\.local\.yaml$/;

/**
 * A plaintext `.hack/.env` or `.hack/.env.<overlay>` file. Committed
 * templates (`.env.example`, `.sample`, `.template`, `.dist`) hold no values
 * and are excluded; backups (`.bak`, `.old`, ...) may and are not.
 */
export const PLAINTEXT_DOTENV_NAME =
  /^\.env(\.(?!(?:example|sample|template|dist)$)[A-Za-z0-9_-]+)?$/;

export const LOOSE_ENV_LAYER_WARNING_INTERVAL_MS = 24 * 60 * 60 * 1000;

const LOCAL_LAYER = MACHINE_LOCAL_LAYER_NAME;
const PLAINTEXT_DOTENV = PLAINTEXT_DOTENV_NAME;
const THROTTLE_SUBDIR = "env-layer-mode-warnings";
const MAX_STAMP_BYTES = 16 * 1024;

type ThrottleState = {
  readonly warnedAt: number;
  readonly entries: readonly string[];
  readonly truncated?: boolean;
};

/** Fallback in-process throttle used only when the stamp file cannot be written. */
const fallbackThrottleByProject = new Map<string, ThrottleState>();

// Control and formatting characters a terminal could act on: C0, DEL, C1,
// line/paragraph separators and bidirectional overrides.
const UNPRINTABLE =
  /[\u0000-\u001f\u007f-\u009f\u2028\u2029\u202a-\u202e\u2066-\u2069]/g;

/**
 * A file name or path for terminal output: every control or formatting
 * character is shown as `\u{…}`, so a name a repository chose can neither
 * inject terminal sequences nor fake extra lines (HACK-2165).
 */
export function displayPath(path: string): string {
  return path.replace(
    UNPRINTABLE,
    (char) => `\\u{${(char.codePointAt(0) ?? 0).toString(16)}}`
  );
}

/**
 * The warning for one loose file; names the file and its mode, never a
 * value. It offers no copyable shell command: the name may come from a
 * repository, so the remedy is the focused `hack env fix-perms` command.
 */
export function looseEnvLayerWarning(opts: {
  readonly name: string;
  readonly mode: number;
}): string {
  const mode = (opts.mode & 0o777).toString(8).padStart(4, "0");
  const holds = PLAINTEXT_DOTENV.test(opts.name)
    ? "plaintext env values"
    : "machine-local env values";
  return `WARN: .hack/${displayPath(opts.name)} holds ${holds} and is readable by other users (mode ${mode}). Hack makes it 0600 on its next write; to fix it now, run 'hack env fix-perms'.\n`;
}

function looseEntryKey(opts: {
  readonly name: string;
  readonly mode: number;
}): string {
  return `${(opts.mode & 0o777).toString(8).padStart(4, "0")}\0${opts.name}`;
}

async function resolveThrottleStampPath(opts: {
  readonly projectDir: string;
  readonly throttleDir?: string;
}): Promise<{
  readonly dir: string;
  readonly stampPath: string;
  readonly key: string;
}> {
  const canonicalProjectDir = await realpath(opts.projectDir).catch(() =>
    resolve(opts.projectDir)
  );
  const hash = createHash("sha256")
    .update(canonicalProjectDir)
    .digest("hex")
    .slice(0, 32);
  const dir =
    opts.throttleDir ??
    resolve(resolveGlobalHackDir(), "state", THROTTLE_SUBDIR);
  return {
    dir,
    stampPath: join(dir, `${hash}.stamp`),
    key: `${dir}\0${canonicalProjectDir}`,
  };
}

function isWithinThrottleWindow(opts: {
  readonly now: number;
  readonly lastWarnedMs: number;
}): boolean {
  return (
    opts.now >= opts.lastWarnedMs &&
    opts.now - opts.lastWarnedMs < LOOSE_ENV_LAYER_WARNING_INTERVAL_MS
  );
}

async function readThrottleStamp(
  stampPath: string
): Promise<ThrottleState | null> {
  let handle: Awaited<ReturnType<typeof open>> | null = null;
  try {
    const flags =
      fsConstants.O_RDONLY |
      (fsConstants.O_NOFOLLOW ?? 0) |
      (fsConstants.O_NONBLOCK ?? 0);
    handle = await open(stampPath, flags);
    const info = await handle.stat();
    if (!info.isFile() || info.size <= 0 || info.size > MAX_STAMP_BYTES) {
      return null;
    }
    const raw = await handle.readFile({ encoding: "utf8" });
    const parsed: unknown = JSON.parse(raw);
    if (
      typeof parsed !== "object" ||
      parsed === null ||
      !("warnedAt" in parsed) ||
      !("entries" in parsed)
    ) {
      return null;
    }
    const { warnedAt, entries, truncated } = parsed as {
      readonly warnedAt: unknown;
      readonly entries: unknown;
      readonly truncated?: unknown;
    };
    if (
      typeof warnedAt !== "number" ||
      !Number.isFinite(warnedAt) ||
      !Array.isArray(entries) ||
      !entries.every((item) => typeof item === "string") ||
      (truncated !== undefined && typeof truncated !== "boolean")
    ) {
      return null;
    }
    return truncated === true
      ? { warnedAt, entries, truncated: true }
      : { warnedAt, entries };
  } catch {
    return null;
  } finally {
    await handle?.close().catch(() => undefined);
  }
}

function serializeBoundedThrottleState(state: ThrottleState): string {
  const full = `${JSON.stringify(state)}\n`;
  if (Buffer.byteLength(full, "utf8") <= MAX_STAMP_BYTES) {
    return full;
  }
  const compact: ThrottleState = {
    warnedAt: state.warnedAt,
    entries: [],
    truncated: true,
  };
  return `${JSON.stringify(compact)}\n`;
}

async function writeThrottleStamp(opts: {
  readonly dir: string;
  readonly stampPath: string;
  readonly state: ThrottleState;
}): Promise<boolean> {
  const payload = serializeBoundedThrottleState(opts.state);
  if (Buffer.byteLength(payload, "utf8") > MAX_STAMP_BYTES) {
    return false;
  }
  try {
    await mkdir(opts.dir, { recursive: true, mode: 0o700 });
    const flags =
      fsConstants.O_CREAT |
      fsConstants.O_WRONLY |
      fsConstants.O_TRUNC |
      (fsConstants.O_NOFOLLOW ?? 0);
    const handle = await open(opts.stampPath, flags, 0o600);
    try {
      await handle.chmod(0o600);
      await handle.writeFile(payload, "utf8");
    } finally {
      await handle.close();
    }
    return true;
  } catch {
    return false;
  }
}

const THROTTLE_LOCK_STALE_MS = 5000;
const THROTTLE_LOCK_WAIT_MS = 500;
const THROTTLE_LOCK_POLL_MS = 10;
const inProcessThrottleQueues = new Map<string, Promise<void>>();

async function withInProcessThrottleQueue<T>(
  key: string,
  fn: () => Promise<T>
): Promise<T> {
  const previous = inProcessThrottleQueues.get(key) ?? Promise.resolve();
  let releaseCurrent: (() => void) | undefined;
  const current = new Promise<void>((resolveRelease) => {
    releaseCurrent = resolveRelease;
  });
  const tail = previous.then(() => current);
  inProcessThrottleQueues.set(key, tail);
  await previous;
  try {
    return await fn();
  } finally {
    releaseCurrent?.();
    if (inProcessThrottleQueues.get(key) === tail) {
      inProcessThrottleQueues.delete(key);
    }
  }
}

function errorCode(error: unknown): string | null {
  return error && typeof error === "object" && "code" in error
    ? String((error as { readonly code?: unknown }).code)
    : null;
}

async function tryRemoveStaleThrottleLock(
  lockPath: string
): Promise<"removed" | "not-stale" | "failed"> {
  const stats = await lstat(lockPath).catch(() => null);
  if (!stats || Date.now() - stats.mtimeMs <= THROTTLE_LOCK_STALE_MS) {
    return "not-stale";
  }
  try {
    await unlink(lockPath);
    return "removed";
  } catch (unlinkError: unknown) {
    return errorCode(unlinkError) === "ENOENT" ? "removed" : "failed";
  }
}

async function acquireThrottleFileLock(opts: {
  readonly dir: string;
  readonly lockPath: string;
}): Promise<boolean> {
  try {
    await mkdir(opts.dir, { recursive: true, mode: 0o700 });
  } catch {
    return false;
  }
  const flags =
    fsConstants.O_CREAT |
    fsConstants.O_EXCL |
    fsConstants.O_WRONLY |
    (fsConstants.O_NOFOLLOW ?? 0);
  const deadline = Date.now() + THROTTLE_LOCK_WAIT_MS;
  while (true) {
    try {
      const handle = await open(opts.lockPath, flags, 0o600);
      await handle.close();
      return true;
    } catch (error: unknown) {
      if (errorCode(error) !== "EEXIST") {
        return false;
      }
      const stale = await tryRemoveStaleThrottleLock(opts.lockPath);
      if (stale === "failed" || Date.now() >= deadline) {
        return false;
      }
      if (stale === "removed") {
        continue;
      }
      await new Promise((resolveDelay) =>
        setTimeout(resolveDelay, THROTTLE_LOCK_POLL_MS)
      );
    }
  }
}

async function withProjectThrottleLock<T>(
  opts: {
    readonly dir: string;
    readonly stampPath: string;
    readonly key: string;
  },
  fn: () => Promise<T>
): Promise<T> {
  return await withInProcessThrottleQueue(opts.key, async () => {
    const lockPath = `${opts.stampPath}.lock`;
    const acquired = await acquireThrottleFileLock({ dir: opts.dir, lockPath });
    try {
      return await fn();
    } finally {
      if (acquired) {
        await unlink(lockPath).catch(() => undefined);
      }
    }
  });
}

async function collectLooseEnvFiles(
  projectDir: string
): Promise<readonly { readonly name: string; readonly mode: number }[]> {
  const names = await readdir(projectDir).catch(() => [] as string[]);
  const loose: { readonly name: string; readonly mode: number }[] = [];
  for (const name of names.sort()) {
    if (!(LOCAL_LAYER.test(name) || PLAINTEXT_DOTENV.test(name))) {
      continue;
    }
    const info = await lstat(join(projectDir, name)).catch(() => null);
    if (
      info?.isFile() &&
      info.uid === process.getuid?.() &&
      (info.mode & 0o077) !== 0
    ) {
      loose.push({ name, mode: info.mode });
    }
  }
  return loose;
}

function mergeActiveThrottleState(opts: {
  readonly diskState: ThrottleState | null;
  readonly fallbackRaw: ThrottleState | undefined;
  readonly now: number;
}): {
  readonly activeDisk: ThrottleState | null;
  readonly activeFallback: ThrottleState | null;
  readonly activeState: ThrottleState | null;
} {
  const activeDisk =
    opts.diskState &&
    isWithinThrottleWindow({
      now: opts.now,
      lastWarnedMs: opts.diskState.warnedAt,
    })
      ? opts.diskState
      : null;
  const activeFallback =
    opts.fallbackRaw &&
    isWithinThrottleWindow({
      now: opts.now,
      lastWarnedMs: opts.fallbackRaw.warnedAt,
    })
      ? opts.fallbackRaw
      : null;
  const activeState: ThrottleState | null =
    activeDisk && activeFallback
      ? {
          warnedAt: Math.min(activeDisk.warnedAt, activeFallback.warnedAt),
          entries: [
            ...new Set([...activeDisk.entries, ...activeFallback.entries]),
          ].sort(),
          ...(activeDisk.truncated || activeFallback.truncated
            ? { truncated: true }
            : {}),
        }
      : (activeDisk ?? activeFallback);
  return { activeDisk, activeFallback, activeState };
}

/** Clears the 24-hour warning throttle for a project (called after `hack env fix-perms`). */
export async function clearLooseEnvLayerWarningThrottle(opts: {
  readonly projectDir: string;
  readonly throttleDir?: string;
}): Promise<void> {
  const { dir, stampPath, key } = await resolveThrottleStampPath(opts);
  await withProjectThrottleLock({ dir, stampPath, key }, async () => {
    fallbackThrottleByProject.delete(key);
    await unlink(stampPath).catch(() => undefined);
  });
}

/**
 * Warns at most once per project per 24 hours about machine-local env layers or
 * plaintext `.hack/.env*` files in `projectDir` that are regular files of this
 * user's with group or other permission bits. A newly exposed file (or one
 * whose mode loosened) warns immediately without repeating already-reported
 * files during the active 24-hour window. Best effort: an unreadable directory
 * or read-only state directory never throws.
 */
export async function reportLooseEnvLayerModes(opts: {
  readonly projectDir: string;
  readonly write?: (text: string) => void;
  readonly now?: number;
  readonly throttleDir?: string;
}): Promise<void> {
  const write =
    opts.write ?? ((text: string) => void process.stderr.write(text));
  const loose = await collectLooseEnvFiles(opts.projectDir);
  if (loose.length === 0) {
    return;
  }

  const now = opts.now ?? Date.now();
  const { dir, stampPath, key } = await resolveThrottleStampPath({
    projectDir: opts.projectDir,
    throttleDir: opts.throttleDir,
  });

  await withProjectThrottleLock({ dir, stampPath, key }, async () => {
    const { activeDisk, activeFallback, activeState } =
      mergeActiveThrottleState({
        diskState: await readThrottleStamp(stampPath),
        fallbackRaw: fallbackThrottleByProject.get(key),
        now,
      });

    const alreadyWarned = new Set(activeState?.entries ?? []);
    const toWarn = activeState?.truncated
      ? []
      : loose.filter((item) => !alreadyWarned.has(looseEntryKey(item)));
    if (toWarn.length === 0) {
      if (
        activeDisk &&
        (activeDisk.truncated ||
          !activeFallback ||
          activeFallback.entries.every((entry) =>
            activeDisk.entries.includes(entry)
          ))
      ) {
        fallbackThrottleByProject.delete(key);
      }
      return;
    }

    for (const item of toWarn) {
      write(looseEnvLayerWarning(item));
    }

    const nextState: ThrottleState = {
      warnedAt: activeState?.warnedAt ?? now,
      entries: [
        ...new Set([
          ...(activeState?.entries ?? []),
          ...loose.map((item) => looseEntryKey(item)),
        ]),
      ].sort(),
    };
    const persisted = await writeThrottleStamp({
      dir,
      stampPath,
      state: nextState,
    });
    if (persisted) {
      fallbackThrottleByProject.delete(key);
    } else {
      fallbackThrottleByProject.set(key, nextState);
    }
  });
}
