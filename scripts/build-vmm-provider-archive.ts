#!/usr/bin/env bun
/**
 * Build Hack's standalone `hack-vmm` provider archive from pinned libkrun sources +
 * committed patches, libkrunfw, and Hack's static `hack-vm-agent` binary.
 *
 * Builds Hack's standalone `hack-vmm` provider archive from pinned libkrun sources,
 * committed patches, libkrunfw, and Hack's static `hack-vm-agent` binary.
 *
 * The resulting archive contains ONLY:
 *   - `<directory>/lib/libkrun.dylib`
 *   - `<directory>/lib/libkrunfw.5.dylib`
 *   - `<directory>/lib/libkrunfw.dylib` -> `libkrunfw.5.dylib`
 *   - `<directory>/bin/hack-vm-agent`
 *   - `<directory>/checksums.txt`
 *
 * Usage:
 *   # Staged-inputs mode (deterministic assembly on macOS or Linux, offline):
 *   bun scripts/build-vmm-provider-archive.ts \
 *     --libkrun PATH --libkrunfw PATH --agent PATH --out DIR
 *
 *   # Full source build mode (Apple Silicon macOS):
 *   bun scripts/build-vmm-provider-archive.ts \
 *     --libkrunfw PATH [--libkrun-repository URL_OR_PATH] [--agent PATH] --out DIR
 *
 *   # Standalone verification mode:
 *   bun scripts/build-vmm-provider-archive.ts --verify ARCHIVE [--recipe PATH]
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  readlinkSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { basename, join, resolve } from "node:path";
import {
  deterministicGzip,
  gunzip,
  readTar,
  type TarEntry,
  writeTar,
} from "./lib/deterministic-tar.ts";

const ROOT = resolve(import.meta.dir, "..");
const PATCHES_DIR = join(ROOT, "packages/runtime-core/provider-patches");
const DEFAULT_RECIPE_PATH = join(PATCHES_DIR, "hack-vmm.json");
const SHA256_HEX = /^[a-f0-9]{64}$/;
const GIT_SHA_HEX = /^[a-f0-9]{40}$/;
const CHECKSUM_LINE = /^([a-f0-9]{64}) {2}(\S+)$/;
const TRAILING_SLASHES = /\/+$/;
const ADHOC_SIGNATURE = /Signature=adhoc/;

export const FORBIDDEN_LEGACY_NAMES = [
  "legacy-vm",
  "legacy-vm-bin",
  "legacy-vm-agent",
] as const;

export interface VmmProviderContents {
  readonly libkrun: string;
  readonly libkrunfw: string;
  readonly libkrunfw_symlink: string;
  readonly agent: string;
  readonly checksums: string;
}

export interface VmmProviderGuestContents {
  readonly agent_rootfs: string;
  readonly storage_template: string;
  readonly overlay_template: string;
}

export interface VmmProviderRecipe {
  readonly schema: "hack.vmm-provider-build/v1";
  readonly version: string;
  readonly platform: string;
  readonly directory: string;
  readonly asset: string;
  readonly release_tag: string;
  readonly mtime: number;
  readonly contents: VmmProviderContents;
  readonly guest_contents?: VmmProviderGuestContents;
  readonly forbidden_entries: readonly string[];
  readonly libkrun: {
    readonly repository: string;
    readonly commit: string;
    readonly patches: readonly string[];
    readonly cargo_features: readonly string[];
    readonly install_name: string;
    readonly macos_deployment_target: string;
  };
  readonly agent: {
    readonly manifest: string;
    readonly binary: string;
    readonly target: string;
  };
  readonly toolchain: {
    readonly rust: string;
    readonly musl_target: string;
    readonly xcode: string;
  };
}

export interface BuildVmmProviderArchiveOptions {
  readonly outDir: string;
  readonly recipePath?: string;
  readonly libkrunPath?: string;
  readonly libkrunfwPath: string;
  readonly agentPath?: string;
  readonly agentRootfsPath?: string;
  readonly storageTemplatePath?: string;
  readonly overlayTemplatePath?: string;
  readonly libkrunRepository?: string;
  readonly mtime?: number;
}

export interface VmmProviderBuildInfo {
  readonly schema: "hack.vmm-provider-build-info/v1";
  readonly version: string;
  readonly platform: string;
  readonly directory: string;
  readonly asset: string;
  readonly release_tag: string;
  readonly mode: "staged" | "source";
  readonly archive_sha256: string;
  readonly size_bytes: number;
  readonly mtime: number;
  readonly files: Readonly<Record<string, string>>;
  readonly libkrun: {
    readonly commit: string;
    readonly patches: readonly {
      readonly file: string;
      readonly sha256: string;
    }[];
  };
  readonly agent: {
    readonly manifest: string;
    readonly binary: string;
    readonly target: string;
  };
  readonly toolchain: Readonly<Record<string, string>>;
}

export interface VmmProviderBuildResult {
  readonly archivePath: string;
  readonly sha256Path: string;
  readonly checksumsPath: string;
  readonly buildInfoPath: string;
  readonly archiveSha256: string;
  readonly sizeBytes: number;
  readonly checksums: Readonly<Record<string, string>>;
  readonly buildInfo: VmmProviderBuildInfo;
}

export interface VerifyVmmProviderArchiveOptions {
  readonly archiveBytes: Uint8Array;
  readonly recipe?: VmmProviderRecipe;
  readonly expectedSha256?: string;
}

export interface VmmProviderVerificationResult {
  readonly archiveSha256: string;
  readonly sizeBytes: number;
  readonly mtime: number;
  readonly entries: readonly TarEntry[];
  readonly checksums: Readonly<Record<string, string>>;
}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

function fail(message: string): never {
  throw new Error(message);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function requireString(
  record: Record<string, unknown>,
  key: string,
  context: string
): string {
  const value = record[key];
  if (typeof value !== "string" || value.trim().length === 0) {
    fail(`${context}.${key} must be a non-empty string.`);
  }
  return value;
}

function requireStringArray(
  record: Record<string, unknown>,
  key: string,
  context: string
): string[] {
  const value = record[key];
  if (
    !(
      Array.isArray(value) &&
      value.every((item) => typeof item === "string" && item.trim().length > 0)
    )
  ) {
    fail(`${context}.${key} must be an array of non-empty strings.`);
  }
  return [...value];
}

function requireSafeRelativePath(value: string, label: string): string {
  if (
    value.startsWith("/") ||
    value.endsWith("/") ||
    value
      .split("/")
      .some((segment) => segment === "" || segment === "." || segment === "..")
  ) {
    fail(
      `${label} must be a safe relative path, got ${JSON.stringify(value)}.`
    );
  }
  return value;
}

function sha256(data: Uint8Array): string {
  return createHash("sha256").update(data).digest("hex");
}

function run(
  command: string,
  args: readonly string[],
  options: { cwd?: string; env?: NodeJS.ProcessEnv; capture?: boolean } = {}
): string {
  const result = spawnSync(command, args, {
    cwd: options.cwd,
    env: options.env ?? process.env,
    stdio: options.capture ? ["ignore", "pipe", "pipe"] : "inherit",
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  if (result.status !== 0) {
    const detail = options.capture ? `\n${result.stderr ?? ""}` : "";
    fail(
      `${command} ${args.join(" ")} exited ${result.status ?? result.signal}${detail}`
    );
  }
  return options.capture ? (result.stdout ?? "") : "";
}

function tryRunFirstLine(
  command: string,
  args: readonly string[],
  env: NodeJS.ProcessEnv
): string | undefined {
  const result = spawnSync(command, args, {
    env,
    stdio: ["ignore", "pipe", "pipe"],
    encoding: "utf8",
    timeout: 10_000,
  });
  if (result.status !== 0) {
    return undefined;
  }
  const stdout = (result.stdout ?? "").trim();
  const stderr = (result.stderr ?? "").trim();
  const first = (stdout || stderr).split("\n")[0]?.trim();
  return first || undefined;
}

/**
 * Load and validate the standalone `hack-vmm` provider build recipe.
 */
