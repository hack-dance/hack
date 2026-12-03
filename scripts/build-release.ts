#!/usr/bin/env bun

import { chmod, mkdir, readdir, rm } from "node:fs/promises";
import { basename, relative, resolve } from "node:path";
import {
  renderProjectBranchesSchemaJson,
  renderProjectConfigSchemaJson,
  renderProjectEnvSchemaJson,
  renderProjectManagedEnvSchemaJson,
} from "../src/templates.ts";
import { buildConfigCompiler } from "./build-config-compiler.ts";
import { buildLifecycleSupervisor } from "./build-lifecycle-supervisor.ts";
import { CLI_COMPILE_DEFINE_ARGS } from "./lib/cli-compile-define.ts";

const NATIVE_RELEASE_EXECUTABLES = [
  "hack-native",
  "hack-relay-guest",
  "hack-storage-root-witness",
] as const;
const NATIVE_RELEASE_DATA = [
  "native-storage-tool.json",
  "provider-pins.json",
  "native-provider.tar.gz",
] as const;

interface BuildArgs {
  readonly outDirRaw: string | null;
  readonly versionOverride: string | null;
  readonly skipTests: boolean;
  readonly noClean: boolean;
  readonly nativeBundle: string | null;
}

interface ParseOk {
  readonly ok: true;
  readonly args: BuildArgs;
}
interface ParseErr {
  readonly ok: false;
  readonly message: string;
}

if (import.meta.main) {
  const parsed = parseArgs({ argv: Bun.argv.slice(2) });
  if (parsed.ok) {
    process.exitCode = await main({ args: parsed.args });
  } else {
    process.stderr.write(`${parsed.message}\n`);
    process.exitCode = 1;
  }
}

