import { expect, mock, test } from "bun:test";
import { readdir, readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { createElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import versions from "../../scripts/docs/versions.json";
import {
  lastUpdated,
  licenseUrl,
  loggingServices,
  publisher,
  repositoryUrl,
  securityPolicyUrl,
  sitePages,
  thirdPartyNotices,
} from "./site-pages";

// next/link needs the Next.js runtime; a plain <a> keeps the same props.
mock.module("next/link", () => ({
  default: (props: Record<string, unknown>) => createElement("a", props),
}));
// The docs' navigation bar needs the Next.js router; the pages' own content
// does not, so a bare <header> and <main> stand in for the layout.
mock.module("fumadocs-ui/layouts/home", () => ({
  HomeLayout: ({
    children,
    nav,
  }: {
    children: ReactNode;
    nav: { title: ReactNode };
  }) =>
    createElement(
      "div",
      null,
      createElement("header", null, nav.title),
      createElement("main", null, children)
    ),
}));

const site = resolve(import.meta.dirname, "..");
const repository = resolve(site, "..");

/** A file of this repository, by path from its root. */
function source(path: string): Promise<string> {
  return readFile(resolve(repository, path), "utf8");
}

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
const outsideHosts = new Set(["github.com"]);

/** A link to one of this repository's own files on a release line. */
const repositoryFile = new RegExp(`^${repositoryUrl}/blob/(?:main|next)/(.+)$`);

const heading = /<h1>([^<]*)<\/h1>/;
const link = /<a\b[^>]*\bhref="([^"]*)"/g;
const quote = /<blockquote>([\s\S]*?)<\/blockquote>/g;
const tags = /<[^>]+>/g;
const spaces = /\s+/g;

/** Wording that would bind a reader or claim something source cannot show. */
const bindingWording =
  /you (?:accept|agree to) (?:these|the|our) |by using|belongs? to|governing law|not liable|you are responsible|you may|approved by/i;
/** Claims about hosting, company practice or contacts that source cannot show. */
const unsupportedWording =
  /vercel|request logs|retention|service-level|response time|no accounts?\b|best effort|mailto:|sends? nothing/i;
const siteTracking =
  /document\.cookie|next\/script|next\/headers|@vercel\/|googletagmanager|google-analytics|posthog|plausible|segment\.com/i;
const signedIn = /authorization/i;
const loggingImage = /image: (grafana\/[^"]+)"/g;
const reportingOptOut = /reporting_enabled|GF_ANALYTICS|disable-reporting/;
const analyticsPackage = /analytics|speed-insights|sentry|posthog/i;
const typescript = /\.tsx?$/;
const testFile = /\.test\.tsx?$/;

async function render(path: string): Promise<string> {
  const page = await import(`../app${path}/page.tsx`);
  return renderToStaticMarkup(createElement(page.default));
}

/** Text with entities the pages use decoded and whitespace collapsed. */
function plain(html: string): string {
  return html
    .replace(tags, "")
    .replaceAll("&#x27;", "'")
    .replaceAll("&quot;", '"')
    .replace(spaces, " ")
    .trim();
}

async function text(path: string): Promise<string> {
  return plain(await render(path));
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
        const file = repositoryFile.exec(target)?.[1];
        if (file) {
          expect((await source(file)).length).toBeGreaterThan(0);
        }
      }
    }
    // Each page's footer reaches the other two.
    for (const other of sitePages) {
      expect(targets).toContain(other.path);
    }
  });
}

test("the publisher is the one the license and the plugin manifests name", async () => {
  expect((await source("LICENSE")).toLowerCase()).toContain(
    publisher.toLowerCase()
  );
  for (const plugin of ["hack", "hack-mcp"]) {
    const manifest = JSON.parse(await source(`plugins/${plugin}/plugin.json`));
    expect(manifest.author.name).toBe(publisher);
    expect(manifest.license).toBe("MIT");
  }
});

test("the pages use the docs' mark, name both release lines and claim nothing source cannot show", async () => {
  const docs = await source("site/components/docs-layout.tsx");
  expect(docs).toContain('className="hack-mark"');
  for (const { path } of sitePages) {
    expect(await render(path)).toContain('class="hack-mark"');
    const words = await text(path);
    expect(words).toContain("v4 (stable");
    expect(words).toContain("v5 (prerelease)");
    expect(words).not.toMatch(bindingWording);
    expect(words).not.toMatch(unsupportedWording);
  }
});

test("/terms quotes the repository license exactly and links the third-party notices", async () => {
  const html = await render("/terms");
  const license = (await source("LICENSE")).replace(spaces, " ");
  expect(license).toStartWith("MIT License");
  const quotes = [...html.matchAll(quote)].map((match) =>
    plain(match[1] ?? "")
  );
  expect(quotes).toHaveLength(2);
  for (const words of quotes) {
    expect(license).toContain(words);
  }
  expect(license).toContain('"AS IS", WITHOUT WARRANTY OF ANY KIND');
  for (const url of [
    licenseUrl,
    ...thirdPartyNotices.map((notice) => notice.url),
  ]) {
    expect(html).toContain(`href="${url}"`);
  }
  expect(plain(html)).toContain("It adds no terms of its own.");
});

test("/support uses the security routes in SECURITY.md", async () => {
  const html = await render("/support");
  expect(html).toContain(`href="${securityPolicyUrl}"`);
  expect(html).toContain("Report a vulnerability");
  const policy = await source("SECURITY.md");
  expect(policy).toContain("Report a vulnerability");
  expect(policy).toContain("asking for a private follow-up channel");
  expect(await source("docs/versions/v5/guides/desktop-app.md")).toContain(
    "unsupported preview"
  );
});

