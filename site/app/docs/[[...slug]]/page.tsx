import { DocsBody, DocsPage, DocsTitle } from "fumadocs-ui/layouts/docs/page";
import defaultComponents from "fumadocs-ui/mdx";
import { notFound, redirect } from "next/navigation";
import { DiagramImage } from "@/components/diagram-image";
import {
  docsVersionPattern,
  legacyDocsRoutes,
  movedV5DocsRoutes,
  resolveDocsAlias,
} from "@/lib/docs-routes";
import { sources } from "@/lib/source";

interface Props {
  params: Promise<{ slug?: string[] }>;
}

function findPage(slug: string[]) {
  const version = slug[0];
  if (version !== "v4" && version !== "v5") {
    return undefined;
  }
  return sources[version].getPage(slug.slice(1));
}

function resolvePage(slug: string[]) {
  if (!slug.length) {
    redirect("/docs/v5");
  }
  const version = slug[0];
  if (version !== "v4" && version !== "v5") {
    if (docsVersionPattern.test(version ?? "")) {
      notFound();
    }
    const path = slug.join("/");
    const target =
      resolveDocsAlias(path, legacyDocsRoutes) ??
      resolveDocsAlias(path, movedV5DocsRoutes) ??
      path;
    redirect(`/docs/v5/${target}`);
  }
  const page = sources[version].getPage(slug.slice(1));
  if (!page) {
    const moved =
      version === "v5"
        ? resolveDocsAlias(slug.slice(1).join("/"), movedV5DocsRoutes)
        : undefined;
    if (moved) {
      redirect(`/docs/v5/${moved}`);
    }
    notFound();
  }
  return page;
}

export default async function Page({ params }: Props) {
  const page = resolvePage((await params).slug ?? []);
  const markdownUrl = `${page.url}.md`;
  const MDX = page.data.body;
  return (
    <DocsPage toc={page.data.toc}>
      <div className="docs-page-header">
        <DocsTitle>{page.data.title}</DocsTitle>
        <a
          className="docs-markdown-link"
          href={markdownUrl}
          type="text/markdown"
        >
          View as Markdown
        </a>
      </div>
      <DocsBody>
        <MDX components={{ ...defaultComponents, img: DiagramImage }} />
      </DocsBody>
    </DocsPage>
  );
}
export function generateStaticParams() {
  return (["v4", "v5"] as const).flatMap((version) =>
    sources[version]
      .getPages()
      .map((page) => ({ slug: [version, ...page.slugs] }))
  );
}
export async function generateMetadata({ params }: Props) {
  const page = findPage((await params).slug ?? []);
  if (!page) {
    return {};
  }
  return {
    title: page.data.title,
    alternates: {
      canonical: page.url,
      types: {
        "text/markdown": `${page.url}.md`,
      },
    },
  };
}
