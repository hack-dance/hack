#!/usr/bin/env bun
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  loadVmmRecipe,
  verifyVmmProviderArchive,
} from "./build-vmm-provider-archive.ts";

/**
 * Prototype build-time input, not a runtime download. The digest must come from
 * a separately reviewed build receipt; an archive's own checksums prove only
 * consistency. Production workflows still need a committed, qualified pin.
 * Materialize the firmware alias so the existing flat native installer can copy
 * regular files. The destination is the build's new assets/native directory.
 */
export function stageVmmLibraries(opts: {
  readonly archive: string;
  readonly sha256: string;
  readonly destination: string;
}): void {
  if (!/^[a-f0-9]{64}$/.test(opts.sha256)) {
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
