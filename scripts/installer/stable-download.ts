/**
 * The stable download installers (`hack-install.sh`, `hack-codex-install.sh`).
 *
 * This module has no package dependencies: the release workflow's publish job
 * renders the final installers from it without installing the workspace.
 *
 * Digest rule. The archive is checked before anything in it is unpacked or
 * run, against a SHA-256 that never comes from the archive or from a mirror:
 *
 * 1. `HACK_INSTALL_SHA256`, when the operator sets it;
 * 2. else the digest rendered into the installer for its own release;
 * 3. else the `hack-<version>-SHA256SUMS` asset of that release, always
 *    fetched from the official GitHub release URL.
 *
 * `HACK_RELEASE_BASE_URL` moves only the archive download.
 */
import { createHash } from "node:crypto";
import { chmod, readdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";

/** Every platform a stable release ships a CLI archive for. */
export const STABLE_ARCHIVE_TARGETS = [
  "darwin-arm64",
  "darwin-x86_64",
  "linux-arm64",
  "linux-x86_64",
] as const;
export type StableArchiveTarget = (typeof STABLE_ARCHIVE_TARGETS)[number];

/** Archive digests rendered into an installer for one release. */
export interface StableInstallerPin {
  readonly version: string;
  /** Lowercase SHA-256 per target; a missing target falls back to the checksum asset. */
  readonly digests: Readonly<Partial<Record<StableArchiveTarget, string>>>;
}

const SHA256 = /^[a-f0-9]{64}$/;
const VERSION = /^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.+-]+)?$/;

export function stableArchiveName(
  version: string,
  target: StableArchiveTarget
): string {
  return `hack-${version}-${target}.tar.gz`;
}

/** The release asset that lists each archive digest, outside every archive. */
export function stableChecksumAssetName(version: string): string {
  return `hack-${version}-SHA256SUMS`;
}

function pinnedCases(pin: StableInstallerPin | undefined): string[] {
  if (!pin) {
    return [];
  }
  if (!VERSION.test(pin.version)) {
    throw new Error("Invalid installer pin version.");
  }
  const lines: string[] = [];
  for (const target of STABLE_ARCHIVE_TARGETS) {
    const digest = pin.digests[target];
    if (digest === undefined) {
      continue;
    }
    if (!SHA256.test(digest)) {
      throw new Error(`Invalid installer pin digest for ${target}.`);
    }
    lines.push(
      `    ${stableArchiveName(pin.version, target)}) printf '%s' '${digest}' ;;`
    );
  }
  return lines;
}

