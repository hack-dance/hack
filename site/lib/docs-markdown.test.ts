import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  computeMarkdownEtag,
  createDocsMarkdownHandler,
  type DocsMarkdownVersion,
  MARKDOWN_CACHE_CONTROL,
} from "@/lib/docs-markdown";

let tempRoot = "";
const installMarkdown = "# Install\n\nInstall Hack.\n";
const rootMarkdown = "# Documentation\n\nOverview.\n";

const allowlistedPages: Record<DocsMarkdownVersion, Map<string, string[]>> = {
  v4: new Map([["", []]]),
  v5: new Map([
    ["", []],
    ["install", ["install"]],
    ["upgrade", ["upgrade"]],
    ["agent-handoff", ["agent-handoff"]],
    ["missing-twin", ["missing-twin"]],
    ["escaped-twin", ["..", "..", "etc", "passwd"]],
  ]),
};

function makeHandler(opts?: {
  readonly readMarkdownFile?: (filePath: string) => Promise<string>;
}) {
  return createDocsMarkdownHandler({
    publicDocsRoot: tempRoot,
    getPage: (version, segments) => {
      const slugs = allowlistedPages[version].get(segments.join("/"));
      return slugs ? { slugs } : undefined;
    },
    readMarkdownFile: opts?.readMarkdownFile,
  });
}

beforeAll(async () => {
  tempRoot = await mkdtemp(join(tmpdir(), "hack-docs-markdown-"));
  await mkdir(join(tempRoot, "v5"), { recursive: true });
  await writeFile(join(tempRoot, "v5.md"), rootMarkdown, "utf8");
  await writeFile(join(tempRoot, "v5", "install.md"), installMarkdown, "utf8");
  await writeFile(join(tempRoot, "v4.md"), "# v4 Docs\n", "utf8");
});

afterAll(async () => {
  if (tempRoot) {
    await rm(tempRoot, { recursive: true, force: true });
  }
});

test("serves an allowlisted raw Markdown twin with weak ETag, Cache-Control, and Vary", async () => {
  const GET = makeHandler();
  const response = await GET(
    new Request("https://hack.foo/docs/v5/install.md"),
    {
      params: Promise.resolve({ slug: ["docs", "md", "v5", "install"] }),
    }
  );

  expect(response.status).toBe(200);
  expect(response.headers.get("content-type")).toBe(
    "text/markdown; charset=utf-8"
  );
  expect(response.headers.get("cache-control")).toBe(MARKDOWN_CACHE_CONTROL);
  expect(response.headers.get("vary")).toBe("Accept-Encoding");
  const etag = computeMarkdownEtag(installMarkdown);
  expect(etag.startsWith('W/"')).toBe(true);
  expect(response.headers.get("etag")).toBe(etag);
  expect(await response.text()).toBe(installMarkdown);
});

test("returns 304 with Vary on RFC 9110 If-None-Match matches and 200 on non-matches including quoted wildcards", async () => {
  const GET = makeHandler();
  const weakEtag = computeMarkdownEtag(installMarkdown);
  const strongForm = weakEtag.slice(2);

  for (const header of [
    weakEtag,
    strongForm,
    `"other", ${weakEtag}`,
    `"a,b", ${strongForm}`,
    "*",
  ]) {
    const response = await GET(
      new Request("https://hack.foo/docs/v5/install.md", {
        headers: { "if-none-match": header },
      }),
      { params: Promise.resolve({ slug: ["docs", "md", "v5", "install"] }) }
    );
    expect(response.status).toBe(304);
    expect(response.headers.get("etag")).toBe(weakEtag);
    expect(response.headers.get("cache-control")).toBe(MARKDOWN_CACHE_CONTROL);
    expect(response.headers.get("vary")).toBe("Accept-Encoding");
    expect(await response.text()).toBe("");
  }

  for (const nonMatchHeader of [
    '"stale-etag"',
    '"x,*,y"',
    '"other", *',
    `"bad tag", ${weakEtag}`,
    "not-a-quoted-tag",
  ]) {
    const mismatch = await GET(
      new Request("https://hack.foo/docs/v5/install.md", {
        headers: { "if-none-match": nonMatchHeader },
      }),
      { params: Promise.resolve({ slug: ["docs", "md", "v5", "install"] }) }
    );
    expect(mismatch.status).toBe(200);
    expect(await mismatch.text()).toBe(installMarkdown);
  }
});