async function main({ args }: { readonly args: BuildArgs }): Promise<number> {
  const repoRoot = resolve(import.meta.dir, "..");
  const pkg = await Bun.file(resolve(repoRoot, "package.json")).json();
  const version =
    typeof args.versionOverride === "string"
      ? args.versionOverride
      : pkg.version;

  if (typeof version !== "string" || version.trim().length === 0) {
    process.stderr.write(
      "Unable to determine version from package.json or --version.\n"
    );
    return 1;
  }

  const distRoot = resolve(repoRoot, "dist");
  const releaseRoot = args.outDirRaw
    ? resolve(repoRoot, args.outDirRaw)
    : resolve(distRoot, "release");
  const target = resolveTarget();
  if (!target) {
    process.stderr.write(
      `Unsupported platform/arch: ${process.platform}/${process.arch}\n`
    );
    return 1;
  }

  if (
    args.nativeBundle &&
    (target.platform !== "darwin" || target.arch !== "arm64")
  ) {
    throw new Error("--native-bundle requires Apple Silicon macOS.");
  }

  const releaseDirName = `hack-${version}-release`;
  const releaseDir = resolve(releaseRoot, releaseDirName);

  if (!args.noClean) {
    await rm(releaseDir, { recursive: true, force: true });
  }
  await ensureDir(releaseDir);

  if (!args.skipTests) {
    const testExit = await run({ cmd: ["bun", "test"], cwd: repoRoot });
    if (testExit !== 0) {
      return testExit;
    }
  }

  await buildConfigCompiler();
  await buildLifecycleSupervisor();
  const binaryPath = resolve(distRoot, "hack");
  const buildExit = await run({
    cmd: [
      "bun",
      "build",
      "index.ts",
      "--compile",
      ...CLI_COMPILE_DEFINE_ARGS,
      "--define",
      `__HACK_BUILD_VERSION__=${JSON.stringify(version)}`,
      // A compiled hack must not load a .env (which could set BUN_OPTIONS)
      // or a bunfig.toml (preloads) from the directory it runs in: that
      // directory may be an untrusted project. Same flags as the prerelease
      // manager.
      "--no-compile-autoload-dotenv",
      "--no-compile-autoload-bunfig",
      "--no-compile-autoload-tsconfig",
      "--no-compile-autoload-package-json",
      // Ship JavaScriptCore bytecode beside the source so a start does not
      // parse the whole bundle: about 250 ms less on every invocation, for a
      // larger executable. ESM output keeps top-level await working.
      "--bytecode",
      "--format=esm",
      "--outfile",
      binaryPath,
    ],
    cwd: repoRoot,
  });
  if (buildExit !== 0) {
    return buildExit;
  }

  const releaseBinary = resolve(releaseDir, "hack");
  await copyFile({ from: binaryPath, to: releaseBinary });
  await chmodExecutable({ path: releaseBinary });
  const compilerPath = resolve(releaseDir, "hack-config-compiler");
  await copyFile({
    from: resolve(distRoot, "hack-config-compiler"),
    to: compilerPath,
  });
  await chmodExecutable({ path: compilerPath });

  await copyFile({
    from: resolve(distRoot, "hack-lifecycle-supervisor"),
    to: resolve(releaseDir, "hack-lifecycle-supervisor"),
  });
  await chmodExecutable({
    path: resolve(releaseDir, "hack-lifecycle-supervisor"),
  });

  const assetsDir = resolve(releaseDir, "assets");
  const gifsDir = resolve(assetsDir, "gifs");
  const schemasDir = resolve(assetsDir, "schemas");
  await ensureDir(gifsDir);
  await ensureDir(schemasDir);

  await copyIfPresent({
    path: resolve(repoRoot, "assets/cut.gif"),
    destDir: gifsDir,
  });
  await copyIfPresent({
    path: resolve(repoRoot, "assets/hacker-mash.gif"),
    destDir: gifsDir,
  });

  await Bun.write(
    resolve(schemasDir, "hack.config.schema.json"),
    renderProjectConfigSchemaJson()
  );
  await Bun.write(
    resolve(schemasDir, "hack.env.schema.json"),
    renderProjectEnvSchemaJson()
  );
  await Bun.write(
    resolve(schemasDir, "hack.env.managed.schema.json"),
    renderProjectManagedEnvSchemaJson()
  );
  await Bun.write(
    resolve(schemasDir, "hack.branches.schema.json"),
    renderProjectBranchesSchemaJson()
  );
  for (const name of ["hack.project.schema.json", "hack.local.schema.json"]) {
    await copyFile({
      from: resolve(repoRoot, "packages/config-compiler/generated", name),
      to: resolve(schemasDir, name),
    });
  }

  const gumSourceDir = resolve(repoRoot, "binaries", "gum");
  const gumDestDir = resolve(releaseDir, "binaries", "gum");
  const gumFiles = await listFiles({ dir: gumSourceDir });
  if (gumFiles.length > 0) {
    await ensureDir(gumDestDir);
    for (const file of gumFiles) {
      await copyFile({
        from: resolve(gumSourceDir, file),
        to: resolve(gumDestDir, file),
      });
    }
  }

  await copyIfPresent({
    path: resolve(repoRoot, "README.md"),
    destDir: releaseDir,
  });

  const installScriptPath = resolve(releaseDir, "install.sh");
  await Bun.write(
    installScriptPath,
    renderInstallScript({ nativeBundle: args.nativeBundle !== null })
  );
  await chmodExecutable({ path: installScriptPath });

  const slimInstallScriptPath = resolve(releaseDir, "install-codex-slim.sh");
  await Bun.write(
    slimInstallScriptPath,
    renderCodexSlimInstallScript({ nativeBundle: args.nativeBundle !== null })
  );
  await chmodExecutable({ path: slimInstallScriptPath });

  if (args.nativeBundle) {
    await stageNativeRelease({
      bundle: resolve(args.nativeBundle),
      releaseDir,
    });
  }

  const tarballPath = await writeReleaseArchive({
    releaseRoot,
    version,
    target,
  });

  const downloadScriptName = `hack-${version}-install.sh`;
  const downloadScriptPath = resolve(releaseRoot, downloadScriptName);
  const downloadScriptAltPath = resolve(releaseRoot, "hack-install.sh");
  const downloadScript = renderDownloadInstallScript();
  await Bun.write(downloadScriptPath, downloadScript);
  await Bun.write(downloadScriptAltPath, downloadScript);
  await chmodExecutable({ path: downloadScriptPath });
  await chmodExecutable({ path: downloadScriptAltPath });

  const slimDownloadScriptName = `hack-${version}-codex-install.sh`;
  const slimDownloadScriptPath = resolve(releaseRoot, slimDownloadScriptName);
  const slimDownloadScriptAltPath = resolve(
    releaseRoot,
    "hack-codex-install.sh"
  );
  const slimDownloadScript = renderDownloadCodexSlimInstallScript();
  await Bun.write(slimDownloadScriptPath, slimDownloadScript);
  await Bun.write(slimDownloadScriptAltPath, slimDownloadScript);
  await chmodExecutable({ path: slimDownloadScriptPath });
  await chmodExecutable({ path: slimDownloadScriptAltPath });

  process.stdout.write(
    `${[
      "Release prepared:",
      `  Dir: ${releaseDir}`,
      `  Tarball: ${tarballPath}`,
      `  Install script: ${downloadScriptPath}`,
      `  Install script (latest): ${downloadScriptAltPath}`,
      `  Slim install script: ${slimDownloadScriptPath}`,
      `  Slim install script (latest): ${slimDownloadScriptAltPath}`,
    ].join("\n")}\n`
  );
  return 0;
}

