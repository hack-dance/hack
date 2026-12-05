/**
 * Homepage copy, the version eyebrow and the install commands it shows.
 *
 * The headline and description are shared with the site metadata in
 * `app/layout.tsx`, so the page and its `<title>`/description cannot drift.
 */

/** The headline as the page sets it: one line per entry. */
export const taglineLines = [
  "Hack on your project,",
  "not your setup",
] as const;

export const tagline = taglineLines.join(" ");

/**
 * The description in the three parts the page sets apart: the middle sentence
 * is emphasised. The metadata uses them joined.
 */
export const descriptionParts = {
  lead: "One command starts your API, your database and the tunnel to staging, and catches the sign-in you forgot.",
  emphasis: "Every branch gets its own running copy.",
  tail: "One config brings the right env to any machine or sandbox.",
} as const;

export const description = [
  descriptionParts.lead,
  descriptionParts.emphasis,
  descriptionParts.tail,
].join(" ");

const prereleaseLabel = /\(next\.(\d+)\)$/;

/**
 * The native preview release the v5 docs are pinned to, from the manifest label
 * (`v5 (next.16)` gives `v5.0.0-next.16`). The homepage eyebrow links to it.
 *
 * A label this cannot read (for example a stable `v5.0.0`) throws, so the build
 * fails until the eyebrow is updated for that pin; it never guesses a tag.
 */
export function prereleaseTag(label: string): string {
  const number = prereleaseLabel.exec(label)?.[1];
  if (number === undefined) {
    throw new Error(
      `Homepage install block cannot read a prerelease from the v5 label: ${label}`
    );
  }
  return `v5.0.0-next.${number}`;
}

/** The stable install command, as the root README and the v5 install page give it. */
export const stableInstallCommand = "brew install hack-dance/tap/hack";

/**
 * The homepage install block: the stable install and the one-time machine
 * setup, as the v5 install page gives them. The native preview's `hack-next`
 * installer stays on that page, not on the homepage.
 */
export function installCommand(): string {
  return [stableInstallCommand, "hack global install"].join("\n");
}

const stableVersion = /^\d+\.\d+\.\d+$/;

/**
 * The stable release tag from the root `package.json` version (`5.0.0` gives
 * `v5.0.0`).
 *
 * A version with a prerelease or build suffix is not a stable release, so it
 * gives `undefined` and the page shows only the prerelease.
 */
export function stableTag(version: string): string | undefined {
  return stableVersion.test(version) ? `v${version}` : undefined;
}

/**
 * The stable eyebrow for this site, which documents Hack 5: a plain 5.x (or
 * later) release. An older line, such as the `4.3.1` the root package carries
 * before the 5.0.0 release bump, shows no stable eyebrow rather than a v4
 * version on the v5 homepage.
 */
export function currentStableTag(version: string): string | undefined {
  const major = Number(version.split(".")[0]);
  return major >= 5 ? stableTag(version) : undefined;
}

/** The GitHub release page for a tag. */
export function releaseUrl(tag: string): string {
  return `https://github.com/hack-dance/hack/releases/tag/${tag}`;
}