export function loadVmmRecipe(
  path: string = DEFAULT_RECIPE_PATH
): VmmProviderRecipe {
  const parsed: unknown = JSON.parse(readFileSync(path, "utf8"));
  if (!isRecord(parsed) || parsed.schema !== "hack.vmm-provider-build/v1") {
    fail("Unsupported hack-vmm provider build recipe schema.");
  }
  if ("upstream" in parsed) {
    fail(
      "hack-vmm provider recipe must not depend on an upstream legacy VM release."
    );
  }

  const version = requireString(parsed, "version", "recipe");
  const platform = requireString(parsed, "platform", "recipe");
  const directory = requireSafeRelativePath(
    requireString(parsed, "directory", "recipe"),
    "recipe.directory"
  );
  const asset = requireSafeRelativePath(
    requireString(parsed, "asset", "recipe"),
    "recipe.asset"
  );
  const releaseTag = requireString(parsed, "release_tag", "recipe");
  if (!releaseTag.startsWith("provider-")) {
    fail(
      `recipe.release_tag must use the provider-* namespace, got ${JSON.stringify(releaseTag)}.`
    );
  }

  const mtime = parsed.mtime;
  if (typeof mtime !== "number" || !Number.isSafeInteger(mtime) || mtime <= 0) {
    fail("recipe.mtime must be a positive integer Unix timestamp.");
  }

  if (!isRecord(parsed.contents)) {
    fail("recipe.contents must be an object.");
  }
  const contents: VmmProviderContents = {
    libkrun: requireSafeRelativePath(
      requireString(parsed.contents, "libkrun", "recipe.contents"),
      "recipe.contents.libkrun"
    ),
    libkrunfw: requireSafeRelativePath(
      requireString(parsed.contents, "libkrunfw", "recipe.contents"),
      "recipe.contents.libkrunfw"
    ),
    libkrunfw_symlink: requireSafeRelativePath(
      requireString(parsed.contents, "libkrunfw_symlink", "recipe.contents"),
      "recipe.contents.libkrunfw_symlink"
    ),
    agent: requireSafeRelativePath(
      requireString(parsed.contents, "agent", "recipe.contents"),
      "recipe.contents.agent"
    ),
    checksums: requireSafeRelativePath(
      requireString(parsed.contents, "checksums", "recipe.contents"),
      "recipe.contents.checksums"
    ),
  };

  let guestContents: VmmProviderGuestContents | undefined;
  if ("guest_contents" in parsed && parsed.guest_contents !== undefined) {
    if (!isRecord(parsed.guest_contents)) {
      fail("recipe.guest_contents must be an object.");
    }
    guestContents = {
      agent_rootfs: requireSafeRelativePath(
        requireString(
          parsed.guest_contents,
          "agent_rootfs",
          "recipe.guest_contents"
        ),
        "recipe.guest_contents.agent_rootfs"
      ),
      storage_template: requireSafeRelativePath(
        requireString(
          parsed.guest_contents,
          "storage_template",
          "recipe.guest_contents"
        ),
        "recipe.guest_contents.storage_template"
      ),
      overlay_template: requireSafeRelativePath(
        requireString(
          parsed.guest_contents,
          "overlay_template",
          "recipe.guest_contents"
        ),
        "recipe.guest_contents.overlay_template"
      ),
    };
  }

  const forbiddenEntries = requireStringArray(
    parsed,
    "forbidden_entries",
    "recipe"
  );

  if (!isRecord(parsed.libkrun)) {
    fail("recipe.libkrun must be an object.");
  }
  const commit = requireString(parsed.libkrun, "commit", "recipe.libkrun");
  if (!GIT_SHA_HEX.test(commit)) {
    fail(`recipe.libkrun.commit must be a 40-char hex SHA, got ${commit}.`);
  }
  const patches = requireStringArray(
    parsed.libkrun,
    "patches",
    "recipe.libkrun"
  ).map((patch) => requireSafeRelativePath(patch, "recipe.libkrun.patches"));

  const libkrun = {
    repository: requireString(parsed.libkrun, "repository", "recipe.libkrun"),
    commit,
    patches,
    cargo_features: requireStringArray(
      parsed.libkrun,
      "cargo_features",
      "recipe.libkrun"
    ),
    install_name: requireString(
      parsed.libkrun,
      "install_name",
      "recipe.libkrun"
    ),
    macos_deployment_target: requireString(
      parsed.libkrun,
      "macos_deployment_target",
      "recipe.libkrun"
    ),
  };

  if (!isRecord(parsed.agent)) {
    fail("recipe.agent must be an object.");
  }
  const agent = {
    manifest: requireSafeRelativePath(
      requireString(parsed.agent, "manifest", "recipe.agent"),
      "recipe.agent.manifest"
    ),
    binary: requireSafeRelativePath(
      requireString(parsed.agent, "binary", "recipe.agent"),
      "recipe.agent.binary"
    ),
    target: requireString(parsed.agent, "target", "recipe.agent"),
  };

  if (!isRecord(parsed.toolchain)) {
    fail("recipe.toolchain must be an object.");
  }
  const toolchain = {
    rust: requireString(parsed.toolchain, "rust", "recipe.toolchain"),
    musl_target: requireString(
      parsed.toolchain,
      "musl_target",
      "recipe.toolchain"
    ),
    xcode: requireString(parsed.toolchain, "xcode", "recipe.toolchain"),
  };

  return {
    schema: "hack.vmm-provider-build/v1",
    version,
    platform,
    directory,
    asset,
    release_tag: releaseTag,
    mtime,
    contents,
    ...(guestContents ? { guest_contents: guestContents } : {}),
    forbidden_entries: forbiddenEntries,
    libkrun,
    agent,
    toolchain,
  };
}