function parseArgs({
  argv,
}: {
  readonly argv: readonly string[];
}): ParseOk | ParseErr {
  let outDirRaw: string | null = null;
  let versionOverride: string | null = null;
  let skipTests = false;
  let noClean = false;
  let nativeBundle: string | null = null;

  for (const arg of argv) {
    if (arg === "--skip-tests") {
      skipTests = true;
      continue;
    }
    if (arg === "--no-clean") {
      noClean = true;
      continue;
    }
    if (arg.startsWith("--native-bundle=")) {
      nativeBundle = arg.slice("--native-bundle=".length);
      if (!nativeBundle) {
        return { ok: false, message: "Invalid --native-bundle (empty)" };
      }
      continue;
    }
    if (arg.startsWith("--out=")) {
      const value = arg.slice("--out=".length).trim();
      if (value.length === 0) {
        return { ok: false, message: "Invalid --out (empty)" };
      }
      outDirRaw = value;
      continue;
    }
    if (arg.startsWith("--version=")) {
      const value = arg.slice("--version=".length).trim();
      if (value.length === 0) {
        return { ok: false, message: "Invalid --version (empty)" };
      }
      versionOverride = value;
      continue;
    }
    if (arg === "--help" || arg === "-h") {
      return {
        ok: false,
        message: [
          "Build local release artifacts into dist/release.",
          "",
          "Usage:",
          "  bun run scripts/build-release.ts [--out=dist/release] [--version=X.Y.Z]",
          "                                   [--skip-tests] [--no-clean] [--native-bundle=<dir>]",
          "",
        ].join("\n"),
      };
    }
    return { ok: false, message: `Unknown arg: ${arg}` };
  }

  return {
    ok: true,
    args: { outDirRaw, versionOverride, skipTests, noClean, nativeBundle },
  };
}

async function stageNativeRelease(opts: {
  readonly bundle: string;
  readonly releaseDir: string;
}): Promise<void> {
  const nativeDir = resolve(opts.releaseDir, "assets/native");
  await ensureDir(nativeDir);
  await chmod(nativeDir, 0o700);
  for (const name of [...NATIVE_RELEASE_EXECUTABLES, ...NATIVE_RELEASE_DATA]) {
    const to = resolve(nativeDir, name);
    await copyFile({ from: resolve(opts.bundle, name), to });
    if (name === "hack-storage-root-witness") {
      await chmod(to, 0o500);
    } else if (name === "hack-native" || name === "hack-relay-guest") {
      await chmodExecutable({ path: to });
    }
  }
}

async function run({
  cmd,
  cwd,
}: {
  readonly cmd: readonly string[];
  readonly cwd: string;
}): Promise<number> {
  const proc = Bun.spawn([...cmd], {
    cwd,
    stdin: "inherit",
    stdout: "inherit",
    stderr: "inherit",
  });
  return await proc.exited;
}

