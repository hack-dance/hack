import { createHash } from "node:crypto";
import { lstat, mkdir, readdir } from "node:fs/promises";
import { dirname, posix, resolve } from "node:path";

import { isRecord } from "../src/lib/guards.ts";

const DOS_TIME = 0; // 00:00:00
const DOS_DATE = 0x00_21; // 1980-01-01
const UTF8_FLAG = 0x08_00;
const LOCAL_FILE_HEADER_SIG = 0x04_03_4b_50;
const CENTRAL_DIR_HEADER_SIG = 0x02_01_4b_50;
const EOCD_SIG = 0x06_05_4b_50;

const PORTABLE_SCHEMA_URL =
  "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json";

/** Client-specific overlay folders excluded from the OpenAI submission ZIP. */
const SKIPPED_TOP_LEVEL_DIRS = new Set([
  ".claude-plugin",
  ".codex-plugin",
  ".cursor-plugin",
]);

/** Claude-only assets excluded from the OpenAI submission ZIP. */
const SKIPPED_RELATIVE_FILES = new Set(["assets/icon.png"]);

/** Exact non-skill files allowed in the OpenAI submission ZIP. */
const ALLOWED_ROOT_FILES = new Set([
  "plugin.json",
  "README.md",
  "assets/logo.svg",
  "assets/logo-dark.svg",
]);

const ALLOWED_SKILL_FILE_PATTERN =
  /^skills\/[a-z0-9-]+\/(?:SKILL\.md|agents\/openai\.yaml|references\/[a-z0-9-]+\.md)$/;

const DISALLOWED_ROOT_KEYS = [
  "mcpServers",
  "hooks",
  "rules",
  "apps",
  "skills",
  "review",
] as const;

const DISALLOWED_OPENAI_KEYS = [
  "review",
  "hooks",
  "apps",
  "mcpServers",
] as const;

const MANIFEST_ASSET_KEYS = [
  "logo",
  "logoDark",
  "composerIcon",
  "composerIconDark",
] as const;

export interface ZipEntry {
  readonly path: string;
  readonly data: Uint8Array<ArrayBuffer>;
}

export interface BuiltOpenAiPluginZip {
  readonly outPath: string;
  readonly version: string;
  readonly sha256: string;
  readonly bytes: number;
  readonly entries: readonly string[];
}