function isForbiddenLegacyPath(
  entryPath: string,
  recipe: VmmProviderRecipe
): boolean {
  const normalized = entryPath.replace(TRAILING_SLASHES, "");
  const segments = normalized.split("/");
  const base = segments.at(-1)?.toLowerCase() ?? "";
  for (const forbidden of FORBIDDEN_LEGACY_NAMES) {
    if (
      base === forbidden ||
      segments.some((segment) => segment.toLowerCase() === forbidden)
    ) {
      return true;
    }
  }
  const relativePath = normalized.startsWith(`${recipe.directory}/`)
    ? normalized.slice(recipe.directory.length + 1)
    : normalized;
  for (const forbidden of recipe.forbidden_entries) {
    if (
      relativePath.toLowerCase() === forbidden.toLowerCase() ||
      base === forbidden.toLowerCase()
    ) {
      return true;
    }
  }
  return false;
}

/**
 * Strictly refuse any forbidden legacy VM archive entries.
 */
export function assertNoForbiddenEntries(
  entries: readonly TarEntry[],
  recipe: VmmProviderRecipe
): void {
  for (const entry of entries) {
    if (isForbiddenLegacyPath(entry.path, recipe)) {
      fail(
        `Forbidden legacy entry in hack-vmm provider archive: ${entry.path}.`
      );
    }
    if (
      entry.type === "symlink" &&
      isForbiddenLegacyPath(entry.linkname, recipe)
    ) {
      fail(
        `Forbidden legacy symlink target in hack-vmm provider archive: ${entry.path} -> ${entry.linkname}.`
      );
    }
  }
}

function readInputFile(
  filePath: string,
  label: string,
  recipe: VmmProviderRecipe
): Uint8Array {
  const resolved = resolve(filePath);
  if (isForbiddenLegacyPath(basename(resolved), recipe)) {
    fail(
      `Refusing forbidden legacy input for ${label}: ${basename(resolved)}.`
    );
  }
  if (!existsSync(resolved)) {
    fail(`Missing ${label} input file: ${resolved}.`);
  }
  const info = statSync(resolved);
  if (!info.isFile()) {
    fail(`${label} input must be a regular file: ${resolved}.`);
  }
  const bytes = new Uint8Array(readFileSync(resolved));
  if (bytes.length === 0) {
    fail(`${label} input file is empty: ${resolved}.`);
  }
  return bytes;
}

function expectedLinkTarget(recipe: VmmProviderRecipe): string {
  return basename(recipe.contents.libkrunfw);
}

function formatChecksums(checksums: Readonly<Record<string, string>>): string {
  const keys = Object.keys(checksums).sort((a, b) =>
    Buffer.compare(Buffer.from(a), Buffer.from(b))
  );
  return `${keys.map((key) => `${checksums[key]}  ${key}`).join("\n")}\n`;
}

function parseChecksums(text: string): Record<string, string> {
  const result: Record<string, string> = {};
  const lines = text.trimEnd().split("\n");
  if (!text.endsWith("\n") || lines.length === 0) {
    fail("checksums.txt must be non-empty and newline-terminated.");
  }
  for (const line of lines) {
    const match = CHECKSUM_LINE.exec(line);
    if (!(match?.[1] && match[2])) {
      fail(`Malformed checksums.txt line: ${JSON.stringify(line)}.`);
    }
    const digest = match[1];
    const file = match[2];
    if (file in result) {
      fail(`Duplicate entry in checksums.txt: ${file}.`);
    }
    result[file] = digest;
  }
  return result;
}

function checkoutLibkrun(
  recipe: VmmProviderRecipe,
  source: string,
  directory: string
): void {
  const git = (args: string[]) => run("git", ["-C", directory, ...args]);
  mkdirSync(directory);
  run("git", ["init", "-q", directory]);
  git([
    "-c",
    "uploadpack.allowAnySHA1InWant=true",
    "fetch",
    "-q",
    "--depth",
    "1",
    "--no-tags",
    source,
    recipe.libkrun.commit,
  ]);
  git([
    "-c",
    "advice.detachedHead=false",
    "checkout",
    "-q",
    "--detach",
    "FETCH_HEAD",
  ]);
  const head = run("git", ["-C", directory, "rev-parse", "HEAD"], {
    capture: true,
  }).trim();
  if (head !== recipe.libkrun.commit) {
    fail(`libkrun checkout is ${head}, not ${recipe.libkrun.commit}.`);
  }
  for (const patch of recipe.libkrun.patches) {
    const patchPath = join(PATCHES_DIR, patch);
    git(["apply", "--check", patchPath]);
    git(["apply", patchPath]);
  }
}

