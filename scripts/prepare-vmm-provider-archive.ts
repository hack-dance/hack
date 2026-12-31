#!/usr/bin/env bun
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  type Stats,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildVmmProviderArchive,
  type CommandRunner,
  loadVmmRecipe,
  normalizeLibkrunRepository,
} from "./build-vmm-provider-archive.ts";

export interface PinnedVmmProviderMember {
  readonly path: string;
  readonly sha256: string;
}

export interface PinnedVmmProviderSource {
  readonly releaseTag: string;
  readonly asset: string;
  readonly url: string;
  readonly sha256: string;
  readonly directory: string;
  readonly members: {
    readonly libkrunfw: PinnedVmmProviderMember;
    readonly storageTemplate: PinnedVmmProviderMember;
    readonly overlayTemplate: PinnedVmmProviderMember;
    readonly agentRootfs: string;
  };
}

/**
 * Pinned release base archive published by Hack (`provider-smolvm-1.35.4-hack.1`)
 * that supplies the development SHA-256-pinned Apple Silicon `libkrunfw.5.dylib` (ABI 5),
 * Alpine `agent-rootfs/`, and compressed ext4 disk templates.
 *
 * `libkrun.dylib` is NEVER copied from this archive: `prepareVmmProviderArchive`
 * invokes `buildVmmProviderArchive` in source mode so `libkrun.dylib` is built
 * from the immutable `libkrun` commit and committed vsock drain patch in
 * `packages/runtime-core/provider-patches/hack-vmm.json`, then repacked with the
 * freshly built `hack-vm-agent` and these verified firmware/guest inputs. No
 * legacy `smolvm*` binaries are ever copied or staged.
 */
export const PINNED_VMM_PROVIDER_SOURCE: PinnedVmmProviderSource = {
  releaseTag: "provider-smolvm-1.35.4-hack.1",
  asset: "smolvm-1.35.4-hack.1-darwin-arm64.tar.gz",
  url: "https://github.com/hack-dance/hack/releases/download/provider-smolvm-1.35.4-hack.1/smolvm-1.35.4-hack.1-darwin-arm64.tar.gz",
  sha256: "c1059a1c82c4313d831c129efe4f97f244b73f65e9297a3964e05d3f85ed7542",
  directory: "smolvm-1.35.4-darwin-arm64",
  members: {
    libkrunfw: {
      path: "lib/libkrunfw.5.dylib",
      sha256:
        "33f12be46065231ebaae6f03afd2926a5911b3deec17de2ec4bd9bc8618ad3f6",
    },
    storageTemplate: {
      path: "storage-template.ext4.zst",
      sha256:
        "2444c7d310c21de3dcee067d47c2fbc03bae992f3bb988e0d2a5e2fb3e21fe69",
    },
    overlayTemplate: {
      path: "overlay-template.ext4.zst",
      sha256:
        "25d60ee209b22bf371f5e53c132c0cd92ad050e06a74b905ff03fefe76d9a5e0",
    },
    agentRootfs: "agent-rootfs",
  },
} as const;

const DOWNLOAD_ATTEMPTS = 4;
const DOWNLOAD_TIMEOUT_MS = 120_000;

function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function makeDirsWritableNoFollow(dir: string): void {
  let info: Stats;
  try {
    info = lstatSync(dir);
  } catch {
    return;
  }
  if (info.isSymbolicLink() || !info.isDirectory()) {
    return;
  }
  chmodSync(dir, (info.mode & 0o7777) | 0o700);
  for (const name of readdirSync(dir)) {
    const child = join(dir, name);
    const childInfo = lstatSync(child);
    if (!childInfo.isSymbolicLink() && childInfo.isDirectory()) {
      makeDirsWritableNoFollow(child);
    }
  }
}

function removeTreeNoFollow(dir: string): void {
  makeDirsWritableNoFollow(dir);
  rmSync(dir, { recursive: true, force: true });
}

function assertRegularFile(path: string, label: string): void {
  const info = lstatSync(path);
  if (info.isSymbolicLink() || !info.isFile()) {
    throw new Error(`${label} must be a regular non-symlink file: ${path}`);
  }
}

