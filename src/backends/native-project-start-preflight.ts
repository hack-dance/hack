import { createHash } from "node:crypto";
import { type BigIntStats, constants as fsConstants } from "node:fs";
import { lstat, open, readdir, readlink } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import projectPrivateFiles from "../project-private-files.json";
import {
  type NativeProjectInput,
  requireNativeShellDeliveryFits,
  selectActiveNativeProjectInput,
} from "./native-project-input.ts";
import {
  type NativeProjectReviewSelection,
  selectNativeProjectReviewSelection,
  withNativeProjectReview,
} from "./native-project-review.ts";
import {
  invokeNativeRuntime,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
  nativeFailureNote,
} from "./native-runtime-client.ts";
import {
  applyNativeRuntimeMetadata,
  type NativeRuntimeMetadataSelection,
} from "./native-runtime-metadata.ts";
import { readNativeStartRefusals } from "./native-start-refusals.ts";

const MAX_CONFIG_FINGERPRINT_BYTES = 1024 * 1024;
const MAX_SOURCE_TREE_ENTRIES = 2000;
const PROJECT_CONFIG_FILES = [
  "hack.project.json",
  "hack.config.json",
  "hack.local.json",
  "hack.toml",
] as const;
const EXCLUDED_SOURCE_DIRS = new Set([
  ".git",
  ".worktrees",
  ".delta",
  ".ai",
  ".hack-local",
  ".hack-v5-private",
  "node_modules",
  "target",
  "dist",
  ".next",
  ".turbo",
  "coverage",
  ".cache",
  ".aws",
  ".ssh",
  ".gnupg",
  ".config",
  ".codex",
  ".claude",
  ".cursor",
  ".agents",
  "secrets",
  "credentials",
]);
const GENERATED_STATE_DIRS = new Set(
  projectPrivateFiles.generatedStateDirs.map((dir) => dir.toLowerCase())
);

/**
 * Strictly invalidated witness produced by `preflightNativeRestart` when the
 * restart preflight already ran `withNativeProjectReview` on a stable snapshot
 * (verified both before and after `project plan`) and confirmed zero static
 * start refusals, `enrollment_compatible === true`, and shell delivery fit.
 * `requireNativeStaticStartReview` reuses it only when a fresh re-read of
 * Compose, config files, env overlays, runtime metadata, managed delivery,
 * profiles, branch, runtime, and bounded non-excluded source-tree admission
 * entries matches `key` byte-for-byte (never for branches, build services,
 * dependency selections, large trees >2,000 entries, or ambiguous/non-regular
 * inputs).
 */
export interface NativeVerifiedStaticStartReview {
  readonly key: string;
  readonly selection?: NativeProjectReviewSelection;
}

export function sentinelStaticReviewComposeJson(opts: {
  readonly normalizedComposeJson: string;
  readonly buildServices: ReadonlySet<string>;
}): string {
  const compose: unknown = JSON.parse(opts.normalizedComposeJson);
  if (!(isRecord(compose) && isRecord(compose.services))) {
    throw new ClosedCliError("Native static start input is invalid.");
  }
  for (const service of opts.buildServices) {
    const spec = compose.services[service];
    if (isRecord(spec)) {
      // Pure build admission already passed. A sentinel lets file-local checks
      // review this service before its real image exists; it is never started.
      spec.image = `sha256:${"0".repeat(64)}`;
      Reflect.deleteProperty(spec, "build");
    }
  }
  return JSON.stringify(compose);
}

function canonicalRecordEntries<T>(
  record: Readonly<Record<string, T>> | undefined
): readonly (readonly [string, T])[] {
  if (!record) {
    return [];
  }
  return Object.keys(record)
    .sort()
    .map((key) => [key, record[key] as T] as const);
}

function isEnoent(error: unknown): boolean {
  return (
    isRecord(error) && typeof error.code === "string" && error.code === "ENOENT"
  );
}