function renderDownloadScript(opts: {
  readonly innerInstaller: "install.sh" | "install-codex-slim.sh";
  readonly pin?: StableInstallerPin;
}): string {
  return [
    "#!/usr/bin/env bash",
    "set -euo pipefail",
    "",
    'REPO_OWNER="hack-dance"',
    'REPO_NAME="hack"',
    'REPO="$REPO_OWNER/$REPO_NAME"',
    'API_URL="https://api.github.com/repos/$REPO/releases/latest"',
    'OFFICIAL_URL="https://github.com/$REPO/releases/download"',
    "# A mirror serves the archive only. The digest never comes from the mirror.",
    'BASE_URL="${HACK_RELEASE_BASE_URL:-$OFFICIAL_URL}"',
    "",
    'fail() { echo "hack-install: $*" >&2; exit 1; }',
    "",
    "# Archive digests for the release this installer was published with.",
    "pinned_sha256() {",
    '  case "$1" in',
    ...pinnedCases(opts.pin),
    "    *) ;;",
    "  esac",
    "}",
    "",
    "if command -v sha256sum >/dev/null 2>&1; then",
    '  sha256_of() { local out; out="$(sha256sum "$1")" || return 1; printf "%s" "${out%% *}"; }',
    "elif command -v shasum >/dev/null 2>&1; then",
    '  sha256_of() { local out; out="$(shasum -a 256 "$1")" || return 1; printf "%s" "${out%% *}"; }',
    "else",
    '  fail "Required tool unavailable: sha256sum (or shasum). Nothing was installed."',
    "fi",
    "",
    "# Version: the first argument (`bash hack-install.sh 5.0.0`, or",
    "# `curl ... | bash -s -- 5.0.0`), then HACK_INSTALL_TAG or",
    "# HACK_INSTALL_VERSION, then the release this installer was published",
    "# with, and only an installer without one asks for the latest release.",
    `PUBLISHED_TAG="${opts.pin ? `v${opts.pin.version}` : ""}"`,
    'if [ "$#" -gt 1 ]; then',
    '  fail "Usage: hack-install.sh [version], for example 5.0.0. Nothing was installed."',
    "fi",
    'if [ -n "${1:-}" ]; then',
    '  TAG="v${1#v}"',
    'elif [ -n "${HACK_INSTALL_TAG:-}" ]; then',
    '  TAG="$HACK_INSTALL_TAG"',
    'elif [ -n "${HACK_INSTALL_VERSION:-}" ]; then',
    '  TAG="v$HACK_INSTALL_VERSION"',
    'elif [ -n "$PUBLISHED_TAG" ]; then',
    '  TAG="$PUBLISHED_TAG"',
    "else",
    '  TAG=$(curl -fsSL "$API_URL" | sed -n \'s/.*"tag_name": "\\([^"]*\\)".*/\\1/p\' | head -n1)',
    "fi",
    "",
    'if [ -z "$TAG" ]; then',
    '  echo "Failed to resolve release tag."',
    "  exit 1",
    "fi",
    "",
    'VERSION="${TAG#v}"',
    "# The version names files and URLs; refuse anything else before the network.",
    'case "$VERSION" in',
    "  [0-9]*.[0-9]*.[0-9]*) ;;",
    '  *) fail "Not a release version: $TAG. Nothing was installed." ;;',
    "esac",
    'case "$VERSION" in',
    '  *[!0-9A-Za-z.+-]*) fail "Not a release version: $TAG. Nothing was installed." ;;',
    "esac",
    "OS=\"$(uname -s | tr '[:upper:]' '[:lower:]')\"",
    'ARCH="$(uname -m)"',
    'if [ "$ARCH" = "x86_64" ] || [ "$ARCH" = "amd64" ]; then',
    '  ARCH="x86_64"',
    'elif [ "$ARCH" = "arm64" ] || [ "$ARCH" = "aarch64" ]; then',
    '  ARCH="arm64"',
    "else",
    '  echo "Unsupported architecture: $ARCH"',
    "  exit 1",
    "fi",
    "",
    'if [ "$OS" != "darwin" ] && [ "$OS" != "linux" ]; then',
    '  echo "Unsupported OS: $OS"',
    "  exit 1",
    "fi",
    "",
    'TARBALL="hack-$VERSION-$OS-$ARCH.tar.gz"',
    'URL="$BASE_URL/$TAG/$TARBALL"',
    "",
    "# An explicit template honours TMPDIR on macOS too; a bare `mktemp -d` there",
    "# ignores it and uses the per-user temporary folder.",
    'tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/hack-install.XXXXXX")',
    'cleanup() { rm -rf "$tmpdir"; }',
    "trap cleanup EXIT",
    "",
    "# Resolve the expected digest before downloading the archive.",
    'EXPECTED="${HACK_INSTALL_SHA256:-}"',
    'if [ -z "$EXPECTED" ]; then',
    '  EXPECTED="$(pinned_sha256 "$TARBALL")"',
    "fi",
    'if [ -z "$EXPECTED" ]; then',
    '  SUMS="hack-$VERSION-SHA256SUMS"',
    '  curl --proto \'=https\' --tlsv1.2 -fsSL "$OFFICIAL_URL/$TAG/$SUMS" -o "$tmpdir/$SUMS" ||',
    '    fail "No published checksum for $TARBALL ($SUMS is missing from release $TAG). Releases published before this check have no such file, and their own installers do not verify the archive. To install one, set HACK_INSTALL_SHA256 to the archive\'s lowercase hex SHA-256 from a source you trust. Nothing was installed."',
    '  while read -r sum name || [ -n "$sum" ]; do',
    '    if [ "$name" = "$TARBALL" ]; then',
    '      EXPECTED="$sum"',
    "      break",
    "    fi",
    '  done < "$tmpdir/$SUMS"',
    '  [ -n "$EXPECTED" ] || fail "$SUMS does not list $TARBALL. Nothing was installed."',
    "fi",
    'case "$EXPECTED" in',
    '  *[!0-9a-f]*) fail "Expected a lowercase hex SHA-256 for $TARBALL. Nothing was installed." ;;',
    "esac",
    '[ "${#EXPECTED}" -eq 64 ] || fail "Expected a lowercase hex SHA-256 for $TARBALL. Nothing was installed."',
    "",
    'echo "Downloading $URL"',
    'curl -fsSL "$URL" -o "$tmpdir/$TARBALL"',
    'ACTUAL="$(sha256_of "$tmpdir/$TARBALL")"',
    'if [ "$ACTUAL" != "$EXPECTED" ]; then',
    '  fail "Checksum mismatch for $TARBALL (expected $EXPECTED, got $ACTUAL). Nothing was unpacked or installed."',
    "fi",
    "# Install as the current user; archive builder IDs need not exist or be assignable here.",
    'tar --no-same-owner -xzf "$tmpdir/$TARBALL" -C "$tmpdir"',
    "",
    'INSTALL_DIR="$tmpdir/hack-$VERSION-release"',
    'if [ ! -d "$INSTALL_DIR" ]; then',
    '  echo "Missing release directory: $INSTALL_DIR"',
    "  exit 1",
    "fi",
    "",
    `bash "$INSTALL_DIR/${opts.innerInstaller}"`,
    "",
  ].join("\n");
}