/** Deterministic ZIP writer (sorted paths, fixed 1980-01-01 DOS timestamps, UTF-8). */
export function createDeterministicZip(
  entries: readonly ZipEntry[]
): Uint8Array<ArrayBuffer> {
  const sorted = [...entries].sort((a, b) =>
    a.path < b.path ? -1 : a.path > b.path ? 1 : 0
  );
  const encoder = new TextEncoder();
  const localParts: Uint8Array[] = [];
  const centralParts: Uint8Array[] = [];
  let offset = 0;

  for (const entry of sorted) {
    const nameBytes = encoder.encode(entry.path);
    const crc = Bun.hash.crc32(entry.data) >>> 0;
    const deflated = Bun.deflateSync(entry.data, { level: 9 });
    const useDeflate = deflated.length < entry.data.length;
    const method = useDeflate ? 8 : 0;
    const payload = useDeflate ? deflated : entry.data;

    const localHeader = new Uint8Array(30 + nameBytes.length);
    const lv = new DataView(localHeader.buffer);
    lv.setUint32(0, LOCAL_FILE_HEADER_SIG, true);
    lv.setUint16(4, 20, true);
    lv.setUint16(6, UTF8_FLAG, true);
    lv.setUint16(8, method, true);
    lv.setUint16(10, DOS_TIME, true);
    lv.setUint16(12, DOS_DATE, true);
    lv.setUint32(14, crc, true);
    lv.setUint32(18, payload.length, true);
    lv.setUint32(22, entry.data.length, true);
    lv.setUint16(26, nameBytes.length, true);
    lv.setUint16(28, 0, true);
    localHeader.set(nameBytes, 30);

    localParts.push(localHeader, payload);

    const centralHeader = new Uint8Array(46 + nameBytes.length);
    const cv = new DataView(centralHeader.buffer);
    cv.setUint32(0, CENTRAL_DIR_HEADER_SIG, true);
    cv.setUint16(4, (3 << 8) | 20, true);
    cv.setUint16(6, 20, true);
    cv.setUint16(8, UTF8_FLAG, true);
    cv.setUint16(10, method, true);
    cv.setUint16(12, DOS_TIME, true);
    cv.setUint16(14, DOS_DATE, true);
    cv.setUint32(16, crc, true);
    cv.setUint32(20, payload.length, true);
    cv.setUint32(24, entry.data.length, true);
    cv.setUint16(28, nameBytes.length, true);
    cv.setUint16(30, 0, true);
    cv.setUint16(32, 0, true);
    cv.setUint16(34, 0, true);
    cv.setUint16(36, 0, true);
    cv.setUint32(38, 0o10_0644 << 16, true);
    cv.setUint32(42, offset, true);
    centralHeader.set(nameBytes, 46);

    centralParts.push(centralHeader);
    offset += localHeader.length + payload.length;
  }

  const centralSize = centralParts.reduce((sum, part) => sum + part.length, 0);
  const eocd = new Uint8Array(22);
  const ev = new DataView(eocd.buffer);
  ev.setUint32(0, EOCD_SIG, true);
  ev.setUint16(4, 0, true);
  ev.setUint16(6, 0, true);
  ev.setUint16(8, sorted.length, true);
  ev.setUint16(10, sorted.length, true);
  ev.setUint32(12, centralSize, true);
  ev.setUint32(16, offset, true);
  ev.setUint16(20, 0, true);

  const out = new Uint8Array(offset + centralSize + eocd.length);
  let cursor = 0;
  for (const part of [...localParts, ...centralParts, eocd]) {
    out.set(part, cursor);
    cursor += part.length;
  }
  return out;
}

/** Parse a ZIP buffer into a map of path -> verified uncompressed bytes. */
export function parseZipEntries(
  bytes: Uint8Array<ArrayBuffer>
): ReadonlyMap<string, Uint8Array<ArrayBuffer>> {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const decoder = new TextDecoder();
  const result = new Map<string, Uint8Array<ArrayBuffer>>();

  const eocdOffset = bytes.length - 22;
  if (eocdOffset < 0 || view.getUint32(eocdOffset, true) !== EOCD_SIG) {
    throw new Error("Invalid ZIP: missing End of Central Directory record");
  }
  const entryCount = view.getUint16(eocdOffset + 10, true);
  const centralOffset = view.getUint32(eocdOffset + 16, true);

  let pos = centralOffset;
  for (let i = 0; i < entryCount; i += 1) {
    if (view.getUint32(pos, true) !== CENTRAL_DIR_HEADER_SIG) {
      throw new Error("Invalid ZIP: corrupt central directory header");
    }
    const method = view.getUint16(pos + 10, true);
    const expectedCrc = view.getUint32(pos + 16, true);
    const compressedSize = view.getUint32(pos + 20, true);
    const uncompressedSize = view.getUint32(pos + 24, true);
    const nameLen = view.getUint16(pos + 28, true);
    const extraLen = view.getUint16(pos + 30, true);
    const commentLen = view.getUint16(pos + 32, true);
    const localOffset = view.getUint32(pos + 42, true);
    const name = decoder.decode(bytes.subarray(pos + 46, pos + 46 + nameLen));
    pos += 46 + nameLen + extraLen + commentLen;

    if (view.getUint32(localOffset, true) !== LOCAL_FILE_HEADER_SIG) {
      throw new Error(`Invalid ZIP: corrupt local header for ${name}`);
    }
    const localNameLen = view.getUint16(localOffset + 26, true);
    const localExtraLen = view.getUint16(localOffset + 28, true);
    const dataStart = localOffset + 30 + localNameLen + localExtraLen;
    const rawPayload = bytes.subarray(dataStart, dataStart + compressedSize);
    const data =
      method === 0
        ? new Uint8Array(rawPayload)
        : method === 8
          ? new Uint8Array(Bun.inflateSync(rawPayload))
          : (() => {
              throw new Error(`Unsupported ZIP method ${method} for ${name}`);
            })();

    if (data.length !== uncompressedSize) {
      throw new Error(`Size mismatch for ZIP entry ${name}`);
    }
    const actualCrc = Bun.hash.crc32(data) >>> 0;
    if (actualCrc !== expectedCrc) {
      throw new Error(`CRC-32 mismatch for ZIP entry ${name}`);
    }
    result.set(name, data);
  }
  return result;
}

