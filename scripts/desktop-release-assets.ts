import { lstat, readdir } from "node:fs/promises";
import { join } from "node:path";

import { digest } from "./installer/integrity.ts";

const versionPattern = /^\d+\.\d+\.\d+(?:-next\.\d+)?$(?![\s\S])/;
export const desktopSums = "SHA256SUMS-desktop";

export function desktopDownloads(version: string): string[] {
  if (!versionPattern.test(version)) {
    throw new Error("Expected a stable or next desktop release version");
  }
  const prefix = `hack-desktop-${version}`;
  return ["arm64", "x86_64"].flatMap((arch) => [
    `${prefix}-darwin-${arch}.dmg`,
    `${prefix}-darwin-${arch}.zip`,
    `${prefix}-linux-${arch}.tar.gz`,
    `${prefix}-linux-${arch}.deb`,
  ]);
}

/** Validate the four native builds before retaining or publishing their downloads. */
export async function desktopReleaseAssets({
  root,
  version,
  writeSums = false,
}: {
  root: string;
  version: string;
  writeSums?: boolean;
}): Promise<string[]> {
  const downloads = desktopDownloads(version);
  const assets = [...downloads, desktopSums];
  const expected = writeSums ? downloads : assets;
  if (
    JSON.stringify((await readdir(root)).sort()) !==
    JSON.stringify([...expected].sort())
  ) {
    throw new Error("Incomplete or unexpected desktop release files");
  }
  for (const name of expected) {
    const stat = await lstat(join(root, name));
    if (!stat.isFile() || stat.nlink !== 1 || stat.size === 0) {
      throw new Error(`Expected a non-empty regular file: ${name}`);
    }
  }
  const sums = downloads
    .map((name) => `${digest(join(root, name))}  ${name}\n`)
    .join("");
  const manifest = Bun.file(join(root, desktopSums));
  if (writeSums) {
    await Bun.write(manifest, sums);
  } else if ((await manifest.text()) !== sums) {
    throw new Error("Desktop downloads differ from SHA256SUMS-desktop");
  }
  return assets;
}

if (import.meta.main) {
  const [mode, root, version] = Bun.argv.slice(2);
  if (!((mode === "assemble" || mode === "verify") && root && version)) {
    throw new Error(
      "Usage: desktop-release-assets.ts assemble|verify DIR VERSION"
    );
  }
  await desktopReleaseAssets({ root, version, writeSums: mode === "assemble" });
}