test("returns 404 text/plain instead of 500 when an allowlisted traced file is missing on disk", async () => {
  const GET = makeHandler();
  const response = await GET(
    new Request("https://hack.foo/docs/v5/missing-twin.md"),
    { params: Promise.resolve({ slug: ["docs", "md", "v5", "missing-twin"] }) }
  );

  expect(response.status).toBe(404);
  expect(response.headers.get("content-type")).toBe(
    "text/plain; charset=utf-8"
  );
  expect(await response.text()).toBe("Not found\n");
});

test("rethrows unexpected non-ENOENT read errors instead of masking them as 404", async () => {
  const GET = makeHandler({
    readMarkdownFile: () => {
      const error = Object.assign(new Error("permission denied"), {
        code: "EACCES",
      });
      return Promise.reject(error);
    },
  });

  await expect(
    GET(new Request("https://hack.foo/docs/v5/install.md"), {
      params: Promise.resolve({ slug: ["docs", "md", "v5", "install"] }),
    })
  ).rejects.toThrow("permission denied");
});

test("rejects non-lowercase .md extensions and /DOCS prefixes with 404 text/plain", async () => {
  const GET = makeHandler();
  for (const slug of [
    ["docs", "MD", "v5", "install"],
    ["docs", "Md", "v5", "install"],
    ["docs", "MD"],
    ["DOCS", "md", "v5", "install"],
    ["DOCS", "md"],
    ["v5", "install"],
  ]) {
    const response = await GET(
      new Request("https://hack.foo/docs/v5/install.MD"),
      {
        params: Promise.resolve({ slug }),
      }
    );
    expect(response.status).toBe(404);
    expect(response.headers.get("content-type")).toBe(
      "text/plain; charset=utf-8"
    );
  }
});

test("redirects /docs.md, moved v5 routes, and legacy routes while preserving query strings", async () => {
  const GET = makeHandler();

  const docsRoot = await GET(
    new Request("https://hack.foo/docs.md?source=agent"),
    { params: Promise.resolve({ slug: ["docs", "md"] }) }
  );
  expect(docsRoot.status).toBe(307);
  expect(docsRoot.headers.get("location")).toBe("/docs/v5.md?source=agent");

  const movedV5 = await GET(
    new Request("https://hack.foo/docs/v5/guides/upgrade-from-v4.md?a=1"),
    {
      params: Promise.resolve({
        slug: ["docs", "md", "v5", "guides", "upgrade-from-v4"],
      }),
    }
  );
  expect(movedV5.status).toBe(308);
  expect(movedV5.headers.get("location")).toBe("/docs/v5/upgrade.md?a=1");

  const legacy = await GET(
    new Request("https://hack.foo/docs/agent-guidance.md?source=agent"),
    { params: Promise.resolve({ slug: ["docs", "md", "agent-guidance"] }) }
  );
  expect(legacy.status).toBe(308);
  expect(legacy.headers.get("location")).toBe(
    "/docs/v5/agent-handoff.md?source=agent"
  );
});

test("refuses traversal slugs, unknown versions, and Object.prototype keys with 404", async () => {
  const GET = makeHandler();
  for (const slug of [
    ["docs", "md", "v5", "escaped-twin"],
    ["docs", "md", "v6", "install"],
    ["docs", "md", "v5", "constructor"],
    ["docs", "md", "v5", "toString"],
    ["docs", "md", "__proto__"],
  ]) {
    const response = await GET(new Request("https://hack.foo/docs/v5/bad.md"), {
      params: Promise.resolve({ slug }),
    });
    expect(response.status).toBe(404);
    expect(response.headers.get("content-type")).toBe(
      "text/plain; charset=utf-8"
    );
  }
});
