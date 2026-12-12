#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "Usage: check-pinned-agent-rootfs.sh AGENT_ROOTFS_TAR_GZ [ARTIFACT_RS]" >&2
  exit 2
fi

archive=$1
artifact_rs=${2:-packages/runtime-core/src/provider/artifact.rs}

if [ ! -f "$archive" ] || [ -L "$archive" ]; then
  echo "Expected regular non-symlink agent-rootfs.tar.gz at $archive" >&2
  exit 1
fi
if [ ! -f "$artifact_rs" ]; then
  echo "Expected artifact.rs at $artifact_rs" >&2
  exit 1
fi

expected=$(
  awk '
    /pub const PINNED_AGENT_ROOTFS_ARCHIVE_SHA256/ { want = 1 }
    want && /"[0-9a-f]{64}"/ {
      if (match($0, /[0-9a-f]{64}/)) {
        print substr($0, RSTART, RLENGTH)
        exit
      }
    }
  ' "$artifact_rs"
)

if ! printf '%s' "$expected" | grep -Eq '^[0-9a-f]{64}$'; then
  echo "Could not read PINNED_AGENT_ROOTFS_ARCHIVE_SHA256 from $artifact_rs" >&2
  exit 1
fi

if command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$archive" | awk '{print $1}')
else
  actual=$(sha256sum "$archive" | awk '{print $1}')
fi

if [ "$actual" != "$expected" ]; then
  echo "agent-rootfs.tar.gz SHA-256 mismatch: expected $expected (PINNED_AGENT_ROOTFS_ARCHIVE_SHA256), got $actual" >&2
  exit 1
fi
