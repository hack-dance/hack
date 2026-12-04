/**
 * The Hack symbol as the agent plugins present it in a client's plugin list.
 *
 * The one source is the desktop app's one-colour mark,
 * `apps/desktop/assets/brand/hack-mark.svg` (a 22 by 20 cell pixel grid). Its
 * cells are copied below so that the generator needs only `src/` (release
 * preparation runs it from a tree without the desktop app).
 * `scripts/generate-agent-plugins.ts` writes the images into each plugin's
 * `assets/` folder. `tests/agent-plugin-generation.test.ts` fails when the
 * copy differs from the app's file or a committed image is stale, so the
 * listing cannot drift from the app.
 *
 * Plugin clients ask for square images of at least 48 by 48. The mark is
 * centred in a 96 by 96 box with no tile behind it. The primary file follows
 * the viewer's colour scheme by itself, for a client that reads only `logo`;
 * the dark file is fixed light ink, for a client that reads `logoDark`.
 */

/** Ink on a light surface and on a dark one, as the desktop app's icons use. */
export const PLUGIN_BRAND_INK = { light: "#111111", dark: "#F4F4F4" } as const;

/** The mark's source file, by path from the repository root. */
export const PLUGIN_BRAND_MARK_SOURCE =
  "apps/desktop/assets/brand/hack-mark.svg";

/** Plugin-relative paths of the generated image files. */
export const PLUGIN_BRAND_ASSETS = {
  logo: "assets/logo.svg",
  logoDark: "assets/logo-dark.svg",
} as const;

/**
 * Presentation fields every Hack plugin shares in its OpenAI `interface`
 * block. The composer icon is the same image as the logo.
 */
export const PLUGIN_BRAND_INTERFACE = {
  brandColor: PLUGIN_BRAND_INK.light,
  brandColorDark: PLUGIN_BRAND_INK.dark,
  composerIcon: `./${PLUGIN_BRAND_ASSETS.logo}`,
  composerIconDark: `./${PLUGIN_BRAND_ASSETS.logoDark}`,
  logo: `./${PLUGIN_BRAND_ASSETS.logo}`,
  logoDark: `./${PLUGIN_BRAND_ASSETS.logoDark}`,
} as const;

const CELLS = /<g fill="#000">(.*)<\/g>/s;

/** The cells of a mark file: the `<rect>` runs inside its one group. */
export function pluginBrandMarkCells(source: string): string {
  const cells = CELLS.exec(source)?.[1];
  if (cells === undefined) {
    throw new Error('The Hack mark source has no <g fill="#000"> group.');
  }
  return cells;
}

/** The mark's cells, equal to those of {@link PLUGIN_BRAND_MARK_SOURCE}. */
export const PLUGIN_BRAND_MARK_CELLS =
  '<rect x="3" y="0" width="14" height="1"/><rect x="1" y="1" width="18" height="1"/><rect x="1" y="2" width="2" height="1"/><rect x="17" y="2" width="2" height="1"/><rect x="0" y="3" width="2" height="1"/><rect x="18" y="3" width="2" height="1"/><rect x="1" y="4" width="2" height="1"/><rect x="19" y="4" width="2" height="1"/><rect x="0" y="5" width="2" height="1"/><rect x="18" y="5" width="2" height="1"/><rect x="0" y="6" width="2" height="1"/><rect x="4" y="6" width="2" height="1"/><rect x="18" y="6" width="2" height="1"/><rect x="0" y="7" width="2" height="1"/><rect x="5" y="7" width="2" height="1"/><rect x="18" y="7" width="2" height="1"/><rect x="0" y="8" width="2" height="1"/><rect x="6" y="8" width="2" height="1"/><rect x="18" y="8" width="2" height="1"/><rect x="0" y="9" width="2" height="1"/><rect x="5" y="9" width="2" height="1"/><rect x="18" y="9" width="2" height="1"/><rect x="0" y="10" width="2" height="1"/><rect x="4" y="10" width="2" height="1"/><rect x="18" y="10" width="2" height="1"/><rect x="0" y="11" width="2" height="1"/><rect x="10" y="11" width="6" height="1"/><rect x="18" y="11" width="2" height="1"/><rect x="-1" y="12" width="2" height="1"/><rect x="9" y="12" width="6" height="1"/><rect x="17" y="12" width="2" height="1"/><rect x="0" y="13" width="2" height="1"/><rect x="18" y="13" width="2" height="1"/><rect x="0" y="14" width="2" height="1"/><rect x="18" y="14" width="2" height="1"/><rect x="0" y="15" width="2" height="1"/><rect x="18" y="15" width="2" height="1"/><rect x="0" y="16" width="2" height="1"/><rect x="18" y="16" width="2" height="1"/><rect x="1" y="17" width="2" height="1"/><rect x="17" y="17" width="2" height="1"/><rect x="1" y="18" width="18" height="1"/><rect x="3" y="19" width="14" height="1"/>';

// The cells span x -1..21 and y 0..20. A 24 by 24 cell box from (-2, -2)
// centres them; four pixels per cell gives the 96 by 96 image.
const OPEN =
  '<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96" viewBox="0 0 96 96" shape-rendering="crispEdges">';
const PLACE = 'transform="translate(8 8) scale(4)"';

/** Every generated plugin image, keyed by its plugin-relative path. */
export function renderPluginBrandAssets(
  cells: string = PLUGIN_BRAND_MARK_CELLS
): ReadonlyMap<string, string> {
  const { light, dark } = PLUGIN_BRAND_INK;
  return new Map([
    [
      PLUGIN_BRAND_ASSETS.logo,
      `${OPEN}<style>g{fill:${light}}@media (prefers-color-scheme:dark){g{fill:${dark}}}</style>` +
        `<g ${PLACE}>${cells}</g></svg>\n`,
    ],
    [
      PLUGIN_BRAND_ASSETS.logoDark,
      `${OPEN}<g fill="${dark}" ${PLACE}>${cells}</g></svg>\n`,
    ],
  ]);
}
