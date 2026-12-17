import { createHash } from "node:crypto";
import type { Stats } from "node:fs";
import {
  chmod,
  copyFile,
  lstat,
  mkdir,
  mkdtemp,
  open,
  readdir,
  readFile,
  rename,
  rm,
  writeFile,
} from "node:fs/promises";
import { dirname, join } from "node:path";
import { isRecord } from "./guards.ts";
import { withProjectsRegistryLock } from "./projects-registry-lock.ts";
import {
  makeOwnedTreeWritable,
  markReleaseStage,
  RELEASE_BACKUP_SCHEMA,
  type ReleaseBackupStatus,
  reclaimReleaseBackups,
  reclaimReleaseStages,
  recoverDisplacedReleaseAssets,
} from "./release-staging.ts";
import {
  verifyStagedReleaseCompanions,
  verifyStagedReleaseVersion,
} from "./release-version.ts";
import { escapeTerminalControls } from "./terminal-text.ts";

async function present(path: string) {
  return await lstat(path).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") {
      return null;
    }
    throw error;
  });
}

async function assertInstalledAssets(path: string, info: Stats) {
  if (!info.isDirectory()) {
    const entry = info.isSymbolicLink() ? "symlink" : "entry";
    throw new Error(
      `The updater needs a real directory at ${escapeTerminalControls(path)}. Move the ${entry} aside, create the directory and restore any custom assets as regular files before retrying.`
    );
  }
  await assertTree(path, "installed");
}

async function assertTree(path: string, tree: "installed" | "release") {
  const info = await lstat(path);
  if (info.isDirectory()) {
    for (const name of await readdir(path)) {
      await assertTree(join(path, name), tree);
    }
  } else if (!info.isFile()) {
    if (tree === "installed") {
      throw new Error(
        `Found a link or special file at ${escapeTerminalControls(path)}. Move this entry outside the assets directory before retrying. Restore any custom assets as regular files.`
      );
    }
    throw new Error(
      `Release contains a link or special file at ${escapeTerminalControls(path)}. Installation unchanged.`
    );
  }
}

// Describe the failed operation itself. A separate access check can race the write.
function backupAccessError(parent: string, cause: unknown): never {
  if (
    isRecord(cause) &&
    (cause.code === "EACCES" ||
      cause.code === "EPERM" ||
      cause.code === "EROFS")
  ) {
    throw new Error(
      `Cannot create the update backup under ${escapeTerminalControls(parent)} (${cause.code}). The updater needs write access to the parent of the assets directory. Check the location and permissions before retrying.`,
      { cause }
    );
  }
  throw cause;
}

async function syncDirectory(path: string) {
  const file = await open(path, "r");
  try {
    await file.sync();
  } finally {
    await file.close();
  }
}

async function syncTree(path: string): Promise<void> {
  const info = await lstat(path);
  if (info.isDirectory()) {
    for (const name of await readdir(path)) {
      await syncTree(join(path, name));
    }
  }
  await syncDirectory(path);
}

async function assertIdentity(path: string, expected: Stats | null) {
  const current = await present(path);
  if (current?.dev !== expected?.dev || current?.ino !== expected?.ino) {
    throw new Error(
      "Installation identity changed; refusing to replace or remove it."
    );
  }
}

/**
 * Recursively copy a verified regular tree while preserving exact source file
 * and directory modes (including 0700 on `assets/native` and 0500 on
 * `hack-storage-root-witness`). Any overwritten destination entry is made
 * owner-writable before replacement so re-updating a native install never
 * fails with EACCES.
 */
async function copyTreePreservingModes(opts: {
  readonly source: string;
  readonly dest: string;
  readonly skipTopLevel?: ReadonlySet<string>;
}): Promise<void> {
  const srcInfo = await lstat(opts.source);
  if (srcInfo.isDirectory()) {
    await mkdir(opts.dest, { recursive: true, mode: 0o700 });
    const destInfo = await lstat(opts.dest);
    if ((destInfo.mode & 0o700) !== 0o700) {
      await chmod(opts.dest, (destInfo.mode & 0o777) | 0o700);
    }
    for (const name of await readdir(opts.source)) {
      if (opts.skipTopLevel?.has(name)) {
        continue;
      }
      await copyTreePreservingModes({
        source: join(opts.source, name),
        dest: join(opts.dest, name),
      });
    }
    await chmod(opts.dest, srcInfo.mode & 0o777);
    return;
  }
  if (!srcInfo.isFile()) {
    throw new Error(
      `Install tree contains a link or special file at ${escapeTerminalControls(opts.source)}. Installation unchanged.`
    );
  }
  const existing = await present(opts.dest);
  if (existing !== null) {
    if (existing.isDirectory()) {
      await makeOwnedTreeWritable(opts.dest);
      await rm(opts.dest, { recursive: true });
    } else if (existing.isFile() && (existing.mode & 0o200) === 0) {
      await chmod(opts.dest, (existing.mode & 0o777) | 0o200);
    }
  }
  await copyFile(opts.source, opts.dest);
  await chmod(opts.dest, srcInfo.mode & 0o777);
}

