import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { isAbsolute, relative, resolve, sep } from "node:path";
import {
  docsVersionPattern,
  legacyDocsRoutes,
  movedV5DocsRoutes,
  resolveDocsAlias,
} from "@/lib/docs-routes";

export type DocsMarkdownVersion = "v4" | "v5";

export interface DocsMarkdownRouteContext {
  params: Promise<{ slug?: string[] }>;
}

export interface DocsMarkdownPage {
  readonly slugs: readonly string[];
}

export interface DocsMarkdownHandlerDeps {
  readonly publicDocsRoot: string;
  readonly getPage: (
    version: DocsMarkdownVersion,
    segments: string[]
  ) => DocsMarkdownPage | undefined;
  readonly readMarkdownFile?: (filePath: string) => Promise<string>;
}

export const MARKDOWN_CACHE_CONTROL =
  "public, max-age=0, s-maxage=3600, stale-while-revalidate=86400";

export function resolvePublicDocsRoot(cwd = process.cwd()): string {
  const candidates = [
    resolve(cwd, "public/docs"),
    resolve(cwd, "site/public/docs"),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  return candidates[0];
}

function notFoundMarkdown(): Response {
  return new Response("Not found\n", {
    status: 404,
    headers: {
      "Content-Type": "text/plain; charset=utf-8",
    },
  });
}

function redirectMarkdown(
  targetPath: string,
  request: Request,
  status: 307 | 308 = 308
): Response {
  const { search } = new URL(request.url);
  return new Response(null, {
    status,
    headers: {
      Location: `${targetPath}${search}`,
    },
  });
}

function isMissingFileError(error: unknown): boolean {
  if (typeof error !== "object" || error === null || !("code" in error)) {
    return false;
  }
  const code = (error as { code?: unknown }).code;
  return code === "ENOENT" || code === "ENOTDIR";
}

function isContainedInRoot(root: string, candidate: string): boolean {
  const rel = relative(root, candidate);
  return (
    rel.length > 0 &&
    rel !== ".." &&
    !rel.startsWith(`..${sep}`) &&
    !isAbsolute(rel)
  );
}

export function computeMarkdownEtag(content: string): string {
  const digest = createHash("sha256").update(content, "utf8").digest("hex");
  return `W/"${digest}"`;
}

function stripWeakEtagPrefix(tag: string): string {
  return tag.startsWith("W/") ? tag.slice(2) : tag;
}

function skipOws(headerValue: string, start: number): number {
  let cursor = start;
  while (
    cursor < headerValue.length &&
    (headerValue[cursor] === " " || headerValue[cursor] === "\t")
  ) {
    cursor += 1;
  }
  return cursor;
}

function readEntityTag(
  headerValue: string,
  start: number
): { readonly tag: string; readonly nextCursor: number } | null {
  let cursor = headerValue.startsWith("W/", start) ? start + 2 : start;
  if (headerValue[cursor] !== '"') {
    return null;
  }
  cursor += 1;
  while (cursor < headerValue.length && headerValue[cursor] !== '"') {
    const code = headerValue.charCodeAt(cursor);
    if (code < 0x21 || code === 0x7f) {
      return null;
    }
    cursor += 1;
  }
  if (cursor >= headerValue.length) {
    return null;
  }
  return { tag: headerValue.slice(start, cursor + 1), nextCursor: cursor + 1 };
}

/**
 * Parse a comma-separated RFC 9110 `If-None-Match` entity-tag list without
 * splitting inside quoted opaque-tags (e.g. `"x,*,y"`). Returns `null` if the
 * header is syntactically malformed.
 */
function parseEntityTagList(headerValue: string): string[] | null {
  const tags: string[] = [];
  let cursor = 0;

  while (cursor < headerValue.length) {
    cursor = skipOws(headerValue, cursor);
    if (cursor >= headerValue.length) {
      break;
    }
    if (headerValue[cursor] === ",") {
      cursor += 1;
      continue;
    }
    const parsed = readEntityTag(headerValue, cursor);
    if (!parsed) {
      return null;
    }
    tags.push(parsed.tag);
    cursor = skipOws(headerValue, parsed.nextCursor);
    if (cursor < headerValue.length) {
      if (headerValue[cursor] !== ",") {
        return null;
      }
      cursor += 1;
    }
  }
  return tags;
}

export function ifNoneMatchMatches(
  headerValue: string | null,
  etag: string
): boolean {
  if (!headerValue) {
    return false;
  }
  const trimmed = headerValue.trim();
  if (trimmed === "*") {
    return true;
  }
  const tags = parseEntityTagList(trimmed);
  if (!tags) {
    return false;
  }
  const normalizedTarget = stripWeakEtagPrefix(etag);
  return tags.some((tag) => stripWeakEtagPrefix(tag) === normalizedTarget);
}

type ResolvedMarkdownTarget =
  | { readonly kind: "not-found" }
  | {
      readonly kind: "redirect";
      readonly location: string;
      readonly status: 307 | 308;
    }
  | { readonly kind: "file"; readonly relativePath: string };

function resolveUnversionedTarget(
  slug: readonly string[],
  getPage: DocsMarkdownHandlerDeps["getPage"]
): ResolvedMarkdownTarget {
  if (docsVersionPattern.test(slug[0] ?? "")) {
    return { kind: "not-found" };
  }
  const rawPath = slug.join("/");
  const mapped =
    resolveDocsAlias(rawPath, legacyDocsRoutes) ??
    resolveDocsAlias(rawPath, movedV5DocsRoutes) ??
    rawPath;
  const mappedSegments = mapped.split("/").filter(Boolean);
  if (!getPage("v5", mappedSegments)) {
    return { kind: "not-found" };
  }
  return { kind: "redirect", location: `/docs/v5/${mapped}.md`, status: 308 };
}

function resolveMarkdownTarget(
  rawSlug: readonly string[],
  getPage: DocsMarkdownHandlerDeps["getPage"]
): ResolvedMarkdownTarget {
  if (rawSlug.length < 2) {
    return { kind: "not-found" };
  }
  const [prefix, ext, ...slug] = rawSlug;
  if (prefix !== "docs" || ext !== "md") {
    return { kind: "not-found" };
  }
  if (slug.length === 0) {
    return { kind: "redirect", location: "/docs/v5.md", status: 307 };
  }
  const version = slug[0];
  if (version !== "v4" && version !== "v5") {
    return resolveUnversionedTarget(slug, getPage);
  }
  const pageSegments = slug.slice(1);
  const page = getPage(version, pageSegments);
  if (!page) {
    const moved =
      version === "v5"
        ? resolveDocsAlias(pageSegments.join("/"), movedV5DocsRoutes)
        : undefined;
    return moved
      ? { kind: "redirect", location: `/docs/v5/${moved}.md`, status: 308 }
      : { kind: "not-found" };
  }
  const relativePath = `${version}${page.slugs.length === 0 ? "" : `/${page.slugs.join("/")}`}.md`;
  return { kind: "file", relativePath };
}

function buildMarkdownResponse(request: Request, markdown: string): Response {
  const etag = computeMarkdownEtag(markdown);
  if (ifNoneMatchMatches(request.headers.get("if-none-match"), etag)) {
    return new Response(null, {
      status: 304,
      headers: {
        ETag: etag,
        "Cache-Control": MARKDOWN_CACHE_CONTROL,
        Vary: "Accept-Encoding",
      },
    });
  }
  return new Response(markdown, {
    status: 200,
    headers: {
      "Content-Type": "text/markdown; charset=utf-8",
      "Cache-Control": MARKDOWN_CACHE_CONTROL,
      ETag: etag,
      Vary: "Accept-Encoding",
    },
  });
}

export function createDocsMarkdownHandler(
  deps: DocsMarkdownHandlerDeps
): (request: Request, context: DocsMarkdownRouteContext) => Promise<Response> {
  const readMarkdownFile =
    deps.readMarkdownFile ?? ((filePath: string) => readFile(filePath, "utf8"));
  const resolvedRoot = resolve(deps.publicDocsRoot);

  return async function GET(
    request: Request,
    context: DocsMarkdownRouteContext
  ): Promise<Response> {
    const rawSlug = (await context.params).slug ?? [];
    const target = resolveMarkdownTarget(rawSlug, deps.getPage);
    if (target.kind === "not-found") {
      return notFoundMarkdown();
    }
    if (target.kind === "redirect") {
      return redirectMarkdown(target.location, request, target.status);
    }

    const filePath = resolve(resolvedRoot, target.relativePath);
    if (!isContainedInRoot(resolvedRoot, filePath)) {
      return notFoundMarkdown();
    }

    try {
      const markdown = await readMarkdownFile(filePath);
      return buildMarkdownResponse(request, markdown);
    } catch (error) {
      if (isMissingFileError(error)) {
        return notFoundMarkdown();
      }
      throw error;
    }
  };
}