function isAllowedOpenAiZipPath(relativePath: string): boolean {
  return (
    ALLOWED_ROOT_FILES.has(relativePath) ||
    ALLOWED_SKILL_FILE_PATTERN.test(relativePath)
  );
}

async function walkPluginFiles(opts: {
  readonly rootDir: string;
  readonly relativeDir: string;
  readonly files: string[];
}): Promise<void> {
  const { rootDir, relativeDir, files } = opts;
  const currentDir = relativeDir ? resolve(rootDir, relativeDir) : rootDir;
  const names = (await readdir(currentDir)).sort();

  for (const name of names) {
    const relative = relativeDir ? posix.join(relativeDir, name) : name;
    const fullPath = resolve(rootDir, relative);
    const info = await lstat(fullPath);

    if (info.isSymbolicLink()) {
      throw new Error(`OpenAI submission ZIP refuses symlinks: ${relative}`);
    }
    if (info.isDirectory()) {
      if (!relativeDir && SKIPPED_TOP_LEVEL_DIRS.has(name)) {
        continue;
      }
      await walkPluginFiles({ rootDir, relativeDir: relative, files });
      continue;
    }
    if (!info.isFile()) {
      throw new Error(`Unsupported filesystem entry in plugin: ${relative}`);
    }
    if (SKIPPED_RELATIVE_FILES.has(relative)) {
      continue;
    }
    if (!isAllowedOpenAiZipPath(relative)) {
      throw new Error(
        `Disallowed file in OpenAI submission package: ${relative}`
      );
    }
    files.push(relative);
  }
}

function normalizeManifestRelativePath(field: string, value: unknown): string {
  if (typeof value !== "string" || !value.startsWith("./")) {
    throw new Error(
      `Manifest field ${field} must be a ./-prefixed relative path`
    );
  }
  const normalized = posix.normalize(value.slice(2));
  if (
    normalized.startsWith("..") ||
    normalized.startsWith("/") ||
    normalized === "."
  ) {
    throw new Error(`Manifest field ${field} escapes plugin root: ${value}`);
  }
  return normalized;
}

function assertNonEmptyString(
  field: string,
  value: unknown,
  maxLength: number
): string {
  if (
    typeof value !== "string" ||
    value.trim().length === 0 ||
    value.length > maxLength
  ) {
    throw new Error(
      `Manifest field ${field} must be a non-empty string of at most ${maxLength} characters`
    );
  }
  return value;
}