function buildLibkrunFromSource(
  recipe: VmmProviderRecipe,
  workDir: string,
  sourceDir: string
): string {
  const toolchain = recipe.toolchain.rust;
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    RUSTUP_TOOLCHAIN: toolchain,
  };
  const sysroot = run("rustc", ["--print", "sysroot"], {
    env,
    capture: true,
  }).trim();
  const host = "aarch64-apple-darwin";
  const remap = `--remap-path-prefix=${workDir}=/build`;
  Object.assign(env, {
    CARGO_HOME: join(workDir, "cargo-home"),
    PATH: `${join(sysroot, "lib/rustlib", host, "bin/gcc-ld")}:${process.env.PATH ?? ""}`,
    MACOSX_DEPLOYMENT_TARGET: recipe.libkrun.macos_deployment_target,
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER: "/usr/bin/clang",
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS: [
      "-C link-arg=-target -C link-arg=aarch64-linux-gnu",
      "-C link-arg=-fuse-ld=lld -C link-arg=-Wl,-strip-debug",
      remap,
    ].join(" "),
    CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS: remap,
    CARGO_INCREMENTAL: "0",
  });
  for (const key of [
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_BUILD_TARGET",
  ]) {
    delete env[key];
  }
  run(
    "cargo",
    [
      "build",
      "--release",
      "--locked",
      ...recipe.libkrun.cargo_features.flatMap((feature) => [
        "--features",
        feature,
      ]),
    ],
    { cwd: sourceDir, env }
  );
  const library = join(workDir, "libkrun.dylib");
  copyFileSync(join(sourceDir, "target/release/libkrun.dylib"), library);
  run("install_name_tool", ["-id", recipe.libkrun.install_name, library], {
    env,
  });
  run("codesign", ["--force", "--sign", "-", library], { env });
  run("codesign", ["--verify", "--strict", library], { env });
  const signature = spawnSync("codesign", ["-dv", library], {
    env,
    encoding: "utf8",
  });
  if (!ADHOC_SIGNATURE.test(signature.stderr ?? "")) {
    fail("Rebuilt libkrun.dylib is not ad-hoc signed.");
  }
  const contents = readFileSync(library);
  for (const hostPath of [workDir, process.env.HOME ?? "/nonexistent-home"]) {
    if (hostPath.length > 0 && contents.includes(Buffer.from(hostPath))) {
      fail(`Rebuilt libkrun.dylib contains host path ${hostPath}.`);
    }
  }
  return library;
}

function buildAgentFromSource(
  recipe: VmmProviderRecipe,
  workDir: string
): string {
  const targetDir = join(workDir, "agent-target");
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    CARGO_INCREMENTAL: "0",
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS: `-C link-self-contained=no --remap-path-prefix=${ROOT}=/src --remap-path-prefix=${workDir}=/build`,
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER: join(
      ROOT,
      "scripts/zig-aarch64-musl-linker"
    ),
  };
  run(
    "cargo",
    [
      "build",
      "--locked",
      "--release",
      "--jobs",
      "2",
      "--bin",
      recipe.agent.binary,
      "--manifest-path",
      join(ROOT, recipe.agent.manifest),
      "--target",
      recipe.agent.target,
      "--target-dir",
      targetDir,
    ],
    { cwd: ROOT, env }
  );
  return join(targetDir, recipe.agent.target, "release", recipe.agent.binary);
}

function collectToolchainInfo(
  recipe: VmmProviderRecipe,
  mode: "staged" | "source"
): Record<string, string> {
  const info: Record<string, string> = {
    bun: Bun.version,
    pinned_rust: recipe.toolchain.rust,
    pinned_musl_target: recipe.toolchain.musl_target,
    pinned_xcode: recipe.toolchain.xcode,
  };
  if (mode === "source") {
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      RUSTUP_TOOLCHAIN: recipe.toolchain.rust,
    };
    const rustc = tryRunFirstLine("rustc", ["--version"], env);
    const cargo = tryRunFirstLine("cargo", ["--version"], env);
    const sdk = tryRunFirstLine(
      "xcrun",
      ["--sdk", "macosx", "--show-sdk-version"],
      env
    );
    const clang = tryRunFirstLine("clang", ["--version"], env);
    if (rustc) {
      info.rustc = rustc;
    }
    if (cargo) {
      info.cargo = cargo;
    }
    if (sdk) {
      info.sdk = sdk;
    }
    if (clang) {
      info.clang = clang;
    }
  }
  return info;
}

function assertNoHostPaths(
  jsonText: string,
  forbiddenHostPaths: readonly (string | undefined)[]
): void {
  for (const candidate of forbiddenHostPaths) {
    if (candidate && candidate.length > 1 && jsonText.includes(candidate)) {
      fail("build-info.json leaked a host filesystem path.");
    }
  }
}

function assertDeterministicGzipHeader(archiveBytes: Uint8Array): void {
  const invalid =
    archiveBytes.length < 10 ||
    archiveBytes[0] !== 0x1f ||
    archiveBytes[1] !== 0x8b ||
    archiveBytes[2] !== 0x08 ||
    archiveBytes[3] !== 0 ||
    archiveBytes.subarray(4, 8).some(Boolean);
  if (invalid) {
    fail("Archive gzip header is not deterministic (expected no flags/mtime).");
  }
}

function assertSortedUniformEntries(entries: readonly TarEntry[]): number {
  if (entries.length === 0) {
    fail("Archive is empty.");
  }
  const firstMtime = entries[0]?.mtime ?? 0;
  for (let index = 0; index < entries.length; index++) {
    const entry = entries[index];
    if (!entry) {
      continue;
    }
    if (entry.mtime !== firstMtime) {
      fail(
        `Archive mtime is not uniform (${entry.path} has ${entry.mtime}, expected ${firstMtime}).`
      );
    }
    const prev = index > 0 ? entries[index - 1] : undefined;
    if (
      prev &&
      Buffer.compare(Buffer.from(prev.path), Buffer.from(entry.path)) >= 0
    ) {
      fail(`Archive entries are not strictly sorted at ${entry.path}.`);
    }
  }
  return firstMtime;
}

