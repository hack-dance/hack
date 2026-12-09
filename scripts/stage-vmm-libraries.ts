#!/usr/bin/env bun
import {
  chmodSync,
  mkdirSync,
  readFileSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join } from "node:path";
import {
  loadVmmRecipe,
  verifyVmmProviderArchive,
} from "./build-vmm-provider-archive.ts";
import type { TarEntry } from "./lib/deterministic-tar.ts";

function stageAgentRootfs(opts: {
  readonly entries: readonly TarEntry[];
  readonly archivePrefix: string;
  readonly targetRoot: string;
}): void {
  const prefixWithSlash = `${opts.archivePrefix}/`;
  const hasRoot = opts.entries.some(
    (entry) => entry.path === opts.archivePrefix && entry.type === "directory"
  );
  if (!hasRoot) {
    return;
  }

  mkdirSync(opts.targetRoot, { mode: 0o755 });
  const children = opts.entries.filter((entry) =>
    entry.path.startsWith(prefixWithSlash)
  );
  const dirsToRestore: { readonly path: string; readonly mode: number }[] = [];

  for (const entry of children) {
    if (entry.type !== "directory") {
      continue;
    }
    const rel = entry.path.slice(prefixWithSlash.length);
    const full = join(opts.targetRoot, rel);
    mkdirSync(full, { mode: (entry.mode & 0o7777) | 0o700 });
    dirsToRestore.push({ path: full, mode: entry.mode & 0o7777 });
  }

  for (const entry of children) {
    const rel = entry.path.slice(prefixWithSlash.length);
    const full = join(opts.targetRoot, rel);
    if (entry.type === "file") {
      writeFileSync(full, entry.data, {
        flag: "wx",
        mode: entry.mode & 0o7777,
      });
    } else if (entry.type === "symlink") {
      symlinkSync(entry.linkname, full);
    }
  }

  // Restore exact directory permissions deepest-first so read-only directories
  // (such as var/empty with 0o500) do not block staging their descendants.
  dirsToRestore.sort(
    (a, b) => b.path.split("/").length - a.path.split("/").length
  );
  for (const dir of dirsToRestore) {
    chmodSync(dir.path, dir.mode);
  }
}

/**
 * Prototype build-time input, not a runtime download. The digest must come from
 * a separately reviewed build receipt; an archive's own checksums prove only
 * consistency. Production workflows still need a committed, qualified pin.
 * Materialize the firmware alias so the existing flat native installer can copy
 * regular files. The destination is the build's new assets/native directory;
 * when the archive includes guest inputs, compressed disk templates are staged
 * as flat regular files in `destination` and `agent-rootfs/` is staged beside
 * `destination` (`dirname(destination)/agent-rootfs`) so `assets/native` stays
 * flat for the release installer while `artifact::resolve_agent_rootfs` finds it.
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
    writeFileSync(join(opts.destination, name), entry.data, {
      flag: "wx",
      mode: 0o644,
    });
  }

  const guest = recipe.guest_contents;
  if (guest) {
    for (const source of [guest.storage_template, guest.overlay_template]) {
      const entry = verified.entries.find(
        (item) => item.path === `${recipe.directory}/${source}`
      );
      if (entry?.type === "file") {
        writeFileSync(join(opts.destination, basename(source)), entry.data, {
          flag: "wx",
          mode: 0o644,
        });
      }
    }
    stageAgentRootfs({
      entries: verified.entries,
      archivePrefix: `${recipe.directory}/${guest.agent_rootfs}`,
      targetRoot: join(dirname(opts.destination), basename(guest.agent_rootfs)),
    });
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