function assertOpenAiInterface(
  iface: unknown,
  zipPaths: ReadonlySet<string>
): void {
  if (!isRecord(iface)) {
    throw new Error("extensions.com.openai.interface must be an object");
  }
  assertNonEmptyString("interface.displayName", iface.displayName, 30);
  assertNonEmptyString(
    "interface.shortDescription",
    iface.shortDescription,
    30
  );
  assertNonEmptyString(
    "interface.longDescription",
    iface.longDescription,
    4000
  );
  assertNonEmptyString("interface.developerName", iface.developerName, 80);
  assertNonEmptyString("interface.category", iface.category, 80);

  if (
    !Array.isArray(iface.capabilities) ||
    iface.capabilities.length > 20 ||
    iface.capabilities.some(
      (item) =>
        typeof item !== "string" || item.length === 0 || item.length > 120
    )
  ) {
    throw new Error(
      "interface.capabilities must be an array of at most 20 strings (<= 120 chars each)"
    );
  }

  if (
    !Array.isArray(iface.defaultPrompt) ||
    iface.defaultPrompt.length === 0 ||
    iface.defaultPrompt.length > 3
  ) {
    throw new Error("interface.defaultPrompt must have 1 to 3 entries");
  }
  const seenPrompts = new Set<string>();
  for (const prompt of iface.defaultPrompt) {
    const text = assertNonEmptyString("interface.defaultPrompt[]", prompt, 128);
    if (text.includes("@")) {
      throw new Error("interface.defaultPrompt must not contain @mentions");
    }
    if (seenPrompts.has(text)) {
      throw new Error("interface.defaultPrompt entries must be unique");
    }
    seenPrompts.add(text);
  }

  for (const assetKey of MANIFEST_ASSET_KEYS) {
    const raw = iface[assetKey];
    if (raw === undefined) {
      if (assetKey === "logo" || assetKey === "composerIcon") {
        throw new Error(`interface.${assetKey} is required`);
      }
      continue;
    }
    const pathInZip = normalizeManifestRelativePath(
      `interface.${assetKey}`,
      raw
    );
    if (!zipPaths.has(pathInZip)) {
      throw new Error(
        `Manifest interface.${assetKey} target missing from ZIP: ${pathInZip}`
      );
    }
  }
}

function assertOpenAiExtension(
  openai: unknown,
  zipPaths: ReadonlySet<string>
): void {
  if (!isRecord(openai)) {
    throw new Error("plugin.json must define extensions.com.openai");
  }
  for (const key of DISALLOWED_OPENAI_KEYS) {
    if (key in openai) {
      throw new Error(
        `Skills-only OpenAI submission must omit extensions.com.openai.${key}`
      );
    }
  }
  if (openai.requires_local_executor !== true) {
    throw new Error(
      "extensions.com.openai.requires_local_executor must be true"
    );
  }
  const onboardingPath = normalizeManifestRelativePath(
    "extensions.com.openai.onboardingSkill",
    openai.onboardingSkill
  );
  if (!zipPaths.has(onboardingPath)) {
    throw new Error(
      `Manifest onboardingSkill target missing from ZIP: ${onboardingPath}`
    );
  }
  if (!isRecord(openai.publication)) {
    throw new Error("extensions.com.openai.publication must be an object");
  }
  assertNonEmptyString(
    "publication.release_notes",
    openai.publication.release_notes,
    4000
  );
  assertOpenAiInterface(openai.interface, zipPaths);
}

/** Validate the root portable `plugin.json` against OpenAI skills-only rules. */
export function validateOpenAiSubmissionManifest(opts: {
  readonly manifest: unknown;
  readonly expectedVersion?: string;
  readonly zipPaths: ReadonlySet<string>;
}): string {
  const { manifest, expectedVersion, zipPaths } = opts;
  if (!isRecord(manifest)) {
    throw new Error("plugin.json must be a JSON object");
  }
  if (manifest.$schema !== PORTABLE_SCHEMA_URL) {
    throw new Error(`plugin.json $schema must be ${PORTABLE_SCHEMA_URL}`);
  }
  if (manifest.name !== "hack") {
    throw new Error("OpenAI submission package name must be hack");
  }
  const version = assertNonEmptyString("version", manifest.version, 64);
  if (expectedVersion !== undefined && version !== expectedVersion) {
    throw new Error(
      `plugin.json version (${version}) does not match expected version (${expectedVersion})`
    );
  }
  for (const key of DISALLOWED_ROOT_KEYS) {
    if (key in manifest) {
      throw new Error(`Skills-only OpenAI submission must omit root ${key}`);
    }
  }
  if (!isRecord(manifest.extensions)) {
    throw new Error("plugin.json must define extensions.com.openai");
  }
  assertOpenAiExtension(manifest.extensions["com.openai"], zipPaths);
  return version;
}

