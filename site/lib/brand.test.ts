import { expect, test } from "bun:test";
import { access, readFile } from "node:fs/promises";
import { resolve } from "node:path";
import {
  brandPngFiles,
  brandSvgFiles,
  faviconSvg,
  INK,
  MARK_SOURCE,
  markCells,
} from "@/lib/brand";

const root = resolve(import.meta.dirname, "../..");
const source = await readFile(resolve(root, MARK_SOURCE), "utf8");

test("every committed symbol file is what the desktop app's mark gives", async () => {
  for (const [path, expected] of Object.entries(brandSvgFiles(source))) {
    const committed = await readFile(resolve(root, path), "utf8");
    expect(committed, `${path}: run bun site/scripts/render-brand.ts`).toBe(
      expected
    );
  }
});

test("the favicon has no background and follows the colour scheme", () => {
  const svg = faviconSvg(markCells(source));
  expect(svg).toContain(`g{fill:${INK.light}}`);
  expect(svg).toContain(
    `@media (prefers-color-scheme:dark){g{fill:${INK.dark}}}`
  );
  // Only the mark's own cells: none of them spans the whole square.
  expect(svg).not.toContain('width="24"');
});

test("the PNG fallbacks exist", async () => {
  for (const path of Object.keys(brandPngFiles(source))) {
    await access(resolve(root, path));
  }
});

test("a mark source without its group is refused", () => {
  expect(() => markCells("<svg></svg>")).toThrow("no <g");
});