async function ensureDir(path: string): Promise<void> {
  await mkdir(path, { recursive: true });
}

async function listFiles({ dir }: { readonly dir: string }): Promise<string[]> {
  try {
    const entries = await readdir(dir);
    return entries.filter((entry) => !entry.startsWith(".")).sort();
  } catch {
    return [];
  }
}

async function fileExists(path: string): Promise<boolean> {
  try {
    await Bun.file(path).stat();
    return true;
  } catch {
    return false;
  }
}

async function copyIfPresent({
  path,
  destDir,
}: {
  readonly path: string;
  readonly destDir: string;
}) {
  const exists = await fileExists(path);
  if (!exists) {
    return;
  }
  await copyFile({ from: path, to: resolve(destDir, basename(path)) });
}

async function copyFile({
  from,
  to,
}: {
  readonly from: string;
  readonly to: string;
}): Promise<void> {
  await Bun.write(to, Bun.file(from));
}

async function chmodExecutable({
  path,
}: {
  readonly path: string;
}): Promise<void> {
  await chmod(path, 0o755);
}

/**
 * Shell helper shared by both bundled installers. An upgrade runs while the
 * previous `hack` may still be executing as `hackd`; writing over a running
 * executable fails with "Text file busy" on Linux and can invalidate the code
 * signature of the running copy on macOS. Stage each executable next to its
 * destination and rename it into place: the running process keeps its old
 * file, and the path never holds a partial binary. A function, not a constant:
 * the build's `main` runs at the top of this module, before later constants exist.
 */
function installExecutableFunction(): readonly string[] {
  return [
    "install_executable() {",
    '  local source="$1"',
    '  local dest="$2"',
    "  local staged",
    '  staged="$(mktemp "$dest.XXXXXX")"',
    '  if cp "$source" "$staged" && chmod 755 "$staged" && mv -f "$staged" "$dest"; then',
    "    return 0",
    "  fi",
    '  rm -f "$staged"',
    '  echo "Failed to install $dest" >&2',
    "  return 1",
    "}",
    "",
  ];
}

/**
 * Copy the bundled assets into the install directory.
 *
 * With a native bundle, `assets/native` is installed file by file instead of by
 * the recursive copy. A reinstall must replace `hack-storage-root-witness`,
 * which is installed without owner write permission, and may run while the
 * previous `hack-native` is still executing. Each file is staged beside its
 * destination with the source mode and renamed into place, so the copy never
 * opens an installed file for writing and a running runtime keeps its old file.
 * The native directory is flat by construction (`stageNativeRelease`); anything
 * else in it fails the install instead of being copied half-way.
 */
function installAssetsLines(opts: {
  readonly nativeBundle: boolean;
}): readonly string[] {
  if (!opts.nativeBundle) {
    return [
      'if [ -d "$ASSETS_DIR" ]; then',
      '  mkdir -p "$INSTALL_ASSETS"',
      '  cp -R "$ASSETS_DIR/." "$INSTALL_ASSETS"',
      "fi",
    ];
  }
  return [
    "install_native_assets() {",
    '  local source="$ASSETS_DIR/native"',
    '  local dest="$INSTALL_ASSETS/native"',
    "  local entry name staged",
    '  mkdir -p "$dest"',
    '  chmod 700 "$dest"',
    '  for entry in "$source"/*; do',
    '    name="$(basename "$entry")"',
    '    if [ -L "$entry" ] || [ ! -f "$entry" ]; then',
    '      echo "Unexpected native asset: $name" >&2',
    "      return 1",
    "    fi",
    '    staged="$(mktemp "$dest/.$name.XXXXXX")"',
    '    if cp -p "$entry" "$staged" && mv -f "$staged" "$dest/$name"; then',
    "      continue",
    "    fi",
    '    rm -f "$staged"',
    '    echo "Failed to install $dest/$name" >&2',
    "    return 1",
    "  done",
    "}",
    "",
    'if [ -d "$ASSETS_DIR" ]; then',
    '  mkdir -p "$INSTALL_ASSETS"',
    '  for entry in "$ASSETS_DIR"/* "$ASSETS_DIR"/.[!.]*; do',
    '    [ -e "$entry" ] || continue',
    '    [ "$(basename "$entry")" = native ] && continue',
    '    cp -R "$entry" "$INSTALL_ASSETS/"',
    "  done",
    "  install_native_assets",
    "fi",
  ];
}