async function fetchVerifiedArchiveBytes(opts: {
  readonly url: string;
  readonly expectedSha256: string;
  readonly timeoutMs: number;
  readonly fetchImpl: typeof fetch;
}): Promise<Uint8Array> {
  const controller = new AbortController();
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    controller.abort(
      new Error(`Download timed out after ${opts.timeoutMs}ms: ${opts.url}`)
    );
  }, opts.timeoutMs);
  let bytes: Uint8Array;
  try {
    const response = await opts.fetchImpl(opts.url, {
      redirect: "follow",
      signal: controller.signal,
    });
    if (!response.ok) {
      await response.body?.cancel().catch(() => undefined);
      throw new Error(`HTTP ${response.status} downloading ${opts.url}`);
    }
    // Keep the abort timer armed until the full response body completes or fails,
    // so a stall after HTTP 200 headers cannot hang indefinitely.
    bytes = new Uint8Array(await response.arrayBuffer());
  } catch (error) {
    if (timedOut) {
      throw new Error(
        `Download timed out after ${opts.timeoutMs}ms: ${opts.url}`,
        { cause: error }
      );
    }
    throw error;
  } finally {
    clearTimeout(timer);
  }
  const actualSha = createHash("sha256").update(bytes).digest("hex");
  if (actualSha !== opts.expectedSha256) {
    throw new Error(
      `Pinned provider base archive SHA-256 mismatch: expected ${opts.expectedSha256}, got ${actualSha}`
    );
  }
  return bytes;
}

export async function downloadVerifiedSourceArchive(opts: {
  readonly destination: string;
  readonly url: string;
  readonly expectedSha256: string;
  readonly timeoutMs?: number;
  readonly maxAttempts?: number;
  readonly retryDelayMs?: (attempt: number) => number;
  readonly fetchImpl?: typeof fetch;
}): Promise<string> {
  const timeoutMs = opts.timeoutMs ?? DOWNLOAD_TIMEOUT_MS;
  const maxAttempts = opts.maxAttempts ?? DOWNLOAD_ATTEMPTS;
  const retryDelayMs = opts.retryDelayMs ?? ((attempt) => attempt * 5000);
  const fetchImpl = opts.fetchImpl ?? fetch;

  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) {
    throw new Error(`timeoutMs must be positive, got ${timeoutMs}`);
  }
  if (!Number.isSafeInteger(maxAttempts) || maxAttempts < 1) {
    throw new Error(
      `maxAttempts must be a positive integer, got ${maxAttempts}`
    );
  }

  const tmpPath = `${opts.destination}.part-${process.pid}-${Date.now()}`;
  let lastError: unknown = null;

  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    try {
      const bytes = await fetchVerifiedArchiveBytes({
        url: opts.url,
        expectedSha256: opts.expectedSha256,
        timeoutMs,
        fetchImpl,
      });
      writeFileSync(tmpPath, bytes, { mode: 0o600 });
      renameSync(tmpPath, opts.destination);
      return opts.destination;
    } catch (error) {
      rmSync(tmpPath, { force: true });
      lastError = error;
      if (attempt < maxAttempts) {
        const delayMs = retryDelayMs(attempt);
        process.stderr.write(
          `Provider base archive download attempt ${attempt}/${maxAttempts} failed (${String(error)}); retrying in ${delayMs / 1000}s\n`
        );
        if (delayMs > 0) {
          await Bun.sleep(delayMs);
        }
      }
    }
  }

  throw new Error(
    `Unable to acquire verified provider base archive after ${maxAttempts} attempts: ${String(lastError)}`
  );
}

async function resolveVerifiedSourceArchive(opts: {
  readonly sourceArchive?: string;
  readonly cacheDir?: string;
  readonly workDir: string;
  readonly sourceSpec: PinnedVmmProviderSource;
}): Promise<string> {
  const { sourceSpec } = opts;
  if (opts.sourceArchive) {
    const resolved = resolve(opts.sourceArchive);
    assertRegularFile(resolved, "VMM provider source archive");
    const actualSha = sha256File(resolved);
    if (actualSha !== sourceSpec.sha256) {
      throw new Error(
        `VMM provider source archive SHA-256 mismatch: expected ${sourceSpec.sha256}, got ${actualSha}`
      );
    }
    return resolved;
  }

  const targetDir = opts.cacheDir ? resolve(opts.cacheDir) : opts.workDir;
  if (existsSync(targetDir) && lstatSync(targetDir).isSymbolicLink()) {
    throw new Error(
      `Refusing symlinked provider cache directory: ${targetDir}`
    );
  }
  mkdirSync(targetDir, { recursive: true, mode: 0o700 });
  const cachedPath = join(targetDir, sourceSpec.asset);
  if (existsSync(cachedPath)) {
    assertRegularFile(cachedPath, "Cached VMM provider source archive");
    if (sha256File(cachedPath) === sourceSpec.sha256) {
      return cachedPath;
    }
    rmSync(cachedPath, { force: true });
  }

  return await downloadVerifiedSourceArchive({
    destination: cachedPath,
    url: sourceSpec.url,
    expectedSha256: sourceSpec.sha256,
  });
}