function sameBigIntFileStat(
  a: {
    readonly dev: bigint;
    readonly ino: bigint;
    readonly size: bigint;
    readonly mtimeNs: bigint;
    readonly ctimeNs: bigint;
  },
  b: {
    readonly dev: bigint;
    readonly ino: bigint;
    readonly size: bigint;
    readonly mtimeNs: bigint;
    readonly ctimeNs: bigint;
  }
): boolean {
  return (
    a.dev === b.dev &&
    a.ino === b.ino &&
    a.size === b.size &&
    a.mtimeNs === b.mtimeNs &&
    a.ctimeNs === b.ctimeNs
  );
}

interface RegularFileFingerprint {
  readonly sha256: string;
  readonly token: string;
}

async function readRegularFileFingerprint(
  filePath: string
): Promise<RegularFileFingerprint | "absent" | undefined> {
  let entry: BigIntStats;
  try {
    entry = await lstat(filePath, { bigint: true });
  } catch (error: unknown) {
    return isEnoent(error) ? "absent" : undefined;
  }
  if (!entry.isFile() || entry.size > BigInt(MAX_CONFIG_FINGERPRINT_BYTES)) {
    return undefined;
  }
  let handle: Awaited<ReturnType<typeof open>> | undefined;
  try {
    handle = await open(
      filePath,
      fsConstants.O_RDONLY | fsConstants.O_NOFOLLOW
    );
    const before = await handle.stat({ bigint: true });
    if (
      !before.isFile() ||
      before.size > BigInt(MAX_CONFIG_FINGERPRINT_BYTES) ||
      before.dev !== entry.dev ||
      before.ino !== entry.ino
    ) {
      return undefined;
    }
    const bytes = await handle.readFile();
    const after = await handle.stat({ bigint: true });
    const named = await lstat(filePath, { bigint: true });
    if (
      bytes.byteLength > MAX_CONFIG_FINGERPRINT_BYTES ||
      BigInt(bytes.byteLength) !== before.size ||
      !sameBigIntFileStat(before, after) ||
      !named.isFile() ||
      !sameBigIntFileStat(after, named)
    ) {
      return undefined;
    }
    const sha256 = createHash("sha256").update(bytes).digest("hex");
    return {
      sha256,
      token: `${sha256}:${after.dev}:${after.ino}:${after.size}:${after.mtimeNs}:${after.ctimeNs}`,
    };
  } catch {
    return undefined;
  } finally {
    await handle?.close().catch(() => undefined);
  }
}

async function readDirectoryFilesFingerprints(
  directory: string,
  fileNames: readonly string[]
): Promise<readonly string[] | undefined> {
  try {
    const dirStat = await lstat(directory);
    if (!dirStat.isDirectory()) {
      return undefined;
    }
  } catch (error: unknown) {
    return isEnoent(error) ? fileNames.map(() => "absent") : undefined;
  }
  const results = await Promise.all(
    fileNames.map((name) => readRegularFileFingerprint(join(directory, name)))
  );
  const tokens: string[] = [];
  for (const result of results) {
    if (result === undefined) {
      return undefined;
    }
    tokens.push(result === "absent" ? "absent" : result.token);
  }
  return tokens;
}

function resolvePostMetadataComposeJson(opts: {
  readonly input: NativeProjectInput;
  readonly runtimeMetadata?: NativeRuntimeMetadataSelection;
  readonly branch?: string | null;
  readonly httpsPort?: number | null;
}): string | undefined {
  if (opts.runtimeMetadata === undefined) {
    return opts.input.normalizedComposeJson;
  }
  try {
    return applyNativeRuntimeMetadata({
      input: opts.input,
      selection: opts.runtimeMetadata,
      branch: opts.branch ?? null,
      httpsPort: opts.httpsPort ?? null,
    }).input.normalizedComposeJson;
  } catch {
    return undefined;
  }
}

function isExcludedSourceAdmissionEntry(
  parentLower: string | undefined,
  nameLower: string
): boolean {
  return (
    EXCLUDED_SOURCE_DIRS.has(nameLower) ||
    (parentLower === ".hack" && GENERATED_STATE_DIRS.has(nameLower))
  );
}

interface SourceTreeBudget {
  remaining: number;
}

