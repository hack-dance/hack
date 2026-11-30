#!/usr/bin/env bun
/**
 * Build Hack's SmolVM provider archive (HACK-2766) from the official upstream release and
 * the libkrun patches committed under `packages/runtime-core/provider-patches/`.
 *
 * The archive is the official `smolvm-<upstream>-darwin-arm64.tar.gz` with exactly two
 * files changed: `lib/libkrun.dylib`, rebuilt from the libkrun commit that upstream
 * release ships plus the committed patches, and `checksums.txt`, whose line for that
 * library is updated. Every other entry keeps its upstream bytes, type, mode and link
 * target; `smolvm-bin` and its signature are untouched.
 *
 * Steps: verify the upstream archive against `provider-pins.json` (`smolvm.upstream`);
 * fetch libkrun at the pinned commit and apply the patches; build the library with the
 * pinned Rust toolchain; set its install name to upstream's, ad-hoc sign it and check that
 * it exports every `krun_*` symbol the upstream library exports; then write the archive
 * deterministically: entries sorted by path, owner `root:root` (0:0), every mtime set to
 * the newest upstream mtime, no extended attributes, gzip without a name or timestamp. The
 * same inputs (upstream archive, libkrun commit, patches, Rust and Xcode versions) give the
 * same SHA-256. Build paths are remapped, so the library holds no path of the build host.
 *
 * Usage:
 *   bun scripts/build-provider-archive.ts --out DIR [--upstream-archive FILE]
 *     [--libkrun-repository URL_OR_PATH] [--check]
 *
 * `--out` must not exist. It receives the archive, `<archive>.sha256` and `build-info.json`
 * (inputs, toolchain versions and the digest; no host paths) plus a `work/` directory.
 * `--upstream-archive` uses a local copy of the official archive instead of downloading
 * it; it is verified the same way. `--libkrun-repository` fetches the pinned commit from
 * another clone. `--check` exits 1 unless the digest and size equal the pin in
 * `provider-pins.json` (`smolvm.archive_sha256`, `smolvm.size_bytes`).
 *
 * Requirements: Apple Silicon macOS, Xcode command line tools, rustup with the pinned
 * toolchain and its musl target (`rustup toolchain install <rust> --target <musl_target>`).
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const PATCHES = join(ROOT, "packages/runtime-core/provider-patches");
const RECIPE_PATH = join(PATCHES, "smolvm.json");
const PINS_PATH = join(ROOT, "packages/runtime-core/provider-pins.json");
const MAX_UPSTREAM_BYTES = 128 * 1024 * 1024;
const BLOCK = 512;

export interface Recipe {
  schema: "hack.provider-build/v1";
  version: string;
  platform: string;
  directory: string;
  asset: string;
  release_tag: string;
  replaced_files: string[];
  libkrun: {
    repository: string;
    commit: string;
    patches: string[];
    cargo_features: string[];
    install_name: string;
    macos_deployment_target: string;
  };
  toolchain: { rust: string; musl_target: string; xcode: string };
}

export interface UpstreamPin {
  version: string;
  url: string;
  archive_sha256: string;
  size_bytes: number;
}

/** One tar entry; only the three types the upstream archive uses. */
export interface TarEntry {
  path: string;
  type: "file" | "directory" | "symlink";
  mode: number;
  mtime: number;
  linkname: string;
  data: Uint8Array;
}