/** `hack-install.sh`: verify the archive, then run its `install.sh`. */
export function renderDownloadInstallScript(pin?: StableInstallerPin): string {
  return renderDownloadScript({ innerInstaller: "install.sh", pin });
}

/** `hack-codex-install.sh`: verify the archive, then run its slim installer. */
export function renderDownloadCodexSlimInstallScript(
  pin?: StableInstallerPin
): string {
  return renderDownloadScript({ innerInstaller: "install-codex-slim.sh", pin });
}

async function sha256File(path: string): Promise<string> {
  return createHash("sha256")
    .update(await readFile(path))
    .digest("hex");
}

/**
 * Write the four download installers into `dir`, pinned to the digests of the
 * archives for `version` found there. `requireAll` (the publish job) refuses
 * unless every stable target is present and also writes the checksum asset;
 * a local single-platform build pins only what it built.
 */
export async function writeStableDownloadInstallers(opts: {
  readonly dir: string;
  readonly version: string;
  readonly requireAll: boolean;
}): Promise<StableInstallerPin> {
  if (!VERSION.test(opts.version)) {
    throw new Error("Invalid release version.");
  }
  const present = new Set(await readdir(opts.dir));
  const digests: Partial<Record<StableArchiveTarget, string>> = {};
  for (const target of STABLE_ARCHIVE_TARGETS) {
    const name = stableArchiveName(opts.version, target);
    if (present.has(name)) {
      digests[target] = await sha256File(join(opts.dir, name));
    } else if (opts.requireAll) {
      throw new Error(`Missing release archive: ${name}`);
    }
  }
  const pin: StableInstallerPin = { version: opts.version, digests };
  if (opts.requireAll) {
    await writeFile(
      join(opts.dir, stableChecksumAssetName(opts.version)),
      STABLE_ARCHIVE_TARGETS.map(
        (target) =>
          `${digests[target]}  ${stableArchiveName(opts.version, target)}\n`
      ).join("")
    );
  }
  for (const [name, script] of [
    [`hack-${opts.version}-install.sh`, renderDownloadInstallScript(pin)],
    ["hack-install.sh", renderDownloadInstallScript(pin)],
    [
      `hack-${opts.version}-codex-install.sh`,
      renderDownloadCodexSlimInstallScript(pin),
    ],
    ["hack-codex-install.sh", renderDownloadCodexSlimInstallScript(pin)],
  ] as const) {
    const path = join(opts.dir, name);
    await writeFile(path, script);
    await chmod(path, 0o755);
  }
  return pin;
}

if (import.meta.main) {
  const [dir, version] = Bun.argv.slice(2);
  if (!(dir && version) || Bun.argv.length !== 4) {
    process.stderr.write(
      "Usage: bun scripts/installer/stable-download.ts <dir with all release archives> <version>\n"
    );
    process.exit(1);
  }
  await writeStableDownloadInstallers({ dir, version, requireAll: true });
}