function assertRequiredEntry(
  byPath: ReadonlyMap<string, TarEntry>,
  spec: {
    readonly path: string;
    readonly type: TarEntry["type"];
    readonly linkname?: string;
  }
): void {
  const actual = byPath.get(spec.path);
  if (!actual) {
    fail(`Archive inventory mismatch.\nMissing required entry: ${spec.path}.`);
  }
  if (actual.type !== spec.type) {
    fail(
      `Archive entry ${spec.path} has type ${actual.type}, expected ${spec.type}.`
    );
  }
  if (spec.type === "symlink" && actual.linkname !== spec.linkname) {
    fail(
      `Symlink ${spec.path} points to ${JSON.stringify(actual.linkname)}, expected ${JSON.stringify(spec.linkname)}.`
    );
  }
  if (spec.type === "file" && actual.data.length === 0) {
    fail(`Archive file ${spec.path} must not be empty.`);
  }
}

function validateOptionalGuestEntry(opts: {
  readonly entry: TarEntry;
  readonly allowedTemplates: ReadonlySet<string>;
  readonly rootfsDir: string | undefined;
  readonly rootfsPrefix: string | undefined;
}): boolean {
  const { entry, allowedTemplates, rootfsDir, rootfsPrefix } = opts;
  if (allowedTemplates.has(entry.path)) {
    if (entry.type !== "file" || entry.data.length === 0) {
      fail(
        `Archive template entry ${entry.path} must be a non-empty regular file.`
      );
    }
    return false;
  }
  if (rootfsDir && entry.path === rootfsDir) {
    if (entry.type !== "directory") {
      fail(
        `Archive entry ${entry.path} has type ${entry.type}, expected directory.`
      );
    }
    return false;
  }
  if (rootfsPrefix && entry.path.startsWith(rootfsPrefix)) {
    return true;
  }
  fail(`Archive inventory mismatch.\nUnexpected entry: ${entry.path}.`);
}

function assertOptionalGuestEntries(opts: {
  readonly entries: readonly TarEntry[];
  readonly byPath: ReadonlyMap<string, TarEntry>;
  readonly requiredPaths: ReadonlySet<string>;
  readonly recipe: VmmProviderRecipe;
}): void {
  const dir = opts.recipe.directory;
  const guest = opts.recipe.guest_contents;
  const allowedTemplates = guest
    ? new Set([
        `${dir}/${guest.storage_template}`,
        `${dir}/${guest.overlay_template}`,
      ])
    : new Set<string>();
  const rootfsDir = guest ? `${dir}/${guest.agent_rootfs}` : undefined;
  const rootfsPrefix = rootfsDir ? `${rootfsDir}/` : undefined;
  let hasRootfsChild = false;

  for (const entry of opts.entries) {
    if (opts.requiredPaths.has(entry.path)) {
      continue;
    }
    if (
      validateOptionalGuestEntry({
        entry,
        allowedTemplates,
        rootfsDir,
        rootfsPrefix,
      })
    ) {
      hasRootfsChild = true;
    }
  }

  if (hasRootfsChild && rootfsDir && !opts.byPath.has(rootfsDir)) {
    fail(
      `Archive inventory mismatch.\nMissing guest rootfs directory: ${rootfsDir}.`
    );
  }
}

function assertExactInventory(
  entries: readonly TarEntry[],
  recipe: VmmProviderRecipe
): Map<string, TarEntry> {
  const dir = recipe.directory;
  const requiredSpecs = [
    { path: dir, type: "directory" as const },
    { path: `${dir}/bin`, type: "directory" as const },
    { path: `${dir}/${recipe.contents.agent}`, type: "file" as const },
    { path: `${dir}/${recipe.contents.checksums}`, type: "file" as const },
    { path: `${dir}/lib`, type: "directory" as const },
    { path: `${dir}/${recipe.contents.libkrun}`, type: "file" as const },
    { path: `${dir}/${recipe.contents.libkrunfw}`, type: "file" as const },
    {
      path: `${dir}/${recipe.contents.libkrunfw_symlink}`,
      type: "symlink" as const,
      linkname: expectedLinkTarget(recipe),
    },
  ];

  const byPath = new Map(entries.map((entry) => [entry.path, entry]));
  if (byPath.size !== entries.length) {
    fail("Archive contains duplicate entry paths.");
  }

  const requiredPaths = new Set(requiredSpecs.map((spec) => spec.path));
  for (const spec of requiredSpecs) {
    assertRequiredEntry(byPath, spec);
  }
  assertOptionalGuestEntries({ entries, byPath, requiredPaths, recipe });
  return byPath;
}

