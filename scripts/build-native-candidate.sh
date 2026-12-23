#!/bin/sh
# Explicit candidate bundle only: never modifies the installed hack, shell, or runtime state.
set -eu
umask 077
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
if [ "$#" -lt 1 ] || [ "$#" -gt 3 ]; then
  echo "Usage: scripts/build-native-candidate.sh /absolute/new/bundle-directory [--version=5.MINOR.PATCH-next.N | --runtime-only] [--with-vmm | --without-vmm]" >&2
  exit 64
fi
out_arg=$1
shift
version=
metadata=
runtime_only=false
with_vmm=true
vmm_flag=
if [ "${HACK_CANDIDATE_WITH_VMM:-1}" = 0 ]; then
  with_vmm=false
fi
source_revision=$(git -C "$repo" rev-parse HEAD)
if [ -n "$(git -C "$repo" status --porcelain --untracked-files=normal)" ]; then
  echo "Candidate storage tool provenance requires a clean source checkout" >&2
  exit 73
fi
for opt in "$@"; do
  case "$opt" in
    --version=*)
      if [ -n "$version" ] || [ "$runtime_only" = true ]; then
        echo "Conflicting build options" >&2
        exit 64
      fi
      version=${opt#--version=}
      metadata=$(HACK_PRERELEASE_VERSION="$version" HACK_PRERELEASE_SOURCE_REVISION="$source_revision" bun "$repo/scripts/prerelease-plan.ts" metadata)
      if [ -n "$(git -C "$repo" status --porcelain --untracked-files=normal)" ]; then
        echo "Versioned prereleases require a clean source checkout" >&2
        exit 73
      fi
      ;;
    --runtime-only)
      if [ -n "$version" ] || [ "$runtime_only" = true ]; then
        echo "Conflicting build options" >&2
        exit 64
      fi
      runtime_only=true
      ;;
    --with-vmm)
      if [ -n "$vmm_flag" ]; then
        echo "Conflicting build options" >&2
        exit 64
      fi
      vmm_flag=with
      with_vmm=true
      ;;
    --without-vmm)
      if [ -n "$vmm_flag" ]; then
        echo "Conflicting build options" >&2
        exit 64
      fi
      vmm_flag=without
      with_vmm=false
      ;;
    *) echo "Unknown build option" >&2; exit 64 ;;
  esac
