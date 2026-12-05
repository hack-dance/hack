#!/bin/sh
# Codex cloud Install script. Codex runs it from the checkout with network
# access and then publishes the filesystem, so tools go in a folder beside the
# checkout, not in $HOME or /usr/local/bin. Safe to run again: it skips the
# install when the pinned version is already there.
set -eu
export HACK_NO_INTERACTIVE=1
repo=$(pwd -P)
tools="$(dirname "$repo")/.$(basename "$repo")-tools"
hack_version=5.0.0-next.34
hack="$tools/hack-next/bin/hack-next"
mkdir -p "$tools"

if [ "$("$hack" --version 2>/dev/null || true)" = "hack v$hack_version" ]; then
  echo "hack: v$hack_version already installed"
else
  tmp=$(mktemp -d)
  # The installer is checked against the release's INSTALLER-SHA256SUMS; it
  # then checks the manager it downloads and the bundle against their digests.
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/hack-next-install.sh \
    --output "$tmp/hack-next-install.sh"
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/INSTALLER-SHA256SUMS \
    --output "$tmp/INSTALLER-SHA256SUMS"
  (cd "$tmp" && grep ' hack-next-install.sh$' INSTALLER-SHA256SUMS | sha256sum --check --quiet)
  sh "$tmp/hack-next-install.sh" --root "$tools/hack-next"
  rm -rf "$tmp"
fi
[ "$("$hack" --version)" = "hack v$hack_version" ] ||
  { echo "hack: expected v$hack_version, got $("$hack" --version)" >&2; exit 1; }

# Project steps: replace with your own. Dependencies that need a private
# registry token from Hack's env get it for this one command only; it is never
# written to a profile or file. --env base skips overlays, --ignore-scripts
# blocks install scripts. The key must be an Environment variable here.
if [ -f package-lock.json ]; then
  "$hack" host exec --env base -- npm ci --ignore-scripts --no-audit --no-fund
fi

# Health check: the project's values decrypt with this environment's key
# (nothing is printed; a missing or wrong key fails here, not in a task).
"$hack" env exec --env base -- true && echo "hack: $("$hack" --version) ready in $tools"
