import { resolve } from "node:path";
import { assertPinnedInstallers } from "./installer-pin";
import { extractHackFooUrls } from "./llms";
import { publishedTerminology } from "./prepare";
import { isVersionedSearchUrl } from "./version-boundary";
import versions from "./versions.json";

const base = new URL(process.argv[2] ?? "http://127.0.0.1:3000");
if (
  !["127.0.0.1", "localhost", "[::1]"].includes(base.hostname) ||
  base.protocol !== "http:"
) {
  throw new Error("Use HTTP loopback preview");
}
async function read(path: string) {
  const response = await fetch(new URL(path, base), {
    signal: AbortSignal.timeout(20_000),
    redirect: "error",
  });
  if (response.status !== 200) {
    throw new Error(`${path}: HTTP ${response.status}`);
  }
  return response.text();
}
function hasAcceptEncodingVary(response: Response): boolean {
  const vary = response.headers.get("vary") ?? "";
  return vary
    .split(",")
    .map((entry) => entry.trim().toLowerCase())
    .includes("accept-encoding");
}
async function readMarkdown(path: string) {
  const response = await fetch(new URL(path, base), {
    signal: AbortSignal.timeout(20_000),
    redirect: "error",
  });
  if (response.status !== 200) {
    throw new Error(`${path}: HTTP ${response.status}`);
  }
  const contentType = response.headers.get("content-type") ?? "";
  if (!/^text\/markdown;\s*charset=utf-8$/i.test(contentType.trim())) {
    throw new Error(
      `${path}: expected text/markdown; charset=utf-8, got ${contentType || "(missing)"}`
    );
  }
  const etag = response.headers.get("etag") ?? "";
  if (!/^W\/"[a-f0-9]{64}"$/.test(etag.trim())) {
    throw new Error(
      `${path}: expected weak SHA-256 ETag, got ${etag || "(missing)"}`
    );
  }
  if (!hasAcceptEncodingVary(response)) {
    throw new Error(
      `${path}: expected Vary: Accept-Encoding, got ${response.headers.get("vary") ?? "(missing)"}`
    );
  }
  const text = await response.text();
  if (!/^#\s+.+$/m.test(text) || /^\s*<!doctype|^\s*<html/i.test(text)) {
    throw new Error(`${path}: response is not plain Markdown`);
  }
  return { text, etag: etag.trim() };
}
async function assertMarkdownConditionalGet(path: string, etag: string) {
  const strongForm = etag.slice(2);
  for (const header of [etag, strongForm]) {
    const response = await fetch(new URL(path, base), {
      headers: { "if-none-match": header },
      signal: AbortSignal.timeout(20_000),
      redirect: "error",
    });
    if (response.status !== 304) {
      throw new Error(
        `Conditional GET ${path} (${header}): expected 304, got HTTP ${response.status}`
      );
    }
    if (response.headers.get("etag")?.trim() !== etag) {
      throw new Error(
        `Conditional GET ${path} (${header}): ETag mismatch (${response.headers.get("etag") ?? "(missing)"})`
      );
    }
    if (!hasAcceptEncodingVary(response)) {
      throw new Error(
        `Conditional GET ${path} (${header}): 304 missing Vary: Accept-Encoding`
      );
    }
    if ((await response.text()) !== "") {
      throw new Error(`Conditional GET ${path} (${header}): 304 had body`);
    }
  }
  for (const nonMatchHeader of ['"0000000000000000"', '"x,*,y"']) {
    const miss = await fetch(new URL(path, base), {
      headers: { "if-none-match": nonMatchHeader },
      signal: AbortSignal.timeout(20_000),
      redirect: "error",
    });
    if (miss.status !== 200) {
      throw new Error(
        `Conditional GET ${path} (${nonMatchHeader}): expected 200, got HTTP ${miss.status}`
      );
    }
  }
}
async function assertMarkdownHead(path: string) {
  const response = await fetch(new URL(path, base), {
    method: "HEAD",
    signal: AbortSignal.timeout(20_000),
    redirect: "error",
  });
  if (response.status !== 200) {
    throw new Error(`HEAD ${path}: HTTP ${response.status}`);
  }
  const contentType = response.headers.get("content-type") ?? "";
  if (!/^text\/markdown;\s*charset=utf-8$/i.test(contentType.trim())) {
    throw new Error(
      `HEAD ${path}: expected text/markdown; charset=utf-8, got ${contentType || "(missing)"}`
    );
  }
  const etag = response.headers.get("etag") ?? "";
  if (!/^W\/"[a-f0-9]{64}"$/.test(etag.trim())) {
    throw new Error(
      `HEAD ${path}: expected weak SHA-256 ETag, got ${etag || "(missing)"}`
    );
  }
  if (!hasAcceptEncodingVary(response)) {
    throw new Error(
      `HEAD ${path}: expected Vary: Accept-Encoding, got ${response.headers.get("vary") ?? "(missing)"}`
    );
  }
}
async function assertRedirect(path: string, expectedLocation: string) {
  const requestUrl = new URL(path, base);
  const expectedUrl = new URL(expectedLocation, base);
  const response = await fetch(requestUrl, {
    signal: AbortSignal.timeout(20_000),
    redirect: "manual",
  });
  const location = response.headers.get("location") ?? "";
  if (!([307, 308].includes(response.status) && location)) {
    throw new Error(
      `Expected redirect for ${path} -> ${expectedLocation}, got HTTP ${response.status} Location=${location || "(missing)"}`
    );
  }
  const locations = location
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
  if (requestUrl.pathname.endsWith(".md") && locations.length !== 1) {
    throw new Error(`Duplicate Location header for ${path}: ${location}`);
  }
  for (const entry of locations) {
    const resolved = new URL(entry, base);
    if (
      resolved.origin !== expectedUrl.origin ||
      resolved.pathname !== expectedUrl.pathname ||
      resolved.search !== expectedUrl.search
    ) {
      throw new Error(
        `Unexpected redirect for ${path}: got ${location}, expected ${expectedLocation}`
      );
    }
  }
}
async function assertMarkdownNotFound(path: string) {
  const response = await fetch(new URL(path, base), {
    signal: AbortSignal.timeout(20_000),
    redirect: "manual",
  });
  if (response.status !== 404) {
    throw new Error(
      `Unknown Markdown route not rejected with 404: ${path} (HTTP ${response.status})`
    );
  }
  const contentType = (response.headers.get("content-type") ?? "").trim();
  if (/^text\/markdown\b/i.test(contentType)) {
    throw new Error(
      `Unknown Markdown route returned text/markdown 404: ${path} (${contentType})`
    );
  }
  const body = await response.text();
  if (/^\s*<!doctype|^\s*<html/i.test(body)) {
    throw new Error(`Unknown Markdown route returned HTML 404 body: ${path}`);
  }
}
function hasAlternateMarkdownLink(html: string, href: string): boolean {
  for (const tag of html.match(/<link\b[^>]*>/gi) ?? []) {
    if (
      tag.includes('rel="alternate"') &&
      tag.includes('type="text/markdown"') &&
      tag.includes(`href="${href}"`)
    ) {
      return true;
    }
  }
  return false;
}
if (!(await read("/")).includes("hack.foo")) {
  throw new Error("Homepage missing");
}
await assertRedirect("/docs", "/docs/v5");
await assertRedirect("/docs.md", "/docs/v5.md");
await assertRedirect("/docs.md?source=agent", "/docs/v5.md?source=agent");
// The old upgrade checklist route keeps working after its merge into `upgrade`.
await assertRedirect("/docs/v5/guides/upgrade-from-v4", "/docs/v5/upgrade");
await assertRedirect(
  "/docs/v5/guides/upgrade-from-v4.md",
  "/docs/v5/upgrade.md"
);
await assertRedirect("/docs/guides/upgrade-from-v4.md", "/docs/v5/upgrade.md");
await assertRedirect(
  "/docs/v5/recipes.md?source=agent",
  "/docs/v5/recipes/overview.md?source=agent"
);
await assertRedirect(
  "/docs/agent-guidance.md?source=agent",
  "/docs/v5/agent-handoff.md?source=agent"
);
await assertMarkdownHead("/docs/v5.md");
await assertMarkdownHead("/docs/v4.md");
await assertMarkdownHead("/docs/v5/guides/cloud-environments.md");
let total = 0;
const verifiedMarkdownRoutes = new Set<string>();
for (const version of ["v4", "v5"] as const) {
  const m = versions[version];
  const pages = [
    ...m.entries.filter(
      (e) => !m.editorial.some((page) => page.slug === e.slug)
    ),
    ...m.editorial,
  ];
  for (const { slug } of pages) {
    const route = `/docs/${version}${slug === "index" ? "" : `/${slug}`}`;
    const markdownRoute = `${route}.md`;
    const html = await read(route);
    if (/<img\b[^>]*\bsrc=["'](?:https?:)?\/\//i.test(html)) {
      throw new Error(`Remote image embed in rendered page: ${route}`);
    }
    if (!html.includes(`href="https://hack.foo${route}"`)) {
      throw new Error(`Canonical missing: ${route}`);
    }
    if (!hasAlternateMarkdownLink(html, `https://hack.foo${markdownRoute}`)) {
      throw new Error(`Alternate text/markdown link missing: ${route}`);
    }
    if (
      !(
        html.includes(`href="${markdownRoute}"`) &&
        html.includes("View as Markdown")
      )
    ) {
      throw new Error(`View as Markdown link missing: ${route}`);
    }
    const { etag } = await readMarkdown(markdownRoute);
    if (
      markdownRoute === "/docs/v5/install.md" ||
      markdownRoute === "/docs/v4.md"
    ) {
      await assertMarkdownConditionalGet(markdownRoute, etag);
    }
    verifiedMarkdownRoutes.add(markdownRoute);
    if (version === "v5") {
      const prerelease = /next\.(\d+)/.exec(m.label)?.[1];
      if (!prerelease) {
        throw new Error("Missing v5 prerelease pin");
      }
      assertPinnedInstallers({
        text: html,
        tag: `v5.0.0-next.${prerelease}`,
        source: route,
      });
    }
    total++;
  }
  if (version === "v5") {
    // The homepage shows the stable install; any preview link names the pin.
    const prerelease = /next\.(\d+)/.exec(m.label)?.[1];
    if (!prerelease) {
      throw new Error("Missing v5 prerelease pin");
    }
    const tag = `v5.0.0-next.${prerelease}`;
    const home = await read("/");
    assertPinnedInstallers({ text: home, tag, source: "/" });
    if (!home.includes("brew install hack-dance/tap/hack")) {
      throw new Error("Homepage does not show the stable install command");
    }
    if (home.includes("hack-next-install.sh")) {
      throw new Error("Homepage shows the native preview installer");
    }
  }
  const results = JSON.parse(
    await read(`/api/search?version=${version}&query=secrets`)
  );
  if (
    !(Array.isArray(results) && results.length) ||
    results.some((r) => !isVersionedSearchUrl(r.url, version))
  ) {
    throw new Error(`Search isolation failed: ${version}`);
  }
  for (const name of ["llms.txt", "llms-full.txt"]) {
    const text = await read(`/${version}/${name}`);
    if (
      !text.includes(`/docs/${version}`) ||
      text.includes(`/docs/${version === "v4" ? "v5" : "v4"}/`) ||
      publishedTerminology(text) !== text
    ) {
      throw new Error(`Export isolation failed: ${version}/${name}`);
    }
    if (name === "llms.txt") {
      for (const rawUrl of extractHackFooUrls(text)) {
        const pathname = new URL(rawUrl).pathname;
        if (!verifiedMarkdownRoutes.has(pathname)) {
          await read(pathname);
        }
      }
    }
  }
}
for (const path of [
  "/docs/v99",
  "/docs/v4/not-a-page",
  "/docs/v5/constructor",
]) {
  if (
    (await fetch(new URL(path, base), { redirect: "manual" })).status !== 404
  ) {
    throw new Error(`Unknown route not rejected: ${path}`);
  }
}
for (const path of [
  "/docs/v99.md",
  "/docs/v4/not-a-page.md",
  "/docs/v5/not-a-page.md",
  "/docs/v5/constructor.md",
  "/docs/constructor.md",
  "/docs/not-a-page.md",
  "/docs/v5/index.md",
  "/docs/v5/install.MD",
  "/docs/v5/install.Md",
  "/docs/v5.MD",
  "/docs.MD",
  "/DOCS/v5/install.md",
  "/DOCS.md",
]) {
  await assertMarkdownNotFound(path);
}
if (
  (await fetch(new URL("/api/search?version=v99&query=test", base))).status !==
  400
) {
  throw new Error("Unknown search version not rejected");
}
// Check the published HTML for the three pages linked from the footer.
const sitemap = await read("/sitemap.xml");
const homepage = await read("/");
for (const [route, heading, detail] of [
  ["/support", "Support", "github.com/hack-dance/hack/security/policy"],
  ["/privacy", "Privacy", "hack update --check --json --observe"],
  ["/terms", "Terms", "github.com/hack-dance/hack/blob/main/LICENSE"],
] as const) {
  const html = await read(route);
  if (
    !(
      html.includes(`>${heading}</h1>`) &&
      html.includes(detail) &&
      html.includes("Hack Dance LLC") &&
      html.includes(`href="https://hack.foo${route}"`)
    )
  ) {
    throw new Error(`Site page incomplete: ${route}`);
  }
  if (!sitemap.includes(`<loc>https://hack.foo${route}</loc>`)) {
    throw new Error(`Site page missing from the sitemap: ${route}`);
  }
  if (!homepage.includes(`href="${route}"`)) {
    throw new Error(`Homepage footer does not link: ${route}`);
  }
}
await read("/robots.txt");
await read("/llms.txt");
await read("/llms-full.txt");
console.log(
  `Versioned HTTP smoke passed: ${total} docs (+ ${verifiedMarkdownRoutes.size} raw Markdown twins), isolated searches/exports, default redirect and unknown-version refusals.`
);

for (const [old, target] of [
  ["agent-guidance", "agent-handoff"],
  ["agent-guidance.md", "agent-handoff.md"],
  ["install.md", "install.md"],
  ["guides/global-settings", "guides/global-settings"],
  ["guides/getting-started", "getting-started"],
  ["guides/getting-started.md", "getting-started.md"],
  ["guides/v5-dogfooding", "getting-started"],
]) {
  await assertRedirect(`/docs/${old}`, `/docs/v5/${target}`);
}

// Every Mermaid block in a published source must reach the browser as its two
// Pele renders. The count comes from the sources, not from the staged output,
// so a page whose diagrams are dropped anywhere in the pipeline fails here.
const repositoryRoot = new URL("../../", import.meta.url).pathname;
const mermaidFence = /^(?:```|~~~)mermaid[ \t]*$/gm;
const diagramImage = /<img\b[^>]*>/g;
const expandControl =
  /<button\b[^>]*aria-label="Open diagram full size: [^"]*"[^>]*class="diagram-expand"|<button\b[^>]*class="diagram-expand"[^>]*aria-label="Open diagram full size: [^"]*"/g;
const diagramSource = /src="(\/diagrams\/[a-f0-9]+\.(light|dark)\.svg)"/;
let diagramBlocks = 0;
const diagramFiles = new Set<string>();
for (const version of ["v4", "v5"] as const) {
  const m = versions[version];
  const sources = [
    ...m.entries
      .filter((e) => !m.editorial.some((page) => page.slug === e.slug))
      .map((e) => ({ slug: e.slug, file: e.snapshot })),
    ...m.editorial.map((page) => ({
      slug: page.slug,
      file: `docs/versions/${version}/${page.slug}.md`,
    })),
  ];
  for (const { slug, file } of sources) {
    const blocks = (
      (await Bun.file(`${repositoryRoot}${file}`).text()).match(mermaidFence) ??
      []
    ).length;
    if (blocks === 0) {
      continue;
    }
    const route = `/docs/${version}${slug === "index" ? "" : `/${slug}`}`;
    const shown = { light: 0, dark: 0 };
    const html = await read(route);
    for (const tag of html.match(diagramImage) ?? []) {
      const source = diagramSource.exec(tag);
      const variant = source?.[2] as "light" | "dark" | undefined;
      if (
        source?.[1] &&
        variant &&
        tag.includes(`class="diagram diagram-${variant}"`)
      ) {
        shown[variant] += 1;
        diagramFiles.add(source[1]);
      }
    }
    if (shown.light !== blocks || shown.dark !== blocks) {
      throw new Error(
        `${route}: ${blocks} Mermaid blocks but ${shown.light} light and ${shown.dark} dark diagram images`
      );
    }
    // Each image carries the control that opens it full size.
    const controls = (html.match(expandControl) ?? []).length;
    if (controls !== blocks * 2) {
      throw new Error(
        `${route}: ${blocks * 2} diagram images but ${controls} full-size controls`
      );
    }
    diagramBlocks += blocks;
  }
}
if (diagramBlocks === 0) {
  throw new Error("No Mermaid blocks found in the published sources");
}
for (const file of diagramFiles) {
  const image = await fetch(new URL(file, base), {
    signal: AbortSignal.timeout(20_000),
  });
  if (
    !(
      image.status === 200 &&
      image.headers.get("content-type")?.startsWith("image/svg+xml") &&
      (await image.text()).includes("<svg")
    )
  ) {
    throw new Error(`Diagram not served as SVG: ${file}`);
  }
}
console.log(
  `Diagram smoke passed: ${diagramBlocks} Mermaid blocks shown as ${diagramFiles.size} served SVGs.`
);

// Recipe pages contain copy-paste examples, so check their rendered links too:
// a multiline Markdown link can escape the preparation step's line-based rewrite.
const recipeLinks = new Map<string, string>();
const recipeEntryPoints = new Set([
  "index",
  "install",
  "getting-started",
  "upgrade",
  "release-notes",
  "env",
  "reference/configuration-fields",
  "native/start",
  "troubleshooting",
  "native/setup",
  "native/log-follow",
  "native/existing-compose-project",
]);
const v5Slugs = new Set(
  [...versions.v5.entries, ...versions.v5.editorial].map((page) => page.slug)
);
for (const slug of v5Slugs) {
  if (!(slug.startsWith("recipes/") || recipeEntryPoints.has(slug))) {
    continue;
  }
  const route = `/docs/v5${slug === "index" ? "" : `/${slug}`}`;
  const html = await read(route);
  if (html.includes("language-mermaid")) {
    throw new Error(`Unrendered Mermaid source: ${route}`);
  }
  for (const match of html.matchAll(/href="([^"<>]+)"/g)) {
    const url = new URL(match[1] ?? "", new URL(route, base));
    if (
      (url.origin === base.origin || url.origin === "https://hack.foo") &&
      (url.pathname === "/docs/v5" || url.pathname.startsWith("/docs/v5/"))
    ) {
      recipeLinks.set(`${url.pathname}${url.hash}`, route);
    }
  }
}
for (const [target, source] of recipeLinks) {
  const url = new URL(target, base);
  const html = await read(url.pathname);
  const id = decodeURIComponent(url.hash.slice(1)).replaceAll("&", "&amp;");
  if (id && !html.includes(`id="${id}"`)) {
    throw new Error(`Missing recipe link anchor: ${source} -> ${target}`);
  }
}
console.log(
  `Recipe smoke passed: ${recipeLinks.size} local links and anchors.`
);

// Section roots must reach the overview, including through the legacy redirect.
for (const prefix of ["/docs/v5/", "/docs/"]) {
  const response = await fetch(new URL(`${prefix}recipes`, base), {
    signal: AbortSignal.timeout(20_000),
  });
  if (
    response.status !== 200 ||
    new URL(response.url).pathname !== "/docs/v5/recipes/overview" ||
    !(await response.text()).includes(
      'href="https://hack.foo/docs/v5/recipes/overview"'
    )
  ) {
    throw new Error(`Recipes section root failed: ${prefix}recipes`);
  }
}

// v5 aliases keep their old routes, with and without the version prefix.
for (const [old, target] of [
  ["recipes", "recipes/overview"],
  ["recipes.md", "recipes/overview.md"],
  ["guides/native-candidate", "native/full-reference"],
  ["guides/candidate-install", "native/install"],
  ["reference/native-authored-commands", "native/authored-commands"],
  ["reference/native-config-import", "native/config-import"],
]) {
  for (const prefix of ["/docs/v5/", "/docs/"]) {
    await assertRedirect(`${prefix}${old}`, `/docs/v5/${target}`);
  }
}

// Verify serverless output tracing includes every raw Markdown twin in production builds.
const repoRoot = resolve(import.meta.dir, "../..");
const buildIdFile = Bun.file(resolve(repoRoot, "site/.next/BUILD_ID"));
if (await buildIdFile.exists()) {
  const tracePath = resolve(
    repoRoot,
    "site/.next/server/app/api/docs-markdown/[...slug]/route.js.nft.json"
  );
  const traceFile = Bun.file(tracePath);
  if (!(await traceFile.exists())) {
    throw new Error(`Missing docs-markdown build trace: ${tracePath}`);
  }
  const traceData: unknown = await traceFile.json();
  const tracedFiles =
    typeof traceData === "object" &&
    traceData !== null &&
    "files" in traceData &&
    Array.isArray(traceData.files)
      ? traceData.files.filter(
          (entry): entry is string => typeof entry === "string"
        )
      : [];
  const tracedSet = new Set(
    tracedFiles.map((entry) => entry.replaceAll("\\", "/"))
  );
  for (const markdownRoute of verifiedMarkdownRoutes) {
    const suffix = `/public${markdownRoute}`;
    if (![...tracedSet].some((file) => file.endsWith(suffix))) {
      throw new Error(
        `Raw Markdown twin missing from route.js.nft.json trace: ${markdownRoute}`
      );
    }
  }
  console.log(
    `Serverless trace smoke passed: ${verifiedMarkdownRoutes.size} raw Markdown twins traced.`
  );
}