async function fingerprintSourceAdmissionEntry(opts: {
  readonly entryPath: string;
  readonly relPath: string;
  readonly nameLower: string;
  readonly budget: SourceTreeBudget;
}): Promise<string | undefined> {
  if (opts.budget.remaining <= 0) {
    return undefined;
  }
  opts.budget.remaining -= 1;
  let entryStat: BigIntStats;
  try {
    entryStat = await lstat(opts.entryPath, { bigint: true });
  } catch {
    return undefined;
  }
  if (entryStat.isDirectory()) {
    const childDigest = await fingerprintSourceAdmissionDirectory({
      dirPath: opts.entryPath,
      relPrefix: opts.relPath,
      parentLower: opts.nameLower,
      budget: opts.budget,
    });
    if (childDigest === undefined) {
      return undefined;
    }
    return `d:${opts.relPath}:${entryStat.mode}:${entryStat.dev}:${entryStat.ino}:${childDigest}`;
  }
  if (entryStat.isSymbolicLink()) {
    try {
      const target = await readlink(opts.entryPath);
      return `l:${opts.relPath}:${entryStat.mode}:${entryStat.dev}:${entryStat.ino}:${entryStat.nlink}:${entryStat.mtimeNs}:${entryStat.ctimeNs}:${target}`;
    } catch {
      return undefined;
    }
  }
  const kind = entryStat.isFile() ? "f" : "o";
  return `${kind}:${opts.relPath}:${entryStat.mode}:${entryStat.dev}:${entryStat.ino}:${entryStat.nlink}:${entryStat.size}:${entryStat.mtimeNs}:${entryStat.ctimeNs}`;
}

async function fingerprintSourceAdmissionDirectory(opts: {
  readonly dirPath: string;
  readonly relPrefix: string;
  readonly parentLower: string | undefined;
  readonly budget: SourceTreeBudget;
}): Promise<string | undefined> {
  let names: string[];
  try {
    names = await readdir(opts.dirPath);
  } catch {
    return undefined;
  }
  const included = names
    .filter(
      (name) =>
        !isExcludedSourceAdmissionEntry(opts.parentLower, name.toLowerCase())
    )
    .sort();
  if (included.length > opts.budget.remaining) {
    return undefined;
  }
  const tokens = await Promise.all(
    included.map((name) =>
      fingerprintSourceAdmissionEntry({
        entryPath: join(opts.dirPath, name),
        relPath: opts.relPrefix ? `${opts.relPrefix}/${name}` : name,
        nameLower: name.toLowerCase(),
        budget: opts.budget,
      })
    )
  );
  const resolvedTokens: string[] = [];
  for (const token of tokens) {
    if (token === undefined) {
      return undefined;
    }
    resolvedTokens.push(token);
  }
  return createHash("sha256").update(resolvedTokens.join("\0")).digest("hex");
}

async function fingerprintSourceAdmissionTree(
  projectRoot: string
): Promise<string | undefined> {
  let rootStat: BigIntStats;
  try {
    rootStat = await lstat(projectRoot, { bigint: true });
  } catch {
    return undefined;
  }
  if (!rootStat.isDirectory()) {
    return undefined;
  }
  const budget: SourceTreeBudget = { remaining: MAX_SOURCE_TREE_ENTRIES };
  const digest = await fingerprintSourceAdmissionDirectory({
    dirPath: projectRoot,
    relPrefix: "",
    parentLower: undefined,
    budget,
  });
  if (digest === undefined) {
    return undefined;
  }
  return `${rootStat.dev}:${rootStat.ino}:${digest}`;
}

interface StaticReviewFilesSnapshot {
  readonly projectDir: string;
  readonly composeToken: string;
  readonly hackFiles: readonly string[];
  readonly devFiles: readonly string[];
  readonly rootFiles: readonly string[];
  readonly sourceTreeToken: string;
}