async function stageReleaseAssets(opts: {
  readonly oldAssets: Stats | null;
  readonly assetsDir: string;
  readonly extractedReleaseDir: string;
  readonly assetsStage: string;
}): Promise<void> {
  const releaseAssets = join(opts.extractedReleaseDir, "assets");
  const releaseNative = join(releaseAssets, "native");
  const hasReleaseAssets = Boolean(await present(releaseAssets));
  const hasReleaseNative = Boolean(await present(releaseNative));

  await mkdir(opts.assetsStage, { mode: 0o700 });
  if (opts.oldAssets) {
    // When the incoming release ships `assets/native`, replace that directory
    // cleanly rather than merging stale or 0500 native files from the old tree.
    await copyTreePreservingModes({
      source: opts.assetsDir,
      dest: opts.assetsStage,
      skipTopLevel: hasReleaseNative ? new Set(["native"]) : undefined,
    });
    // Ensure the stage root stays writable while incoming files are overlaid.
    await chmod(opts.assetsStage, 0o700);
  }
  if (hasReleaseAssets) {
    for (const name of await readdir(releaseAssets)) {
      await copyTreePreservingModes({
        source: join(releaseAssets, name),
        dest: join(opts.assetsStage, name),
      });
    }
  }
  // The runtime checks for exactly 0755, even if tar applied umask 077.
  // Only normalize a new bundle. Keep any carried-over native assets intact.
  if (hasReleaseNative) {
    const agent = join(opts.assetsStage, "native", "hack-vm-agent");
    if ((await present(agent))?.isFile()) {
      await chmod(agent, 0o755);
    }
  }
  const releaseBinaries = join(opts.extractedReleaseDir, "binaries");
  if (await present(releaseBinaries)) {
    await copyTreePreservingModes({
      source: releaseBinaries,
      dest: join(opts.assetsStage, "binaries"),
    });
  }
}

type ReleaseBackupManifest = {
  readonly schema: typeof RELEASE_BACKUP_SCHEMA;
  readonly version: string;
  readonly status: ReleaseBackupStatus;
  readonly createdAt: string;
  readonly completedAt: string | null;
  readonly uid: number | null;
  readonly device: number;
  readonly inode: number;
  readonly binary: string;
  readonly assets: string;
  readonly previousBinary: string | null;
  readonly previousAssets: string | null;
  readonly previousSha256: string | null;
  readonly installedSha256: string;
  readonly compiler: string | null;
  readonly installedCompilerSha256: string | null;
  readonly previousCompiler: string | null;
  readonly previousCompilerSha256: string | null;
  readonly supervisor: string | null;
  readonly installedSupervisorSha256: string | null;
  readonly previousSupervisor: string | null;
  readonly previousSupervisorSha256: string | null;
};

async function writeManifestAtomic(
  backupDir: string,
  manifest: ReleaseBackupManifest
): Promise<void> {
  const finalPath = join(backupDir, "manifest.json");
  const tempPath = join(backupDir, ".manifest.json.tmp");
  await writeFile(tempPath, `${JSON.stringify(manifest, null, 2)}\n`, {
    mode: 0o600,
  });
  const handle = await open(tempPath, "r");
  try {
    await handle.sync();
  } finally {
    await handle.close();
  }
  await rename(tempPath, finalPath);
  await syncDirectory(backupDir);
}