export function renderInstallScript(
  opts: { readonly nativeBundle?: boolean } = {}
): string {
  return [
    "#!/usr/bin/env bash",
    "set -euo pipefail",
    "",
    'ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"',
    'INSTALL_BIN="${HACK_INSTALL_BIN:-$HOME/.hack/bin}"',
    'INSTALL_ASSETS="${HACK_INSTALL_ASSETS:-$HOME/.hack/assets}"',
    'ASSETS_DIR="$ROOT/assets"',
    'BINARIES_DIR="$ROOT/binaries"',
    "",
    ...installExecutableFunction(),
    'mkdir -p "$INSTALL_BIN" "$INSTALL_ASSETS"',
    'install_executable "$ROOT/hack-config-compiler" "$INSTALL_BIN/hack-config-compiler"',
    'install_executable "$ROOT/hack-lifecycle-supervisor" "$INSTALL_BIN/hack-lifecycle-supervisor"',
    'install_executable "$ROOT/hack" "$INSTALL_BIN/hack"',
    "",
    ...installAssetsLines({ nativeBundle: opts.nativeBundle === true }),
    "",
    'if [ -d "$BINARIES_DIR" ]; then',
    '  mkdir -p "$INSTALL_ASSETS/binaries"',
    '  cp -R "$BINARIES_DIR/." "$INSTALL_ASSETS/binaries"',
    "fi",
    "",
    'has_cmd() { command -v "$1" >/dev/null 2>&1; }',
    "",
    "prompt_confirm() {",
    '  local prompt="$1"',
    '  local default="${2:-n}"',
    '  if [ "${HACK_INSTALL_NONINTERACTIVE:-}" = "1" ]; then',
    '    [ "$default" = "y" ] && return 0 || return 1',
    "  fi",
    '  local suffix="[y/N]"',
    '  if [ "$default" = "y" ]; then',
    '    suffix="[Y/n]"',
    "  fi",
    "  if has_cmd gum; then",
    '    if [ "$default" = "y" ]; then',
    '      gum confirm "$prompt" && return 0 || return 1',
    "    else",
    '      gum confirm --default=false "$prompt" && return 0 || return 1',
    "    fi",
    "  fi",
    '  read -r -p "$prompt $suffix " reply',
    '  if [ -z "$reply" ]; then',
    '    reply="$default"',
    "  fi",
    '  case "$reply" in',
    "    y|Y|yes|YES) return 0 ;;",
    "    *) return 1 ;;",
    "  esac",
    "}",
    "",
    "ensure_brew_pkg() {",
    '  local pkg="$1"',
    '  local reason="$2"',
    '  local default="$3"',
    "  if ! has_cmd brew; then",
    '    echo "Homebrew not found; skipping $pkg install ($reason)."',
    "    return",
    "  fi",
    '  if brew list "$pkg" >/dev/null 2>&1; then',
    "    return",
    "  fi",
    '  if [ "${HACK_INSTALL_NONINTERACTIVE:-}" = "1" ] || [ ! -t 0 ] || [ ! -t 1 ]; then',
    '    echo "Homebrew install requires consent. Run: brew install $pkg"',
    "    return",
    "  fi",
    '  if prompt_confirm "Install $pkg via Homebrew? ($reason)" "$default"; then',
    '    brew install "$pkg"',
    "  else",
    '    echo "Skipping $pkg install."',
    "  fi",
    "}",
    "",
    "if has_cmd docker; then",
    "  :",
    "else",
    opts.nativeBundle
      ? '  echo "Docker not found. Compose projects need Docker; native projects (Apple Silicon) do not: run hack native setup."'
      : '  echo "Docker not found. Install Docker to run Compose projects with hack."',
    "fi",
    "",
    'ensure_brew_pkg "chafa" "used for hack the planet" "y"',
    'ensure_brew_pkg "dnsmasq" "required for *.hack DNS" "y"',
    'ensure_brew_pkg "mkcert" "used for hack global cert" "n"',
    "",
    'echo "Installed hack to $INSTALL_BIN/hack"',
    'if [[ ":$PATH:" != *":$INSTALL_BIN:"* ]]; then',
    '  if prompt_confirm "Add hack to PATH by updating your shell config?" "y"; then',
    '    shell_name="$(basename "${SHELL:-}")"',
    '    if [ "$shell_name" = "zsh" ]; then',
    '      rc_file="$HOME/.zshrc"',
    '    elif [ "$shell_name" = "bash" ]; then',
    '      rc_file="$HOME/.bashrc"',
    "    else",
    '      rc_file="$HOME/.profile"',
    "    fi",
    '    line="export PATH=\\"$INSTALL_BIN:\\$PATH\\""',
    '    assets_line="export HACK_ASSETS_DIR=\\"$INSTALL_ASSETS\\""',
    '    if [ -f "$rc_file" ] && grep -Fq "$line" "$rc_file"; then',
    "      :",
    "    else",
    '      echo "$line" >> "$rc_file"',
    "    fi",
    '    if [ -f "$rc_file" ] && grep -Fq "$assets_line" "$rc_file"; then',
    "      :",
    "    else",
    '      echo "$assets_line" >> "$rc_file"',
    "    fi",
    '    export PATH="$INSTALL_BIN:$PATH"',
    "  else",
    '    echo "Add $INSTALL_BIN to PATH if needed:"',
    '    echo "  export PATH=\\"$INSTALL_BIN:\\$PATH\\""',
    "  fi",
    "fi",
    'if [ -z "${HACK_ASSETS_DIR:-}" ]; then',
    '  export HACK_ASSETS_DIR="$INSTALL_ASSETS"',
    "fi",
    'if prompt_confirm "Run \'hack global install\' now?" "y"; then',
    '  if ! "$INSTALL_BIN/hack" global install; then',
    '    echo "hack global install did not finish. Fix the problem above, then rerun: hack global install"',
    "  fi",
    "else",
    '  echo "Next: hack global install"',
    "fi",
    "",
  ].join("\n");
}

