/**
 * The Hack symbol as the site, its favicon and the root README use it.
 *
 * The one source is the desktop app's one-colour mark,
 * `apps/desktop/assets/brand/hack-mark.svg` (a 22 by 20 cell pixel grid drawn
 * by `apps/desktop/scripts/hack-mark.ts`). Everything here is derived from its
 * cells, so the site and the app cannot drift. `scripts/render-brand.ts` writes
 * the files; `lib/brand.test.ts` fails when a committed file is stale.
 *
 * The symbol stands alone: no tile behind it. It follows the theme either
 * through `currentColor` (the page, as a CSS mask) or through a
 * `prefers-color-scheme` rule inside the file (the favicon).
 */

/** Ink on a light surface and on a dark one, as the desktop app's icons use. */
export const INK = { light: "#111111", dark: "#f4f4f4" } as const;

const CELLS = /<g fill="#000">(.*)<\/g>/s;

/** The mark's cells: the `<rect>` runs inside the source file's one group. */
export function markCells(source: string): string {
  const cells = CELLS.exec(source)?.[1];
  if (cells === undefined) {
    throw new Error('The Hack mark source has no <g fill="#000"> group.');
  }
  return cells;
}

const OPEN =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="-1 0 22 20" shape-rendering="crispEdges">';

/** The mark in one fixed colour, in its own 22 by 20 box. */
export function markSvg(cells: string, ink: string): string {
  return `${OPEN}<g fill="${ink}">${cells}</g></svg>\n`;
}

/**
 * The favicon: the mark centred in a square, dark ink by default and light ink
 * when the browser reports a dark colour scheme. No background.
 */
export function faviconSvg(cells: string): string {
  return (
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="-2 -2 24 24" shape-rendering="crispEdges">' +
    `<style>g{fill:${INK.light}}@media (prefers-color-scheme:dark){g{fill:${INK.dark}}}</style>` +
    `<g>${cells}</g></svg>\n`
  );
}

/** One fixed-colour square favicon, the source of the PNG fallbacks. */
export function squareSvg(cells: string, ink: string): string {
  return (
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="-2 -2 24 24" shape-rendering="crispEdges">' +
    `<g fill="${ink}">${cells}</g></svg>\n`
  );
}

/**
 * The home-screen icon. Phones do not keep transparency there, so this one has
 * a full-bleed dark ground; the phone rounds the corners itself.
 */
export function touchIconSvg(cells: string): string {
  return (
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="-8 -9 36 36" shape-rendering="crispEdges">' +
    '<rect x="-8" y="-9" width="36" height="36" fill="#0b0b0b"/>' +
    `<g fill="${INK.dark}">${cells}</g></svg>\n`
  );
}

/** Every committed SVG, by path from the repository root. */
export function brandSvgFiles(source: string): Record<string, string> {
  const cells = markCells(source);
  return {
    "site/public/brand/hack-mark.svg": markSvg(cells, "#000"),
    "site/public/brand/favicon.svg": faviconSvg(cells),
    "assets/brand/hack-mark-light.svg": markSvg(cells, INK.light),
    "assets/brand/hack-mark-dark.svg": markSvg(cells, INK.dark),
  };
}

/** The PNG fallbacks: path from the repository root, source SVG and pixel size. */
export function brandPngFiles(
  source: string
): Record<string, { svg: string; size: number }> {
  const cells = markCells(source);
  return {
    "site/public/brand/favicon-light.png": {
      svg: squareSvg(cells, INK.light),
      size: 96,
    },
    "site/public/brand/favicon-dark.png": {
      svg: squareSvg(cells, INK.dark),
      size: 96,
    },
    "site/public/brand/apple-touch-icon.png": {
      svg: touchIconSvg(cells),
      size: 180,
    },
  };
}

/** The mark's source file, by path from the repository root. */
export const MARK_SOURCE = "apps/desktop/assets/brand/hack-mark.svg";
