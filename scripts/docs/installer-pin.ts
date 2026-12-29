import { candidateVersion } from "../installer/integrity";

const installerDownload =
  /(releases\/download\/)([^/\s]+)(\/(?:hack-next-install\.sh|hack-next-manager-darwin-arm64|INSTALLER-SHA256SUMS))(?=$|[\s"'`\\?#<)&])/g;
const installerVersion = /^(V|hack_version)=(5\.0\.0-next\.\d+)\b/gm;
// Only the manager example's lead-in moves with its downloads. Preserve
// references to earlier releases in the compatibility and recovery notes.
const managerExample = /^(The example names `)(v5\.0\.0-next\.\d+)(?=`)/gm;
const prereleaseTag = /^v5\.0\.0-next\.\d+$/;

/** Align prerelease examples while leaving other channels for validation to reject. */
export function pinInstallerExamples(options: {
  readonly text: string;
  readonly tag: string;
}): string {
  return options.text
    .replace(installerDownload, (match, prefix, tag, artifact) =>
      prereleaseTag.test(tag) ? `${prefix}${options.tag}${artifact}` : match
    )
    .replace(managerExample, (_match, prefix) => `${prefix}${options.tag}`)
    .replace(
      installerVersion,
      (_match, name) => `${name}=${options.tag.slice(1)}`
    );
}

/** Check every installer example, including URLs that name a different release channel. */
export function assertPinnedInstallers(options: {
  readonly text: string;
  readonly tag: string;
  readonly source: string;
}): void {
  const tags = [
    ...Array.from(
      options.text.matchAll(installerDownload),
      (match) => match[2]
    ),
    ...Array.from(
      options.text.matchAll(installerVersion),
      (match) => `v${match[2]}`
    ),
    ...Array.from(options.text.matchAll(managerExample), (match) => match[2]),
  ];
  for (const tag of tags) {
    if (tag !== options.tag) {
      throw new Error(
        `${options.source} installs ${tag}, not the pinned ${options.tag}`
      );
    }
  }
}

// A release is built before the site can link to its new tag. Pin only
// the copy shipped inside the Linux archive to the version being built.
if (import.meta.main) {
  const version = Bun.argv[2];
  candidateVersion(version);
  const text = await Bun.stdin.text();
  process.stdout.write(pinInstallerExamples({ text, tag: `v${version}` }));
}
