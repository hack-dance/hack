import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import {
  docsVersionPattern,
  legacyDocsRoutes,
  movedV5DocsRoutes,
  resolveDocsAlias,
} from "@/lib/docs-routes";
import { sources } from "@/lib/source";

interface RouteContext {
  params: Promise<{ slug?: string[] }>;
}

function resolvePublicDocsRoot(): string {
  const candidates = [
    resolve(process.cwd(), "public/docs"),
    resolve(process.cwd(), "site/public/docs"),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  return candidates[0];
}

const publicDocsRoot = resolvePublicDocsRoot();

function notFoundMarkdown(): Response {
  return new Response("Not found\n", {
    status: 404,
    headers: {
      "Content-Type": "text/plain; charset=utf-8",
    },
  });
}

function redirectMarkdown(targetPath: string, request: Request): Response {
  const { search } = new URL(request.url);
  return new Response(null, {
    status: 308,
    headers: {
      Location: `${targetPath}${search}`,
    },
  });
}

export async function GET(
  request: Request,
  context: RouteContext
): Promise<Response> {
  const slug = (await context.params).slug ?? [];
  if (slug.length === 0) {
    return notFoundMarkdown();
  }
  const version = slug[0];
  if (version !== "v4" && version !== "v5") {
    if (docsVersionPattern.test(version ?? "")) {
      return notFoundMarkdown();
    }
    const rawPath = slug.join("/");
    const mapped =
      resolveDocsAlias(rawPath, legacyDocsRoutes) ??
      resolveDocsAlias(rawPath, movedV5DocsRoutes) ??
      rawPath;
    const mappedSegments = mapped.split("/").filter(Boolean);
    if (!sources.v5.getPage(mappedSegments)) {
      return notFoundMarkdown();
    }
    return redirectMarkdown(`/docs/v5/${mapped}.md`, request);
  }

  const pageSegments = slug.slice(1);
  const page = sources[version].getPage(pageSegments);
  if (!page) {
    if (version === "v5") {
      const moved = resolveDocsAlias(pageSegments.join("/"), movedV5DocsRoutes);
      if (moved) {
        return redirectMarkdown(`/docs/v5/${moved}.md`, request);
      }
    }
    return notFoundMarkdown();
  }

  const relativePath = `${version}${page.slugs.length === 0 ? "" : `/${page.slugs.join("/")}`}.md`;
  const markdown = await readFile(
    resolve(publicDocsRoot, relativePath),
    "utf8"
  );
  return new Response(markdown, {
    status: 200,
    headers: {
      "Content-Type": "text/markdown; charset=utf-8",
      "Cache-Control":
        "public, max-age=0, s-maxage=3600, stale-while-revalidate=86400",
    },
  });
}