test("/privacy describes the CLI's update request and downloads as the source makes them", async () => {
  const words = await text("/privacy");
  expect(words).toContain("its user agent is hack-cli");
  for (const file of ["src/lib/self-update.ts", "src/lib/update-observe.ts"]) {
    const code = await source(file);
    expect(code).toContain("https://api.github.com/repos/");
    expect(code).toContain('"user-agent": "hack-cli"');
    expect(code).not.toMatch(signedIn);
  }
  const rust = await source("packages/hack-cli/src/update/api.rs");
  expect(rust).toContain('.user_agent("hack-cli")');

  expect(words).toContain("hack global install download the Mutagen");
  for (const file of [
    "src/commands/update.ts",
    "src/commands/global.ts",
    "src/commands/doctor.ts",
  ]) {
    expect(await source(file)).toContain(
      "await ensureBundledMutagenInstalled("
    );
  }

  expect(words).toContain("With --accept-downloads it does not ask.");
  const setup = await source("src/commands/native.ts");
  expect(setup).toContain("previewNativeSetup({ runtime, inspection })");
  expect(setup).toContain("args.options.acceptDownloads === true");
  expect(words).toContain("hack desktop offers to download it");
  expect(await source("src/commands/desktop.ts")).toContain("askConfirm(");
});

test("/privacy describes Hack Desktop's automatic update check as the app schedules it", async () => {
  const words = await text("/privacy");
  expect(words).toContain("Hack Desktop checks for updates automatically.");
  expect(words).toContain("at most once every 24 hours while it stays open");
  expect(words).toContain("tries again up to once a minute");
  const schedule = await source("apps/desktop/app/src/health_commands.rs");
  const start = schedule.indexOf("fn refresh_update_notice");
  const body = schedule.slice(start, schedule.indexOf("observe_update", start));
  expect(start).toBeGreaterThan(-1);
  expect(body).toContain("Duration::from_secs(60)");
  expect(body).toContain("Duration::from_secs(24 * 60 * 60)");
  expect(body).toContain("!self.window_visible");
  expect(body).toContain(".cli_ready()");
  expect(await source("apps/desktop/app/src/view.rs")).toContain(
    "self.refresh_update_notice(cx)"
  );
  expect(words).toContain("hack update --check --json --observe");
  expect(await source("apps/desktop/core/src/upgrade.rs")).toContain(
    '&["update", "--check", "--json", "--observe"]'
  );
});

test("/privacy names the logging images Hack runs, and Hack still leaves their reporting on", async () => {
  const html = await render("/privacy");
  const templates = await source("src/templates.ts");
  const images = [...templates.matchAll(loggingImage)].map(
    (match) => match[1] ?? ""
  );
  expect(images.toSorted()).toEqual(
    loggingServices.map((service) => service.image).toSorted()
  );
  for (const service of loggingServices) {
    // The upstream file cited is the one for the image's own version.
    const version = service.image.split(":")[1]?.replace("v", "");
    expect(service.source).toContain(`/blob/v${version}/`);
    expect(html).toContain(`href="${service.source}"`);
  }
  // An opt-out here makes the page wrong: update both together.
  expect(templates).not.toMatch(reportingOptOut);
  expect(await source("src/lib/global-logging.ts")).toContain(
    '{ enabled: false, source: "default" }'
  );
  const words = plain(html);
  expect(words).toContain("In v5 these services are off on a new install.");
  expect(words).toContain("In v4, hack global install starts them.");
});

test("/privacy describes the v5 plugins as they are bundled", async () => {
  const words = await text("/privacy");
  expect(words).toContain("over standard input and output");
  const mcp = JSON.parse(await source("plugins/hack-mcp/.mcp.json"));
  expect(mcp.mcpServers).toEqual({
    hack: { command: "hack", args: ["mcp", "serve"] },
  });
  expect(await source("src/mcp/server.ts")).toContain(
    "new StdioServerTransport()"
  );
  const bundled = await readdir(resolve(repository, "plugins/hack"));
  expect(bundled).toContain("skills");
  expect(bundled).not.toContain(".mcp.json");
  expect(bundled).not.toContain("hooks");
  expect(await source("plugins/hack/skills/hack-feedback/SKILL.md")).toContain(
    "Nothing is posted until the user confirms the destination"
  );
});

test("the site's own code has no analytics scripts or cookie calls", async () => {
  expect(await source("site/package.json")).not.toMatch(analyticsPackage);
  let checked = 0;
  for (const folder of ["app", "components"]) {
    for (const file of await readdir(resolve(site, folder), {
      recursive: true,
    })) {
      if (typescript.test(file) && !testFile.test(file)) {
        checked += 1;
        expect(
          siteTracking.test(await source(`site/${folder}/${file}`)),
          `tracking or cookie code in ${folder}/${file}`
        ).toBe(false);
      }
    }
  }
  expect(checked).toBeGreaterThan(5);
});

test("the home page footer and the sitemap list every page", async () => {
  const home = await readFile(resolve(site, "app/page.tsx"), "utf8");
  for (const page of sitePages) {
    expect(home).toContain(`<Link href="${page.path}">`);
  }
  const sitemap = await readFile(resolve(site, "app/sitemap.ts"), "utf8");
  expect(sitemap).toContain("...sitePages.map((page) => page.path)");
});
