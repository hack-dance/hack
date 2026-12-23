import {
  chmod,
  lstat,
  open,
  readdir,
  readFile,
  rename,
  rm,
  writeFile,
} from "node:fs/promises";
import { dirname, join } from "node:path";
import { isRecord } from "./guards.ts";

const STAGE = /^\.hack-update-stage-[A-Za-z0-9]{6}$/;
const BACKUP = /^\.hack-update-backup-[A-Za-z0-9]{6}$/;
const ENTRIES = new Set([
  "stage.json",
  "hack",
  "hack-config-compiler",
  "hack-lifecycle-supervisor",
  "hack-cli-compat",
  "rollback-supervisor",
  "rollback-compat",
  "rollback",
  "rollback-compiler",
]);
const BACKUP_ENTRIES = new Set([
  "manifest.json",
  "hack",
  "hack-config-compiler",
  "hack-lifecycle-supervisor",
  "hack-cli-compat",
  "assets",
  "new-assets",
]);
const SCHEMA = "hack.update-stage/v1";
export const RELEASE_BACKUP_SCHEMA = "hack.update-backup/v1";
const MAX_BACKUP_MANIFEST_BYTES = 64 * 1024;

export const DEFAULT_KEEP_COMPLETE_BACKUPS = 2;
export const DEFAULT_MAX_COMPLETE_BACKUP_AGE_MS = 7 * 24 * 60 * 60 * 1000;
export const DEFAULT_MAX_INCOMPLETE_BACKUP_AGE_MS = 24 * 60 * 60 * 1000;

export type ReleaseBackupStatus =
  | "staging"
  | "assets-displaced"
  | "assets-published"
  | "complete"
  | "rollback-uncertain";

/** Mark only a newly created directory containing regenerable executables. */
export async function markReleaseStage(stage: string, binary: string) {
  const info = await lstat(stage);
  await writeFile(
    join(stage, "stage.json"),
    JSON.stringify({
      schema: SCHEMA,
      binary,
      device: info.dev,
      inode: info.ino,
      uid: process.getuid?.(),
    }),
    { mode: 0o600, flag: "wx" }
  );
  const file = await open(join(stage, "stage.json"), "r");
  try {
    await file.sync();
  } finally {
    await file.close();
  }
}

/** Under the update lock, reclaim only recorded private executable stages.
 * Complete backup manifests and unrecognised directories are never adopted/deleted. */
export async function reclaimReleaseStages(binary: string) {
  const parent = dirname(binary);
  for (const name of await readdir(parent)) {
    if (!STAGE.test(name)) {
      continue;
    }
    const stage = join(parent, name);
    const info = await lstat(stage);
    if (
      !info.isDirectory() ||
      info.uid !== process.getuid?.() ||
      (info.mode & 0o7777) !== 0o700
    ) {
      continue;
    }
    const path = join(stage, "stage.json");
    const receipt = await lstat(path).catch(() => null);
    if (
      !receipt?.isFile() ||
      receipt.uid !== info.uid ||
      (receipt.mode & 0o7777) !== 0o600 ||
      receipt.size > 4096
    ) {
      continue;
    }
    const raw: unknown = await readFile(path, "utf8").then((text) => {
      try {
        return JSON.parse(text) as unknown;
      } catch {
        return null;
      }
    });
    if (
      !isRecord(raw) ||
      raw.schema !== SCHEMA ||
      raw.binary !== binary ||
      raw.device !== info.dev ||
      raw.inode !== info.ino ||
      raw.uid !== info.uid
    ) {
      continue;
    }
    let recognized = true;
    for (const entry of await readdir(stage)) {
      const file = await lstat(join(stage, entry));
      if (!(ENTRIES.has(entry) && file.isFile()) || file.uid !== info.uid) {
        recognized = false;
      }
    }
    if (!recognized) {
      continue;
    }
    const current = await lstat(stage);
    if (current.dev !== info.dev || current.ino !== info.ino) {
      throw new Error("Update stage identity changed; cleanup refused.");
    }
    await rm(stage, { recursive: true });
  }
}

