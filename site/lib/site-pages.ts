/**
 * The support, privacy and terms pages: the routes plugin directories link to.
 *
 * The sitemap, the pages' own footer and the route test read this list, so a
 * page cannot be added in one place and missed in another.
 */

/** The publisher, as the plugin manifests name it. */
export const publisher = "Hack Dance LLC";

/** Shown on every page; change it with the wording, never on its own. */
export const lastUpdated = "December 4, 2026";

export const repositoryUrl = "https://github.com/hack-dance/hack";
export const issuesUrl = `${repositoryUrl}/issues`;
/** GitHub's rendering of the default branch's `SECURITY.md`. */
export const securityPolicyUrl = `${repositoryUrl}/security/policy`;
export const licenseUrl = `${repositoryUrl}/blob/main/LICENSE`;

export const sitePages = [
  {
    path: "/support",
    title: "Support",
    description:
      "Where to get help with Hack, what to put in a report and how to report a security problem.",
  },
  {
    path: "/privacy",
    title: "Privacy",
    description:
      "What the Hack CLI, the Hack agent plugins and the hack.foo website do and do not collect.",
  },
  {
    path: "/terms",
    title: "Terms",
    description:
      "Terms of use for the hack.foo website and the Hack plugin listings.",
  },
] as const;

export type SitePagePath = (typeof sitePages)[number]["path"];

/** One page's entry; a path that is not in the list fails the build. */
export function sitePage(path: SitePagePath) {
  const page = sitePages.find((entry) => entry.path === path);
  if (!page) {
    throw new Error(`Unknown site page: ${path}`);
  }
  return page;
}
