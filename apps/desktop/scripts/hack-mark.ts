/**
 * The Hack mark: a 20 x 20 pixel frame holding a shell prompt (`>_`), with
 * two rows shifted by one pixel for the glitch. Prints the one-colour mark
 * used in the app (`mark`) or a 1024 px Dock tile (`dark`, `light`).
 * scripts/render-app-icon.sh writes the files and rasterises the tiles.
 */

const N = 20;

type Cell = readonly [x: number, y: number];

/** Distance from `v` to the band [lo, hi]; 0 inside it. */
function outside(v: number, lo: number, hi: number): number {
  if (v < lo) {
    return lo - v;
  }
  return v > hi ? v - hi : 0;
}

function inside(
  x: number,
  y: number,
  a: number,
  b: number,
  r: number
): boolean {
  const cx = x + 0.5;
  const cy = y + 0.5;
  if (cx < a || cy < a || cx > b || cy > b) {
    return false;
  }
  const k = a + r;
  const m = b - r;
  const dx = outside(cx, k, m);
  const dy = outside(cy, k, m);
  return dx * dx + dy * dy <= r * r;
}

function cells(): Cell[] {
  const set = new Set<string>();
  for (let y = 0; y < N; y++) {
    for (let x = 0; x < N; x++) {
      if (inside(x, y, 0, N, 5) && !inside(x, y, 2, N - 2, 3)) {
        set.add(`${x},${y}`);
      }
    }
  }
  const glyphs: [rows: string[], ox: number, oy: number][] = [
    [["##...", ".##..", "..##.", ".##..", "##..."], 4, 6],
    [["######", "######"], 10, 11],
  ];
  for (const [rows, ox, oy] of glyphs) {
    rows.forEach((row, j) => {
      [...row].forEach((ch, i) => {
        if (ch === "#") {
          set.add(`${ox + i},${oy + j}`);
        }
      });
    });
  }
  const shift: Record<number, number> = { 4: 1, 12: -1 };
  return [...set].map((key) => {
    const [x, y] = key.split(",").map(Number) as [number, number];
    return [x + (shift[y] ?? 0), y] as const;
  });
}

/** One rect per horizontal run of pixels, scaled by `s` from origin (ox, oy). */
function runs(all: Cell[], ox = 0, oy = 0, s = 1): string {
  const out: string[] = [];
  for (let y = 0; y < N; y++) {
    const xs = all
      .filter(([, cy]) => cy === y)
      .map(([x]) => x)
      .sort((a, b) => a - b);
    for (let i = 0; i < xs.length; ) {
      let j = i;
      while (j + 1 < xs.length && xs[j + 1] === (xs[j] as number) + 1) {
        j++;
      }
      const x0 = xs[i] as number;
      out.push(
        `<rect x="${+(ox + x0 * s).toFixed(3)}" y="${+(oy + y * s).toFixed(3)}" width="${+((j - i + 1) * s).toFixed(3)}" height="${+s.toFixed(3)}"/>`
      );
      i = j + 1;
    }
  }
  return out.join("");
}

// The frame spans x -1..20 after the glitch shift, so the box is 22 wide.
const markSvg = (): string =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="-1 0 22 20" shape-rendering="crispEdges"><g fill="#000">${runs(cells())}</g></svg>\n`;

const TILES = {
  dark: { fill: "#0b0b0b", edge: "#ffffff", edgeAlpha: 0.14, ink: "#f4f4f4" },
  light: { fill: "#f6f6f6", edge: "#000000", edgeAlpha: 0.1, ink: "#111111" },
} as const;

/** macOS icon grid: an 824 pt tile centred on a 1024 canvas, mark at 64 %. */
function tileSvg(mode: keyof typeof TILES): string {
  const { fill, edge, edgeAlpha, ink } = TILES[mode];
  const t0 = 100;
  const t = 824;
  const s = (t * 0.64) / 22;
  const ox = t0 + (t - 22 * s) / 2 + s;
  const oy = t0 + (t - 20 * s) / 2;
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024" shape-rendering="crispEdges">` +
    `<rect x="${t0}" y="${t0}" width="${t}" height="${t}" rx="185" fill="${fill}" shape-rendering="geometricPrecision"/>` +
    `<rect x="${t0 + 2}" y="${t0 + 2}" width="${t - 4}" height="${t - 4}" rx="183" fill="none" stroke="${edge}" stroke-opacity="${edgeAlpha}" stroke-width="4" shape-rendering="geometricPrecision"/>` +
    `<g fill="${ink}">${runs(cells(), ox, oy, s)}</g></svg>\n`
  );
}

const which = process.argv[2];
if (which === "mark") {
  process.stdout.write(markSvg());
} else if (which === "dark" || which === "light") {
  process.stdout.write(tileSvg(which));
} else {
  process.stderr.write("usage: bun scripts/hack-mark.ts mark|dark|light\n");
  process.exit(2);
}
