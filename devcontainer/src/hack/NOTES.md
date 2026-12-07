## Usage

Add the Hack Dev Container Feature to `.devcontainer/devcontainer.json`:

```json
{
  "image": "mcr.microsoft.com/devcontainers/base:ubuntu-24.04",
  "features": {
    "ghcr.io/hack-dance/hack/features/hack:1": {
      "version": "next"
    }
  }
}
```

### Options

- `version` (default `"next"` during v5 prereleases):
  - `"next"`: latest v5 prerelease (`v5.x.y-next.N`)
  - `"5.0.0-next.35"`: exact v5 prerelease version
  - `"latest"`: latest stable v5 release (available once `v5.0.0` ships)
  - `"5.x"` or `"5.0"`: latest matching stable v5 release
  - `"5.0.0"`: exact stable v5 release

### Checksum verification and supported platforms

- Linux glibc (`x86_64` / `amd64` and `arm64` / `aarch64`) only. Alpine (`musl`) base images are rejected explicitly.
- Prerelease installs verify `SHA256SUMS-linux` before unpacking the official Linux Compose bundle (`hack-<version>-linux-<arch>-compose.tar.gz`) and verify every extracted file against the bundle's inner `SHA256SUMS`, then expose `/usr/local/bin/hack` via the relocatable `hack-v5` launcher so the install works across container overlayfs layers and for any container user.
- Stable v5 installs verify `hack-<version>-SHA256SUMS` and pass `HACK_INSTALL_SHA256` to the official `hack-install.sh` without running `hack global install` during image build.
- Pair with `ghcr.io/devcontainers/features/docker-outside-of-docker:1` (or `docker-in-docker:2`) if you want Docker Compose inside the dev container.

### Maintainer notes

- Bump `"version"` in `devcontainer/src/hack/devcontainer-feature.json` whenever changing `install.sh` or feature metadata; `devcontainer features publish` skips versions that already exist in GHCR.
- On the very first publish to GHCR, the new `hack/features/hack` and `hack/features` packages start out private by default and must be switched to public once in GitHub Packages settings before external consumers can pull `ghcr.io/hack-dance/hack/features/hack:1`.