type VerifiedReleaseBackup = {
  readonly dir: string;
  readonly name: string;
  readonly dev: number;
  readonly ino: number;
  readonly status: ReleaseBackupStatus;
  readonly createdAtMs: number | null;
  readonly completedAtMs: number | null;
  readonly hasDisplacedAssets: boolean;
};

/**
 * Make a verified private tree owner-writable before removal so read-only
 * files (such as `assets/native/hack-storage-root-witness` at 0500) can be
 * cleaned up without EACCES. Refuses symlinks and special files.
 */
export async function makeOwnedTreeWritable(path: string): Promise<void> {
  const info = await lstat(path);
  if (info.isSymbolicLink()) {
    throw new Error(`Refusing to modify symlink at ${path}.`);
  }
  if (info.isDirectory()) {
    if ((info.mode & 0o700) !== 0o700) {
      await chmod(path, (info.mode & 0o777) | 0o700);
    }
    for (const entry of await readdir(path)) {
      await makeOwnedTreeWritable(join(path, entry));
    }
  } else if (info.isFile()) {
    if ((info.mode & 0o200) === 0) {
      await chmod(path, (info.mode & 0o777) | 0o200);
    }
  } else {
    throw new Error(`Refusing to modify non-regular entry at ${path}.`);
  }
}

async function isRegularOwnedTree(
  path: string,
  expectedUid: number
): Promise<boolean> {
  const info = await lstat(path).catch(() => null);
  if (!info || info.isSymbolicLink() || info.uid !== expectedUid) {
    return false;
  }
  if (info.isDirectory()) {
    const entries = await readdir(path).catch(() => null);
    if (entries === null) {
      return false;
    }
    for (const entry of entries) {
      if (!(await isRegularOwnedTree(join(path, entry), expectedUid))) {
        return false;
      }
    }
    return true;
  }
  return info.isFile();
}

function parseIsoTimestamp(value: unknown): number | null {
  if (typeof value !== "string" || value.trim().length === 0) {
    return null;
  }
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : null;
}

function parseBackupStatus(value: unknown): ReleaseBackupStatus | null {
  if (
    value === "staging" ||
    value === "assets-displaced" ||
    value === "assets-published" ||
    value === "complete" ||
    value === "rollback-uncertain"
  ) {
    return value;
  }
  return null;
}

async function inspectOwnedBackupDir(opts: {
  readonly dir: string;
  readonly name: string;
  readonly binaryPath: string;
  readonly assetsDir: string;
}): Promise<VerifiedReleaseBackup | null> {
  const info = await lstat(opts.dir).catch(() => null);
  const currentUid = process.getuid?.();
  if (
    !info?.isDirectory() ||
    info.isSymbolicLink() ||
    currentUid === undefined ||
    info.uid !== currentUid ||
    (info.mode & 0o7777) !== 0o700
  ) {
    return null;
  }
  const manifestPath = join(opts.dir, "manifest.json");
  const receipt = await lstat(manifestPath).catch(() => null);
  if (
    !receipt?.isFile() ||
    receipt.isSymbolicLink() ||
    receipt.uid !== info.uid ||
    (receipt.mode & 0o7777) !== 0o600 ||
    receipt.size > MAX_BACKUP_MANIFEST_BYTES
  ) {
    return null;
  }
  const raw: unknown = await readFile(manifestPath, "utf8")
    .then((text) => JSON.parse(text) as unknown)
    .catch(() => null);
  if (!isRecord(raw)) {
    return null;
  }
  const status = parseBackupStatus(raw.status);
  if (
    raw.schema !== RELEASE_BACKUP_SCHEMA ||
    status === null ||
    raw.binary !== opts.binaryPath ||
    raw.assets !== opts.assetsDir ||
    raw.uid !== info.uid ||
    raw.device !== Number(info.dev) ||
    raw.inode !== Number(info.ino)
  ) {
    return null;
  }
  const entries = await readdir(opts.dir).catch(() => null);
  if (entries === null) {
    return null;
  }
  let hasDisplacedAssets = false;
  for (const entry of entries) {
    if (!BACKUP_ENTRIES.has(entry)) {
      return null;
    }
    const entryPath = join(opts.dir, entry);
    if (!(await isRegularOwnedTree(entryPath, info.uid))) {
      return null;
    }
    if (entry === "assets") {
      const assetsStat = await lstat(entryPath).catch(() => null);
      if (!assetsStat?.isDirectory()) {
        return null;
      }
      hasDisplacedAssets = true;
    }
  }
  return {
    dir: opts.dir,
    name: opts.name,
    dev: Number(info.dev),
    ino: Number(info.ino),
    status,
    createdAtMs: parseIsoTimestamp(raw.createdAt),
    completedAtMs: parseIsoTimestamp(raw.completedAt),
    hasDisplacedAssets,
  };
}