/** Collect and validate every allowlisted entry for the OpenAI submission ZIP. */
export async function collectOpenAiPluginEntries(opts: {
  readonly pluginRoot: string;
  readonly expectedVersion?: string;
}): Promise<{
  readonly version: string;
  readonly entries: readonly ZipEntry[];
}> {
  const { pluginRoot, expectedVersion } = opts;
  const relativeFiles: string[] = [];
  await walkPluginFiles({
    rootDir: pluginRoot,
    relativeDir: "",
    files: relativeFiles,
  });
  relativeFiles.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));

  const zipPaths = new Set(relativeFiles);
  if (!zipPaths.has("plugin.json")) {
    throw new Error("Missing root plugin.json in OpenAI submission package");
  }
  if (!zipPaths.has("README.md")) {
    throw new Error("Missing README.md in OpenAI submission package");
  }

  const manifest: unknown = await Bun.file(
    resolve(pluginRoot, "plugin.json")
  ).json();
  const version = validateOpenAiSubmissionManifest({
    manifest,
    expectedVersion,
    zipPaths,
  });

  const entries: ZipEntry[] = [];
  for (const relative of relativeFiles) {
    const data = new Uint8Array(
      await Bun.file(resolve(pluginRoot, relative)).arrayBuffer()
    );
    entries.push({ path: relative, data });
  }
  return { version, entries };
}

/** Default output path for the OpenAI submission ZIP under `dist/`. */
export function defaultOpenAiZipPath(
  repoRoot: string,
  version: string
): string {
  return resolve(repoRoot, "dist", `hack-openai-plugin-${version}.zip`);
}

async function readPackageVersion(repoRoot: string): Promise<string> {
  const pkg: unknown = await Bun.file(resolve(repoRoot, "package.json")).json();
  if (!isRecord(pkg) || typeof pkg.version !== "string") {
    throw new Error("package.json is missing a string version");
  }
  return pkg.version;
}

/** Build the deterministic OpenAI submission ZIP for `plugins/hack`. */
export async function buildOpenAiPluginZip(opts: {
  readonly repoRoot: string;
  readonly pluginRoot?: string;
  readonly outPath?: string;
  readonly expectedVersion?: string;
}): Promise<BuiltOpenAiPluginZip> {
  const repoRoot = resolve(opts.repoRoot);
  const pluginRoot = opts.pluginRoot
    ? resolve(opts.pluginRoot)
    : resolve(repoRoot, "plugins", "hack");
  const expectedVersion =
    opts.expectedVersion ?? (await readPackageVersion(repoRoot));
  const { version, entries } = await collectOpenAiPluginEntries({
    pluginRoot,
    expectedVersion,
  });
  const zipBytes = createDeterministicZip(entries);
  const outPath = opts.outPath
    ? resolve(opts.outPath)
    : defaultOpenAiZipPath(repoRoot, version);

  await mkdir(dirname(outPath), { recursive: true });
  await Bun.write(outPath, zipBytes);

  const sha256 = createHash("sha256").update(zipBytes).digest("hex");
  return {
    outPath,
    version,
    sha256,
    bytes: zipBytes.length,
    entries: entries.map((entry) => entry.path),
  };
}

function parseOutArg(argv: readonly string[]): string | undefined {
  let outPath: string | undefined;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--out") {
      const next = argv[i + 1];
      if (!next) {
        throw new Error("--out requires a file path");
      }
      if (outPath !== undefined) {
        throw new Error("--out may only be specified once");
      }
      outPath = next;
      i += 1;
      continue;
    }
    if (arg?.startsWith("--out=")) {
      const value = arg.slice("--out=".length);
      if (!value) {
        throw new Error("--out requires a file path");
      }
      if (outPath !== undefined) {
        throw new Error("--out may only be specified once");
      }
      outPath = value;
      continue;
    }
    throw new Error(`Unknown argument: ${arg}`);
  }
  return outPath;
}

if (import.meta.main) {
  const repoRoot = resolve(import.meta.dir, "..");
  const outPath = parseOutArg(process.argv.slice(2));
  const built = await buildOpenAiPluginZip({ repoRoot, outPath });
  console.log(
    `Built OpenAI plugin ZIP: ${built.outPath} (v${built.version}, ${built.entries.length} files, ${built.bytes} bytes, sha256=${built.sha256})`
  );
}
