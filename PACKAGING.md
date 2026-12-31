# Packaging & Distribution

This doc covers how to package the stable `hack` CLI for local testing and public release, plus
how the installer works and where assets live. v5 prerelease bundles use a separate channel; see
[the prerelease guide](docs/guides/prereleases.md).

## Local workflows (source)

### Dev wrapper (fastest iteration)
```bash
bun install
bun run install:dev
hack --help
```
Installs a small wrapper at `~/.hack/bin/hack` that runs your working tree directly.

### Compiled binary (release-like)
```bash
bun install
bun run install:bin
hack --help
```
Builds `dist/hack` and installs it to `~/.hack/bin/hack`.

### Check which install is active
```bash
bun run install:status
```
Shows whether the current `hack` is a dev wrapper or a compiled binary.

## Release workflow (semantic-release)

After a push to `main`, Release Prepare verifies the successful CI run on that
exact commit, including all eight test shards and the Compose upgrade trial.
It runs semantic-release to compute the version from Conventional Commits,
update the changelog and package versions, and create the release commit and
tag. The stable tag triggers Release to build and upload the packages and
update the Homebrew tap.

Notes:
- Use `bun run commit` for a Commitizen prompt (commitlint enforces Conventional Commits).
- To force a release, make a Conventional Commit that bumps the right level
  (e.g. `fix:` for patch, `feat:` for minor, `feat!:` or `BREAKING CHANGE:` for major).
- If you want to package locally without tagging, use `bun run build:release`.

## Release build (local packaging)

```bash
bun run build:release
```

Each host writes its archive and the standard and slim download installers. A local
build's installers carry the digest of that host's archive only:
- `dist/release/hack-<version>-<platform>-<arch>.tar.gz`
- `dist/release/hack-install.sh` and `hack-<version>-install.sh`
- `dist/release/hack-codex-install.sh` and `hack-<version>-codex-install.sh`

Flags:
- `--out=<dir>`: custom output dir (default: `dist/release`)
- `--version=<x.y.z>`: override package version
- `--skip-tests`: skip `bun test`
- `--no-clean`: keep existing release dir

For `--native-bundle=<dir>` on Apple Silicon, first follow the
[firmware recipe](packages/runtime-core/provider-patches/firmware/README.md).
Set `HACK_VMM_FIRMWARE_DIR` to the absolute Linux output directory containing
`kernel.config` and `kernel.c` for both the Native build and release packaging.
Packaging checks the kernel against the reviewed source build and emits
`hack-native-sources.tar` alongside the downloads. A local development build
can still use the pinned binary when you omit this variable. That bundle
does not qualify for release.

## Stable release rehearsal

The **Stable Release Rehearsal** workflow builds packages on Linux x64, Linux
arm64, macOS arm64, and macOS x64. It runs the installed compiler and lifecycle
supervisor checks and stores the archives, installer scripts, package file list,
SHA-256 digests, and source revision as Actions artifacts. Use those artifacts
to qualify a release candidate before tagging it.

To qualify the Homebrew formula on a disposable Mac with Homebrew installed,
collect all four platform archives from the same rehearsal
into one directory. Set `archive_dir` to the absolute path of that directory
and set `version` to the packaged version.

```bash
brew tap-new --no-git local/hack-rehearsal
tap_dir="$(brew --repository local/hack-rehearsal)"
bun scripts/update-homebrew-tap.ts --tag="v$version" --version="$version" \
  --archive-dir="$archive_dir" --tap-dir="$tap_dir"
HOMEBREW_NO_AUTO_UPDATE=1 brew install local/hack-rehearsal/hack
HOMEBREW_NO_AUTO_UPDATE=1 brew test local/hack-rehearsal/hack
brew uninstall local/hack-rehearsal/hack
brew untap local/hack-rehearsal
```

The generated formula uses local file URLs and hashes the collected archives.
Its test checks the installed CLI version, the compiler handshake and
`hack config validate --json`.

## Release contents (tarball layout)

```
hack-<version>-release/
  hack
  hack-config-compiler
  hack-lifecycle-supervisor
  install.sh
  assets/
    gifs/
      cut.gif
      hacker-mash.gif
    schemas/
      hack.config.schema.json
      hack.branches.schema.json
  binaries/
    gum/
      gum_0.17.0_Darwin_arm64.tar.gz
      gum_0.17.0_Darwin_x86_64.tar.gz
  README.md
  SHA256SUMS
```

Tarball name: `hack-<version>-<platform>-<arch>.tar.gz`

## install.sh behavior

There are two scripts:

- **Top-level install script** (`hack-install.sh`): downloads the tarball for your
  platform, extracts it to a temp dir, runs the inner installer, then cleans up.
- **Inner install script** (inside the tarball): copies the binary + assets into `~/.hack/`,
  offers to update your shell config (`PATH` + `HACK_ASSETS_DIR`), and optionally runs
  `hack global install`.

Defaults:
- Binary: `~/.hack/bin/hack`
- Assets: `~/.hack/assets`

Environment overrides:
- `HACK_INSTALL_BIN`: override install bin dir
- `HACK_INSTALL_ASSETS`: override assets dir
- `HACK_INSTALL_NONINTERACTIVE=1`: skip prompts. Homebrew packages are reported as manual commands.
- `HACK_INSTALL_TAG`: override release tag (top-level installer)
- `HACK_INSTALL_VERSION`: override version (top-level installer)
- `HACK_RELEASE_BASE_URL`: override the archive download base URL (top-level installer).
  The digest never comes from this URL.
- `TMPDIR`: where the top-level installer keeps its download and extraction scratch
  (`/tmp` when unset), on Linux and macOS alike. The scratch is removed on exit.
- `HACK_INSTALL_SHA256`: the expected archive SHA-256 (top-level installer); overrides
  the digest written into the installer.

Archive verification (top-level installer, `scripts/installer/stable-download.ts`):
the archive is checked before it is unpacked, against `HACK_INSTALL_SHA256`, else the
digest rendered into the installer, else `hack-<version>-SHA256SUMS` from the official
release. The release workflow renders the installers and that checksum file once, in
its publish job, from all four final archives, and then checks the folder it is about
to publish (`scripts/installer/check-stable-release-assets.ts`). A `stable-dry-run` runs
the same download, render and check steps on the dry-run archives and publishes nothing. A local `bun run build:release` pins
only the archive it built. The `SHA256SUMS` inside the archive lists the payload files
and cannot vouch for the archive itself.

Dependency checks (macOS, inside the inner installer):
- `chafa` (used by `hack the planet`)
- `dnsmasq` (local DNS for `.hack.local` and legacy `.hack` names)
- `mkcert` (only for `hack global cert`)

Gum is **not** installed via brew; the CLI uses the bundled gum tarballs when present.

The inner script can optionally run `hack global install` after setup.

## Assets + discovery

- `HACK_ASSETS_DIR` is used to locate bundled gum tarballs.
- `hack global install` generates schemas into `~/.hack/schemas/` and serves them locally.

## Public distribution (recommended)

- Publish release tarballs (per-arch if needed) to GitHub Releases:
  - `hack-<version>-darwin-arm64.tar.gz`
  - `hack-<version>-darwin-x86_64.tar.gz`
- Publish the install script as an asset:
  - `hack-install.sh` (latest-friendly)
- Publish `hack-<version>-SHA256SUMS` (one line per archive) beside the archives.
- Provide a one-line install snippet that downloads + runs the installer:

```bash
curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh | bash
```

## Verification checklist

- `hack --help` works after install.
- `hack global install` succeeds on a clean machine.
- `hack doctor` passes and a project's local HTTPS URL opens.