async function listVerifiedBackups(opts: {
  readonly binaryPath: string;
  readonly assetsDir: string;
}): Promise<VerifiedReleaseBackup[]> {
  const parent = dirname(opts.assetsDir);
  const names = await readdir(parent).catch(() => []);
  const verified: VerifiedReleaseBackup[] = [];
  for (const name of names) {
    if (!BACKUP.test(name)) {
      continue;
    }
    const backup = await inspectOwnedBackupDir({
      dir: join(parent, name),
      name,
      binaryPath: opts.binaryPath,
      assetsDir: opts.assetsDir,
    });
    if (backup !== null) {
      verified.push(backup);
    }
  }
  return verified;
}

async function syncDirectoryPath(path: string): Promise<void> {
  const file = await open(path, "r");
  try {
    await file.sync();
  } finally {
    await file.close();
  }
}

/**
 * Under the update lock, recover `assetsDir` if a previous update was killed
 * in the narrow window after displacing `assetsDir` into its backup directory
 * and before renaming `new-assets` into place.
 *
 * Fail-closed: if `assetsDir` already exists, nothing is touched; if more than
 * one `assets-displaced` backup holds displaced assets, refuses instead of guessing.
 */
export async function recoverDisplacedReleaseAssets(opts: {
  readonly binaryPath: string;
  readonly assetsDir: string;
}): Promise<{
  readonly recovered: boolean;
  readonly backupDir: string | null;
}> {
  const existing = await lstat(opts.assetsDir).catch(
    (error: NodeJS.ErrnoException) => {
      if (error.code === "ENOENT") {
        return null;
      }
      throw error;
    }
  );
  if (existing !== null) {
    return { recovered: false, backupDir: null };
  }

  const backups = await listVerifiedBackups(opts);
  const displaced = backups.filter(
    (backup) =>
      backup.status === "assets-displaced" && backup.hasDisplacedAssets
  );
  if (displaced.length === 0) {
    return { recovered: false, backupDir: null };
  }
  if (displaced.length > 1) {
    const dirs = displaced.map((entry) => entry.dir).join(", ");
    throw new Error(
      `Multiple interrupted update backups hold displaced assets (${dirs}); inspect and restore ${opts.assetsDir} before retrying.`
    );
  }

  const match = displaced[0];
  if (!match) {
    return { recovered: false, backupDir: null };
  }
  const current = await lstat(match.dir);
  if (Number(current.dev) !== match.dev || Number(current.ino) !== match.ino) {
    throw new Error(
      "Interrupted update backup identity changed; asset recovery refused."
    );
  }
  const stillMissing = await lstat(opts.assetsDir).catch(
    (error: NodeJS.ErrnoException) => (error.code === "ENOENT" ? null : "error")
  );
  if (stillMissing !== null) {
    throw new Error(
      "Assets target reappeared during interrupted update recovery; refusing to overwrite."
    );
  }

  await rename(join(match.dir, "assets"), opts.assetsDir);
  await syncDirectoryPath(dirname(opts.assetsDir));
  await syncDirectoryPath(match.dir);
  return { recovered: true, backupDir: match.dir };
}

/**
 * Under the update lock, reclaim only verified, strictly aged backup
 * directories whose completion phase makes removal safe. The caller must
 * validate the full installed assets tree first, including nested entries.
 *
 * Best-effort: an unexpected per-directory cleanup failure (such as EBUSY,
 * EPERM, or an identity change) skips that backup and reports it in `skipped`
 * so an unremovable old backup can never permanently block `hack update`.
 *
 * Never removes:
 * - unrecognised, foreign-owned, non-private, symlinked, or legacy backups;
 * - any `rollback-uncertain` backup;
 * - backups holding `assets/` without a live directory at the assets path;
 * - any `assets-displaced` backup that still contains displaced `assets/`;
 * - any incomplete (`staging`, `assets-published`, or already-recovered
 *   `assets-displaced`) backup younger than `maxIncompleteAgeMs` (or future-dated);
 * - the newest `keepComplete` completed backups, or any completed backup
 *   younger than `maxCompleteAgeMs` (or with an invalid/future timestamp).
 */
