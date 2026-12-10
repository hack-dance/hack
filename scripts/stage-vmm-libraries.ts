#!/usr/bin/env bun
import { chmodSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import {
  loadVmmRecipe,
  verifyVmmProviderArchive,
} from "./build-vmm-provider-archive.ts";
import {
  deterministicGzip,
  type TarEntry,
  writeTar,
} from "./lib/deterministic-tar.ts";

function buildAgentRootfsArchive(opts: {
  readonly entries: readonly TarEntry[];
  readonly archivePrefix: string;
  readonly mtime: number;
}): Uint8Array | null {
  const prefixWithSlash = `${opts.archivePrefix}/`;
  const rootEntry = opts.entries.find(
    (entry) => entry.path === opts.archivePrefix && entry.type === "directory"
  );
  if (!rootEntry) {
    return null;
  }

  const rootName = basename(opts.archivePrefix);
  const rewritten: TarEntry[] = [
    {
      ...rootEntry,
      path: rootName,
    },
  ];
  for (const entry of opts.entries) {
    if (!entry.path.startsWith(prefixWithSlash)) {
      continue;
    }
    const rel = entry.path.slice(prefixWithSlash.length);
    rewritten.push({
      ...entry,
      path: `${rootName}/${rel}`,
    });
  }
  return deterministicGzip(writeTar(rewritten, opts.mtime));
}

function writeStagedFile(path: string, data: Uint8Array, mode: number): void {
  writeFileSync(path, data, { flag: "wx", mode });
  // Explicitly enforce mode after creation so a strict process umask (e.g. umask 077
  // in build-native-candidate.sh) cannot strip group/other read permissions.
  chmodSync(path, mode);
}

/**
 * Verify a standalone `hack-vmm` provider archive against an independently
 * supplied SHA-256 digest and stage all VMM runtime libraries and guest inputs
 * as flat regular files inside `destination` (`assets/native`):
 * - `libkrun.dylib`, `libkrunfw.5.dylib`, `libkrunfw.dylib`
 * - `storage-template.ext4.zst`, `overlay-template.ext4.zst` (when present)
 * - `agent-rootfs.tar.gz` (deterministic flat archive of `agent-rootfs/`, when
 *   present) so the release tarball and installed `assets/` tree stay 100%
 *   symlink-free for installed v4/v5 self-updaters and atomic reinstalls.
 */
const SHA256_HEX = /^[a-f0-9]{64}$/;

export function stageVmmLibraries(opts: {
  readonly archive: string;
  readonly sha256: string;
  readonly destination: string;
}): void {
  if (!SHA256_HEX.test(opts.sha256)) {
    throw new Error("A reviewed provider archive SHA-256 is required.");
  }
  const recipe = loadVmmRecipe();
  const verified = verifyVmmProviderArchive({
    archiveBytes: readFileSync(opts.archive),
    expectedSha256: opts.sha256,
    recipe,
  });
  const files = [
    ["libkrun.dylib", recipe.contents.libkrun],
    ["libkrunfw.5.dylib", recipe.contents.libkrunfw],
    ["libkrunfw.dylib", recipe.contents.libkrunfw],
  ] as const;
  for (const [name, source] of files) {
    const entry = verified.entries.find(
      (item) => item.path === `${recipe.directory}/${source}`
    );
    if (entry?.type !== "file") {
      throw new Error(`Missing verified library: ${source}`);
    }
    writeStagedFile(join(opts.destination, name), entry.data, 0o644);
  }

  const guest = recipe.guest_contents;
  if (guest) {
    for (const source of [guest.storage_template, guest.overlay_template]) {
      const entry = verified.entries.find(
        (item) => item.path === `${recipe.directory}/${source}`
      );
      if (entry?.type === "file") {
        writeStagedFile(
          join(opts.destination, basename(source)),
          entry.data,
          0o644
        );
      }
    }
    const agentRootfsTarGz = buildAgentRootfsArchive({
      entries: verified.entries,
      archivePrefix: `${recipe.directory}/${guest.agent_rootfs}`,
      mtime: recipe.mtime,
    });
    if (agentRootfsTarGz) {
      writeStagedFile(
        join(opts.destination, `${basename(guest.agent_rootfs)}.tar.gz`),
        agentRootfsTarGz,
        0o644
      );
    }
  }
}

if (import.meta.main) {
  const [archive, sha256, destination] = Bun.argv.slice(2);
  if (!(archive && sha256 && destination) || Bun.argv.length !== 5) {
    throw new Error(
      "Usage: stage-vmm-libraries.ts ARCHIVE REVIEWED_SHA256 NEW_NATIVE_DIRECTORY"
    );
  }
  stageVmmLibraries({ archive, sha256, destination });
}