done
case "$out_arg" in /*) ;; *) echo "Output must be an absolute new directory" >&2; exit 64 ;; esac
set -- "$out_arg"
if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
  echo "Native candidate bundle currently supports Apple Silicon macOS only" >&2
  exit 69
fi
if [ -e "$1" ] || [ -L "$1" ]; then
  echo "Refusing to replace an existing output path" >&2
  exit 73
fi
parent=$(CDPATH= cd -- "$(dirname -- "$1")" && pwd -P)
out="$parent/$(basename -- "$1")"
vmm_root="${out}.vmm"
if [ "$with_vmm" = true ] && { [ -e "$vmm_root" ] || [ -L "$vmm_root" ]; }; then
  echo "Refusing to replace an existing VMM sibling output path: $vmm_root" >&2
  exit 73
fi
cd "$repo"
case "$(rustc --version)" in "rustc 1.97.1 "*) ;; *) echo "Pinned Rust 1.97.1 is required" >&2; exit 69 ;; esac
if [ "$(zig version)" != 0.15.2 ]; then
  echo "Pinned Zig 0.15.2 is required" >&2
  exit 69
fi
command -v python3 >/dev/null
if [ "$(bun --version)" != 1.4.4 ]; then
  echo "Pinned Bun 1.4.4 is required" >&2
  exit 69
fi
# Zig's musl link of hack-storage-root-witness exceeds the default macOS soft
# descriptor limit (256) with ProcessFdQuotaExceeded. Raise only this build's
# soft limit, never above the hard limit; a lower result warns and continues.
fd_want=10240
fd_soft=$(ulimit -Sn)
if [ "$fd_soft" != unlimited ] && [ "$fd_soft" -lt "$fd_want" ]; then
  fd_hard=$(ulimit -Hn)
  fd_target=$fd_want
  if [ "$fd_hard" != unlimited ] && [ "$fd_hard" -lt "$fd_want" ]; then
    fd_target=$fd_hard
  fi
  ulimit -Sn "$fd_target" 2>/dev/null || :
  fd_soft=$(ulimit -Sn)
  if [ "$fd_soft" != unlimited ] && [ "$fd_soft" -lt "$fd_want" ]; then
    echo "Open file soft limit is $fd_soft (wanted $fd_want); the storage tool link may fail with ProcessFdQuotaExceeded" >&2
  fi
fi
stdlib=$(rustc --print target-libdir --target aarch64-unknown-linux-musl)
set -- "$stdlib"/libstd-*.rlib
if [ ! -f "$1" ]; then
  echo "Install the pinned Rust toolchain's aarch64-unknown-linux-musl standard library before building" >&2
  exit 69
fi
for path in .hack-local .hack-local/native-candidate-target .hack-local/native-candidate-target/release .hack-local/native-candidate-target/release/hack-native .hack-local/native-candidate-target/release/hack-mcp-adapter .hack-local/native-candidate-target/release/hack-mcp-owner .hack-local/native-candidate-target/release/hack-mcp-backend .hack-local/native-guest-target .hack-local/native-guest-target/aarch64-unknown-linux-musl .hack-local/native-guest-target/aarch64-unknown-linux-musl/release .hack-local/native-guest-target/aarch64-unknown-linux-musl/release/hack-relay-guest .hack-local/native-storage-tool-target .hack-local/native-storage-tool-target/aarch64-unknown-linux-musl .hack-local/native-storage-tool-target/aarch64-unknown-linux-musl/release .hack-local/native-storage-tool-target/aarch64-unknown-linux-musl/release/hack-storage-root-witness; do
  if [ -L "$path" ]; then
    echo "Refusing aliased candidate build directories" >&2
    exit 73
  fi
done
# The isolated target directory also keeps the checkout-bound development build intact.
set -- --bin hack-native
if [ "$runtime_only" = false ]; then
  set -- "$@" --bin hack-mcp-adapter --bin hack-mcp-owner
fi
cargo build --locked --release --jobs 2 "$@" \
  --features installed-candidate,native-config-plan,native-http-probe,native-stream-relay,environment-launcher,shared-mcp \
  --manifest-path packages/runtime-core/Cargo.toml \
  --target-dir .hack-local/native-candidate-target
CARGO_INCREMENTAL=0 \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS='-C link-self-contained=no' \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$repo/scripts/zig-aarch64-musl-linker" \
cargo build --locked --release --jobs 2 --bin hack-relay-guest \
  --manifest-path packages/relay-guest/Cargo.toml \
  --target aarch64-unknown-linux-musl \
  --target-dir .hack-local/native-guest-target
guest=.hack-local/native-guest-target/aarch64-unknown-linux-musl/release/hack-relay-guest
python3 scripts/verify-native-relay.py "$guest"
CARGO_INCREMENTAL=0 \
CC_aarch64_unknown_linux_musl="$repo/scripts/zig-aarch64-musl-linker" \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS='-C link-self-contained=no' \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$repo/scripts/zig-aarch64-musl-linker" \
cargo build --locked --release --jobs 2 --bin hack-storage-root-witness \
  --features storage-root-witness-tool \
  --manifest-path packages/runtime-core/Cargo.toml \
  --target aarch64-unknown-linux-musl \
  --target-dir .hack-local/native-storage-tool-target
storage_tool=.hack-local/native-storage-tool-target/aarch64-unknown-linux-musl/release/hack-storage-root-witness
python3 scripts/verify-native-relay.py "$storage_tool" --storage-witness
# Exclusive mkdir refuses races; an interrupted bundle is retained for inspection.
mkdir -m 700 "$out"
if [ "$with_vmm" = true ]; then
  mkdir -m 700 "$vmm_root"
fi
cp .hack-local/native-candidate-target/release/hack-native "$out/hack-native"
cp "$guest" "$out/hack-relay-guest"
cp "$storage_tool" "$out/hack-storage-root-witness"
chmod 500 "$out/hack-storage-root-witness"
python3 scripts/verify-native-relay.py "$out/hack-storage-root-witness" --storage-witness
if [ "$(git -C "$repo" rev-parse HEAD)" != "$source_revision" ] || [ -n "$(git -C "$repo" status --porcelain --untracked-files=normal)" ]; then
  echo "Candidate source changed during build; retaining incomplete output" >&2
  exit 73
fi
bun scripts/package-native-storage-tool.ts "$out" "$source_revision"
chmod 755 "$out/hack-native" "$out/hack-relay-guest"
python3 scripts/verify-native-relay.py "$out/hack-relay-guest"
cp packages/runtime-core/provider-pins.json "$out/provider-pins.json"
/usr/bin/codesign --verify --strict "$out/hack-native"
bun scripts/check-native-authored-artifact.ts "$out/hack-native"
if [ "$with_vmm" = true ]; then
  for path in .hack-local/native-vmm-target .hack-local/native-vmm-target/release .hack-local/native-vmm-target/release/hack-vmm .hack-local/native-image-store-target .hack-local/native-image-store-target/release .hack-local/native-image-store-target/release/hack-image-store .hack-local/native-vm-agent-target .hack-local/native-vm-agent-target/aarch64-unknown-linux-musl .hack-local/native-vm-agent-target/aarch64-unknown-linux-musl/release .hack-local/native-vm-agent-target/aarch64-unknown-linux-musl/release/hack-vm-agent .hack-local/vmm-provider-cache; do
    if [ -L "$path" ]; then
      echo "Refusing aliased VMM candidate build directories" >&2
      exit 73
    fi
  done
  cargo build --locked --release --jobs 2 --bin hack-vmm \
    --manifest-path packages/hack-vmm/Cargo.toml \
    --target-dir .hack-local/native-vmm-target
  cargo build --locked --release --jobs 2 --bin hack-image-store \
    --manifest-path packages/hack-image-store/Cargo.toml \
    --target-dir .hack-local/native-image-store-target
  CARGO_INCREMENTAL=0 \
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS='-C link-self-contained=no' \
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$repo/scripts/zig-aarch64-musl-linker" \
  cargo build --locked --release --jobs 2 --bin hack-vm-agent \
    --manifest-path packages/hack-vm-agent/Cargo.toml \
    --target aarch64-unknown-linux-musl \
    --target-dir .hack-local/native-vm-agent-target
  vmm_stage="$vmm_root/assets/native"
  mkdir -m 700 "$vmm_root/assets"
  mkdir -m 700 "$vmm_stage"
  cp .hack-local/native-vmm-target/release/hack-vmm "$vmm_stage/hack-vmm"
  cp .hack-local/native-image-store-target/release/hack-image-store "$vmm_stage/hack-image-store"
  cp .hack-local/native-vm-agent-target/aarch64-unknown-linux-musl/release/hack-vm-agent "$vmm_stage/hack-vm-agent"
  if [ -n "${HACK_VMM_PROVIDER_ARCHIVE:-}${HACK_VMM_PROVIDER_SHA256:-}" ]; then
    bun scripts/stage-vmm-libraries.ts "${HACK_VMM_PROVIDER_ARCHIVE:-}" "${HACK_VMM_PROVIDER_SHA256:-}" "$vmm_stage"
  else
    vmm_provider_work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hack-vmm-provider.XXXXXX")
    chmod 700 "$vmm_provider_work"
    vmm_provider_cache="${HACK_VMM_PROVIDER_CACHE_DIR:-$repo/.hack-local/vmm-provider-cache}"
    vmm_provider_out="$vmm_provider_work/archive"
    if bun scripts/prepare-vmm-provider-archive.ts \
      --agent "$vmm_stage/hack-vm-agent" \
      --out-dir "$vmm_provider_out" \
      --cache-dir "$vmm_provider_cache" >/dev/null; then
      vmm_provider_archive="$vmm_provider_out/hack-vmm-provider-0.1.0-darwin-arm64.tar.gz"
      vmm_provider_sha=$(awk '{print $1}' "$vmm_provider_archive.sha256")
      bun scripts/stage-vmm-libraries.ts "$vmm_provider_archive" "$vmm_provider_sha" "$vmm_stage"
      bash scripts/check-pinned-agent-rootfs.sh "$vmm_stage/agent-rootfs.tar.gz"
      rm -rf "$vmm_provider_work"
    else
      rm -rf "$vmm_provider_work"
      exit 1
    fi
  fi
  chmod 755 "$vmm_stage/hack-vmm" "$vmm_stage/hack-image-store" "$vmm_stage/hack-vm-agent"
  /usr/bin/codesign --force --sign - --options runtime --entitlements "$repo/scripts/vmm.entitlements" "$vmm_stage/hack-vmm"
  /usr/bin/codesign --verify --strict "$vmm_stage/hack-vmm"
  /usr/bin/codesign --force --sign - --options runtime "$vmm_stage/hack-image-store"
  /usr/bin/codesign --verify --strict "$vmm_stage/hack-image-store"
  for dylib in libkrun.dylib libkrunfw.5.dylib; do
    if [ -f "$vmm_stage/$dylib" ]; then
      /usr/bin/codesign --verify --strict "$vmm_stage/$dylib"
    fi
  done
  if [ -f "$vmm_stage/libkrun.dylib" ]; then
    env -u DYLD_LIBRARY_PATH "$vmm_stage/hack-vmm" inspect-abi --libkrun "$vmm_stage/libkrun.dylib" |
      python3 -c 'import json, sys; d = json.load(sys.stdin); assert d.get("all_required_present") is True and d.get("krunfw_loadable") is True, d'
  fi
  (
    cd "$vmm_root"
    shasum -a 256 assets/native/hack-vmm assets/native/hack-image-store assets/native/hack-vm-agent > SHA256SUMS
    if [ -f assets/native/libkrun.dylib ]; then
      shasum -a 256 assets/native/libkrun.dylib assets/native/libkrunfw.5.dylib >> SHA256SUMS
    fi
    for guest_asset in storage-template.ext4.zst overlay-template.ext4.zst agent-rootfs.tar.gz; do
      if [ -f "assets/native/$guest_asset" ]; then
        shasum -a 256 "assets/native/$guest_asset" >> SHA256SUMS
      fi
    done
  )
fi
if [ "$runtime_only" = true ]; then
  exit 0
fi
# The CLI runs inside projects the user may not trust. Without these flags a
# compiled Bun program loads the working directory's bunfig.toml (its preloads
# run as the CLI) and .env (it fills in any variable the caller did not set,
# such as DOCKER_HOST or a HACK_* setting), and reads tsconfig.json and
# package.json.
# The bytecode cache spares each start a parse of the whole bundle (about
# 250 ms); ESM output keeps top-level await working.
if [ -n "$version" ]; then
  bun build index.ts --compile --no-compile-autoload-dotenv --no-compile-autoload-bunfig --no-compile-autoload-tsconfig --no-compile-autoload-package-json --bytecode --format=esm --define "__HACK_BUILD_VERSION__=\"$version\"" --outfile "$out/hack-cli-compat"
else
  bun build index.ts --compile --no-compile-autoload-dotenv --no-compile-autoload-bunfig --no-compile-autoload-tsconfig --no-compile-autoload-package-json --bytecode --format=esm --outfile "$out/hack-cli-compat"
fi
bun scripts/build-rust-cli.ts "$out/hack-cli" "$version"
bun scripts/build-lifecycle-supervisor.ts
cp dist/hack-lifecycle-supervisor "$out/hack-lifecycle-supervisor"
chmod 755 "$out/hack-lifecycle-supervisor"
/usr/bin/codesign --force --sign - "$out/hack-lifecycle-supervisor"
/usr/bin/codesign --verify --strict "$out/hack-lifecycle-supervisor"
bun scripts/build-config-compiler.ts
cp dist/hack-config-compiler "$out/hack-config-compiler"
cp packages/config-compiler/generated/hack.project.schema.json "$out/hack.project.schema.json"
cp packages/config-compiler/generated/hack.local.schema.json "$out/hack.local.schema.json"
chmod 755 "$out/hack-config-compiler"
chmod 600 "$out/hack.project.schema.json" "$out/hack.local.schema.json"
/usr/bin/codesign --force --sign - --preserve-metadata=entitlements,flags,runtime "$out/hack-config-compiler"
/usr/bin/codesign --verify --strict "$out/hack-config-compiler"
# Bun appends the compiled program to its runtime. Re-sign those final bytes;
# preserve runtime metadata rather than trusting the embedded runtime's signature.
/usr/bin/codesign --force --sign - --preserve-metadata=entitlements,flags,runtime "$out/hack-cli-compat"
/usr/bin/codesign --verify --strict "$out/hack-cli-compat"
/usr/bin/codesign --verify --strict "$out/hack-cli"
# Same flags: the MCP backend is a compiled Bun program too. Its owner starts it
# in a private directory, so this is defence in depth.
bun build scripts/run-mcp-socket-backend.ts --compile --no-compile-autoload-dotenv --no-compile-autoload-bunfig --no-compile-autoload-tsconfig --no-compile-autoload-package-json --outfile .hack-local/native-candidate-target/release/hack-mcp-backend
/usr/bin/codesign --force --sign - --preserve-metadata=entitlements,flags,runtime .hack-local/native-candidate-target/release/hack-mcp-backend
for artifact in hack-mcp-adapter hack-mcp-owner hack-mcp-backend; do
  /usr/bin/codesign --verify --strict ".hack-local/native-candidate-target/release/$artifact"
done
bun scripts/package-mcp-bundle.ts --output "$out/mcp" \
  --adapter .hack-local/native-candidate-target/release/hack-mcp-adapter \
  --owner .hack-local/native-candidate-target/release/hack-mcp-owner \
  --backend .hack-local/native-candidate-target/release/hack-mcp-backend >/dev/null
cp scripts/hack-v5.sh "$out/hack-v5"
chmod 755 "$out/hack-cli" "$out/hack-cli-compat" "$out/hack-v5"
cp docs/guides/native-candidate.md "$out/README.md"
if [ -n "$version" ]; then
  printf '%s\n' "$metadata" > "$out/prerelease.json"
  if [ "$("$out/hack-cli" --version)" != "hack v$version" ] || [ "$("$out/hack-cli-compat" --version)" != "hack v$version" ]; then
    echo "Compiled CLI did not report the prerelease version" >&2
    exit 65
  fi
fi
if [ "$with_vmm" = true ]; then
  cp -p "$vmm_stage/hack-vmm" "$out/hack-vmm"
  cp -p "$vmm_stage/hack-image-store" "$out/hack-image-store"
  cp -p "$vmm_stage/hack-vm-agent" "$out/hack-vm-agent"
  cp -p "$vmm_stage/libkrun.dylib" "$out/libkrun.dylib"
  cp -p "$vmm_stage/libkrunfw.5.dylib" "$out/libkrunfw.5.dylib"
  cp -p "$vmm_stage/storage-template.ext4.zst" "$out/storage-template.ext4.zst"
  cp -p "$vmm_stage/overlay-template.ext4.zst" "$out/overlay-template.ext4.zst"
  cp -p "$vmm_stage/agent-rootfs.tar.gz" "$out/agent-rootfs.tar.gz"
  chmod 755 "$out/hack-vmm" "$out/hack-image-store" "$out/hack-vm-agent"
  chmod 600 "$out/libkrun.dylib" "$out/libkrunfw.5.dylib" "$out/storage-template.ext4.zst" "$out/overlay-template.ext4.zst" "$out/agent-rootfs.tar.gz"
fi
(
  cd "$out"
  if [ -n "$version" ]; then
    shasum -a 256 hack-native hack-relay-guest hack-storage-root-witness native-storage-tool.json hack-cli hack-cli-compat hack-v5 provider-pins.json README.md prerelease.json > SHA256SUMS
  else
    shasum -a 256 hack-native hack-relay-guest hack-storage-root-witness native-storage-tool.json hack-cli hack-cli-compat hack-v5 provider-pins.json README.md > SHA256SUMS
  fi
  shasum -a 256 hack-lifecycle-supervisor hack-config-compiler hack.project.schema.json hack.local.schema.json >> SHA256SUMS
  if [ "$with_vmm" = true ]; then
    shasum -a 256 hack-vmm hack-image-store hack-vm-agent libkrun.dylib libkrunfw.5.dylib storage-template.ext4.zst overlay-template.ext4.zst agent-rootfs.tar.gz >> SHA256SUMS
  fi
  shasum -a 256 mcp/*/manifest.json mcp/*/hack-mcp-adapter mcp/*/hack-mcp-owner mcp/*/hack-mcp-backend >> SHA256SUMS
)
echo "Candidate bundle: $out"
if [ "$with_vmm" = true ]; then
  echo "VMM native sibling bundle: $vmm_root"
fi
echo "Verify SHA256SUMS before copying. Create a separate mode-0700 candidate home."
echo "Run: $out/hack-native --candidate-root /absolute/private/candidate-home info --json"