function assertArchiveChecksums(
  byPath: ReadonlyMap<string, TarEntry>,
  recipe: VmmProviderRecipe
): Record<string, string> {
  const dir = recipe.directory;
  const checksumsPath = `${dir}/${recipe.contents.checksums}`;
  const checksumsEntry = byPath.get(checksumsPath);
  if (checksumsEntry?.type !== "file") {
    fail("Archive is missing checksums.txt.");
  }
  const parsedChecksums = parseChecksums(
    textDecoder.decode(checksumsEntry.data)
  );
  const regularFileRelPaths: string[] = [];
  for (const [fullPath, entry] of byPath) {
    if (entry.type !== "file" || fullPath === checksumsPath) {
      continue;
    }
    if (!fullPath.startsWith(`${dir}/`)) {
      fail(`Archive entry outside recipe directory: ${fullPath}.`);
    }
    regularFileRelPaths.push(fullPath.slice(dir.length + 1));
  }
  const expectedChecksumKeys = [
    ...regularFileRelPaths,
    recipe.contents.libkrunfw_symlink,
  ].sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));

  const parsedKeys = Object.keys(parsedChecksums).sort((a, b) =>
    Buffer.compare(Buffer.from(a), Buffer.from(b))
  );
  if (JSON.stringify(parsedKeys) !== JSON.stringify(expectedChecksumKeys)) {
    fail(
      `checksums.txt keys mismatch. Expected ${expectedChecksumKeys.length} entries, got ${parsedKeys.length}.`
    );
  }

  for (const relPath of regularFileRelPaths) {
    const entry = byPath.get(`${dir}/${relPath}`);
    if (entry?.type !== "file") {
      fail(`Missing archive file for checksum: ${relPath}.`);
    }
    const actualDigest = sha256(entry.data);
    if (parsedChecksums[relPath] !== actualDigest) {
      fail(
        `Checksum mismatch for ${relPath}: checksums.txt has ${parsedChecksums[relPath]}, actual ${actualDigest}.`
      );
    }
  }
  if (
    parsedChecksums[recipe.contents.libkrunfw_symlink] !==
    parsedChecksums[recipe.contents.libkrunfw]
  ) {
    fail(
      `Symlink checksum mismatch for ${recipe.contents.libkrunfw_symlink}: must equal ${recipe.contents.libkrunfw}.`
    );
  }
  return parsedChecksums;
}

/**
 * Verify a `hack-vmm` provider archive's gzip determinism, sorted tar layout,
 * absence of forbidden legacy entries, exact recipe inventory, and SHA-256
 * checksums.
 */
export function verifyVmmProviderArchive(
  options: VerifyVmmProviderArchiveOptions
): VmmProviderVerificationResult {
  const recipe = options.recipe ?? loadVmmRecipe();
  const archiveBytes = options.archiveBytes;

  assertDeterministicGzipHeader(archiveBytes);

  const archiveSha256 = sha256(archiveBytes);
  if (options.expectedSha256 && archiveSha256 !== options.expectedSha256) {
    fail(
      `Archive SHA-256 mismatch: expected ${options.expectedSha256}, got ${archiveSha256}.`
    );
  }

  const entries = readTar(gunzip(archiveBytes));
  // Strictly refuse any forbidden legacy entries first.
  assertNoForbiddenEntries(entries, recipe);
  const firstMtime = assertSortedUniformEntries(entries);
  const byPath = assertExactInventory(entries, recipe);
  const parsedChecksums = assertArchiveChecksums(byPath, recipe);

  return {
    archiveSha256,
    sizeBytes: archiveBytes.length,
    mtime: firstMtime,
    entries,
    checksums: parsedChecksums,
  };
}

function collectAgentRootfsEntries(opts: {
  readonly rootfsPath: string;
  readonly archiveRoot: string;
  readonly relPrefix: string;
  readonly mtime: number;
  readonly recipe: VmmProviderRecipe;
  readonly checksums: Record<string, string>;
}): TarEntry[] {
  const resolved = resolve(opts.rootfsPath);
  if (!existsSync(resolved)) {
    fail(`Missing agent-rootfs input directory: ${resolved}.`);
  }
  const rootStat = lstatSync(resolved);
  if (rootStat.isSymbolicLink() || !rootStat.isDirectory()) {
    fail(
      `agent-rootfs input must be a regular non-symlink directory: ${resolved}.`
    );
  }
  const collected: TarEntry[] = [
    {
      path: `${opts.archiveRoot}/${opts.relPrefix}`,
      type: "directory",
      mode: 0o755,
      mtime: opts.mtime,
      linkname: "",
      data: new Uint8Array(),
    },
  ];

  const walk = (hostDir: string, relDir: string): void => {
    const names = readdirSync(hostDir).sort((a, b) =>
      Buffer.compare(Buffer.from(a), Buffer.from(b))
    );
    for (const name of names) {
      const hostPath = join(hostDir, name);
      const relPath = `${relDir}/${name}`;
      const archivePath = `${opts.archiveRoot}/${relPath}`;
      if (isForbiddenLegacyPath(archivePath, opts.recipe)) {
        fail(`Refusing forbidden legacy entry in agent-rootfs: ${relPath}.`);
      }
      const st = lstatSync(hostPath);
      const mode = st.mode & 0o7777;
      if (st.isSymbolicLink()) {
        const linkname = readlinkSync(hostPath);
        if (isForbiddenLegacyPath(linkname, opts.recipe)) {
          fail(
            `Refusing forbidden legacy symlink target in agent-rootfs: ${relPath} -> ${linkname}.`
          );
        }
        collected.push({
          path: archivePath,
          type: "symlink",
          mode: 0o777,
          mtime: opts.mtime,
          linkname,
          data: new Uint8Array(),
        });
      } else if (st.isDirectory()) {
        collected.push({
          path: archivePath,
          type: "directory",
          mode,
          mtime: opts.mtime,
          linkname: "",
          data: new Uint8Array(),
        });
        walk(hostPath, relPath);
      } else if (st.isFile()) {
        const data = new Uint8Array(readFileSync(hostPath));
        opts.checksums[relPath] = sha256(data);
        collected.push({
          path: archivePath,
          type: "file",
          mode,
          mtime: opts.mtime,
          linkname: "",
          data,
        });
      } else {
        fail(
          `Unsupported special file in agent-rootfs (only regular files, directories, and symlinks are allowed): ${relPath}.`
        );
      }
    }
  };

  walk(resolved, opts.relPrefix);
  return collected;
}

