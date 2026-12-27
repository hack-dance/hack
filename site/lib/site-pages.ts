/**
 * Support, privacy and terms routes for the website and plugin directories.
 *
 * The sitemap, the pages' own footer and the route test read this list, so a
 * page cannot be added in one place and missed in another.
 */

/** The publisher, as the plugin manifests name it. */
export const publisher = "Hack Dance LLC";

/** Shown on every page; change it with the wording, never on its own. */
export const lastUpdated = "December 26, 2026";

/** The stable release the v4 statements on these pages were read from. */
export const stableRelease = "4.3.1";

export const repositoryUrl = "https://github.com/hack-dance/hack";
export const issuesUrl = `${repositoryUrl}/issues`;
/** GitHub's rendering of the default branch's `SECURITY.md`. */
export const securityPolicyUrl = `${repositoryUrl}/security/policy`;
/** The v5 line's `SECURITY.md`, which says what to report for each line. */
export const v5SecurityPolicyUrl = `${repositoryUrl}/blob/next/SECURITY.md`;
export const licenseUrl = `${repositoryUrl}/blob/main/LICENSE`;

/** Third-party license texts kept in the repository, all on the v5 line. */
export const thirdPartyNotices = [
  {
    name: "libghostty-vt and the code it includes",
    use: "the terminal in the Hack Desktop preview",
    url: `${repositoryUrl}/blob/next/apps/desktop/assets/licenses/LICENSE-GHOSTTY`,
  },
  {
    name: "Geist fonts",
    use: "Hack Desktop's screenshot builds",
    url: `${repositoryUrl}/blob/next/apps/desktop/app/assets/capture-fonts/LICENSE.txt`,
  },
] as const;

/**
 * The logging images Hack starts, and the upstream file at that exact version
 * that documents its default usage reporting.
 */
export const loggingServices = [
  {
    name: "Grafana",
    image: "grafana/grafana:10.4.0",
    source: "https://github.com/grafana/grafana/blob/v10.4.0/conf/defaults.ini",
  },
  {
    name: "Loki",
    image: "grafana/loki:2.9.4",
    source:
      "https://github.com/grafana/loki/blob/v2.9.4/cmd/loki/loki-local-config.yaml",
  },
  {
    name: "Alloy",
    image: "grafana/alloy:v1.12.0",
    source:
      "https://github.com/grafana/alloy/blob/v1.12.0/docs/sources/data-collection.md",
  },
] as const;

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
      "Which network requests Hack's CLI, desktop preview, agent plugins and website make, and where they go.",
  },
  {
    path: "/terms",
    title: "Terms",
    description:
      "Read the Hack license and find third-party notices in the repository.",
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
