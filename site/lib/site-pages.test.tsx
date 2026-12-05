import { expect, mock, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { createElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import versions from "../../scripts/docs/versions.json";
import { lastUpdated, publisher, sitePages } from "./site-pages";

// next/link needs the Next.js runtime; a plain <a> keeps the same props.
mock.module("next/link", () => ({
  default: (props: Record<string, unknown>) => createElement("a", props),
}));
// The docs' navigation bar needs the Next.js router; the pages' own content
// does not, so a bare <main> stands in for the layout.
mock.module("fumadocs-ui/layouts/home", () => ({
  HomeLayout: ({ children }: { children: ReactNode }) =>
    createElement("main", null, children),
}));

const site = resolve(import.meta.dirname, "..");

/** Routes a page may link to: the site pages, the home page and the docs. */
const routes = new Set<string>([
  "/",
  "/docs",
  "/llms.txt",
  ...sitePages.map((page) => page.path),
  ...(["v4", "v5"] as const).flatMap((version) =>
    [...versions[version].entries, ...versions[version].editorial].map(
      ({ slug }) => `/docs/${version}${slug === "index" ? "" : `/${slug}`}`
    )
  ),
]);

/** Outside hosts the pages link to. A new one is a deliberate change here. */
const outsideHosts = new Set(["github.com", "vercel.com"]);

const heading = /<h1>([^<]*)<\/h1>/;
const link = /<a\b[^>]*\bhref="([^"]*)"/g;

async function render(path: string): Promise<string> {
  const page = await import(`../app${path}/page.tsx`);
  return renderToStaticMarkup(createElement(page.default));
}

test("the three pages plugin directories need are listed", () => {
  expect(sitePages.map((page) => page.path)).toEqual([
    "/support",
    "/privacy",
    "/terms",
  ]);
});

for (const page of sitePages) {
  test(`${page.path} shows its title, the publisher and the date`, async () => {
    const html = await render(page.path);
    expect(heading.exec(html)?.[1]).toBe(page.title);
    expect(html).toContain(
      `Published by ${publisher}. Last updated ${lastUpdated}.`
    );
    const { metadata } = await import(`../app${page.path}/page.tsx`);
    expect(metadata).toEqual({
      title: page.title,
      description: page.description,
      alternates: { canonical: page.path },
    });
  });

  test(`${page.path} links only to known routes and hosts`, async () => {
    const html = await render(page.path);
    const targets = [...html.matchAll(link)].map((match) => match[1] ?? "");
    expect(targets.length).toBeGreaterThan(0);
    for (const target of targets) {
      if (target.startsWith("/")) {
        expect(routes.has(target), `unknown route ${target}`).toBe(true);
      } else {
        const url = new URL(target);
        expect(url.protocol).toBe("https:");
        expect(outsideHosts.has(url.hostname), `unknown host ${target}`).toBe(
          true
        );
      }
    }
    // Each page's footer reaches the other two.
    for (const other of sitePages) {
      expect(targets).toContain(other.path);
    }
  });
}

test("the publisher and the date are the ones the pages were approved with", () => {
  expect(publisher).toBe("Hack Dance LLC");
  expect(lastUpdated).toBe("December 4, 2026");
});

test("the home page footer and the sitemap list every page", async () => {
  const home = await readFile(resolve(site, "app/page.tsx"), "utf8");
  for (const page of sitePages) {
    expect(home).toContain(`<Link href="${page.path}">`);
  }
  const sitemap = await readFile(resolve(site, "app/sitemap.ts"), "utf8");
  expect(sitemap).toContain("...sitePages.map((page) => page.path)");
});