export function renderCodexSlimInstallScript(
  opts: { readonly nativeBundle?: boolean } = {}
): string {
  return [
    "#!/usr/bin/env bash",
    "set -euo pipefail",
    "",
    'ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"',
    'INSTALL_BIN="${HACK_INSTALL_BIN:-$HOME/.hack/bin}"',
    'INSTALL_ASSETS="${HACK_INSTALL_ASSETS:-$HOME/.hack/assets}"',
    'ASSETS_DIR="$ROOT/assets"',
    'BINARIES_DIR="$ROOT/binaries"',
    'REAL_BIN="$INSTALL_BIN/hack-real"',
    'WRAPPER_BIN="$INSTALL_BIN/hack"',
    "",
    ...installExecutableFunction(),
    'mkdir -p "$INSTALL_BIN" "$INSTALL_ASSETS"',
    'install_executable "$ROOT/hack-config-compiler" "$INSTALL_BIN/hack-config-compiler"',
    'install_executable "$ROOT/hack-lifecycle-supervisor" "$INSTALL_BIN/hack-lifecycle-supervisor"',
    'install_executable "$ROOT/hack" "$REAL_BIN"',
    "",
    ...installAssetsLines({ nativeBundle: opts.nativeBundle === true }),
    "",
    'if [ -d "$BINARIES_DIR" ]; then',
    '  mkdir -p "$INSTALL_ASSETS/binaries"',
    '  cp -R "$BINARIES_DIR/." "$INSTALL_ASSETS/binaries"',
    "fi",
    "",
    // The wrapper path may hold a running standard `hack` from an earlier install.
    'WRAPPER_STAGED="$(mktemp "$WRAPPER_BIN.XXXXXX")"',
    "{",
    `  printf '%s\\n' '#!/usr/bin/env bash' 'set -euo pipefail'`,
    `  printf '%s\\n' 'export HACK_EXECUTION_MODE="\${HACK_EXECUTION_MODE:-codex}"'`,
    `  printf '%s\\n' 'export HACK_DAEMON_DISABLE_DOCKER_EVENTS="\${HACK_DAEMON_DISABLE_DOCKER_EVENTS:-1}"'`,
    `  printf 'export HACK_ASSETS_DIR="\${HACK_ASSETS_DIR:-%s}"\\n' "$INSTALL_ASSETS"`,
    `  printf 'exec "%s" "$@"\\n' "$REAL_BIN"`,
    '} > "$WRAPPER_STAGED"',
    'install_executable "$WRAPPER_STAGED" "$WRAPPER_BIN"',
    'rm -f "$WRAPPER_STAGED"',
    "",
    'echo "Installed slim hack wrapper to $WRAPPER_BIN"',
    'echo "Installed real hack binary to $REAL_BIN"',
    'if [[ ":$PATH:" != *":$INSTALL_BIN:"* ]]; then',
    '  echo "Add $INSTALL_BIN to PATH if needed:"',
    '  echo "  export PATH=\\"$INSTALL_BIN:\\$PATH\\""',
    "fi",
    'echo "Slim mode defaults: HACK_EXECUTION_MODE=${HACK_EXECUTION_MODE:-codex}, HACK_DAEMON_DISABLE_DOCKER_EVENTS=1"',
    "",
  ].join("\n");
}

