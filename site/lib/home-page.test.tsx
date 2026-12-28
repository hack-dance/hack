import { expect, mock, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

mock.module("next/link", () => ({
  default: (props: Record<string, unknown>) => createElement("a", props),
}));
mock.module("next/image", () => ({
  default: (props: Record<string, unknown>) => createElement("img", props),
}));
mock.module("next/font/google", () => ({
  Doto: () => ({ variable: "font-doto" }),
  Geist_Mono: () => ({ variable: "font-mono" }),
}));
mock.module("fumadocs-ui/layouts/shared/slots/theme-switch", () => ({
  ThemeSwitch: () =>
    createElement("button", { "aria-label": "Toggle Theme", type: "button" }),
}));

const siteRoot = resolve(import.meta.dirname, "..");
const htmlTags = /<[^>]+>/g;
const smolvmPattern = /smolvm/i;
const lightThemeBlock = /\.home\s*\{([\s\S]*?)\n\}/;
const darkThemeBlock = /\.dark \.home\s*\{([\s\S]*?)\n\}/;

function relativeLuminance(hex: string): number {
  const clean = hex.replace("#", "");
  const [r, g, b] = [0, 2, 4].map((offset) => {
    const channel = Number.parseInt(clean.slice(offset, offset + 2), 16) / 255;
    return channel <= 0.039_28
      ? channel / 12.92
      : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrastRatio(first: string, second: string): number {
  const l1 = relativeLuminance(first);
  const l2 = relativeLuminance(second);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

function extractCssVar(block: string, name: string): string {
  const match = new RegExp(`${name}:\\s*(#[0-9a-fA-F]{6})\\s*;`).exec(block);
  if (!match?.[1]) {
    throw new Error(`Missing CSS custom property ${name}`);
  }
  return match[1];
}

test("homepage distinguishes stable v4.3.1 from candidate v5.0.0-next.41 and omits unverified claims", async () => {
  const { default: Home } = await import("../app/page");
  const html = renderToStaticMarkup(createElement(Home));
  const visibleText = html.replace(htmlTags, "");

  // Stable and candidate paths stay distinct and current.
  expect(html).toContain("releases/tag/v4.3.1");
  expect(html).toContain("releases/tag/v5.0.0-next.41");
  expect(visibleText).toContain("brew install hack-dance/tap/hack");
  expect(html).not.toContain("hack-next-install.sh");
  expect(html).not.toContain("v5.0.0-next.36");
  expect(html).not.toContain("v5.0.0-next.16");
  expect(html).not.toMatch(smolvmPattern);

  // Honest product explanations: Hack VMM, config vs engine, retained data, --wait, recovery/rollback.
  expect(visibleText).toContain("Hack VMM");
  expect(visibleText).toContain("hack-vmm");
  expect(visibleText).toContain("runtime.engine");
  expect(visibleText).toContain("&quot;$HOME/.hack-next/bin/hack-next&quot;");
  expect(visibleText).toContain("HACK_RUNTIME_BACKEND=compose");
  expect(visibleText).toContain(
    "selects an engine per project on Apple Silicon"
  );
  expect(visibleText).toContain(
    "new native-format projects use Hack VMM by default"
  );
  expect(visibleText).toContain(
    "Existing Compose data keeps the project on Compose"
  );
  expect(visibleText).toContain("hack-next config get runtime.engine --json");
  expect(visibleText).toContain("HACK_RUNTIME_BACKEND takes priority");
  expect(visibleText).toContain(
    "Linux previews use Compose. On an Intel Mac, use stable v4.3.1."
  );
  expect(visibleText).not.toContain("ignored under hack-next");
  expect(visibleText).not.toContain(
    "native on Apple Silicon macOS unless overridden"
  );
  expect(visibleText).toContain("conditional on qualification");
  expect(visibleText).toContain("hack-next up -d --wait");
  expect(visibleText).toContain("data export");
  expect(visibleText).toContain("down --recover");
  expect(html).toContain("/docs/v5/upgrade");

  // Do not contradict the Apple Silicon hack-next launcher, promise an undecided v5 default, or leak broken entities/commands.
  expect(visibleText).not.toContain("Compose stays the default everywhere");
  expect(visibleText).not.toContain("Compose by default everywhere");
  expect(visibleText).not.toContain("standard v5 will default to Compose");
  expect(visibleText).not.toContain("standard v5 keeps Compose as its default");
  expect(visibleText).not.toContain("standard v5 default");
  expect(visibleText).not.toContain("compose (default)");
  expect(html).not.toContain("&amp;lt;");
  expect(html).not.toContain("&amp;gt;");
  expect(html).not.toContain("&amp;amp;");
  expect(visibleText).not.toContain("hack runtime down");

  // Unmeasured speed, resource, and best-case claims must not render.
  for (const forbidden of [
    "300ms",
    "500ms",
    "500 ms",
    "50ms",
    "2.1s",
    "2104",
    "40 MB",
    "1.4 GB",
    "6.2 GB",
    "7× faster",
    "Docker apps required",
    "hack clean",
    "hack sleep",
  ]) {
    expect(
      html,
      `unexpected unverified claim in html: ${forbidden}`
    ).not.toContain(forbidden);
    expect(
      visibleText,
      `unexpected unverified claim in text: ${forbidden}`
    ).not.toContain(forbidden);
  }

  // Accessibility landmarks and skip navigation.
  expect(html).toContain('class="home-skip"');
  expect(html).toContain("<header");
  expect(html).toContain("<main>");
  expect(html).toContain("<footer>");
  expect(html).toContain('aria-label="Site"');
  expect(html).toContain('aria-label="Footer"');
});

test("homepage light and dark themes meet WCAG AA contrast and guard mobile overflow", async () => {
  const css = await readFile(resolve(siteRoot, "app/global.css"), "utf8");
  const lightBlock = lightThemeBlock.exec(css)?.[1] ?? "";
  const darkBlock = darkThemeBlock.exec(css)?.[1] ?? "";

  for (const [theme, block] of [
    ["light", lightBlock],
    ["dark", darkBlock],
  ] as const) {
    const bg = extractCssVar(block, "--bg");
    const panel = extractCssVar(block, "--panel");
    const ink = extractCssVar(block, "--ink");
    const dim = extractCssVar(block, "--dim");
    const faint = extractCssVar(block, "--faint");

    for (const surface of [bg, panel]) {
      expect(
        contrastRatio(ink, surface),
        `${theme} ink`
      ).toBeGreaterThanOrEqual(7);
      expect(
        contrastRatio(dim, surface),
        `${theme} dim`
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        contrastRatio(faint, surface),
        `${theme} faint`
      ).toBeGreaterThanOrEqual(4.5);
    }
  }

  expect(css).toContain(
    ".home .tree {\n  padding: 44px 0 16px;\n  font-size: 12.5px;\n  line-height: 1.5;\n  overflow-x: auto;\n}"
  );
  expect(css).toContain("@media (max-width: 860px)");
  expect(css).toContain("flex-wrap: wrap;");
  expect(css).toContain(".home a:focus-visible");
});
