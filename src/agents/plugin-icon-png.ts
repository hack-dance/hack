import { deflateSync } from "node:zlib";

import { PLUGIN_BRAND_MARK_CELLS } from "./plugin-brand.ts";

/** Plugin-relative path of the generated 512x512 PNG listing icon. */
export const PLUGIN_ICON_PNG_PATH = "assets/icon.png";

/** Pixel dimensions of the generated square PNG listing icon. */
export const PLUGIN_ICON_PNG_SIZE = 512;

const PNG_SIGNATURE = new Uint8Array([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
]);

const RECT_PATTERN =
  /<rect x="(-?\d+)" y="(-?\d+)" width="(\d+)" height="(\d+)"\/>/g;

interface MarkRect {
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
}

function parseMarkRects(cells: string): readonly MarkRect[] {
  const rects: MarkRect[] = [];
  for (const match of cells.matchAll(RECT_PATTERN)) {
    rects.push({
      x: Number(match[1]),
      y: Number(match[2]),
      w: Number(match[3]),
      h: Number(match[4]),
    });
  }
  if (rects.length === 0) {
    throw new Error("Expected at least one mark <rect> cell.");
  }
  return rects;
}

function insideRoundedRect(opts: {
  readonly px: number;
  readonly py: number;
  readonly min: number;
  readonly max: number;
  readonly radius: number;
}): boolean {
  const { px, py, min, max, radius } = opts;
  if (px < min || px > max || py < min || py > max) {
    return false;
  }
  const cx = Math.max(min + radius, Math.min(px, max - radius));
  const cy = Math.max(min + radius, Math.min(py, max - radius));
  const dx = px - cx;
  const dy = py - cy;
  return dx * dx + dy * dy <= radius * radius;
}

function encodePngChunk(type: string, data: Uint8Array): Uint8Array {
  const chunk = new Uint8Array(12 + data.length);
  const view = new DataView(chunk.buffer);
  view.setUint32(0, data.length, false);
  for (let i = 0; i < 4; i += 1) {
    chunk[4 + i] = type.charCodeAt(i);
  }
  chunk.set(data, 8);
  const crc = Bun.hash.crc32(chunk.subarray(4, 8 + data.length)) >>> 0;
  view.setUint32(8 + data.length, crc, false);
  return chunk;
}

const TILE_OUTER = { min: 50, max: 462, radius: 92.5 } as const;
const TILE_INNER = { min: 52, max: 460, radius: 90.5 } as const;

function sampleRoundedTilePixel(
  x: number,
  y: number
): { readonly channel: number; readonly alpha: number } | null {
  let outerHits = 0;
  let innerHits = 0;
  for (let sy = 0; sy < 4; sy += 1) {
    const py = y + (sy + 0.5) * 0.25;
    for (let sx = 0; sx < 4; sx += 1) {
      const px = x + (sx + 0.5) * 0.25;
      if (!insideRoundedRect({ px, py, ...TILE_OUTER })) {
        continue;
      }
      outerHits += 1;
      if (insideRoundedRect({ px, py, ...TILE_INNER })) {
        innerHits += 1;
      }
    }
  }
  if (outerHits === 0) {
    return null;
  }
  const borderRatio = (outerHits - innerHits) / outerHits;
  // #0b0b0b tile with a subtle #ffffff (14% opacity) inner border for dark UIs.
  return {
    channel: Math.round(11 + borderRatio * (255 - 11) * 0.14),
    alpha: Math.round((outerHits / 16) * 255),
  };
}

function paintRoundedTile(raw: Uint8Array, stride: number): void {
  // Tile geometry matches apps/desktop/assets/brand/app-icon-dark.svg scaled 0.5x.
  for (let y = 0; y < PLUGIN_ICON_PNG_SIZE; y += 1) {
    const rowStart = y * stride;
    raw[rowStart] = 0;
    for (let x = 0; x < PLUGIN_ICON_PNG_SIZE; x += 1) {
      const sample = sampleRoundedTilePixel(x, y);
      if (!sample) {
        continue;
      }
      const offset = rowStart + 1 + x * 4;
      raw[offset] = sample.channel;
      raw[offset + 1] = sample.channel;
      raw[offset + 2] = sample.channel;
      raw[offset + 3] = sample.alpha;
    }
  }
}

function paintMarkCells(opts: {
  readonly raw: Uint8Array;
  readonly stride: number;
  readonly rects: readonly MarkRect[];
}): void {
  const { raw, stride, rects } = opts;
  // Cells span x -1..21 (center 10) and y 0..20 (center 10); 12px/cell centers at 256.
  const cellPx = 12;
  const origin = 136;
  for (const rect of rects) {
    const startX = origin + rect.x * cellPx;
    const endX = startX + rect.w * cellPx;
    const startY = origin + rect.y * cellPx;
    const endY = startY + rect.h * cellPx;
    for (let y = startY; y < endY; y += 1) {
      const rowStart = y * stride;
      for (let x = startX; x < endX; x += 1) {
        const offset = rowStart + 1 + x * 4;
        raw[offset] = 0xf4;
        raw[offset + 1] = 0xf4;
        raw[offset + 2] = 0xf4;
        raw[offset + 3] = 0xff;
      }
    }
  }
}

/**
 * Deterministically rasterize the Hack brand mark into a 512x512 RGBA PNG
 * matching the dark desktop app tile so a single directory icon stays legible
 * on both light and dark surfaces.
 */
export function renderPluginIconPng(
  cells: string = PLUGIN_BRAND_MARK_CELLS
): Uint8Array<ArrayBuffer> {
  const rects = parseMarkRects(cells);
  const stride = 1 + PLUGIN_ICON_PNG_SIZE * 4;
  const raw = new Uint8Array(stride * PLUGIN_ICON_PNG_SIZE);

  paintRoundedTile(raw, stride);
  paintMarkCells({ raw, stride, rects });

  const ihdr = new Uint8Array(13);
  const ihdrView = new DataView(ihdr.buffer);
  ihdrView.setUint32(0, PLUGIN_ICON_PNG_SIZE, false);
  ihdrView.setUint32(4, PLUGIN_ICON_PNG_SIZE, false);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0; // compression
  ihdr[11] = 0; // filter
  ihdr[12] = 0; // interlace

  const compressed = new Uint8Array(deflateSync(raw, { level: 9 }));
  const parts = [
    PNG_SIGNATURE,
    encodePngChunk("IHDR", ihdr),
    encodePngChunk("IDAT", compressed),
    encodePngChunk("IEND", new Uint8Array(0)),
  ];
  const totalBytes = parts.reduce((sum, part) => sum + part.length, 0);
  const output = new Uint8Array(totalBytes);
  let offset = 0;
  for (const part of parts) {
    output.set(part, offset);
    offset += part.length;
  }
  return output;
}