function assertPinnedSourceMatchesRecipe(
  sourceSpec: PinnedVmmProviderSource,
  recipePath?: string
): void {
  const recipe = loadVmmRecipe(recipePath);
  const pinned = recipe.libkrunfw.pinned_archive;
  const mismatches: string[] = [];
  if (sourceSpec.releaseTag !== pinned.release_tag) {
    mismatches.push(
      `releaseTag (${sourceSpec.releaseTag} !== ${pinned.release_tag})`
    );
  }
  if (sourceSpec.asset !== pinned.asset) {
    mismatches.push(`asset (${sourceSpec.asset} !== ${pinned.asset})`);
  }
  if (sourceSpec.url !== pinned.url) {
    mismatches.push(`url (${sourceSpec.url} !== ${pinned.url})`);
  }
  if (sourceSpec.sha256 !== pinned.sha256) {
    mismatches.push(`sha256 (${sourceSpec.sha256} !== ${pinned.sha256})`);
  }
  if (sourceSpec.directory !== pinned.directory) {
    mismatches.push(
      `directory (${sourceSpec.directory} !== ${pinned.directory})`
    );
  }
  if (sourceSpec.members.libkrunfw.path !== pinned.member_path) {
    mismatches.push(
      `libkrunfw.path (${sourceSpec.members.libkrunfw.path} !== ${pinned.member_path})`
    );
  }
  if (sourceSpec.members.libkrunfw.sha256 !== pinned.member_sha256) {
    mismatches.push(
      `libkrunfw.sha256 (${sourceSpec.members.libkrunfw.sha256} !== ${pinned.member_sha256})`
    );
  }
  if (mismatches.length > 0) {
    throw new Error(
      `PINNED_VMM_PROVIDER_SOURCE disagrees with hack-vmm.json libkrunfw pin: ${mismatches.join(", ")}`
    );
  }
}

function buildFirmware(input: string, workDir: string): string {
  const dest = join(workDir, "libkrunfw.5.dylib");
  const script = join(
    import.meta.dir,
    "../packages/runtime-core/provider-patches/firmware/build-macos.sh"
  );
  const result = Bun.spawnSync(["/bin/bash", script, input, dest], {
    stderr: "inherit",
    timeout: 180_000,
  });
  if (result.exitCode !== 0) {
    throw new Error("Unable to build libkrunfw from the verified Linux output");
  }
  assertRegularFile(dest, "Source-built libkrunfw");
  return dest;
}

