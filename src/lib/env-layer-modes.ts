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
    const flags = fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0);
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
    const { warnedAt, entries } = parsed as {
      readonly warnedAt: unknown;
      readonly entries: unknown;
    };
    if (
      typeof warnedAt !== "number" ||
      !Number.isFinite(warnedAt) ||
      !Array.isArray(entries) ||
      !entries.every((item) => typeof item === "string")
    ) {
      return null;
    }
    return { warnedAt, entries };
  } catch {
    return null;
  } finally {
    await handle?.close().catch(() => undefined);
  }
}

async function writeThrottleStamp(opts: {
  readonly dir: string;
  readonly stampPath: string;
  readonly state: ThrottleState;
}): Promise<boolean> {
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
      await handle.writeFile(`${JSON.stringify(opts.state)}\n`, "utf8");
    } finally {
      await handle.close();
    }
    return true;
  } catch {
    return false;
  }
}

/** Clears the 24-hour warning throttle for a project (called after `hack env fix-perms`). */
export async function clearLooseEnvLayerWarningThrottle(opts: {
  readonly projectDir: string;
  readonly throttleDir?: string;
}): Promise<void> {
  const { stampPath, key } = await resolveThrottleStampPath(opts);
  fallbackThrottleByProject.delete(key);
  await unlink(stampPath).catch(() => undefined);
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
  const names = await readdir(opts.projectDir).catch(() => [] as string[]);
  const loose: { readonly name: string; readonly mode: number }[] = [];
  for (const name of names.sort()) {
    if (!(LOCAL_LAYER.test(name) || PLAINTEXT_DOTENV.test(name))) {
      continue;
    }
    const path = join(opts.projectDir, name);
    const info = await lstat(path).catch(() => null);
    if (
      info?.isFile() &&
      info.uid === process.getuid?.() &&
      (info.mode & 0o077) !== 0
    ) {
      loose.push({ name, mode: info.mode });
    }
  }
  if (loose.length === 0) {
    return;
  }

  const now = opts.now ?? Date.now();
  const { dir, stampPath, key } = await resolveThrottleStampPath({
    projectDir: opts.projectDir,
    throttleDir: opts.throttleDir,
  });

  const diskState = await readThrottleStamp(stampPath);
  const activeDisk =
    diskState &&
    isWithinThrottleWindow({ now, lastWarnedMs: diskState.warnedAt })
      ? diskState
      : null;
  const fallbackRaw = fallbackThrottleByProject.get(key);
  const activeFallback =
    fallbackRaw &&
    isWithinThrottleWindow({ now, lastWarnedMs: fallbackRaw.warnedAt })
      ? fallbackRaw
      : null;

  const activeState: ThrottleState | null =
    activeDisk && activeFallback
      ? {
          warnedAt: Math.min(activeDisk.warnedAt, activeFallback.warnedAt),
          entries: [
            ...new Set([...activeDisk.entries, ...activeFallback.entries]),
          ].sort(),
        }
      : (activeDisk ?? activeFallback);

  const alreadyWarned = new Set(activeState?.entries ?? []);
  const toWarn = loose.filter(
    (item) => !alreadyWarned.has(looseEntryKey(item))
  );
  if (toWarn.length === 0) {
    if (
      activeDisk &&
      (!activeFallback ||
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

  const nextEntries = [
    ...new Set([
      ...(activeState?.entries ?? []),
      ...loose.map((item) => looseEntryKey(item)),
    ]),
  ].sort();
  const nextState: ThrottleState = {
    warnedAt: activeState?.warnedAt ?? now,
    entries: nextEntries,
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
}