function fail(message: string): never {
  throw new Error(message);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function sha256(data: Uint8Array): string {
  return createHash("sha256").update(data).digest("hex");
}

export function readRecipe(path = RECIPE_PATH): Recipe {
  const value: unknown = JSON.parse(readFileSync(path, "utf8"));
  if (!isRecord(value) || value.schema !== "hack.provider-build/v1") {
    fail("Unsupported provider build recipe.");
  }
  return value as unknown as Recipe;
}

export function readUpstreamPin(path = PINS_PATH): UpstreamPin {
  const pins: unknown = JSON.parse(readFileSync(path, "utf8"));
  const upstream =
    isRecord(pins) && isRecord(pins.smolvm) ? pins.smolvm.upstream : undefined;
  if (
    !(
      isRecord(upstream) &&
      typeof upstream.version === "string" &&
      typeof upstream.url === "string" &&
      typeof upstream.archive_sha256 === "string" &&
      /^[a-f0-9]{64}$/.test(upstream.archive_sha256) &&
      typeof upstream.size_bytes === "number" &&
      Number.isSafeInteger(upstream.size_bytes)
    )
  ) {
    fail("provider-pins.json has no valid smolvm.upstream pin.");
  }
  return upstream as unknown as UpstreamPin;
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

// ---------------------------------------------------------------------------------------
// tar: a reader for the formats the upstream archive may use and a deterministic writer.

function field(header: Uint8Array, offset: number, length: number): string {
  const bytes = header.subarray(offset, offset + length);
  const end = bytes.indexOf(0);
  return new TextDecoder().decode(end === -1 ? bytes : bytes.subarray(0, end));
}

function octal(header: Uint8Array, offset: number, length: number): number {
  if ((header[offset] ?? 0) & 0x80) {
    fail("Base-256 tar numbers are not supported.");
  }
  const text = field(header, offset, length).trim();
  return text === "" ? 0 : Number.parseInt(text, 8);
}

function paxRecords(data: Uint8Array): Map<string, string> {
  const records = new Map<string, string>();
  const text = new TextDecoder().decode(data);
  let index = 0;
  while (index < text.length) {
    const space = text.indexOf(" ", index);
    const length = Number.parseInt(text.slice(index, space), 10);
    if (!(space > index && length > 0)) {
      fail("Malformed pax header.");
    }
    const record = text.slice(space + 1, index + length - 1);
    const equals = record.indexOf("=");
    records.set(record.slice(0, equals), record.slice(equals + 1));
    index += length;
  }
  return records;
}

const KINDS: Readonly<Record<string, TarEntry["type"]>> = {
  "0": "file",
  "\0": "file",
  "5": "directory",
  "2": "symlink",
};

function checkedPath(raw: string): string {
  const path = raw.replace(/\/+$/, "");
  if (path === "" || path.startsWith("/") || path.split("/").includes("..")) {
    fail(`Unsafe tar path ${JSON.stringify(raw)}.`);
  }
  return path;
}

/** Names carried by pax (`x`) or GNU (`L`, `K`) headers for the next entry. */
interface Extended {
  path?: string;
  linkpath?: string;
}

function extend(type: string, data: Uint8Array, extended: Extended): boolean {
  if (type === "x") {
    const records = paxRecords(data);
    extended.path = records.get("path") ?? extended.path;
    extended.linkpath = records.get("linkpath") ?? extended.linkpath;
    return true;
  }
  if (type === "L" || type === "K") {
    const value = new TextDecoder().decode(data).replace(/\0+$/, "");
    if (type === "L") {
      extended.path = value;
    } else {
      extended.linkpath = value;
    }
    return true;
  }
  return false;
}

/** Parse an uncompressed tar stream. Hard links, devices and global headers refuse. */
export function readTar(tar: Uint8Array): TarEntry[] {
  const entries: TarEntry[] = [];
  let offset = 0;
  let extended: Extended = {};
  while (offset + BLOCK <= tar.length) {
    const header = tar.subarray(offset, offset + BLOCK);
    if (header.every((byte) => byte === 0)) {
      break;
    }
    const size = octal(header, 124, 12);
    const type = String.fromCharCode(header[156] ?? 0);
    const data = tar.subarray(offset + BLOCK, offset + BLOCK + size);
    offset += BLOCK + Math.ceil(size / BLOCK) * BLOCK;
    if (extend(type, data, extended)) {
      continue;
    }
    const kind =
      KINDS[type] ??
      fail(`Unsupported tar entry type ${JSON.stringify(type)}.`);
    const prefix = field(header, 345, 155);
    const name = field(header, 0, 100);
    const path = checkedPath(
      extended.path ?? (prefix ? `${prefix}/${name}` : name)
    );
    const linkname = extended.linkpath ?? field(header, 157, 100);
    extended = {};
    entries.push({
      path,
      type: kind,
      mode: octal(header, 100, 8) & 0o7777,
      mtime: octal(header, 136, 12),
      linkname: kind === "symlink" ? linkname : "",
      data: kind === "file" ? data.slice() : new Uint8Array(),
    });
  }
  return entries;
}

const encoder = new TextEncoder();

function put(
  header: Uint8Array,
  offset: number,
  length: number,
  text: string
): void {
  const bytes = encoder.encode(text);
  if (bytes.length > length) {
    fail(`tar field overflow: ${text}`);
  }
  header.set(bytes, offset);
}

function putOctal(
  header: Uint8Array,
  offset: number,
  length: number,
  value: number
): void {
  put(
    header,
    offset,
    length,
    `${value.toString(8).padStart(length - 1, "0")}\0`
  );
}

function splitPath(path: string): { name: string; prefix: string } | undefined {
  if (encoder.encode(path).length <= 100) {
    return { name: path, prefix: "" };
  }
  for (
    let index = path.indexOf("/");
    index !== -1;
    index = path.indexOf("/", index + 1)
  ) {
    const prefix = path.slice(0, index);
    const name = path.slice(index + 1);
    if (
      encoder.encode(prefix).length <= 155 &&
      encoder.encode(name).length <= 100
    ) {
      return { name, prefix };
    }
  }
  return;
}

function header(opts: {
  name: string;
  prefix: string;
  mode: number;
  size: number;
  mtime: number;
  type: string;
  linkname: string;
}): Uint8Array {
  const block = new Uint8Array(BLOCK);
  put(block, 0, 100, opts.name);
  putOctal(block, 100, 8, opts.mode);
  putOctal(block, 108, 8, 0);
  putOctal(block, 116, 8, 0);
  putOctal(block, 124, 12, opts.size);
  putOctal(block, 136, 12, opts.mtime);
  block.fill(0x20, 148, 156);
  put(block, 156, 1, opts.type);
  put(block, 157, 100, opts.linkname);
  put(block, 257, 6, "ustar\0");
  put(block, 263, 2, "00");
  put(block, 265, 32, "root");
  put(block, 297, 32, "root");
  putOctal(block, 329, 8, 0);
  putOctal(block, 337, 8, 0);
  put(block, 345, 155, opts.prefix);
  const sum = block.reduce((total, byte) => total + byte, 0);
  put(block, 148, 8, `${sum.toString(8).padStart(6, "0")}\0 `);
  return block;
}

function paxRecord(key: string, value: string): string {
  const body = ` ${key}=${value}\n`;
  let length = encoder.encode(body).length;
  length += String(length).length;
  if (String(length).length !== String(length - String(length).length).length) {
    length += 1;
  }
  return `${length}${body}`;
}

function padded(data: Uint8Array): Uint8Array[] {
  const rest = data.length % BLOCK;
  return rest === 0 ? [data] : [data, new Uint8Array(BLOCK - rest)];
}

const TYPE_FLAGS: Readonly<Record<TarEntry["type"], string>> = {
  file: "0",
  directory: "5",
  symlink: "2",
};

function fits(text: string, length: number): boolean {
  return encoder.encode(text).length <= length;
}

/** One entry's blocks: a pax header first when its path or link target is too long. */
function entryBlocks(entry: TarEntry, mtime: number): Uint8Array[] {
  const path = entry.type === "directory" ? `${entry.path}/` : entry.path;
  const split = splitPath(path);
  const longLink = !fits(entry.linkname, 100);
  const records = `${split ? "" : paxRecord("path", path)}${longLink ? paxRecord("linkpath", entry.linkname) : ""}`;
  const blocks: Uint8Array[] = [];
  if (records) {
    const data = encoder.encode(records);
    blocks.push(
      header({
        name: "././@PaxHeader",
        prefix: "",
        mode: 0o644,
        size: data.length,
        mtime,
        type: "x",
        linkname: "",
      }),
      ...padded(data)
    );
  }
  const names = split ?? { name: path.slice(-100), prefix: "" };
  const data = entry.type === "file" ? entry.data : new Uint8Array();
  blocks.push(
    header({
      ...names,
      mode: entry.mode,
      size: data.length,
      mtime,
      type: TYPE_FLAGS[entry.type],
      linkname: longLink ? "" : entry.linkname,
    })
  );
  if (data.length > 0) {
    blocks.push(...padded(data));
  }
  return blocks;
}

/**
 * Serialize `entries` deterministically: sorted by path bytes, POSIX ustar headers (a pax
 * `path`/`linkpath` record only when a name does not fit), owner root:root (0:0), `mtime`
 * for every entry and no other metadata.
 */
export function writeTar(
  entries: readonly TarEntry[],
  mtime: number
): Uint8Array {
  const sorted = [...entries].sort((a, b) =>
    Buffer.compare(Buffer.from(a.path), Buffer.from(b.path))
  );
  return Buffer.concat([
    ...sorted.flatMap((entry) => entryBlocks(entry, mtime)),
    new Uint8Array(BLOCK * 2),
  ]);
}

/** gzip with no file name and a zero timestamp, the equivalent of `gzip -n -9`. */
export function deterministicGzip(data: Uint8Array): Uint8Array {
  const gz = Bun.gzipSync(new Uint8Array(data), { level: 9 });
  if (
    gz[0] !== 0x1f ||
    gz[1] !== 0x8b ||
    gz[3] !== 0 ||
    gz.subarray(4, 8).some(Boolean)
  ) {
    fail("gzip header carries a name, flags or a timestamp.");
  }
  return gz;
}

/** The upstream `checksums.txt` with the line for `file` set to `digest`. */
export function replaceChecksum(
  text: string,
  file: string,
  digest: string
): string {
  let replaced = 0;
  const lines = text.split("\n").map((line) => {
    const match = /^([a-f0-9]{64})( +)(\S.*)$/.exec(line);
    if (match && match[3] === file) {
      replaced += 1;
      return `${digest}${match[2]}${file}`;
    }
    return line;
  });
  if (replaced !== 1) {
    fail(`checksums.txt lists ${file} ${replaced} times; expected once.`);
  }
  return lines.join("\n");
}

/** Decompress a gzip stream. */
export function gunzip(data: Uint8Array): Uint8Array {
  return Bun.gunzipSync(new Uint8Array(data));
}

// ---------------------------------------------------------------------------------------

interface Options {
  out: string;
  upstreamArchive?: string;
  libkrunRepository?: string;
  check: boolean;
}

function parseArgs(argv: readonly string[]): Options {
  const options: Partial<Options> = { check: false };
  for (let index = 0; index < argv.length; index++) {
    const arg = argv[index];
    const value = () => argv[++index] ?? fail(`${arg} needs a value.`);
    if (arg === "--out") {
      options.out = resolve(value());
    } else if (arg === "--upstream-archive") {
      options.upstreamArchive = resolve(value());
    } else if (arg === "--libkrun-repository") {
      options.libkrunRepository = value();
    } else if (arg === "--check") {
      options.check = true;
    } else {
      fail(`Unknown argument ${arg}.`);
    }
  }
  if (!options.out) {
    fail("--out DIR is required.");
  }
  return options as Options;
}

async function upstreamArchive(
  options: Options,
  pin: UpstreamPin,
  destination: string
): Promise<Uint8Array> {
  if (options.upstreamArchive) {
    copyFileSync(options.upstreamArchive, destination);
  } else {
    const response = await fetch(pin.url, { redirect: "follow" });
    if (!response.ok) {
      fail(`Upstream archive download failed: HTTP ${response.status}.`);
    }
    const body = new Uint8Array(await response.arrayBuffer());
    if (body.length > MAX_UPSTREAM_BYTES) {
      fail("Upstream archive exceeds its size bound.");
    }
    writeFileSync(destination, body, { mode: 0o600 });
  }
  const bytes = new Uint8Array(readFileSync(destination));
  if (bytes.length !== pin.size_bytes || sha256(bytes) !== pin.archive_sha256) {
    fail(
      `Upstream archive does not match its pin (${bytes.length} bytes, SHA-256 ${sha256(bytes)}).`
    );
  }
  return bytes;
}

function checkoutLibkrun(
  recipe: Recipe,
  source: string,
  directory: string
): void {
  const git = (args: string[]) => run("git", ["-C", directory, ...args]);
  mkdirSync(directory);
  run("git", ["init", "-q", directory]);
  // A local clone serves an unadvertised commit only with allowAnySHA1InWant.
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
    git(["apply", "--check", join(PATCHES, patch)]);
    git(["apply", join(PATCHES, patch)]);
  }
}

function toolchainInfo(env: NodeJS.ProcessEnv): Record<string, string> {
  const line = (command: string, args: string[]) =>
    run(command, args, { env, capture: true }).trim().split("\n")[0] ?? "";
  const ld = spawnSync("ld", ["-v"], { env, encoding: "utf8" });
  return {
    rustc: line("rustc", ["--version"]),
    cargo: line("cargo", ["--version"]),
    xcode: run("xcodebuild", ["-version"], { env, capture: true })
      .trim()
      .replace(/\n/g, " "),
    sdk: line("xcrun", ["--sdk", "macosx", "--show-sdk-version"]),
    ld: (ld.stderr ?? "").trim().split("\n")[0] ?? "",
    clang: line("clang", ["--version"]),
    bun: Bun.version,
  };
}

function buildLibrary(recipe: Recipe, work: string, source: string): string {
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
  const remap = `--remap-path-prefix=${work}=/build`;
  Object.assign(env, {
    CARGO_HOME: join(work, "cargo-home"),
    PATH: `${join(sysroot, "lib/rustlib", host, "bin/gcc-ld")}:${process.env.PATH ?? ""}`,
    MACOSX_DEPLOYMENT_TARGET: recipe.libkrun.macos_deployment_target,
    // The same cross-linker settings libkrun's Makefile exports for the guest init.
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
    { cwd: source, env }
  );
  const library = join(work, "libkrun.dylib");
  copyFileSync(join(source, "target/release/libkrun.dylib"), library);
  run("install_name_tool", ["-id", recipe.libkrun.install_name, library], {
    env,
  });
  run("codesign", ["--force", "--sign", "-", library], { env });
  run("codesign", ["--verify", "--strict", library], { env });
  const signature = spawnSync("codesign", ["-dv", library], {
    env,
    encoding: "utf8",
  });
  if (!/Signature=adhoc/.test(signature.stderr ?? "")) {
    fail("Rebuilt libkrun.dylib is not ad-hoc signed.");
  }
  const contents = readFileSync(library);
  for (const path of [work, process.env.HOME ?? "/nonexistent-home"]) {
    if (contents.includes(Buffer.from(path))) {
      fail(`Rebuilt libkrun.dylib contains the build path ${path}.`);
    }
  }
  return library;
}

function exportedKrunSymbols(library: string): Set<string> {
  return new Set(
    run("nm", ["-gU", library], { capture: true })
      .split("\n")
      .map((line) => line.trim().split(/\s+/).at(-1) ?? "")
      .filter((symbol) => symbol.startsWith("_krun_"))
  );
}

async function main(argv: readonly string[]): Promise<number> {
  if (process.platform !== "darwin" || process.arch !== "arm64") {
    fail("The provider archive builds only on Apple Silicon macOS.");
  }
  const options = parseArgs(argv);
  if (existsSync(options.out)) {
    fail(`${options.out} exists; pass a new directory.`);
  }
  const recipe = readRecipe();
  const upstream = readUpstreamPin();
  const work = join(options.out, "work");
  mkdirSync(work, { recursive: true, mode: 0o700 });

  const upstreamBytes = await upstreamArchive(
    options,
    upstream,
    join(work, "upstream.tar.gz")
  );
  const source = join(work, "libkrun");
  checkoutLibkrun(
    recipe,
    options.libkrunRepository ?? recipe.libkrun.repository,
    source
  );
  const library = buildLibrary(recipe, work, source);

  const entries = readTar(gunzip(upstreamBytes));
  const byPath = new Map(entries.map((entry) => [entry.path, entry]));
  const [libraryName, checksumsName] = recipe.replaced_files as [
    string,
    string,
  ];
  const libraryEntry = byPath.get(`${recipe.directory}/${libraryName}`);
  const checksumsEntry = byPath.get(`${recipe.directory}/${checksumsName}`);
  if (libraryEntry?.type !== "file" || checksumsEntry?.type !== "file") {
    fail("Upstream archive lacks the files the recipe replaces.");
  }
  const upstreamLibrary = join(work, "upstream-libkrun.dylib");
  writeFileSync(upstreamLibrary, libraryEntry.data);
  const missing = [...exportedKrunSymbols(upstreamLibrary)].filter(
    (symbol) => !exportedKrunSymbols(library).has(symbol)
  );
  if (missing.length > 0) {
    fail(
      `Rebuilt libkrun.dylib lacks upstream exports: ${missing.join(", ")}.`
    );
  }
  const rebuilt = new Uint8Array(readFileSync(library));
  const rebuiltDigest = sha256(rebuilt);
  libraryEntry.data = rebuilt;
  checksumsEntry.data = encoder.encode(
    replaceChecksum(
      new TextDecoder().decode(checksumsEntry.data),
      libraryName,
      rebuiltDigest
    )
  );
  const mtime = Math.max(...entries.map((entry) => entry.mtime));
  const archive = deterministicGzip(writeTar(entries, mtime));
  const digest = sha256(archive);

  // Read the result back: same entries, only the two replaced files differ.
  const reread = readTar(gunzip(archive));
  const original = readTar(gunzip(upstreamBytes));
  const changed = original.filter((entry) => {
    const other = reread.find((candidate) => candidate.path === entry.path);
    return (
      !other ||
      other.type !== entry.type ||
      other.mode !== entry.mode ||
      other.linkname !== entry.linkname ||
      sha256(other.data) !== sha256(entry.data)
    );
  });
  const expected = recipe.replaced_files
    .map((file) => `${recipe.directory}/${file}`)
    .sort();
  if (
    reread.length !== original.length ||
    JSON.stringify(changed.map((entry) => entry.path).sort()) !==
      JSON.stringify(expected)
  ) {
    fail(
      `Rebuilt archive differs from upstream beyond ${expected.join(", ")}.`
    );
  }
  const extracted = join(work, "verify");
  mkdirSync(extracted);
  const archivePath = join(options.out, recipe.asset);
  writeFileSync(archivePath, archive, { mode: 0o644 });
  run("/usr/bin/tar", ["-xzf", archivePath, "-C", extracted]);
  run("/usr/bin/codesign", [
    "--verify",
    "--strict",
    join(extracted, recipe.directory, "smolvm-bin"),
  ]);

  writeFileSync(
    join(options.out, `${recipe.asset}.sha256`),
    `${digest}  ${recipe.asset}\n`
  );
  const info = {
    schema: "hack.provider-build-info/v1",
    version: recipe.version,
    asset: recipe.asset,
    archive_sha256: digest,
    size_bytes: archive.length,
    libkrun_dylib_sha256: rebuiltDigest,
    upstream: {
      version: upstream.version,
      archive_sha256: upstream.archive_sha256,
    },
    libkrun: {
      commit: recipe.libkrun.commit,
      patches: recipe.libkrun.patches.map((patch) => ({
        file: patch,
        sha256: sha256(readFileSync(join(PATCHES, patch))),
      })),
    },
    mtime,
    toolchain: toolchainInfo({
      ...process.env,
      RUSTUP_TOOLCHAIN: recipe.toolchain.rust,
    }),
  };
  writeFileSync(
    join(options.out, "build-info.json"),
    `${JSON.stringify(info, null, 2)}\n`
  );
  console.log(`${digest}  ${recipe.asset} (${archive.length} bytes)`);

  if (options.check) {
    const pins = JSON.parse(readFileSync(PINS_PATH, "utf8")) as {
      smolvm: { archive_sha256: string; size_bytes: number };
    };
    if (
      pins.smolvm.archive_sha256 !== digest ||
      pins.smolvm.size_bytes !== archive.length
    ) {
      console.error(
        `Pin mismatch: provider-pins.json has ${pins.smolvm.archive_sha256} (${pins.smolvm.size_bytes} bytes).`
      );
      return 1;
    }
    console.log("Digest and size equal the pin in provider-pins.json.");
  }
  return 0;
}

if (import.meta.main) {
  try {
    process.exit(await main(Bun.argv.slice(2)));
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  }
}