export function renderDownloadInstallScript(): string {
  return [
    "#!/usr/bin/env bash",
    "set -euo pipefail",
    "",
    'REPO_OWNER="hack-dance"',
    'REPO_NAME="hack"',
    'REPO="$REPO_OWNER/$REPO_NAME"',
    'API_URL="https://api.github.com/repos/$REPO/releases/latest"',
    'BASE_URL="${HACK_RELEASE_BASE_URL:-https://github.com/$REPO/releases/download}"',
    "",
    'if [ -n "${HACK_INSTALL_TAG:-}" ]; then',
    '  TAG="$HACK_INSTALL_TAG"',
    'elif [ -n "${HACK_INSTALL_VERSION:-}" ]; then',
    '  TAG="v$HACK_INSTALL_VERSION"',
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
    "tmpdir=$(mktemp -d)",
    'cleanup() { rm -rf "$tmpdir"; }',
    "trap cleanup EXIT",
    "",
    'echo "Downloading $URL"',
    'curl -fsSL "$URL" -o "$tmpdir/$TARBALL"',
    "# Install as the current user; archive builder IDs need not exist or be assignable here.",
    'tar --no-same-owner -xzf "$tmpdir/$TARBALL" -C "$tmpdir"',
    "",
    'INSTALL_DIR="$tmpdir/hack-$VERSION-release"',
    'if [ ! -d "$INSTALL_DIR" ]; then',
    '  echo "Missing release directory: $INSTALL_DIR"',
    "  exit 1",
    "fi",
    "",
    'bash "$INSTALL_DIR/install.sh"',
    "",
  ].join("\n");
}

