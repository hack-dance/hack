/**
 * Writes the Hack symbol files the site and the root README use, from the
 * desktop app's mark. Run from the repository root or from `site/`:
 *
 *   bun site/scripts/render-brand.ts
 *
 * The SVGs are written always. The PNG fallbacks need `rsvg-convert` (librsvg)
 * on PATH; without it they are left as they are and the script says so.
 */
import { spawnSync } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { brandPngFiles, brandSvgFiles, MARK_SOURCE } from "../lib/brand";

const root = resolve(import.meta.dirname, "../..");
const source = await readFile(resolve(root, MARK_SOURCE), "utf8");

for (const [path, svg] of Object.entries(brandSvgFiles(source))) {
  const target = resolve(root, path);
  await mkdir(dirname(target), { recursive: true });
  await writeFile(target, svg);
  process.stdout.write(`wrote ${path}\n`);
}

for (const [path, { svg, size }] of Object.entries(brandPngFiles(source))) {
  const target = resolve(root, path);
  const convert = spawnSync(
    "rsvg-convert",
    ["-w", String(size), "-h", String(size), "-o", target],
    { input: svg, stdio: ["pipe", "ignore", "inherit"] }
  );
  if (convert.error) {
    process.stdout.write(
      "rsvg-convert is not on PATH: PNG fallbacks were not regenerated.\n"
    );
    break;
  }
  if (convert.status !== 0) {
    throw new Error(`rsvg-convert failed for ${path}`);
  }
  process.stdout.write(`wrote ${path}\n`);
}