export async function prepareVmmProviderArchive(opts: {
  readonly firmwareDir?: string;
  readonly agentPath: string;
  readonly outDir: string;
  readonly sourceArchive?: string;
  readonly cacheDir?: string;
  readonly libkrunRepository?: string;
  readonly recipePath?: string;
  readonly sourceSpec?: PinnedVmmProviderSource;
  readonly buildArchive?: typeof buildVmmProviderArchive;
  readonly commandRunner?: CommandRunner;
}) {
  const sourceSpec = opts.sourceSpec ?? PINNED_VMM_PROVIDER_SOURCE;
  if (!opts.sourceSpec) {
    assertPinnedSourceMatchesRecipe(sourceSpec, opts.recipePath);
  }
  const buildArchive = opts.buildArchive ?? buildVmmProviderArchive;

  const workDir = mkdtempSync(join(tmpdir(), "hack-vmm-provider-prep-"));
  chmodSync(workDir, 0o700);
  try {
    const archivePath = await resolveVerifiedSourceArchive({
      sourceArchive: opts.sourceArchive,
      cacheDir: opts.cacheDir,
      workDir,
      sourceSpec,
    });
    const extractDir = join(workDir, "extracted");
    mkdirSync(extractDir, { mode: 0o700 });
    const extract = Bun.spawnSync(
      ["tar", "-xzpf", archivePath, "-C", extractDir],
      {
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    if (extract.exitCode !== 0) {
      throw new Error(
        `Failed to extract verified provider base archive: ${extract.stderr.toString()}`
      );
    }

    const sourceRoot = join(extractDir, sourceSpec.directory);
    const { members } = sourceSpec;
    const verifiedPaths: Record<
      "libkrunfw" | "storageTemplate" | "overlayTemplate",
      string
    > = {
      libkrunfw: join(sourceRoot, members.libkrunfw.path),
      storageTemplate: join(sourceRoot, members.storageTemplate.path),
      overlayTemplate: join(sourceRoot, members.overlayTemplate.path),
    };

    for (const [key, spec] of [
      ["libkrunfw", members.libkrunfw],
      ["storageTemplate", members.storageTemplate],
      ["overlayTemplate", members.overlayTemplate],
    ] as const) {
      const filePath = verifiedPaths[key];
      assertRegularFile(filePath, `Pinned member ${spec.path}`);
      const actual = sha256File(filePath);
      if (actual !== spec.sha256) {
        throw new Error(
          `Pinned member ${spec.path} SHA-256 mismatch: expected ${spec.sha256}, got ${actual}`
        );
      }
    }

    const agentRootfsPath = join(sourceRoot, members.agentRootfs);
    const rootfsInfo = lstatSync(agentRootfsPath);
    if (rootfsInfo.isSymbolicLink() || !rootfsInfo.isDirectory()) {
      throw new Error(
        `Pinned agent-rootfs must be a regular directory: ${agentRootfsPath}`
      );
    }

    // Intentionally omit `libkrunPath`: `buildVmmProviderArchive` must build
    // `libkrun.dylib` from the pinned source commit + committed patches rather
    // than copying any prebuilt `libkrun.dylib` out of the base archive.
    return buildArchive({
      outDir: opts.outDir,
      recipePath: opts.recipePath,
      // Local builds retain the pinned provider by default. Release jobs pass
      // the verified kernel source and fail if it cannot be compiled.
      libkrunfwPath: opts.firmwareDir
        ? buildFirmware(opts.firmwareDir, workDir)
        : verifiedPaths.libkrunfw,
      libkrunfwProvenance: opts.firmwareDir ? "source_build" : "pinned_binary",
      agentPath: opts.agentPath,
      agentRootfsPath,
      storageTemplatePath: verifiedPaths.storageTemplate,
      overlayTemplatePath: verifiedPaths.overlayTemplate,
      libkrunRepository: opts.libkrunRepository
        ? normalizeLibkrunRepository(opts.libkrunRepository)
        : undefined,
      commandRunner: opts.commandRunner,
    });
  } finally {
    removeTreeNoFollow(workDir);
  }
}

const PREPARE_ARG_KEYS: Readonly<
  Record<
    string,
    "agentPath" | "outDir" | "sourceArchive" | "cacheDir" | "libkrunRepository"
  >
> = {
  "--agent": "agentPath",
  "--out-dir": "outDir",
  "--source-archive": "sourceArchive",
  "--cache-dir": "cacheDir",
  "--libkrun-repository": "libkrunRepository",
};

export function parsePrepareArgs(argv: readonly string[]) {
  const parsed: Partial<
    Record<
      | "agentPath"
      | "outDir"
      | "sourceArchive"
      | "cacheDir"
      | "libkrunRepository",
      string
    >
  > = {
    sourceArchive: process.env.HACK_VMM_PROVIDER_SOURCE_ARCHIVE || undefined,
    cacheDir: process.env.HACK_VMM_PROVIDER_CACHE_DIR || undefined,
    libkrunRepository: process.env.HACK_VMM_LIBKRUN_REPOSITORY || undefined,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i] ?? "";
    const key = PREPARE_ARG_KEYS[arg];
    if (!key) {
      throw new Error(`Unknown argument: ${arg}`);
    }
    const value = argv[++i];
    if (value === undefined) {
      throw new Error(`${arg} requires a value`);
    }
    parsed[key] = value || undefined;
  }
  if (!(parsed.agentPath && parsed.outDir)) {
    throw new Error(
      "Usage: prepare-vmm-provider-archive.ts --agent PATH --out-dir DIR [--source-archive PATH] [--cache-dir DIR] [--libkrun-repository URL_OR_PATH]"
    );
  }
  return {
    agentPath: parsed.agentPath,
    outDir: parsed.outDir,
    sourceArchive: parsed.sourceArchive,
    cacheDir: parsed.cacheDir,
    libkrunRepository: parsed.libkrunRepository
      ? normalizeLibkrunRepository(parsed.libkrunRepository)
      : undefined,
  };
}

if (import.meta.main) {
  const args = parsePrepareArgs(Bun.argv.slice(2));
  const result = await prepareVmmProviderArchive({
    ...args,
    firmwareDir: process.env.HACK_VMM_FIRMWARE_DIR,
  });
  process.stdout.write(
    `${JSON.stringify({
      archivePath: result.archivePath,
      archiveSha256: result.archiveSha256,
      sizeBytes: result.sizeBytes,
      buildInfoPath: result.buildInfoPath,
      libkrunProvenance: result.buildInfo.libkrun.provenance,
      libkrunfwProvenance: result.buildInfo.libkrunfw.provenance,
    })}\n`
  );
}