export function renderDownloadCodexSlimInstallScript(): string {
  return [
    "#!/usr/bin/env bash",
    "set -euo pipefail",
    "",
    'REPO_OWNER="hack-dance"',
    'REPO_NAME="hack"',
    'REPO="$REPO_OWNER/$REPO_NAME"',
    'API_URL="https://api.github.com/repos/$REPO/releases/latest"',
    'BASE_URL="${HACK_RELEASE_BASE_URL:-https://github.com/$REPO/releases/download}"',
    "",
    'if [ -n "${HACK_INSTALL_TAG:-}" ]; then',
    '  TAG="$HACK_INSTALL_TAG"',
    'elif [ -n "${HACK_INSTALL_VERSION:-}" ]; then',
    '  TAG="v$HACK_INSTALL_VERSION"',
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
    "tmpdir=$(mktemp -d)",
    'cleanup() { rm -rf "$tmpdir"; }',
    "trap cleanup EXIT",
    "",
    'echo "Downloading $URL"',
    'curl -fsSL "$URL" -o "$tmpdir/$TARBALL"',
    "# Install as the current user; archive builder IDs need not exist or be assignable here.",
    'tar --no-same-owner -xzf "$tmpdir/$TARBALL" -C "$tmpdir"',
    "",
    'INSTALL_DIR="$tmpdir/hack-$VERSION-release"',
    'if [ ! -d "$INSTALL_DIR" ]; then',
    '  echo "Missing release directory: $INSTALL_DIR"',
    "  exit 1",
    "fi",
    "",
    'bash "$INSTALL_DIR/install-codex-slim.sh"',
    "",
  ].join("\n");
}

interface ReleaseTarget {
  readonly platform: string;
  readonly arch: string;
}

function resolveTarget(): ReleaseTarget | null {
  const platform =
    process.platform === "darwin"
      ? "darwin"
      : process.platform === "linux"
        ? "linux"
        : null;
  if (!platform) {
    return null;
  }

  const arch =
    process.arch === "arm64"
      ? "arm64"
      : process.arch === "x64"
        ? "x86_64"
        : null;
  if (!arch) {
    return null;
  }

  return { platform, arch };
}

/** Recreate the stable archive after signing the staged Apple Silicon files. */
export async function finalizeStableNativeArchive(
  releaseRoot: string,
  version: string
): Promise<void> {
  const target = resolveTarget();
  if (!target || target.platform !== "darwin" || target.arch !== "arm64") {
    throw new Error(
      "Finalizing a stable native archive requires Apple Silicon macOS."
    );
  }
  await writeReleaseArchive({
    releaseRoot: resolve(releaseRoot),
    version,
    target,
  });
}

/** Preserve the archive contract used by installed v4 updaters. Tests exercise
 * this exact producer with synthetic executable/assets bytes. */
export async function writeReleaseArchive(opts: {
  readonly releaseRoot: string;
  readonly version: string;
  readonly target: ReleaseTarget;
}): Promise<string> {
  const directoryName = `hack-${opts.version}-release`;
  const directory = resolve(opts.releaseRoot, directoryName);
  await Bun.write(
    resolve(directory, "SHA256SUMS"),
    await renderChecksums({ root: directory })
  );
  const archive = resolve(
    opts.releaseRoot,
    `hack-${opts.version}-${opts.target.platform}-${opts.target.arch}.tar.gz`
  );
  const child = Bun.spawn(
    ["tar", "-czf", archive, "-C", opts.releaseRoot, directoryName],
    {
      env: { ...process.env, COPYFILE_DISABLE: "1" },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: 30_000,
    }
  );
  const [code] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  if (code !== 0) {
    throw new Error("Unable to create checksummed release archive.");
  }
  return archive;
}

async function renderChecksums({
  root,
}: {
  readonly root: string;
}): Promise<string> {
  const files = await walkFiles({ root });
  const lines: string[] = [];

  for (const file of files) {
    const rel = relative(root, file);
    if (rel === "SHA256SUMS") {
      continue;
    }
    const data = await Bun.file(file).arrayBuffer();
    const hasher = new Bun.CryptoHasher("sha256");
    hasher.update(new Uint8Array(data));
    const hash = hasher.digest("hex");
    lines.push(`${hash}  ${rel}`);
  }

  return `${lines.join("\n")}\n`;
}

async function walkFiles({
  root,
}: {
  readonly root: string;
}): Promise<string[]> {
  const out: string[] = [];
  const entries = await readdir(root, { withFileTypes: true });
  for (const entry of entries) {
    const path = resolve(root, entry.name);
    if (entry.isDirectory()) {
      const nested = await walkFiles({ root: path });
      out.push(...nested);
      continue;
    }
    if (entry.isFile()) {
      out.push(path);
    }
  }
  return out.sort();
}