async function fingerprintStaticReviewFiles(opts: {
  readonly projectRoot: string;
  readonly projectDir?: string;
  readonly composeFile: string;
  readonly originalSha256: string;
}): Promise<StaticReviewFilesSnapshot | undefined> {
  const hackDir = join(opts.projectRoot, ".hack");
  const devDir = join(opts.projectRoot, ".dev");
  const projectDir = opts.projectDir ?? hackDir;
  if (projectDir !== hackDir && projectDir !== devDir) {
    return undefined;
  }
  const composeDir = dirname(opts.composeFile);
  if (composeDir !== projectDir && composeDir !== opts.projectRoot) {
    return undefined;
  }
  const [hackFiles, devFiles, rootFiles, composeEntry, sourceTreeToken] =
    await Promise.all([
      readDirectoryFilesFingerprints(hackDir, PROJECT_CONFIG_FILES),
      readDirectoryFilesFingerprints(devDir, PROJECT_CONFIG_FILES),
      readDirectoryFilesFingerprints(opts.projectRoot, [
        ".npmrc",
        ".gitignore",
        ".ignore",
      ]),
      readDirectoryFilesFingerprints(composeDir, [basename(opts.composeFile)]),
      fingerprintSourceAdmissionTree(opts.projectRoot),
    ]);
  if (
    hackFiles === undefined ||
    devFiles === undefined ||
    rootFiles === undefined ||
    composeEntry === undefined ||
    sourceTreeToken === undefined
  ) {
    return undefined;
  }
  const composeToken = composeEntry[0];
  if (
    composeToken === undefined ||
    composeToken === "absent" ||
    !composeToken.startsWith(`${opts.originalSha256}:`)
  ) {
    return undefined;
  }
  return {
    projectDir,
    composeToken,
    hackFiles,
    devFiles,
    rootFiles,
    sourceTreeToken,
  };
}

/**
 * Compute the invalidation digest binding a static start review to the exact
 * runtime binary/home, project/directory/file/branch/profiles, original Compose
 * regular-file identity and digest, `.hack/*` and `.dev/*` config files,
 * `.npmrc`, `.gitignore`, `.ignore`, pre- and post-runtime-metadata Compose
 * JSON, `--start-managed-service` set, and managed env/file delivery payloads.
 * Returns `undefined` on non-standard directories, build/dependency selections,
 * symlinks, non-regular or unreadable files so callers fail closed and run the
 * full review.
 */
export async function computeNativeStaticStartReviewKey(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly projectDir?: string;
  readonly composeFile: string;
  readonly input: NativeProjectInput;
  readonly profiles: readonly string[];
  readonly branch?: string | null;
  readonly deferredRestore?: boolean;
  readonly buildServices: ReadonlySet<string>;
  readonly hasDependencySelection?: boolean;
  readonly runtimeMetadata?: NativeRuntimeMetadataSelection;
  readonly httpsPort?: number | null;
}): Promise<string | undefined> {
  if (
    opts.branch ||
    opts.buildServices.size > 0 ||
    opts.hasDependencySelection === true
  ) {
    return undefined;
  }
  const files = await fingerprintStaticReviewFiles({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    composeFile: opts.composeFile,
    originalSha256: opts.input.originalSha256,
  });
  if (files === undefined) {
    return undefined;
  }
  const postMetadataComposeJson = resolvePostMetadataComposeJson({
    input: opts.input,
    runtimeMetadata: opts.runtimeMetadata,
    branch: opts.branch,
    httpsPort: opts.httpsPort,
  });
  if (postMetadataComposeJson === undefined) {
    return undefined;
  }
  const managedEnvironment = canonicalRecordEntries(
    opts.input.managedEnvironment
  ).map(([service, env]) => [service, canonicalRecordEntries(env)] as const);
  const startManagedServices = Object.keys(opts.input.managedEnvironment)
    .filter(
      (name) =>
        Object.keys(opts.input.managedEnvironment[name] ?? {}).length > 0
    )
    .sort();
  const managedFiles = canonicalRecordEntries(opts.input.managedFiles);
  return createHash("sha256")
    .update(
      JSON.stringify({
        version: 3,
        binary: opts.runtime.binary,
        home: opts.runtime.home,
        projectRoot: opts.projectRoot,
        projectDir: files.projectDir,
        composeFile: opts.composeFile,
        composeToken: files.composeToken,
        hackFiles: files.hackFiles,
        devFiles: files.devFiles,
        rootFiles: files.rootFiles,
        sourceTreeToken: files.sourceTreeToken,
        branch: opts.branch ?? null,
        deferredRestore: Boolean(opts.deferredRestore && opts.branch),
        profiles: opts.profiles,
        runtimeMetadata: opts.runtimeMetadata
          ? {
              projectName: opts.runtimeMetadata.projectName,
              devHost: opts.runtimeMetadata.devHost,
              aliasHost: opts.runtimeMetadata.aliasHost,
            }
          : null,
        httpsPort: opts.httpsPort ?? null,
        originalSha256: opts.input.originalSha256,
        preMetadataComposeJson: opts.input.normalizedComposeJson,
        postMetadataComposeJson,
        startManagedServices,
        managedEnvironment,
        managedFiles,
      })
    )
    .digest("hex");
}

