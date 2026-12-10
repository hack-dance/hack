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
import { buildVmmProviderArchive } from "./build-vmm-provider-archive.ts";

/**
 * Pinned release base archive published by Hack (`provider-smolvm-1.35.4-hack.1`)
 * that supplies the reviewed Apple Silicon `libkrun` / `libkrunfw` dylibs,
 * Alpine `agent-rootfs/`, and compressed ext4 disk templates.
 *
 * Only those reviewed library and guest-input entries are extracted and repacked
 * with the freshly built `hack-vm-agent` via `buildVmmProviderArchive`; no legacy
 * `smolvm*` binaries are ever copied or staged.
 */
export const PINNED_VMM_PROVIDER_SOURCE = {
  releaseTag: "provider-smolvm-1.35.4-hack.1",
  asset: "smolvm-1.35.4-hack.1-darwin-arm64.tar.gz",
  url: "https://github.com/hack-dance/hack/releases/download/provider-smolvm-1.35.4-hack.1/smolvm-1.35.4-hack.1-darwin-arm64.tar.gz",
  sha256: "c1059a1c82c4313d831c129efe4f97f244b73f65e9297a3964e05d3f85ed7542",
  directory: "smolvm-1.35.4-darwin-arm64",
  members: {
    libkrun: {
      path: "lib/libkrun.dylib",
      sha256:
        "5283ac573eda13e4b533c8db986ce3deee39c803cc97ddc1d2f987b284943c37",
    },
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
const DOWNLOAD_RETRY_BASE_DELAY_MS = 5000;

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

export async function downloadVerifiedSourceArchive(opts: {
  readonly destination: string;
  readonly url: string;
  readonly expectedSha256: string;
  readonly timeoutMs?: number;
  readonly attempts?: number;
  readonly retryBaseDelayMs?: number;
}): Promise<string> {
  const attempts = opts.attempts ?? DOWNLOAD_ATTEMPTS;
  const timeoutMs = opts.timeoutMs ?? DOWNLOAD_TIMEOUT_MS;
  const retryBaseDelayMs =
    opts.retryBaseDelayMs ?? DOWNLOAD_RETRY_BASE_DELAY_MS;
  const tmpPath = `${opts.destination}.part-${process.pid}-${Date.now()}`;
  let lastError: unknown = null;

  for (let attempt = 1; attempt <= attempts; attempt++) {
    const controller = new AbortController();
    const timer = setTimeout(() => {
      controller.abort(
        new Error(`Download timed out after ${timeoutMs}ms: ${opts.url}`)
      );
    }, timeoutMs);
    let response: Response | null = null;
    try {
      let bytes: Uint8Array;
      try {
        response = await fetch(opts.url, {
          redirect: "follow",
          signal: controller.signal,
        });
        if (!response.ok) {
          await response.body?.cancel().catch(() => undefined);
          throw new Error(`HTTP ${response.status} downloading ${opts.url}`);
        }
        bytes = new Uint8Array(await response.arrayBuffer());
      } finally {
        clearTimeout(timer);
      }
      const actualSha = createHash("sha256").update(bytes).digest("hex");
      if (actualSha !== opts.expectedSha256) {
        throw new Error(
          `Pinned provider base archive SHA-256 mismatch: expected ${opts.expectedSha256}, got ${actualSha}`
        );
      }
      writeFileSync(tmpPath, bytes, { mode: 0o600 });
      renameSync(tmpPath, opts.destination);
      return opts.destination;
    } catch (error) {
      await response?.body?.cancel().catch(() => undefined);
      rmSync(tmpPath, { force: true });
      lastError = error;
      if (attempt < attempts) {
        const delayMs = attempt * retryBaseDelayMs;
        process.stderr.write(
          `Provider base archive download attempt ${attempt}/${attempts} failed (${String(error)}); retrying in ${delayMs / 1000}s\n`
        );
        if (delayMs > 0) {
          await Bun.sleep(delayMs);
        }
      }
    }
  }

  throw new Error(
    `Unable to acquire verified provider base archive after ${attempts} attempts: ${String(lastError)}`
  );
}

async function resolveVerifiedSourceArchive(opts: {
  readonly sourceArchive?: string;
  readonly cacheDir?: string;
  readonly workDir: string;
}): Promise<string> {
  if (opts.sourceArchive) {
    const resolved = resolve(opts.sourceArchive);
    assertRegularFile(resolved, "VMM provider source archive");
    const actualSha = sha256File(resolved);
    if (actualSha !== PINNED_VMM_PROVIDER_SOURCE.sha256) {
      throw new Error(
        `VMM provider source archive SHA-256 mismatch: expected ${PINNED_VMM_PROVIDER_SOURCE.sha256}, got ${actualSha}`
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
  const cachedPath = join(targetDir, PINNED_VMM_PROVIDER_SOURCE.asset);
  if (existsSync(cachedPath)) {
    assertRegularFile(cachedPath, "Cached VMM provider source archive");
    if (sha256File(cachedPath) === PINNED_VMM_PROVIDER_SOURCE.sha256) {
      return cachedPath;
    }
    rmSync(cachedPath, { force: true });
  }

  return await downloadVerifiedSourceArchive({
    destination: cachedPath,
    url: PINNED_VMM_PROVIDER_SOURCE.url,
    expectedSha256: PINNED_VMM_PROVIDER_SOURCE.sha256,
  });
}

export async function prepareVmmProviderArchive(opts: {
  readonly agentPath: string;
  readonly outDir: string;
  readonly sourceArchive?: string;
  readonly cacheDir?: string;
}) {
  const workDir = mkdtempSync(join(tmpdir(), "hack-vmm-provider-prep-"));
  chmodSync(workDir, 0o700);
  try {
    const archivePath = await resolveVerifiedSourceArchive({
      sourceArchive: opts.sourceArchive,
      cacheDir: opts.cacheDir,
      workDir,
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

    const sourceRoot = join(extractDir, PINNED_VMM_PROVIDER_SOURCE.directory);
    const { members } = PINNED_VMM_PROVIDER_SOURCE;
    const verifiedPaths: Record<
      "libkrun" | "libkrunfw" | "storageTemplate" | "overlayTemplate",
      string
    > = {
      libkrun: join(sourceRoot, members.libkrun.path),
      libkrunfw: join(sourceRoot, members.libkrunfw.path),
      storageTemplate: join(sourceRoot, members.storageTemplate.path),
      overlayTemplate: join(sourceRoot, members.overlayTemplate.path),
    };

    for (const [key, spec] of [
      ["libkrun", members.libkrun],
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

    return buildVmmProviderArchive({
      outDir: opts.outDir,
      libkrunPath: verifiedPaths.libkrun,
      libkrunfwPath: verifiedPaths.libkrunfw,
      agentPath: opts.agentPath,
      agentRootfsPath,
      storageTemplatePath: verifiedPaths.storageTemplate,
      overlayTemplatePath: verifiedPaths.overlayTemplate,
    });
  } finally {
    removeTreeNoFollow(workDir);
  }
}

function parseArgs(argv: readonly string[]) {
  let agentPath: string | null = null;
  let outDir: string | null = null;
  let sourceArchive = process.env.HACK_VMM_PROVIDER_SOURCE_ARCHIVE || undefined;
  let cacheDir = process.env.HACK_VMM_PROVIDER_CACHE_DIR || undefined;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--agent") {
      agentPath = argv[++i] ?? null;
    } else if (arg === "--out-dir") {
      outDir = argv[++i] ?? null;
    } else if (arg === "--source-archive") {
      sourceArchive = argv[++i] || undefined;
    } else if (arg === "--cache-dir") {
      cacheDir = argv[++i] || undefined;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  if (!(agentPath && outDir)) {
    throw new Error(
      "Usage: prepare-vmm-provider-archive.ts --agent PATH --out-dir DIR [--source-archive PATH] [--cache-dir DIR]"
    );
  }
  return { agentPath, outDir, sourceArchive, cacheDir };
}

if (import.meta.main) {
  const args = parseArgs(Bun.argv.slice(2));
  const result = await prepareVmmProviderArchive(args);
  process.stdout.write(
    `${JSON.stringify({
      archivePath: result.archivePath,
      archiveSha256: result.archiveSha256,
      sizeBytes: result.sizeBytes,
    })}\n`
  );
}
