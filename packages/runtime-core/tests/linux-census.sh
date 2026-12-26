#!/usr/bin/env bash
# Nextest run-wrapper: a real libtest executable and its descendants get a private
# PID namespace and matching /proc, away from the runner and other test fixtures.
set -euo pipefail
if (( $# == 0 )); then
  echo 'linux-census: missing test executable' >&2
  exit 2
fi
# The local Rust runner also uses the ci profile. Docker is opt-in there.
if [[ "${HACK_LINUX_CENSUS_ISOLATION:-0}" != 1 ]]; then
  exec "$@"
fi
if [[ "$(uname -s)" != Linux ]]; then
  echo 'linux-census: expected a Linux test executable and arguments' >&2
  exit 2
fi
binary=$(readlink -f -- "$1")
shift
debug=$(dirname -- "$(dirname -- "$binary")")
# Integration tests embed sibling CARGO_BIN_EXE paths. Mount the whole build
# profile read-only at its original path, not a copied or substituted CLI.
if [[ ! -x "$binary" || "$(basename -- "$(dirname -- "$binary")")" != deps ]]; then
  echo 'linux-census: expected a compiled Cargo test under a deps directory' >&2
  exit 2
fi
# Keep glibc compatible with binaries linked on the Ubuntu runner.
image=ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
if grep -qx 'VERSION_ID="24.04"' /etc/os-release; then
  image=ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391
fi
scratch=$(mktemp -d "${TMPDIR:-/tmp}/hack-census.XXXXXX")
cleanup() {
  if [[ -s "$scratch/container.cid" ]]; then
    container=$(cat "$scratch/container.cid")
    if [[ "$container" =~ ^[0-9a-f]{64}$ ]]; then
      docker rm --force "$container" >/dev/null 2>&1 || true
    fi
  fi
  rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir "$scratch/tmp"
# A Cargo profile under /tmp mounts inside the writable fixture. Create that
# mount point as the caller so Docker cannot leave root-owned parents behind.
if [[ "$debug" == /tmp/* ]]; then
  mkdir -p -- "$scratch$debug"
fi
# No host PID namespace, credentials, source tree or Docker socket is mounted.
# Each test's writable fixtures live only in this owned scratch directory.
# Docker's --init reaps orphaned children; --rm plus the cidfile trap own cleanup.
docker run --rm --init --network none --read-only \
  --cidfile "$scratch/container.cid" \
  --user "$(id -u):$(id -g)" \
  --mount "type=bind,src=$debug,dst=$debug,readonly" \
  --mount "type=bind,src=$scratch/tmp,dst=/tmp" \
  --workdir /tmp \
  "$image" "$binary" "$@"