function collectOptionalGuestEntries(opts: {
  readonly options: BuildVmmProviderArchiveOptions;
  readonly recipe: VmmProviderRecipe;
  readonly mtime: number;
  readonly checksums: Record<string, string>;
}): TarEntry[] {
  const { options, recipe, mtime, checksums } = opts;
  if (
    !(
      options.agentRootfsPath ||
      options.storageTemplatePath ||
      options.overlayTemplatePath
    )
  ) {
    return [];
  }
  const guest = recipe.guest_contents;
  if (!guest) {
    fail("Recipe does not declare guest_contents for optional guest inputs.");
  }
  const dir = recipe.directory;
  const guestEntries: TarEntry[] = [];
  const templateInputs: readonly [string | undefined, string, string][] = [
    [options.storageTemplatePath, "storage-template", guest.storage_template],
    [options.overlayTemplatePath, "overlay-template", guest.overlay_template],
  ];
  for (const [inputPath, label, relPath] of templateInputs) {
    if (!inputPath) {
      continue;
    }
    const bytes = readInputFile(inputPath, label, recipe);
    checksums[relPath] = sha256(bytes);
    guestEntries.push({
      path: `${dir}/${relPath}`,
      type: "file",
      mode: 0o644,
      mtime,
      linkname: "",
      data: bytes,
    });
  }
  if (options.agentRootfsPath) {
    guestEntries.push(
      ...collectAgentRootfsEntries({
        rootfsPath: options.agentRootfsPath,
        archiveRoot: dir,
        relPrefix: guest.agent_rootfs,
        mtime,
        recipe,
        checksums,
      })
    );
  }
  return guestEntries;
}

/**
 * Assemble (or build from source and assemble) Hack's deterministic standalone
 * `hack-vmm` provider archive, `<archive>.sha256`, `checksums.txt`, and
 * `build-info.json` (with zero host paths).
 */
export function buildVmmProviderArchive(
  options: BuildVmmProviderArchiveOptions
): VmmProviderBuildResult {
  const outDir = resolve(options.outDir);
  if (existsSync(outDir)) {
    fail(`${outDir} exists; pass a new directory.`);
  }
  const recipe = loadVmmRecipe(options.recipePath);
  const mtime = options.mtime ?? recipe.mtime;
  if (!Number.isSafeInteger(mtime) || mtime <= 0) {
    fail("mtime must be a positive integer Unix timestamp.");
  }

  const mode: "staged" | "source" =
    options.libkrunPath && options.agentPath ? "staged" : "source";

  mkdirSync(outDir, { recursive: true, mode: 0o700 });

  let resolvedLibkrunPath = options.libkrunPath;
  let resolvedAgentPath = options.agentPath;

  if (mode === "source") {
    if (process.platform !== "darwin" || process.arch !== "arm64") {
      fail(
        "Full source build mode requires Apple Silicon macOS (pass --libkrun, --libkrunfw, and --agent for staged assembly)."
      );
    }
    const workDir = join(outDir, "work");
    mkdirSync(workDir, { recursive: true, mode: 0o700 });
    if (!resolvedLibkrunPath) {
      const sourceDir = join(workDir, "libkrun");
      checkoutLibkrun(
        recipe,
        options.libkrunRepository ?? recipe.libkrun.repository,
        sourceDir
      );
      resolvedLibkrunPath = buildLibkrunFromSource(recipe, workDir, sourceDir);
    }
    if (!resolvedAgentPath) {
      resolvedAgentPath = buildAgentFromSource(recipe, workDir);
    }
  }

  if (!resolvedLibkrunPath) {
    fail("Missing libkrun input path.");
  }
  if (!resolvedAgentPath) {
    fail("Missing hack-vm-agent input path.");
  }

  const libkrunBytes = readInputFile(resolvedLibkrunPath, "libkrun", recipe);
  const libkrunfwBytes = readInputFile(
    options.libkrunfwPath,
    "libkrunfw",
    recipe
  );
  const agentBytes = readInputFile(resolvedAgentPath, "hack-vm-agent", recipe);

  const libkrunSha = sha256(libkrunBytes);
  const libkrunfwSha = sha256(libkrunfwBytes);
  const agentSha = sha256(agentBytes);

  const checksums: Record<string, string> = {
    [recipe.contents.agent]: agentSha,
    [recipe.contents.libkrun]: libkrunSha,
    [recipe.contents.libkrunfw]: libkrunfwSha,
    [recipe.contents.libkrunfw_symlink]: libkrunfwSha,
  };

  const dir = recipe.directory;
  const guestEntries = collectOptionalGuestEntries({
    options,
    recipe,
    mtime,
    checksums,
  });

  const checksumsText = formatChecksums(checksums);
  const checksumsBytes = textEncoder.encode(checksumsText);

  const entries: TarEntry[] = [
    {
      path: dir,
      type: "directory",
      mode: 0o755,
      mtime,
      linkname: "",
      data: new Uint8Array(),
    },
    {
      path: `${dir}/bin`,
      type: "directory",
      mode: 0o755,
      mtime,
      linkname: "",
      data: new Uint8Array(),
    },
    {
      path: `${dir}/${recipe.contents.agent}`,
      type: "file",
      mode: 0o755,
      mtime,
      linkname: "",
      data: agentBytes,
    },
    {
      path: `${dir}/${recipe.contents.checksums}`,
      type: "file",
      mode: 0o644,
      mtime,
      linkname: "",
      data: checksumsBytes,
    },
    {
      path: `${dir}/lib`,
      type: "directory",
      mode: 0o755,
      mtime,
      linkname: "",
      data: new Uint8Array(),
    },
    {
      path: `${dir}/${recipe.contents.libkrun}`,
      type: "file",
      mode: 0o755,
      mtime,
      linkname: "",
      data: libkrunBytes,
    },
    {
      path: `${dir}/${recipe.contents.libkrunfw}`,
      type: "file",
      mode: 0o755,
      mtime,
      linkname: "",
      data: libkrunfwBytes,
    },
    {
      path: `${dir}/${recipe.contents.libkrunfw_symlink}`,
      type: "symlink",
      mode: 0o777,
      mtime,
      linkname: expectedLinkTarget(recipe),
      data: new Uint8Array(),
    },
    ...guestEntries,
  ];

  assertNoForbiddenEntries(entries, recipe);

  const archiveBytes = deterministicGzip(writeTar(entries, mtime));
  const archiveSha256 = sha256(archiveBytes);

  // Self-verify the serialized archive before publishing outputs.
  verifyVmmProviderArchive({
    archiveBytes,
    recipe,
    expectedSha256: archiveSha256,
  });

  const archivePath = join(outDir, recipe.asset);
  const sha256Path = join(outDir, `${recipe.asset}.sha256`);
  const checksumsPath = join(outDir, recipe.contents.checksums);
  const buildInfoPath = join(outDir, "build-info.json");

  writeFileSync(archivePath, archiveBytes, { mode: 0o644 });
  writeFileSync(sha256Path, `${archiveSha256}  ${recipe.asset}\n`, {
    mode: 0o644,
  });
  writeFileSync(checksumsPath, checksumsText, { mode: 0o644 });

  const patchDigests = recipe.libkrun.patches.map((patch) => {
    const patchPath = join(PATCHES_DIR, patch);
    if (!(existsSync(patchPath) && lstatSync(patchPath).isFile())) {
      fail(`Missing libkrun patch file: ${patch}.`);
    }
    return {
      file: patch,
      sha256: sha256(new Uint8Array(readFileSync(patchPath))),
    };
  });

  const buildInfo: VmmProviderBuildInfo = {
    schema: "hack.vmm-provider-build-info/v1",
    version: recipe.version,
    platform: recipe.platform,
    directory: recipe.directory,
    asset: recipe.asset,
    release_tag: recipe.release_tag,
    mode,
    archive_sha256: archiveSha256,
    size_bytes: archiveBytes.length,
    mtime,
    files: checksums,
    libkrun: {
      commit: recipe.libkrun.commit,
      patches: patchDigests,
    },
    agent: recipe.agent,
    toolchain: collectToolchainInfo(recipe, mode),
  };

  const buildInfoJson = `${JSON.stringify(buildInfo, null, 2)}\n`;
  assertNoHostPaths(buildInfoJson, [
    outDir,
    ROOT,
    process.env.HOME,
    resolve(resolvedLibkrunPath),
    resolve(options.libkrunfwPath),
    resolve(resolvedAgentPath),
    options.agentRootfsPath ? resolve(options.agentRootfsPath) : undefined,
    options.storageTemplatePath
      ? resolve(options.storageTemplatePath)
      : undefined,
    options.overlayTemplatePath
      ? resolve(options.overlayTemplatePath)
      : undefined,
  ]);
  writeFileSync(buildInfoPath, buildInfoJson, { mode: 0o644 });

  return {
    archivePath,
    sha256Path,
    checksumsPath,
    buildInfoPath,
    archiveSha256,
    sizeBytes: archiveBytes.length,
    checksums,
    buildInfo,
  };
}