export async function reclaimReleaseBackups(opts: {
  readonly binaryPath: string;
  readonly assetsDir: string;
  readonly now?: () => Date;
  readonly keepComplete?: number;
  readonly maxCompleteAgeMs?: number;
  readonly maxIncompleteAgeMs?: number;
  /** Test seam for per-backup removal failure injection. */
  readonly removeDir?: (dir: string) => Promise<void>;
}): Promise<{
  readonly reclaimed: readonly string[];
  readonly skipped: readonly {
    readonly dir: string;
    readonly reason: string;
  }[];
}> {
  const nowMs = (opts.now ?? (() => new Date()))().getTime();
  const keepComplete = Math.max(
    1,
    opts.keepComplete ?? DEFAULT_KEEP_COMPLETE_BACKUPS
  );
  const maxCompleteAgeMs = Math.max(
    0,
    opts.maxCompleteAgeMs ?? DEFAULT_MAX_COMPLETE_BACKUP_AGE_MS
  );
  const maxIncompleteAgeMs = Math.max(
    0,
    opts.maxIncompleteAgeMs ?? DEFAULT_MAX_INCOMPLETE_BACKUP_AGE_MS
  );

  // A link or special file cannot establish that live assets replaced the backup.
  const liveDirectory =
    (await lstat(opts.assetsDir).catch(() => null))?.isDirectory() === true;
  const backups = await listVerifiedBackups(opts);
  const toReclaim: VerifiedReleaseBackup[] = [];

  const completeBackups = backups
    .filter(
      (
        backup
      ): backup is VerifiedReleaseBackup & { readonly completedAtMs: number } =>
        backup.status === "complete" &&
        backup.completedAtMs !== null &&
        backup.completedAtMs <= nowMs &&
        (liveDirectory || !backup.hasDisplacedAssets)
    )
    .sort(
      (a, b) =>
        b.completedAtMs - a.completedAtMs || b.name.localeCompare(a.name)
    );

  for (const backup of completeBackups.slice(keepComplete)) {
    if (nowMs - backup.completedAtMs >= maxCompleteAgeMs) {
      toReclaim.push(backup);
    }
  }

  for (const backup of backups) {
    if (!liveDirectory && backup.hasDisplacedAssets) {
      // Defense-in-depth: never reclaim any backup still holding `assets/`
      // while the live `assetsDir` is absent (e.g. failed rollback write).
      continue;
    }
    const isReclaimableIncomplete =
      backup.status === "staging" ||
      backup.status === "assets-published" ||
      (backup.status === "assets-displaced" && !backup.hasDisplacedAssets);
    if (
      !isReclaimableIncomplete ||
      backup.createdAtMs === null ||
      backup.createdAtMs > nowMs
    ) {
      continue;
    }
    if (nowMs - backup.createdAtMs >= maxIncompleteAgeMs) {
      toReclaim.push(backup);
    }
  }

  const reclaimed: string[] = [];
  const skipped: { readonly dir: string; readonly reason: string }[] = [];
  for (const candidate of toReclaim) {
    try {
      const current = await lstat(candidate.dir);
      if (
        Number(current.dev) !== candidate.dev ||
        Number(current.ino) !== candidate.ino
      ) {
        skipped.push({
          dir: candidate.dir,
          reason: "Update backup identity changed; cleanup skipped.",
        });
        continue;
      }
      await makeOwnedTreeWritable(candidate.dir);
      await (opts.removeDir ?? ((dir) => rm(dir, { recursive: true })))(
        candidate.dir
      );
      reclaimed.push(candidate.dir);
    } catch (error: unknown) {
      skipped.push({
        dir: candidate.dir,
        reason:
          error instanceof Error ? error.message : "Failed to reclaim backup.",
      });
    }
  }
  return { reclaimed, skipped };
}
