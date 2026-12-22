#!/bin/sh
set -eu
install_deps() {
  # Serialize installation with tests using the shared dependency tree.
  mkdir -p /app/node_modules
  exec 9>/app/node_modules/.hack-toolchain.lock
  flock 9
  bun install --frozen-lockfile
}
task=${1:-models}
if [ "$#" -gt 0 ]; then shift; fi
case "$task" in
  models) exec bun run test:models "$@" ;;
  install) install_deps ;;
  test)
    install_deps
    if [ "$#" -eq 0 ]; then bun run test:preflight; fi
    exec bun test "$@"
    ;;
  check) install_deps; bun run typecheck; exec bun run check ;;
  rust-check) cargo fmt --manifest-path packages/runtime-core/Cargo.toml --check; exec cargo clippy --locked --manifest-path packages/runtime-core/Cargo.toml --target-dir /build/rust --all-targets --all-features --jobs 2 -- -D warnings ;;
  rust) exec cargo test --all-features --locked --manifest-path packages/runtime-core/Cargo.toml --target-dir /build/rust --jobs 2 "$@" ;;
  rust-cli)
    manifest=packages/hack-cli/Cargo.toml
    cargo fmt --manifest-path "$manifest" --check
    cargo clippy --locked --release --manifest-path "$manifest" --target-dir /build/cli --all-targets --jobs 2 -- -D warnings
    exec cargo test --locked --release --manifest-path "$manifest" --target-dir /build/cli --jobs 2 "$@"
    ;;
  lifecycle-supervisor) exec bun scripts/build-lifecycle-supervisor.ts ;;
  config-compiler)
    install_deps
    cargo fmt --manifest-path packages/config-compiler/Cargo.toml --check
    cargo clippy --locked --manifest-path packages/config-compiler/Cargo.toml --target-dir /build/config-compiler --all-targets --jobs 2 -- -D warnings
    cargo test --locked --manifest-path packages/config-compiler/Cargo.toml --target-dir /build/config-compiler --jobs 2
    export HACK_CONFIG_COMPILER_TARGET_DIR=/build/config-compiler
    exec bun scripts/build-config-compiler.ts
    ;;
  build)
    install_deps
    bun scripts/build-lifecycle-supervisor.ts
    # Bun 1.3.9 stages in cwd; its cross-device fallback can emit zero-filled
    # executables when cwd is the host bind mount and dist is a named volume.
    cd /app/dist
    bun build /app/index.ts --compile --no-compile-autoload-dotenv --no-compile-autoload-bunfig --no-compile-autoload-tsconfig --no-compile-autoload-package-json --bytecode --format=esm --outfile hack-cli-compat "$@"
    HACK_CLI_TARGET_DIR=/build/cli bun /app/scripts/build-rust-cli.ts
    # A successful compiler exit does not prove the emitted executable can run.
    exec /app/dist/hack --version
    ;;
  exec) exec "$@" ;;
  *) echo "Tasks: models, install, test [paths], check, rust [args], rust-check, rust-cli [args], lifecycle-supervisor, config-compiler, build, exec <command>" >&2; exit 2 ;;
esac
