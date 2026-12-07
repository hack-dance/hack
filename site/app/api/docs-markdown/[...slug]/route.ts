import {
  createDocsMarkdownHandler,
  resolvePublicDocsRoot,
} from "@/lib/docs-markdown";
import { sources } from "@/lib/source";

export const GET = createDocsMarkdownHandler({
  publicDocsRoot: resolvePublicDocsRoot(),
  getPage: (version, segments) => sources[version].getPage(segments),
});