/**
 * Judge the adapted Compose input before hooks, image acquisition or VM boot.
 * This review grants no runtime or retained-run authority. Startup repeats its
 * review after pinning images; neither review substitutes for effect-time checks.
 * Returns the original-input identity it selected when that later review may
 * reuse it (same project, file, branch, profiles and original input).
 */
export async function requireNativeStaticStartReview(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly projectDir?: string;
  readonly composeFile: string;
  readonly input: NativeProjectInput;
  readonly profiles: readonly string[];
  readonly branch?: string | null;
  /** Retained branch identity is selected later under its existing restore proof. */
  readonly deferredRestore?: boolean;
  readonly buildServices: ReadonlySet<string>;
  readonly hasDependencySelection?: boolean;
  readonly runtimeMetadata?: NativeRuntimeMetadataSelection;
  readonly httpsPort?: number | null;
  /**
   * Optional witness from an immediately preceding `preflightNativeRestart` in
   * the same process. Reused only when the freshly prepared input matches `key`
   * byte-for-byte; any change, branch, build, dependency, or ambiguous input
   * falls back to full static review.
   */
  readonly verified?: NativeVerifiedStaticStartReview;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly signal?: AbortSignal;
}): Promise<NativeProjectReviewSelection | undefined> {
  const sentinelComposeJson = sentinelStaticReviewComposeJson({
    normalizedComposeJson: opts.input.normalizedComposeJson,
    buildServices: opts.buildServices,
  });
  if (opts.verified !== undefined && !(opts.deferredRestore && opts.branch)) {
    const currentKey = await computeNativeStaticStartReviewKey(opts);
    if (currentKey !== undefined && currentKey === opts.verified.key) {
      if (opts.signal?.aborted) {
        throw new NativeRuntimeRequestError({
          message:
            "Native runtime request was canceled before admission; no request was started.",
        });
      }
      return opts.verified.selection;
    }
  }
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const branch = opts.deferredRestore ? undefined : opts.branch;
  const signaled: typeof invokeNativeRuntime = (request) =>
    invoke({ ...request, signal: opts.signal });
  const { selection } = await selectNativeProjectReviewSelection({
    ...opts,
    branch,
    invoke: signaled,
  });
  await withNativeProjectReview({
    ...opts,
    branch,
    input: { ...opts.input, normalizedComposeJson: sentinelComposeJson },
    invoke: signaled,
    selectedIdentity: selection,
    run: ({ report }) => {
      const plan = report.plan;
      if (!(isRecord(plan) && isRecord(plan.services))) {
        throw new ClosedCliError("Native static start review is invalid.");
      }
      requireNativeShellDeliveryFits(
        selectActiveNativeProjectInput({
          input: opts.input,
          reviewedPlan: plan,
        })
      );
      const services = Object.keys(plan.services);
      const refusals = readNativeStartRefusals(report.start_refusals, services);
      if (refusals === null) {
        throw new ClosedCliError(
          "Native static start review is unavailable; update the selected native runtime and run hack doctor --native-preflight. No VM was started."
        );
      }
      const first = refusals[0];
      if (first) {
        throw new NativeRuntimeRequestError({
          message: `Native static start review refused (${first.code}); no VM was started.${nativeFailureNote(first)} Run hack doctor --native-preflight to list every static blocker.`,
          nativeCode: first.code,
          nativeMessage: first.message,
          nativeService: first.service,
          nativeStartupPhase: "static-preflight",
        });
      }
      if (plan.enrollment_compatible !== true) {
        throw new ClosedCliError(
          "Native static start review does not admit this configuration; run hack doctor --native-preflight for its blockers. No VM was started."
        );
      }
      return Promise.resolve();
    },
  });
  return selection;
}