interface CliArgs {
  readonly out?: string;
  readonly libkrun?: string;
  readonly libkrunfw?: string;
  readonly agent?: string;
  readonly agentRootfs?: string;
  readonly storageTemplate?: string;
  readonly overlayTemplate?: string;
  readonly libkrunRepository?: string;
  readonly recipe?: string;
  readonly mtime?: number;
  readonly verify?: string;
  readonly expectedSha256?: string;
}

const PATH_FLAGS: Readonly<Record<string, keyof CliArgs>> = {
  "--out": "out",
  "--libkrun": "libkrun",
  "--libkrunfw": "libkrunfw",
  "--agent": "agent",
  "--agent-rootfs": "agentRootfs",
  "--storage-template": "storageTemplate",
  "--overlay-template": "overlayTemplate",
  "--recipe": "recipe",
  "--verify": "verify",
};

function parsePositiveInt(raw: string, flag: string): number {
  const parsed = Number.parseInt(raw, 10);
  if (!Number.isSafeInteger(parsed) || parsed <= 0) {
    fail(`${flag} must be a positive integer Unix timestamp.`);
  }
  return parsed;
}

function parseSha256Hex(raw: string, flag: string): string {
  if (!SHA256_HEX.test(raw)) {
    fail(`${flag} must be a 64-character lowercase hex SHA-256.`);
  }
  return raw;
}

function parseArgs(argv: readonly string[]): CliArgs {
  const args: Record<string, string | number | undefined> = {};

  for (let index = 0; index < argv.length; index++) {
    const flag = argv[index] ?? "";
    const value = argv[++index] ?? fail(`${flag} requires a value.`);
    const pathKey = PATH_FLAGS[flag];
    if (pathKey) {
      args[pathKey] = resolve(value);
    } else if (flag === "--libkrun-repository") {
      args.libkrunRepository = value;
    } else if (flag === "--mtime") {
      args.mtime = parsePositiveInt(value, flag);
    } else if (flag === "--expected-sha256") {
      args.expectedSha256 = parseSha256Hex(value, flag);
    } else {
      fail(`Unknown argument: ${flag}.`);
    }
  }
  return args as CliArgs;
}

function main(argv: readonly string[]): number {
  const args = parseArgs(argv);
  if (args.verify) {
    const recipe = loadVmmRecipe(args.recipe);
    const bytes = new Uint8Array(readFileSync(args.verify));
    const verified = verifyVmmProviderArchive({
      archiveBytes: bytes,
      recipe,
      expectedSha256: args.expectedSha256,
    });
    console.log(
      `Verified ${recipe.asset}: ${verified.archiveSha256} (${verified.sizeBytes} bytes)`
    );
    return 0;
  }

  if (!args.out) {
    fail("--out DIR is required.");
  }
  if (!args.libkrunfw) {
    fail("--libkrunfw PATH is required.");
  }

  const result = buildVmmProviderArchive({
    outDir: args.out,
    recipePath: args.recipe,
    libkrunPath: args.libkrun,
    libkrunfwPath: args.libkrunfw,
    agentPath: args.agent,
    agentRootfsPath: args.agentRootfs,
    storageTemplatePath: args.storageTemplate,
    overlayTemplatePath: args.overlayTemplate,
    libkrunRepository: args.libkrunRepository,
    mtime: args.mtime,
  });
  console.log(
    `${result.archiveSha256}  ${result.buildInfo.asset} (${result.sizeBytes} bytes)`
  );
  return 0;
}

if (import.meta.main) {
  try {
    process.exit(main(Bun.argv.slice(2)));
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  }
}