/** Stage whole asset trees, publish the binary last, and retain a value-free backup manifest. */
export async function publishRelease(opts: {
  readonly version: string;
  readonly extractedReleaseDir: string;
  readonly binaryPath: string;
  readonly assetsDir: string;
  /** Fault injection only; never selected by environment or CLI input. */
  readonly checkpoint?: (phase: string) => void;
  /** Injectable clock for deterministic backup timestamp and age tests. */
  readonly now?: () => Date;
  readonly keepCompleteBackups?: number;
  readonly maxCompleteBackupAgeMs?: number;
  readonly maxIncompleteBackupAgeMs?: number;
}) {
  const now = opts.now ?? (() => new Date());
  const assetsParent = dirname(opts.assetsDir);
  await mkdir(dirname(opts.binaryPath), { recursive: true });
  await mkdir(assetsParent, { recursive: true }).catch((cause: unknown) =>
    backupAccessError(assetsParent, cause)
  );
  return await withProjectsRegistryLock({
    lockPath: `${opts.binaryPath}.update.lock`,
    label: "CLI update",
    run: async () => {
      await reclaimReleaseStages(opts.binaryPath);
      await recoverDisplacedReleaseAssets({
        binaryPath: opts.binaryPath,
        assetsDir: opts.assetsDir,
      });
      const oldBinary = await present(opts.binaryPath);
      const oldAssets = await present(opts.assetsDir);
      const compilerPath = join(
        dirname(opts.binaryPath),
        "hack-config-compiler"
      );
      const oldCompiler = await present(compilerPath);
      const compilerSource = join(
        opts.extractedReleaseDir,
        "hack-config-compiler"
      );
      const hasCompiler = Boolean(await present(compilerSource));
      const supervisorPath = join(
        dirname(opts.binaryPath),
        "hack-lifecycle-supervisor"
      );
      const oldSupervisor = await present(supervisorPath);
      const supervisorSource = join(
        opts.extractedReleaseDir,
        "hack-lifecycle-supervisor"
      );
      const hasSupervisor = Boolean(await present(supervisorSource));
      if (
        (oldBinary && !oldBinary.isFile()) ||
        (oldCompiler && !oldCompiler.isFile()) ||
        (oldSupervisor && !oldSupervisor.isFile())
      ) {
        throw new Error(
          "Refused non-regular installation target; installation unchanged."
        );
      }
      if (oldAssets) {
        await assertInstalledAssets(opts.assetsDir, oldAssets);
      }
      await assertTree(opts.extractedReleaseDir, "release");
      // A rejected link anywhere in the installed tree can point to the last
      // copy of a file in an otherwise expired backup. Validate before cleanup.
      const backupCleanup = await reclaimReleaseBackups({
        binaryPath: opts.binaryPath,
        assetsDir: opts.assetsDir,
        now,
        keepComplete: opts.keepCompleteBackups,
        maxCompleteAgeMs: opts.maxCompleteBackupAgeMs,
        maxIncompleteAgeMs: opts.maxIncompleteBackupAgeMs,
      });
      const backup = await mkdtemp(
        join(assetsParent, ".hack-update-backup-")
      ).catch((cause: unknown) => backupAccessError(assetsParent, cause));
      await chmod(backup, 0o700);
      const backupInfo = await lstat(backup);
      const assetsStage = join(backup, "new-assets");
      const oldAssetsPath = join(backup, "assets");
      const previousBinary = join(backup, "hack");
      const binaryStage = await mkdtemp(
        join(dirname(opts.binaryPath), ".hack-update-stage-")
      );
      await chmod(binaryStage, 0o700);
      let assetsMoved = false;
      let assetsPublished = false;
      let binaryPublished = false;
      let compilerPublished = false;
      let supervisorPublished = false;
      let complete = false;
      let assetsIdentity: Stats | null = null;
      let binaryIdentity: Stats | null = null;
      let compilerIdentity: Stats | null = null;
      let supervisorIdentity: Stats | null = null;
      let manifest: ReleaseBackupManifest | null = null;
      try {
        await markReleaseStage(binaryStage, opts.binaryPath);
        await stageReleaseAssets({
          oldAssets,
          assetsDir: opts.assetsDir,
          extractedReleaseDir: opts.extractedReleaseDir,
          assetsStage,
        });
        if (oldBinary) {
          await copyFile(opts.binaryPath, previousBinary);
        }
        if (oldCompiler) {
          await copyFile(compilerPath, join(backup, "hack-config-compiler"));
        }
        if (hasCompiler) {
          await copyFile(
            compilerSource,
            join(binaryStage, "hack-config-compiler")
          );
          await chmod(join(binaryStage, "hack-config-compiler"), 0o755);
        }
        if (oldSupervisor) {
          await copyFile(
            supervisorPath,
            join(backup, "hack-lifecycle-supervisor")
          );
        }
        if (hasSupervisor) {
          await copyFile(
            supervisorSource,
            join(binaryStage, "hack-lifecycle-supervisor")
          );
          await chmod(join(binaryStage, "hack-lifecycle-supervisor"), 0o755);
        }
        const next = join(binaryStage, "hack");
        await copyFile(join(opts.extractedReleaseDir, "hack"), next);
        await chmod(next, 0o755);
        const file = await open(next, "r");
        try {
          await file.sync();
        } finally {
          await file.close();
        }
        const hash = (bytes: Buffer) =>
          createHash("sha256").update(bytes).digest("hex");
        manifest = {
          schema: RELEASE_BACKUP_SCHEMA,
          version: opts.version,
          status: "staging",
          createdAt: now().toISOString(),
          completedAt: null,
          uid: process.getuid?.() ?? null,
          device: Number(backupInfo.dev),
          inode: Number(backupInfo.ino),
          binary: opts.binaryPath,
          assets: opts.assetsDir,
          previousBinary: oldBinary ? previousBinary : null,
          previousAssets: oldAssets ? oldAssetsPath : null,
          previousSha256: oldBinary
            ? hash(await readFile(previousBinary))
            : null,
          installedSha256: hash(await readFile(next)),
          compiler: hasCompiler ? compilerPath : null,
          installedCompilerSha256: hasCompiler
            ? hash(await readFile(join(binaryStage, "hack-config-compiler")))
            : null,
          previousCompiler: oldCompiler
            ? join(backup, "hack-config-compiler")
            : null,
          previousCompilerSha256: oldCompiler
            ? hash(await readFile(join(backup, "hack-config-compiler")))
            : null,
          supervisor: hasSupervisor ? supervisorPath : null,
          installedSupervisorSha256: hasSupervisor
            ? hash(
                await readFile(join(binaryStage, "hack-lifecycle-supervisor"))
              )
            : null,
          previousSupervisor: oldSupervisor
            ? join(backup, "hack-lifecycle-supervisor")
            : null,
          previousSupervisorSha256: oldSupervisor
            ? hash(await readFile(join(backup, "hack-lifecycle-supervisor")))
            : null,
        };
        await writeManifestAtomic(backup, manifest);
        await syncTree(backup);
        await syncTree(binaryStage);
        await verifyStagedReleaseVersion(next, opts.version);
        await verifyStagedReleaseCompanions({
          cli: next,
          supervisor: hasSupervisor
            ? join(binaryStage, "hack-lifecycle-supervisor")
            : null,
          compiler: hasCompiler
            ? join(binaryStage, "hack-config-compiler")
            : null,
        });
        opts.checkpoint?.("staged");
        assetsIdentity = await lstat(assetsStage);
        binaryIdentity = await lstat(next);
        if (hasCompiler) {
          compilerIdentity = await lstat(
            join(binaryStage, "hack-config-compiler")
          );
        }
        if (hasSupervisor) {
          supervisorIdentity = await lstat(
            join(binaryStage, "hack-lifecycle-supervisor")
          );
        }
        await assertIdentity(opts.assetsDir, oldAssets);
        if (oldAssets) {
          // Record `assets-displaced` before moving `assetsDir` so a kill at
          // any point while `assetsDir` is absent is unambiguously recoverable.
          manifest = { ...manifest, status: "assets-displaced" };
          await writeManifestAtomic(backup, manifest);
          await rename(opts.assetsDir, oldAssetsPath);
          assetsMoved = true;
          opts.checkpoint?.("assets-displaced");
        }
        await rename(assetsStage, opts.assetsDir);
        assetsPublished = true;
        // Narrow kill window between rename above and this manifest update:
        // leaves one `assets-displaced` backup while live `assetsDir` exists
        // (recovery ignores it because `assetsDir` is present; cleanup retains it).
        manifest = { ...manifest, status: "assets-published" };
        await writeManifestAtomic(backup, manifest);
        opts.checkpoint?.("assets-published");
        if (hasCompiler) {
          await assertIdentity(compilerPath, oldCompiler);
          await rename(join(binaryStage, "hack-config-compiler"), compilerPath);
          compilerPublished = true;
        }
        if (hasSupervisor) {
          await assertIdentity(supervisorPath, oldSupervisor);
          await rename(
            join(binaryStage, "hack-lifecycle-supervisor"),
            supervisorPath
          );
          supervisorPublished = true;
        }
        opts.checkpoint?.("compiler-published");
        opts.checkpoint?.("supervisor-published");
        await assertIdentity(opts.binaryPath, oldBinary);
        await rename(next, opts.binaryPath);
        binaryPublished = true;
        await syncDirectory(dirname(opts.binaryPath));
        await syncDirectory(dirname(opts.assetsDir));
        opts.checkpoint?.("binary-published");
        await writeManifestAtomic(backup, {
          ...manifest,
          status: "complete",
          completedAt: now().toISOString(),
        });
        complete = true;
        return {
          backupManifest: join(backup, "manifest.json"),
          // The file now at binaryPath, as verified here: the rename keeps
          // the staged inode. The post-update step re-checks it before it
          // runs that path (HACK-2216).
          installedBinary: {
            dev: Number(binaryIdentity.dev),
            ino: Number(binaryIdentity.ino),
            sha256: manifest.installedSha256,
          },
          ...(backupCleanup.skipped.length > 0
            ? { backupCleanupWarnings: backupCleanup.skipped }
            : {}),
        };
      } catch (error) {
        try {
          if (binaryPublished) {
            await assertIdentity(opts.binaryPath, binaryIdentity);
            if (oldBinary) {
              const rollback = join(binaryStage, "rollback");
              await copyFile(previousBinary, rollback);
              await chmod(rollback, oldBinary.mode & 0o777);
              await rename(rollback, opts.binaryPath);
            } else {
              await rm(opts.binaryPath);
            }
          }
          if (compilerPublished) {
            await assertIdentity(compilerPath, compilerIdentity);
            if (oldCompiler) {
              const rollback = join(binaryStage, "rollback-compiler");
              await copyFile(join(backup, "hack-config-compiler"), rollback);
              await chmod(rollback, oldCompiler.mode & 0o777);
              await rename(rollback, compilerPath);
            } else {
              await rm(compilerPath);
            }
          }
          if (supervisorPublished) {
            await assertIdentity(supervisorPath, supervisorIdentity);
            if (oldSupervisor) {
              const rollback = join(binaryStage, "rollback-supervisor");
              await copyFile(
                join(backup, "hack-lifecycle-supervisor"),
                rollback
              );
              await chmod(rollback, oldSupervisor.mode & 0o777);
              await rename(rollback, supervisorPath);
            } else {
              await rm(supervisorPath);
            }
          }
          if (assetsPublished) {
            await assertIdentity(opts.assetsDir, assetsIdentity);
            if (assetsMoved && manifest !== null) {
              // Transition back to `assets-displaced` before removing live
              // `assetsDir` so a hard kill before `rename(oldAssetsPath, assetsDir)`
              // is recovered by the next update rather than losing old assets.
              manifest = { ...manifest, status: "assets-displaced" };
              await writeManifestAtomic(backup, manifest);
            }
            await makeOwnedTreeWritable(opts.assetsDir);
            await rm(opts.assetsDir, { recursive: true });
            opts.checkpoint?.("rollback-assets-removed");
          }
          if (assetsMoved) {
            await assertIdentity(opts.assetsDir, null);
            await rename(oldAssetsPath, opts.assetsDir);
          }
          await syncDirectory(dirname(opts.binaryPath));
          await syncDirectory(dirname(opts.assetsDir));
        } catch {
          // Keep the complete old copies and manifest if rollback itself is uncertain.
          if (manifest !== null) {
            await writeManifestAtomic(backup, {
              ...manifest,
              status: "rollback-uncertain",
              completedAt: null,
            }).catch(() => undefined);
          }
          complete = true;
          throw new Error(
            `Update rollback could not be confirmed. Keep the backup manifest at ${join(backup, "manifest.json")} and inspect before retrying.`
          );
        }
        throw error;
      } finally {
        await makeOwnedTreeWritable(binaryStage).catch(() => undefined);
        await rm(binaryStage, { recursive: true, force: true });
        if (!complete) {
          await makeOwnedTreeWritable(backup).catch(() => undefined);
          await rm(backup, { recursive: true, force: true });
        }
      }
    },
  });
}
