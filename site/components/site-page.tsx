import { HomeLayout } from "fumadocs-ui/layouts/home";
import type { Metadata } from "next";
import Link from "next/link";
import {
  lastUpdated,
  publisher,
  repositoryUrl,
  type SitePagePath,
  sitePage,
  sitePages,
} from "@/lib/site-pages";

/** Title, description and canonical URL for one of the site pages. */
export function sitePageMetadata(path: SitePagePath): Metadata {
  const page = sitePage(path);
  return {
    title: page.title,
    description: page.description,
    alternates: { canonical: page.path },
  };
}

/**
 * Use the docs navigation and typography for the support, privacy and terms
 * pages. Include the publisher, date and links to all three pages.
 */
export function SitePage({
  path,
  children,
}: {
  path: SitePagePath;
  children: React.ReactNode;
}) {
  const page = sitePage(path);
  return (
    <HomeLayout
      githubUrl={repositoryUrl}
      links={[{ text: "Docs", url: "/docs" }]}
      nav={{
        title: (
          <>
            <span aria-hidden="true" className="hack-mark" />
            <span className="sr-only">Hack</span>
          </>
        ),
        url: "/",
      }}
    >
      <article className="prose mx-auto w-full max-w-3xl px-6 py-12">
        <h1>{page.title}</h1>
        <p>
          Published by {publisher}. Last updated {lastUpdated}.
        </p>
        {children}
      </article>
      <footer className="mx-auto w-full max-w-3xl border-t px-6 py-8 text-fd-muted-foreground text-sm">
        <nav aria-label="Footer" className="flex flex-wrap gap-x-5 gap-y-2">
          <Link href="/">Home</Link>
          <Link href="/docs">Docs</Link>
          {sitePages.map((entry) => (
            <Link href={entry.path} key={entry.path}>
              {entry.title}
            </Link>
          ))}
          <a href={repositoryUrl}>GitHub</a>
        </nav>
      </footer>
    </HomeLayout>
  );
}
