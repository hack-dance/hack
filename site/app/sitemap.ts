import type { MetadataRoute } from "next";
import { sitePages } from "@/lib/site-pages";
import { sources } from "@/lib/source";
export default function sitemap(): MetadataRoute.Sitemap {
  return [
    "/",
    ...sitePages.map((page) => page.path),
    ...Object.values(sources).flatMap((s) => s.getPages().map((p) => p.url)),
  ].map((path) => ({ url: `https://hack.foo${path}` }));
}
