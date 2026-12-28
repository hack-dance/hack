/** Update only current examples in the .41 snapshots. Preserve release history. */
export function curateChannelGuide(
  slug: string,
  source: string,
  revision: string
): string {
  switch (slug) {
    case "guides/prereleases":
      return source
        .replaceAll("the .40 manager", "the .41 manager")
        .replace("before it can install .40", "before it can install .41")
        .replace("The .40 Linux archives", "The .41 Linux archives")
        .replaceAll(".40 Apple Silicon", ".41 Apple Silicon")
        .replace("for preview .40", "for preview .41")
        .replace(
          "prerelease_version=5.0.0-next.40",
          "prerelease_version=5.0.0-next.41"
        )
        .replace(
          "source_revision=22c8216249fc12f21c478290555f8f81acb9d50b",
          `source_revision=${revision}`
        );
    case "native/full-reference":
      return source
        .replaceAll(
          "https://github.com/hack-dance/hack/blob/next/docs/guides/candidate-install.md",
          "candidate-install.md"
        )
        .replace(
          "https://github.com/hack-dance/hack/blob/next/docs/guides/prereleases.md",
          "prereleases.md"
        );
    case "native/install":
      return source
        .replaceAll("5.0.0-next.40", "5.0.0-next.41")
        .replace("the .39 or .40 manager", "the .39, .40 or .41 manager")
        .replace("With both the .40 manager", "With both the .41 manager")
        .replace("The .40\nmanager", "The .41\nmanager")
        .replace("the verified .40 manager", "the verified .41 manager");
    case "native/try-it":
    case "native/overview":
      return source
        .replaceAll("5.0.0-next.40", "5.0.0-next.41")
        .replace("With the .40 manager", "With the .41 manager");
    default:
      return source;
  }
}
