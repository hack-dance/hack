import { createHash, randomUUID } from "node:crypto";
import { constants, type Stats } from "node:fs";
import {
  link,
  lstat,
  mkdir,
  open,
  readdir,
  readFile,
  realpath,
  rename,
  rmdir,
  unlink,
} from "node:fs/promises";
import { basename, dirname, isAbsolute, join, relative } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { ClosedCliError, HackCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import {
  NativeRunStoreLockTimeoutError,
  nativeRunStoreIgnore,
} from "../lib/native-run-store-ignore.ts";
import { nativeHomeProcesses } from "./native-home-processes.ts";
import {
  inspectNativeProjectFinalizationLifetime,
  isNativeProjectFinalizationToken,
  type NativeProjectFinalizationToken,
  withCompletedNativeProjectFinalization,
} from "./native-project-finalization.ts";
import { inspectNativeProjectGraph } from "./native-project-inspect.ts";
import {
  invokeNativeRuntime,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";
import {
  nativeRuntimeFirstRun,
  nativeRuntimeNotSetUpError,
} from "./native-runtime-setup-state.ts";

const HEX32 = /^[a-f0-9]{32}$/;
const HEX64 = /^[a-f0-9]{64}$/;
const LIMIT = 8192;
const RECOVERY_SCHEMA = "hack.native-project-run-filesystem-recovery/v1";
const FOREIGN_SCHEMA = "hack.native-project-run-foreign-home/v1";
const SCOPE_KEYS =
  "branch,dirIdentity,homeIdentity,nativeHome,projectDir,projectRoot,rootIdentity";
// Equivalent to normalizeEnvConfigName(value) === value, with a bounded length.
const ENV_NAME = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const AWS_PROFILE = /^[A-Za-z0-9_+=,.@-]{1,128}$/;
const AWS_REGION = /^[a-z]{2}(?:-[a-z]+)+-\d+$/;
const CONTROL = /[\x00-\x1f\x7f]/;
export type NativeProjectRun = {
  /** Present only for a per-project VM. Persist the enrollment across down. */
  readonly direct?: DirectProjectBinding;
  /** Absent on foreground and legacy runs. */
  readonly detached?: true;
  readonly run: string;
  readonly owner: string;
  readonly namespace: string;
  readonly planId: string;
  /** Absent in legacy mappings; null explicitly selects base-only values. */
  readonly effectiveEnvName?: string | null;
  /** Exact selected Compose profiles; absent legacy mappings must not guess. */
  readonly profiles?: readonly string[];
  /** Public startup selector only; null means no AWS adaptation. Never credentials. */
  readonly aws?: { readonly profile: string; readonly region?: string } | null;
  /** Public gcloud ADC adapter selector; absent means none. Never credential data. */
  readonly gcloud?: { readonly mode: "file" };
  /**
   * Present when startup reviewed public runtime host metadata into this graph.
   * Retained restores must add it again; absent legacy graphs never gain it.
   */
  readonly runtimeMetadata?: true;
  /**
   * Present only when startup selected a named env while the project had no managed
   * env file, so that env selected only the per-env native files. Absent mappings
   * started with managed env files (or are legacy): a later missing file refuses.
   */
  readonly unmanagedEnvironment?: true;
  /**
   * Present only when startup selected a named env while the project had managed env
   * files but not that env's overlay, so the base values applied. The overlay must
   * still be absent; one that appears later is a changed selection.
   */
  readonly baseOnlyEnvironment?: true;
};
export type DirectProjectBinding =
  | { readonly phase: "reserving" | "idle" | "starting"; readonly boot: null }
  | { readonly phase: "running"; readonly boot: string };

function validDirect(value: unknown): value is DirectProjectBinding {
  if (!isRecord(value) || Object.keys(value).sort().join() !== "boot,phase") {
    return false;
  }
  if (value.phase === "running") {
    return typeof value.boot === "string" && DIRECT_BOOT.test(value.boot);
  }
  return (
    value.boot === null &&
    (value.phase === "reserving" ||
      value.phase === "idle" ||
      value.phase === "starting")
  );
}

const DIRECT_BOOT = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i;

/** The startup environment markers a run mapping can carry; at most one is set. */
export type NativeRunEnvironmentMarkers = Pick<
  NativeProjectRun,
  "unmanagedEnvironment" | "baseOnlyEnvironment"
>;
function isOverlay(envName: string, path: string): boolean {
  return [
    `hack.env.${envName}.yaml`,
    `hack.env.${envName}.local.yaml`,
  ].includes(basename(path));
}
function overlayPresent(
  envName: string,
  environmentFiles: readonly string[]
): boolean {
  return environmentFiles.some((path) => isOverlay(envName, path));
}
/**
 * The marker a fresh startup records for its selection: none for a base selection or
 * a named env whose overlay exists, `unmanagedEnvironment` without any managed env
 * file, and `baseOnlyEnvironment` when managed env files exist but not the overlay.
 */
export function nativeRunEnvironmentMarkers(opts: {
  readonly effectiveEnvName: string | null;
  readonly environmentFiles: readonly string[];
}): NativeRunEnvironmentMarkers {
  const selected = opts.effectiveEnvName;
  if (selected === null) {
    return {};
  }
  if (opts.environmentFiles.length === 0) {
    return { unmanagedEnvironment: true };
  }
  return overlayPresent(selected, opts.environmentFiles)
    ? {}
    : { baseOnlyEnvironment: true };
}
/** A managed env file that appeared or was removed since a run started. */
export type NativeRunEnvironmentChange = {
  readonly change: "appeared" | "removed";
  /** Project-relative file name(s) only; never contents. */
  readonly file: string;
};
type ChangedPath =
  | { readonly change: "appeared"; readonly path: string }
  | { readonly change: "removed"; readonly envName: string };
/** The one comparison behind both exported checks; undefined means unchanged. */
function changedEnvironmentFile(opts: {
  readonly run: NativeRunEnvironmentMarkers & { readonly envName: string };
  readonly environmentFiles: readonly string[];
}): ChangedPath | undefined {
  const { envName } = opts.run;
  const overlay = opts.environmentFiles.find((path) =>
    isOverlay(envName, path)
  );
  if (opts.run.unmanagedEnvironment === true) {
    const appeared = overlay ?? opts.environmentFiles[0];
    return appeared === undefined
      ? undefined
      : { change: "appeared", path: appeared };
  }
  if (opts.run.baseOnlyEnvironment === true) {
    return overlay === undefined
      ? undefined
      : { change: "appeared", path: overlay };
  }
  return overlay === undefined ? { change: "removed", envName } : undefined;
}
/**
 * Whether the managed env files a run's recorded selection needs are unchanged. A base
 * selection needs none. A named selection needs its overlay (`hack.env.<env>.yaml` or
 * `hack.env.<env>.local.yaml`), except a run recorded as started without any managed
 * env file (there must still be none) or without the overlay (it must still be
 * absent). A legacy mapping without a recorded selection never qualifies.
 */
export function nativeRunEnvironmentAvailable(opts: {
  readonly run: Pick<
    NativeProjectRun,
    "effectiveEnvName" | "unmanagedEnvironment" | "baseOnlyEnvironment"
  >;
  readonly environmentFiles: readonly string[];
}): boolean {
  const selected = opts.run.effectiveEnvName;
  if (selected === undefined) {
    return false;
  }
  return (
    selected === null ||
    changedEnvironmentFile({
      run: { ...opts.run, envName: selected },
      environmentFiles: opts.environmentFiles,
    }) === undefined
  );
}
/**
 * The managed env file whose appearance or removal changed a recorded named selection,
 * named relative to the project root (a file outside it by its base name), or
 * undefined when nothing changed or the selection is a base or legacy one.
 */
export function nativeRunEnvironmentChange(opts: {
  readonly run: Pick<
    NativeProjectRun,
    "effectiveEnvName" | "unmanagedEnvironment" | "baseOnlyEnvironment"
  >;
  readonly environmentFiles: readonly string[];
  readonly projectRoot: string;
  readonly projectDir: string;
}): NativeRunEnvironmentChange | undefined {
  const selected = opts.run.effectiveEnvName;
  if (selected === undefined || selected === null) {
    return undefined;
  }
  const changed = changedEnvironmentFile({
    run: { ...opts.run, envName: selected },
    environmentFiles: opts.environmentFiles,
  });
  if (changed === undefined) {
    return undefined;
  }
  const label = (path: string) => {
    const name = relative(opts.projectRoot, path);
    return name === "" || name.startsWith("..") || isAbsolute(name)
      ? basename(path)
      : name;
  };
  if (changed.change === "appeared") {
    return { change: "appeared", file: label(changed.path) };
  }
  const overlay = label(
    join(opts.projectDir, `hack.env.${changed.envName}.yaml`)
  );
  const local = label(
    join(opts.projectDir, `hack.env.${changed.envName}.local.yaml`)
  );
  return { change: "removed", file: `${overlay} or ${local}` };
}
/**
 * How to apply a changed env file set: start again with the files as they are now. A
 * removed overlay can also be restored to keep the run; a project with down hooks needs
 * it restored for `hack down`, which runs them with the values the run started with.
 */
export function nativeRunEnvironmentRemedy(opts: {
  readonly change: NativeRunEnvironmentChange;
  /** The command the caller refused, e.g. `hack restart`. */
  readonly retry: string;
}): string {
  return opts.change.change === "appeared"
    ? "Run hack down, then hack up, to start with it"
    : `Restore it and run ${opts.retry} again, or run hack down (with it restored if the project has down hooks), then hack up, to start without it`;
}
/** "<file> appeared since this run started" or "<file> was removed since ..." */
export function describeNativeRunEnvironmentChange(
  change: NativeRunEnvironmentChange
): string {
  return change.change === "appeared"
    ? `${change.file} appeared since this run started`
    : `${change.file} was removed since this run started`;
}
export type NativeProjectRunScope = {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly nativeHome: string;
  readonly branch: string | null;
};
/** Integrity or ownership refusal of the saved mapping: closed, no stack. */
function refused(): Error {
  return new ClosedCliError(
    "Native project run mapping is unsafe, changed, or owned by another run; inspect native state before recovery."
  );
}
function validGcloud(value: unknown): boolean {
  return (
    isRecord(value) &&
    Object.keys(value).join() === "mode" &&
    value.mode === "file"
  );
}
function validAws(value: unknown): boolean {
  return (
    value === null ||
    (isRecord(value) &&
      ["profile", "profile,region"].includes(
        Object.keys(value).sort().join()
      ) &&
      typeof value.profile === "string" &&
      AWS_PROFILE.test(value.profile) &&
      (!Object.hasOwn(value, "region") ||
        (typeof value.region === "string" &&
          value.region.length <= 64 &&
          AWS_REGION.test(value.region))))
  );
}
export function normalizeNativeProfiles(
  profiles: readonly string[] = []
): string[] {
  if (
    profiles.length > 64 ||
    Buffer.byteLength(JSON.stringify(profiles)) > 4096 ||
    profiles.some(
      (profile) =>
        typeof profile !== "string" ||
        !profile ||
        Buffer.byteLength(profile) > 256 ||
        CONTROL.test(profile)
    )
  ) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: "Native profiles require at most 64 bounded nonempty names.",
    });
  }
  return [...new Set(profiles)].sort();
}
function validProfiles(value: unknown): boolean {
  if (!Array.isArray(value)) {
    return false;
  }
  try {
    return (
      JSON.stringify(normalizeNativeProfiles(value)) === JSON.stringify(value)
    );
  } catch {
    return false;
  }
}
/** Mapping key sets written before the startup selectors were complete. */
const LEGACY_KEY_SETS = [
  "namespace,owner,planId,run",
  "effectiveEnvName,namespace,owner,planId,run",
  "aws,effectiveEnvName,namespace,owner,planId,run",
];
/** A complete mapping holds these keys plus any of {@link OPTIONAL_KEYS}. */
const SELECTED_KEYS =
  "aws,effectiveEnvName,namespace,owner,planId,profiles,run";
const OPTIONAL_KEYS = new Set([
  "direct",
  "detached",
  "baseOnlyEnvironment",
  "gcloud",
  "runtimeMetadata",
  "unmanagedEnvironment",
]);
function validKeys(value: Record<string, unknown>): boolean {
  const keys = Object.keys(value).sort();
  return (
    LEGACY_KEY_SETS.includes(keys.join()) ||
    keys.filter((key) => !OPTIONAL_KEYS.has(key)).join() === SELECTED_KEYS
  );
}
function validEnvironmentMarkers(value: Record<string, unknown>): boolean {
  const unmanaged = Object.hasOwn(value, "unmanagedEnvironment");
  const baseOnly = Object.hasOwn(value, "baseOnlyEnvironment");
  return (
    !(unmanaged && baseOnly) &&
    (!unmanaged || value.unmanagedEnvironment === true) &&
    (!baseOnly || value.baseOnlyEnvironment === true) &&
    (!(unmanaged || baseOnly) || typeof value.effectiveEnvName === "string")
  );
}
export function validNativeProjectRun(
  value: unknown
): value is NativeProjectRun {
  return (
    isRecord(value) &&
    validKeys(value) &&
    (!Object.hasOwn(value, "direct") ||
      (validDirect(value.direct) &&
        value.aws === null &&
        !Object.hasOwn(value, "gcloud"))) &&
    (!Object.hasOwn(value, "detached") || value.detached === true) &&
    (!Object.hasOwn(value, "gcloud") || validGcloud(value.gcloud)) &&
    (!Object.hasOwn(value, "runtimeMetadata") ||
      value.runtimeMetadata === true) &&
    validEnvironmentMarkers(value) &&
    (!Object.hasOwn(value, "aws") || validAws(value.aws)) &&
    (!Object.hasOwn(value, "profiles") || validProfiles(value.profiles)) &&
    (!Object.hasOwn(value, "effectiveEnvName") ||
      value.effectiveEnvName === null ||
      (typeof value.effectiveEnvName === "string" &&
        value.effectiveEnvName.length <= 128 &&
        ENV_NAME.test(value.effectiveEnvName))) &&
    typeof value.run === "string" &&
    HEX32.test(value.run) &&
    typeof value.owner === "string" &&
    HEX32.test(value.owner) &&
    typeof value.namespace === "string" &&
    HEX64.test(value.namespace) &&
    typeof value.planId === "string" &&
    HEX64.test(value.planId)
  );
}
async function directory(path: string) {
  const info = await lstat(path);
  if (!info.isDirectory() || info.isSymbolicLink()) {
    throw refused();
  }
  return { dev: info.dev, ino: info.ino };
}
async function scope(opts: NativeProjectRunScope) {
  if (
    opts.branch !== null &&
    (!opts.branch || opts.branch.length > 256 || CONTROL.test(opts.branch))
  ) {
    throw refused();
  }
  const projectRoot = await realpath(opts.projectRoot);
  await directory(opts.projectDir);
  const projectDir = await realpath(opts.projectDir);
  const child = relative(projectRoot, projectDir);
  if (child !== ".hack" && child !== ".dev") {
    throw refused();
  }
  const nativeHome = await realpath(opts.nativeHome);
  return {
    projectRoot,
    projectDir,
    nativeHome,
    branch: opts.branch,
    rootIdentity: await directory(projectRoot),
    dirIdentity: await directory(projectDir),
    homeIdentity: await directory(nativeHome),
  };
}
type StopObservation = {
  /** @internal Inject a publication at the open/stat boundary in tests. */
  readonly afterOpen?: (path: string) => Promise<void>;
  /** @internal Change the published name before the single reopen. */
  readonly beforeReopen?: (path: string) => Promise<void>;
};

function privateMapping(info: Stats) {
  return (
    info.isFile() &&
    info.uid === process.getuid?.() &&
    (info.mode & 0o777) === 0o600 &&
    info.size > 0 &&
    info.size <= LIMIT
  );
}

/** An external down can rename idle over running after the observer opens
 * running. Never parse the unlinked file. Pin the new name once and require
 * a stable private read of that inode. Writers and other readers never retry. */
async function readStopReplacement(
  path: string,
  previous: Stats,
  stop: StopObservation
) {
  const named = await lstat(path);
  if (
    !privateMapping(named) ||
    named.nlink !== 1 ||
    (named.dev === previous.dev && named.ino === previous.ino)
  ) {
    throw refused();
  }
  await stop.beforeReopen?.(path);
  const { identity, value } = await readRecoveryFile(path);
  if (identity.dev !== named.dev || identity.ino !== named.ino) {
    throw refused();
  }
  return value;
}

async function read(path: string, stop?: StopObservation): Promise<unknown> {
  const fd = await open(
    path,
    constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW
  );
  try {
    if (stop?.afterOpen) {
      await stop.afterOpen(path);
    }
    const stat = await fd.stat();
    if (stop && !privateMapping(stat)) {
      throw refused();
    }
    if (stop && stat.nlink === 0) {
      return await readStopReplacement(path, stat, stop);
    }
    if (
      !stat.isFile() ||
      stat.nlink !== 1 ||
      stat.size > LIMIT ||
      (stat.mode & 0o777) !== 0o600
    ) {
      throw refused();
    }
    const buffer = Buffer.alloc(LIMIT + 1);
    const { bytesRead } = await fd.read(buffer, 0, buffer.length, 0);
    if (bytesRead !== stat.size || bytesRead > LIMIT) {
      throw refused();
    }
    return JSON.parse(
      new TextDecoder("utf-8", { fatal: true }).decode(
        buffer.subarray(0, bytesRead)
      )
    ) as unknown;
  } finally {
    await fd.close();
  }
}
async function write(path: string, value: string) {
  const fd = await open(
    path,
    constants.O_CREAT |
      constants.O_EXCL |
      constants.O_WRONLY |
      constants.O_NOFOLLOW,
    0o600
  );
  try {
    await fd.writeFile(value);
    await fd.sync();
  } finally {
    await fd.close();
  }
}
async function sync(path: string) {
  const fd = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    await fd.sync();
  } finally {
    await fd.close();
  }
}
async function verifyIgnore(ignore: string) {
  const fd = await open(
    ignore,
    constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW
  );
  try {
    const info = await fd.stat();
    if (!info.isFile() || info.size !== 2) {
      throw refused();
    }
    const bytes = Buffer.alloc(3);
    const result = await fd.read(bytes, 0, 3, 0);
    if (result.bytesRead !== 2 || bytes.subarray(0, 2).toString() !== "*\n") {
      throw refused();
    }
  } finally {
    await fd.close();
  }
}
async function paths(
  opts: NativeProjectRunScope,
  create: boolean,
  kind: "run" | "restart" | "down-hooks" | "lost-removal" = "run"
) {
  const identity = await scope(opts);
  const internal = join(identity.projectDir, ".internal");
  const root = join(internal, "native-runs");
  for (const path of [internal, root]) {
    if (create) {
      try {
        await mkdir(path, { mode: 0o700 });
      } catch (error) {
        if (!isRecord(error) || error.code !== "EEXIST") {
          throw error;
        }
      }
    }
    await directory(path);
  }
  const ignore = join(root, ".gitignore");
  try {
    await nativeRunStoreIgnore({
      path: ignore,
      create,
      read: () => verifyIgnore(ignore),
      initialize: async () => {
        try {
          await write(ignore, "*\n");
        } catch (error) {
          if (!isRecord(error) || error.code !== "EEXIST") {
            throw error;
          }
        }
        await verifyIgnore(ignore);
      },
    });
  } catch (error) {
    if (error instanceof NativeRunStoreLockTimeoutError) {
      throw error;
    }
    throw refused();
  }
  const key = createHash("sha256")
    .update(JSON.stringify(identity.branch))
    .digest("hex");
  const suffix = kind === "run" ? "" : `.${kind}`;
  return {
    identity,
    root,
    file: join(root, `${key}${suffix}.json`),
    lock: join(root, `${key}${suffix}.lock`),
  };
}

/** Validated, excluded run mapping location for adjacent per-attempt diagnostics. */
export async function nativeRunMappingPath(
  scope: NativeProjectRunScope,
  create: boolean
) {
  return (await paths(scope, create)).file;
}

export type NativeRestartIntent = {
  readonly phase: "prepared" | "cleaned";
  readonly run: NativeProjectRun;
  readonly finalization: NativeProjectFinalizationToken;
};
/**
 * The private directory and the operation lock path shared by restart,
 * filesystem recovery and data removal. Creates the excluded directory.
 */
export async function nativeRestartOperationLock(
  opts: NativeProjectRunScope
): Promise<{ readonly root: string; readonly lock: string }> {
  const p = await paths(opts, true, "restart");
  return { root: p.root, lock: `${p.lock}.operation` };
}
/** Serialize cleanup and replacement hooks; uncertain abandoned ownership requires inspection. */
export function withNativeRestartLock<T>(
  opts: NativeProjectRunScope,
  action: (release: () => Promise<void>) => Promise<T>
): Promise<T> {
  return withVerifiedNativeRestartLock(opts, action);
}

/** Keep the directory open across external work and verify it before effects. */
export async function withVerifiedNativeRestartLock<T>(
  opts: NativeProjectRunScope,
  action: (
    release: () => Promise<void>,
    verify: () => Promise<void>
  ) => Promise<T>
): Promise<T> {
  const { lock } = await nativeRestartOperationLock(opts);
  try {
    await mkdir(lock, { mode: 0o700 });
  } catch {
    throw new ClosedCliError(
      "Native restart is already owned or was interrupted; inspect the pending restart before recovery."
    );
  }
  const held = await heldDirectory(lock);
  let released = false;
  const release = async () => {
    if (!released) {
      released = true;
      await releaseHeldDirectory(lock, held);
    }
  };
  try {
    return await action(release, held.verify);
  } finally {
    await release();
  }
}
function restartRecord(value: unknown, identity: unknown): NativeRestartIntent {
  if (
    !(
      isRecord(value) && isNativeProjectFinalizationToken(value.finalization)
    ) ||
    (value.phase !== "prepared" && value.phase !== "cleaned")
  ) {
    throw refused();
  }
  const run = record(value, identity);
  const finalization = value.finalization;
  if (
    run.run !== finalization.run ||
    run.owner !== finalization.owner ||
    run.namespace !== finalization.namespace ||
    run.planId !== finalization.planId
  ) {
    throw refused();
  }
  return { phase: value.phase, run, finalization };
}
/** Persist the selected old owner before cleanup so a failed restart never falls back to fresh data. */
export async function saveNativeRestartIntent(
  opts: NativeProjectRunScope & { readonly intent: NativeRestartIntent }
): Promise<void> {
  const p = await paths(opts, true, "restart");
  const value = { version: 1, scope: p.identity, ...opts.intent };
  restartRecord(value, p.identity);
  await mkdir(p.lock, { mode: 0o700 });
  const temp = join(p.root, `${randomUUID()}.tmp`);
  try {
    await write(temp, JSON.stringify(value));
    await link(temp, p.file);
    await unlink(temp);
    await sync(p.root);
  } finally {
    await unlink(temp).catch((error: unknown) => {
      if (!isRecord(error) || error.code !== "ENOENT") {
        throw error;
      }
    });
    await rmdir(p.lock);
  }
}
export async function loadNativeRestartIntent(
  opts: NativeProjectRunScope
): Promise<NativeRestartIntent | null> {
  await scope(opts);
  try {
    const p = await paths(opts, false, "restart");
    return restartRecord(await read(p.file), p.identity);
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return null;
    }
    throw refused();
  }
}
/** Only readiness from the exact replacement may retire its pending restart intent. */
export async function removeNativeRestartIntent(
  opts: NativeProjectRunScope & { readonly expected: NativeRestartIntent }
): Promise<void> {
  const p = await paths(opts, false, "restart");
  await mkdir(p.lock, { mode: 0o700 });
  try {
    const current = restartRecord(await read(p.file), p.identity);
    if (JSON.stringify(current) !== JSON.stringify(opts.expected)) {
      throw refused();
    }
    await unlink(p.file);
    await sync(p.root);
  } finally {
    await rmdir(p.lock);
  }
}
/**
 * What {@link retireCleanedNativeRestart} did. Only `retired` changed anything.
 * - `none`: nothing to retire (no intent, a `prepared` one, or another run's).
 * - `locked`: the operation lock (`lock`) is held by a restart, a filesystem
 *   recovery or a data removal, live or interrupted before HACK-2096.
 * - `running`: under the lock, the run no longer read as stopped with its data
 *   retained; whoever resumed it owns the intent.
 * - `unconfirmed`: the inspect under the lock failed (for example the provider
 *   stayed busy past the wait), so the run could not be confirmed stopped.
 * - `unreadable`: the intent could not be read, or removed once read.
 */
export type NativeRestartRetirement =
  | {
      readonly status:
        | "retired"
        | "none"
        | "running"
        | "unconfirmed"
        | "unreadable";
    }
  | { readonly status: "locked"; readonly lock: string };
/**
 * After `hack down --recover` confirmed `run` stopped with its data retained,
 * retire a pending restart of that run whose old run was already cleaned
 * (HACK-2096). Such an intent is left by a replacement start that ended before
 * readiness, for example when its VM was lost. Its old run is stopped and
 * finalized, and its replacement is now retired with the same retained data, so
 * the project is an ordinary stopped project that `hack up` resumes, as after a
 * restart canceled once its cleanup finished.
 *
 * The intent and the run are read again under the operation lock: a restart,
 * recovery or removal may have acted between the down and the lock, so
 * `stillStopped` must confirm there that the run is still
 * `stopped-data-retained`. A `prepared` intent (the old run's stop is
 * unconfirmed), an intent for another run, a held lock and a run that no longer
 * reads as stopped leave the intent alone. Nothing here fails the down that
 * already succeeded: an intent that cannot be read is reported, not retired.
 */
export async function retireCleanedNativeRestart(
  opts: NativeProjectRunScope & {
    readonly run: string;
    readonly stillStopped: () => Promise<boolean>;
  }
): Promise<NativeRestartRetirement> {
  const pending = (intent: NativeRestartIntent | null) =>
    intent?.phase === "cleaned" && intent.run.run === opts.run;
  const read = () =>
    loadNativeRestartIntent(opts).then(
      (intent) => ({ intent }),
      () => undefined
    );
  const first = await read();
  if (!first) {
    return { status: "unreadable" };
  }
  if (!pending(first.intent)) {
    return { status: "none" };
  }
  const { lock } = await nativeRestartOperationLock(opts);
  let entered = false;
  try {
    return await withNativeRestartLock(
      opts,
      async (): Promise<NativeRestartRetirement> => {
        entered = true;
        const current = await read();
        if (!current) {
          return { status: "unreadable" };
        }
        if (!(current.intent && pending(current.intent))) {
          return { status: "none" };
        }
        const stopped = await opts.stillStopped().then(
          (value) => (value ? "stopped" : "running"),
          () => "unconfirmed" as const
        );
        if (stopped !== "stopped") {
          return { status: stopped };
        }
        try {
          await removeNativeRestartIntent({
            ...opts,
            expected: current.intent,
          });
        } catch {
          return { status: "unreadable" };
        }
        return { status: "retired" };
      }
    );
  } catch (error) {
    if (!entered) {
      // A live restart, recovery or removal (or a restart interrupted before
      // HACK-2096) holds the lock; the intent stays for it.
      return { status: "locked", lock };
    }
    throw error;
  }
}
function record(value: unknown, identity: unknown): NativeProjectRun {
  if (
    !isRecord(value) ||
    value.version !== 1 ||
    JSON.stringify(value.scope) !== JSON.stringify(identity) ||
    !validNativeProjectRun(value.run)
  ) {
    throw refused();
  }
  return value.run;
}

type DirectoryIdentity = { readonly dev: number; readonly ino: number };
type RunScopeIdentity = Awaited<ReturnType<typeof scope>>;
type RecoveryPaths = Awaited<ReturnType<typeof paths>>;

export type NativeProjectRunFilesystemInspection = {
  readonly schema: typeof RECOVERY_SCHEMA;
  readonly selectionSha256: string;
  readonly mappingSha256: string;
  readonly run: NativeProjectRun;
  readonly oldDevice: number;
  readonly newDevice: number;
  readonly qualification: "explicit-legacy-rebind-original-volume-continuity-unproven";
};

export type NativeProjectRunFilesystemRecovery =
  NativeProjectRunFilesystemInspection & {
    readonly repaired: true;
    readonly auditPath: string;
  };

function sameIdentity(
  value: unknown,
  expected: DirectoryIdentity,
  oldDevice: number
): boolean {
  return (
    isRecord(value) &&
    Object.keys(value).sort().join() === "dev,ino" &&
    typeof value.dev === "number" &&
    Number.isSafeInteger(value.dev) &&
    value.dev === oldDevice &&
    value.ino === expected.ino
  );
}

async function readRecoveryFile(path: string): Promise<{
  bytes: Buffer;
  value: unknown;
  identity: DirectoryIdentity;
}> {
  const fd = await open(
    path,
    constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW
  );
  try {
    const before = await fd.stat();
    if (!privateMapping(before) || before.nlink !== 1) {
      throw refused();
    }
    const bytes = Buffer.alloc(before.size);
    const result = await fd.read(bytes, 0, bytes.length, 0);
    const after = await fd.stat();
    const named = await lstat(path);
    if (
      result.bytesRead !== bytes.length ||
      before.dev !== after.dev ||
      before.ino !== after.ino ||
      before.size !== after.size ||
      before.mtimeMs !== after.mtimeMs ||
      before.ctimeMs !== after.ctimeMs ||
      named.dev !== after.dev ||
      named.ino !== after.ino ||
      !named.isFile() ||
      named.isSymbolicLink() ||
      after.nlink !== 1 ||
      after.uid !== process.getuid?.() ||
      (after.mode & 0o777) !== 0o600
    ) {
      throw refused();
    }
    const value: unknown = JSON.parse(
      new TextDecoder("utf-8", { fatal: true }).decode(bytes)
    );
    return { bytes, value, identity: { dev: after.dev, ino: after.ino } };
  } finally {
    await fd.close();
  }
}

async function preserveRecoveryAudit(
  path: string,
  expected: string
): Promise<void> {
  const limit = LIMIT * 2 + 4096;
  if (Buffer.byteLength(expected) > limit) {
    throw refused();
  }
  try {
    await write(path, expected);
    return;
  } catch (error) {
    if (!isRecord(error) || error.code !== "EEXIST") {
      throw error;
    }
  }
  const fd = await open(
    path,
    constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW
  );
  try {
    const before = await fd.stat();
    if (
      !before.isFile() ||
      before.nlink !== 1 ||
      before.uid !== process.getuid?.() ||
      (before.mode & 0o777) !== 0o600 ||
      before.size !== Buffer.byteLength(expected) ||
      before.size > limit
    ) {
      throw refused();
    }
    const bytes = Buffer.alloc(before.size);
    const read = await fd.read(bytes, 0, bytes.length, 0);
    const after = await fd.stat();
    const named = await lstat(path);
    if (
      read.bytesRead !== bytes.length ||
      !bytes.equals(Buffer.from(expected)) ||
      before.dev !== after.dev ||
      before.ino !== after.ino ||
      before.mtimeMs !== after.mtimeMs ||
      before.ctimeMs !== after.ctimeMs ||
      named.dev !== after.dev ||
      named.ino !== after.ino ||
      !named.isFile() ||
      named.nlink !== 1
    ) {
      throw refused();
    }
  } finally {
    await fd.close();
  }
}

function oldMapping(
  value: unknown,
  current: RunScopeIdentity
): {
  readonly oldDevice: number;
  readonly run: NativeProjectRun;
  readonly next: string;
} {
  if (
    !isRecord(value) ||
    Object.keys(value).sort().join() !== "run,scope,version" ||
    value.version !== 1 ||
    !validNativeProjectRun(value.run) ||
    !isRecord(value.scope) ||
    Object.keys(value.scope).sort().join() !== SCOPE_KEYS
  ) {
    throw refused();
  }
  const stored = value.scope;
  const oldRoot = stored.rootIdentity;
  if (
    !isRecord(oldRoot) ||
    typeof oldRoot.dev !== "number" ||
    !Number.isSafeInteger(oldRoot.dev) ||
    oldRoot.dev <= 0
  ) {
    throw refused();
  }
  const oldDevice = oldRoot.dev;
  if (
    oldDevice === current.rootIdentity.dev ||
    current.rootIdentity.dev !== current.dirIdentity.dev ||
    current.rootIdentity.dev !== current.homeIdentity.dev ||
    stored.projectRoot !== current.projectRoot ||
    stored.projectDir !== current.projectDir ||
    stored.nativeHome !== current.nativeHome ||
    stored.branch !== current.branch ||
    !sameIdentity(oldRoot, current.rootIdentity, oldDevice) ||
    !sameIdentity(stored.dirIdentity, current.dirIdentity, oldDevice) ||
    !sameIdentity(stored.homeIdentity, current.homeIdentity, oldDevice)
  ) {
    throw refused();
  }
  const next = JSON.stringify({ ...value, scope: current });
  if (
    Buffer.byteLength(next) > LIMIT ||
    JSON.stringify(value.run) !== JSON.stringify(JSON.parse(next).run)
  ) {
    throw refused();
  }
  return { oldDevice, run: value.run, next };
}

async function absentPath(path: string): Promise<void> {
  try {
    await lstat(path);
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return;
    }
    throw refused();
  }
  throw refused();
}

async function recoveryLocksAbsent(p: RecoveryPaths): Promise<void> {
  const restartFile = `${p.file.slice(0, -5)}.restart.json`;
  const restartLock = `${p.lock.slice(0, -5)}.restart.lock`;
  await Promise.all([
    absentPath(p.lock),
    absentPath(`${p.lock}.operation`),
    absentPath(restartFile),
    absentPath(restartLock),
    absentPath(`${restartLock}.operation`),
  ]);
}

async function recoveryDirectories(p: RecoveryPaths): Promise<void> {
  for (const path of [
    p.identity.projectRoot,
    p.identity.projectDir,
    p.identity.nativeHome,
    join(p.identity.projectDir, ".internal"),
    p.root,
  ]) {
    const metadata = await lstat(path);
    if (
      !metadata.isDirectory() ||
      metadata.isSymbolicLink() ||
      metadata.uid !== process.getuid?.() ||
      (metadata.mode & 0o022) !== 0 ||
      (path === p.root && (metadata.mode & 0o777) !== 0o700)
    ) {
      throw refused();
    }
  }
}

async function heldDirectory(path: string) {
  const fd = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const metadata = await fd.stat();
    if (
      !metadata.isDirectory() ||
      metadata.uid !== process.getuid?.() ||
      (metadata.mode & 0o777) !== 0o700
    ) {
      throw refused();
    }
    const verify = async () => {
      const named = await lstat(path);
      const held = await fd.stat();
      if (
        !named.isDirectory() ||
        named.isSymbolicLink() ||
        named.dev !== metadata.dev ||
        named.ino !== metadata.ino ||
        held.dev !== metadata.dev ||
        held.ino !== metadata.ino ||
        named.uid !== metadata.uid ||
        (named.mode & 0o777) !== 0o700
      ) {
        throw refused();
      }
    };
    await verify();
    return { verify, close: () => fd.close() };
  } catch (error) {
    await fd.close();
    throw error;
  }
}

async function releaseHeldDirectory(
  path: string,
  held: Awaited<ReturnType<typeof heldDirectory>>
) {
  try {
    await held.verify();
    await rmdir(path);
  } finally {
    await held.close();
  }
}

async function verifySelectedMappingPath(
  path: string,
  selected: Buffer,
  identity: DirectoryIdentity
): Promise<() => Promise<void>> {
  const fd = await open(
    path,
    constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW
  );
  try {
    const before = await fd.stat();
    if (
      !before.isFile() ||
      before.nlink !== 1 ||
      before.uid !== process.getuid?.() ||
      (before.mode & 0o777) !== 0o600 ||
      before.size !== selected.length ||
      before.dev !== identity.dev ||
      before.ino !== identity.ino
    ) {
      throw refused();
    }
    const bytes = Buffer.alloc(selected.length);
    const read = await fd.read(bytes, 0, bytes.length, 0);
    const after = await fd.stat();
    const named = await lstat(path);
    if (
      read.bytesRead !== bytes.length ||
      !bytes.equals(selected) ||
      before.dev !== after.dev ||
      before.ino !== after.ino ||
      before.mtimeMs !== after.mtimeMs ||
      before.ctimeMs !== after.ctimeMs ||
      named.dev !== after.dev ||
      named.ino !== after.ino ||
      named.nlink !== 1 ||
      named.uid !== process.getuid?.() ||
      (named.mode & 0o777) !== 0o600
    ) {
      throw refused();
    }
    return () => fd.close();
  } catch (error) {
    await fd.close();
    throw error;
  }
}

async function nativeRecoveryAuthority(opts: {
  readonly p: RecoveryPaths;
  readonly run: NativeProjectRun;
  readonly oldDevice: number;
  readonly runtime: NativeRuntimeSelection;
  readonly invoke?: typeof invokeNativeRuntime;
}): Promise<void> {
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const [graph, status] = await Promise.all([
    inspectNativeProjectGraph({
      runtime: opts.runtime,
      projectRoot: opts.p.identity.projectRoot,
      run: opts.run.run,
      invoke,
    }),
    invoke({
      runtime: opts.runtime,
      cwd: opts.p.identity.projectRoot,
      args: ["runtime", "status", "--json"],
      timeoutMs: 30_000,
    }),
  ]);
  const receipt = isRecord(graph) ? graph.receipt : undefined;
  const source = isRecord(receipt) ? receipt.source : undefined;
  const shared = isRecord(source) ? source.shared : undefined;
  const share = isRecord(status) ? status.project_share : undefined;
  if (
    !isRecord(graph) ||
    graph.journal_incomplete !== false ||
    !isRecord(receipt) ||
    receipt.run !== opts.run.run ||
    receipt.owner !== opts.run.owner ||
    receipt.namespace !== opts.run.namespace ||
    receipt.plan_id !== opts.run.planId ||
    !["ready-observed", "stopped-data-retained"].includes(
      String(receipt.phase)
    ) ||
    !isRecord(status) ||
    status.phase !== "running" ||
    status.process_alive !== true ||
    status.persistent_disks_identified !== true ||
    !isRecord(share) ||
    share.project !== opts.p.identity.projectRoot ||
    share.device !== opts.p.identity.rootIdentity.dev ||
    share.inode !== opts.p.identity.rootIdentity.ino ||
    share.unfiltered_source !== true ||
    !isRecord(shared) ||
    shared.project !== share.project ||
    shared.guest_path !== share.guest_path ||
    shared.inode !== share.inode ||
    shared.device !== opts.oldDevice ||
    shared.unfiltered_source !== true
  ) {
    throw refused();
  }
}

async function recoverySelection(opts: {
  readonly scope: NativeProjectRunScope;
  readonly runtime: NativeRuntimeSelection;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly heldLocks?: boolean;
}): Promise<{
  readonly inspection: NativeProjectRunFilesystemInspection;
  readonly p: RecoveryPaths;
  readonly bytes: Buffer;
  readonly fileIdentity: DirectoryIdentity;
  readonly next: string;
}> {
  const p = await paths(opts.scope, false);
  await recoveryDirectories(p);
  if (!opts.heldLocks) {
    await recoveryLocksAbsent(p);
  }
  const { bytes, value, identity } = await readRecoveryFile(p.file);
  const mapping = oldMapping(value, p.identity);
  await nativeRecoveryAuthority({
    p,
    run: mapping.run,
    oldDevice: mapping.oldDevice,
    runtime: opts.runtime,
    invoke: opts.invoke,
  });
  const mappingSha256 = createHash("sha256").update(bytes).digest("hex");
  const selected = {
    schema: RECOVERY_SCHEMA,
    mappingSha256,
    fileIdentity: identity,
    scope: p.identity,
    oldDevice: mapping.oldDevice,
    run: mapping.run,
  };
  const inspection: NativeProjectRunFilesystemInspection = {
    schema: RECOVERY_SCHEMA,
    selectionSha256: createHash("sha256")
      .update(JSON.stringify(selected))
      .digest("hex"),
    mappingSha256,
    run: mapping.run,
    oldDevice: mapping.oldDevice,
    newDevice: p.identity.rootIdentity.dev,
    qualification: "explicit-legacy-rebind-original-volume-continuity-unproven",
  };
  return { inspection, p, bytes, fileIdentity: identity, next: mapping.next };
}

/** Inspect an exact legacy device renumbering without changing frontend or native state. */
export async function inspectNativeProjectRunFilesystemRecovery(opts: {
  readonly scope: NativeProjectRunScope;
  readonly runtime: NativeRuntimeSelection;
  readonly invoke?: typeof invokeNativeRuntime;
}): Promise<NativeProjectRunFilesystemInspection> {
  return (await recoverySelection(opts)).inspection;
}

export type NativeProjectRunCurrentInspection = {
  readonly schema: typeof CURRENT_SCHEMA;
  readonly state: "current";
  readonly mappingSha256: string;
  readonly run: NativeProjectRun;
  /** Absent when the native graph cannot be read, for example while the pool is stopped. */
  readonly graph: {
    readonly phase: string;
    readonly ownershipMatches: boolean;
  } | null;
  readonly repairRequired: false;
};

const CURRENT_SCHEMA = "hack.native-project-run-mapping-inspection/v1";
const GRAPH_PHASE = /^[a-z][a-z-]{0,63}$/;

async function currentGraph(opts: {
  readonly projectRoot: string;
  readonly run: NativeProjectRun;
  readonly runtime: NativeRuntimeSelection;
  readonly invoke?: typeof invokeNativeRuntime;
}): Promise<NativeProjectRunCurrentInspection["graph"]> {
  let observed: unknown;
  try {
    observed = await inspectNativeProjectGraph({
      runtime: opts.runtime,
      projectRoot: opts.projectRoot,
      run: opts.run.run,
      invoke: opts.invoke ?? invokeNativeRuntime,
    });
  } catch {
    return null;
  }
  const receipt = isRecord(observed) ? observed.receipt : undefined;
  if (
    !(
      isRecord(receipt) &&
      typeof receipt.phase === "string" &&
      GRAPH_PHASE.test(receipt.phase)
    )
  ) {
    return null;
  }
  return {
    phase: receipt.phase,
    ownershipMatches:
      isRecord(observed) &&
      observed.journal_incomplete === false &&
      receipt.run === opts.run.run &&
      receipt.owner === opts.run.owner &&
      receipt.namespace === opts.run.namespace &&
      receipt.plan_id === opts.run.planId,
  };
}

/**
 * Read-only Doctor inspection of the saved run mapping. A mapping that still
 * matches this checkout is reported with its native graph phase and whether the
 * graph's ownership matches it; nothing needs repair. Only a mapping whose scope
 * no longer matches falls through to the foreign-home inspection (only the native
 * home differs) and then to the explicit legacy device-rebind inspection, which
 * refuses every other difference.
 */
export async function inspectNativeProjectRunMapping(opts: {
  readonly scope: NativeProjectRunScope;
  readonly runtime: NativeRuntimeSelection;
  readonly invoke?: typeof invokeNativeRuntime;
  /** Test seam for the owning home's frontend PID check. */
  readonly isAlive?: (pid: number) => boolean;
}): Promise<
  | NativeProjectRunCurrentInspection
  | NativeProjectRunFilesystemInspection
  | NativeProjectRunForeignHomeInspection
> {
  const p = await paths(opts.scope, false);
  await recoveryDirectories(p);
  const { bytes, value } = await readRecoveryFile(p.file);
  let run: NativeProjectRun;
  try {
    run = record(value, p.identity);
  } catch {
    const foreign = await foreignHomeSelection({
      scope: opts.scope,
      isAlive: opts.isAlive,
    }).catch(() => undefined);
    return (
      foreign?.inspection ??
      (await inspectNativeProjectRunFilesystemRecovery(opts))
    );
  }
  return {
    schema: CURRENT_SCHEMA,
    state: "current",
    mappingSha256: createHash("sha256").update(bytes).digest("hex"),
    run,
    graph: await currentGraph({
      projectRoot: p.identity.projectRoot,
      run,
      runtime: opts.runtime,
      invoke: opts.invoke,
    }),
    repairRequired: false,
  };
}

/** Explicitly rebind only three mapping device numbers; graph history is untouched. */
export async function recoverNativeProjectRunFilesystem(opts: {
  readonly scope: NativeProjectRunScope;
  readonly runtime: NativeRuntimeSelection;
  readonly expectSelection: string;
  readonly acceptLegacyDeviceRebind: true;
  readonly invoke?: typeof invokeNativeRuntime;
}): Promise<NativeProjectRunFilesystemRecovery> {
  if (
    !HEX64.test(opts.expectSelection) ||
    opts.acceptLegacyDeviceRebind !== true
  ) {
    throw refused();
  }
  const initial = await recoverySelection(opts);
  if (initial.inspection.selectionSha256 !== opts.expectSelection) {
    throw refused();
  }
  const restartLock = `${initial.p.lock.slice(0, -5)}.restart.lock.operation`;
  await mkdir(restartLock, { mode: 0o700 });
  const restartHeld = await heldDirectory(restartLock);
  try {
    await mkdir(initial.p.lock, { mode: 0o700 });
    const mappingHeld = await heldDirectory(initial.p.lock);
    try {
      const selected = await recoverySelection({ ...opts, heldLocks: true });
      if (
        selected.inspection.selectionSha256 !== opts.expectSelection ||
        selected.p.root !== initial.p.root ||
        selected.p.file !== initial.p.file ||
        !selected.bytes.equals(initial.bytes) ||
        selected.fileIdentity.dev !== initial.fileIdentity.dev ||
        selected.fileIdentity.ino !== initial.fileIdentity.ino
      ) {
        throw refused();
      }
      await absentPath(`${selected.p.file.slice(0, -5)}.restart.json`);
      const audit = `${selected.p.file.slice(0, -5)}.filesystem-recovery-${selected.inspection.mappingSha256}.json`;
      const auditText = JSON.stringify({
        version: 1,
        selectionSha256: selected.inspection.selectionSha256,
        mappingSha256: selected.inspection.mappingSha256,
        mapping: selected.bytes.toString("utf8"),
      });
      await preserveRecoveryAudit(audit, auditText);
      await sync(selected.p.root);
      const final = await recoverySelection({ ...opts, heldLocks: true });
      if (
        final.inspection.selectionSha256 !== opts.expectSelection ||
        !final.bytes.equals(selected.bytes) ||
        final.fileIdentity.dev !== selected.fileIdentity.dev ||
        final.fileIdentity.ino !== selected.fileIdentity.ino
      ) {
        throw refused();
      }
      const temporary = join(selected.p.root, `${randomUUID()}.tmp`);
      try {
        await write(temporary, selected.next);
        await Promise.all([restartHeld.verify(), mappingHeld.verify()]);
        const closeMapping = await verifySelectedMappingPath(
          selected.p.file,
          selected.bytes,
          selected.fileIdentity
        );
        try {
          await rename(temporary, selected.p.file);
        } finally {
          await closeMapping();
        }
        await sync(selected.p.root);
      } finally {
        await unlink(temporary).catch((error: unknown) => {
          if (!isRecord(error) || error.code !== "ENOENT") {
            throw error;
          }
        });
      }
      if (
        JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
        JSON.stringify(selected.inspection.run)
      ) {
        throw refused();
      }
      return { ...selected.inspection, repaired: true, auditPath: audit };
    } finally {
      await releaseHeldDirectory(initial.p.lock, mappingHeld);
    }
  } finally {
    await releaseHeldDirectory(restartLock, restartHeld);
  }
}
/**
 * A run mapping that another native home wrote for this exact checkout and
 * instance. Independent installs and older per-version managers can select a
 * different home. The graph and retained data live only in the recorded
 * home; this home can neither restore nor stop it.
 */
export type NativeProjectRunForeignHomeInspection = {
  readonly schema: typeof FOREIGN_SCHEMA;
  readonly state: "foreign-home";
  /** The owning native home, as recorded and still at that path and identity. */
  readonly ownerHome: string;
  /**
   * The owning home's latest frontend lifetime for this run: `stopped` only when it
   * acknowledged confirmed cleanup (`NativeProjectFinalizationLifetime`).
   */
  /**
   * `gone`: the recorded path no longer holds that home (absent, not a directory, or
   * another identity), so its records are gone too (HACK-2524).
   */
  readonly owner: "stopped" | "live" | "interrupted" | "unproven" | "gone";
  /**
   * For a gone home whose path is absent: the missing directory just under a mount
   * base (`/Volumes`, `/mnt`, `/media`, `/run/media/<user>`), likely a disk that is
   * not mounted. The home and its data may well still exist there.
   */
  readonly missingVolume?: string;
  /** The owning frontend's PID for a live or interrupted owner. */
  readonly ownerPid: number | null;
  readonly run: NativeProjectRun;
  readonly mappingSha256: string;
  /** Present only for a cleanly stopped owner; `release` requires it exactly. */
  readonly selectionSha256: string | null;
};

export type NativeProjectRunForeignHomeRelease =
  NativeProjectRunForeignHomeInspection & {
    readonly released: true;
    readonly auditPath: string;
  };

const HOME_LIMIT = 4096;

function directoryIdentity(value: unknown): DirectoryIdentity | undefined {
  return isRecord(value) &&
    Object.keys(value).sort().join() === "dev,ino" &&
    typeof value.dev === "number" &&
    Number.isSafeInteger(value.dev) &&
    typeof value.ino === "number" &&
    Number.isSafeInteger(value.ino)
    ? { dev: value.dev, ino: value.ino }
    : undefined;
}

function sameDirectory(value: unknown, expected: DirectoryIdentity): boolean {
  const identity = directoryIdentity(value);
  return identity?.dev === expected.dev && identity.ino === expected.ino;
}

/**
 * The mapping's owning home when the stored scope differs from this checkout in its
 * native home only: the same canonical project root and directory, their exact
 * identities, and the same instance. Any other difference is not a foreign home.
 */
function foreignHomeMapping(
  value: unknown,
  current: RunScopeIdentity
):
  | {
      readonly ownerHome: string;
      readonly ownerIdentity: DirectoryIdentity;
      readonly run: NativeProjectRun;
    }
  | undefined {
  if (
    !isRecord(value) ||
    Object.keys(value).sort().join() !== "run,scope,version" ||
    value.version !== 1 ||
    !validNativeProjectRun(value.run) ||
    !isRecord(value.scope) ||
    Object.keys(value.scope).sort().join() !== SCOPE_KEYS
  ) {
    return undefined;
  }
  const stored = value.scope;
  const home = stored.nativeHome;
  const ownerIdentity = directoryIdentity(stored.homeIdentity);
  if (
    typeof home !== "string" ||
    !isAbsolute(home) ||
    home.length > HOME_LIMIT ||
    CONTROL.test(home) ||
    home === current.nativeHome ||
    ownerIdentity === undefined ||
    stored.projectRoot !== current.projectRoot ||
    stored.projectDir !== current.projectDir ||
    stored.branch !== current.branch ||
    !sameDirectory(stored.rootIdentity, current.rootIdentity) ||
    !sameDirectory(stored.dirIdentity, current.dirIdentity)
  ) {
    return undefined;
  }
  return { ownerHome: home, ownerIdentity, run: value.run };
}

/** The recorded home is still that exact canonical directory. */
async function ownerHomeMatches(
  home: string,
  identity: DirectoryIdentity
): Promise<boolean> {
  try {
    const info = await lstat(home);
    return (
      info.isDirectory() &&
      !info.isSymbolicLink() &&
      info.dev === identity.dev &&
      info.ino === identity.ino &&
      (await realpath(home)) === home
    );
  } catch {
    return false;
  }
}

async function foreignHomeSelection(opts: {
  readonly scope: NativeProjectRunScope;
  readonly isAlive?: (pid: number) => boolean;
}): Promise<
  | {
      readonly inspection: NativeProjectRunForeignHomeInspection;
      readonly p: RecoveryPaths;
      readonly bytes: Buffer;
      readonly fileIdentity: DirectoryIdentity;
      readonly ownerScope: NativeProjectRunScope;
      readonly attempt: string | null;
      readonly gone: "absent" | "not-directory" | "replaced" | undefined;
    }
  | undefined
> {
  const p = await paths(opts.scope, false);
  await recoveryDirectories(p);
  const { bytes, value, identity } = await readRecoveryFile(p.file);
  const foreign = foreignHomeMapping(value, p.identity);
  if (foreign === undefined) {
    return undefined;
  }
  const ownerScope = { ...opts.scope, nativeHome: foreign.ownerHome };
  const gone = await homeGoneFromPath(foreign.ownerHome, foreign.ownerIdentity);
  const lifetime =
    gone === undefined &&
    (await ownerHomeMatches(foreign.ownerHome, foreign.ownerIdentity))
      ? await inspectNativeProjectFinalizationLifetime({
          scope: ownerScope,
          run: foreign.run,
          isAlive: opts.isAlive,
        })
      : ({ state: "unproven" } as const);
  const mappingSha256 = createHash("sha256").update(bytes).digest("hex");
  const attempt = lifetime.state === "completed" ? lifetime.attempt : null;
  const goneSelection =
    gone === undefined
      ? null
      : createHash("sha256")
          .update(
            JSON.stringify({
              schema: FOREIGN_SCHEMA,
              kind: "gone-home",
              mappingSha256,
              fileIdentity: identity,
              scope: p.identity,
              ownerHome: foreign.ownerHome,
              ownerIdentity: foreign.ownerIdentity,
              run: foreign.run,
              gone,
            })
          )
          .digest("hex");
  const selectionSha256 =
    attempt === null
      ? goneSelection
      : createHash("sha256")
          .update(
            JSON.stringify({
              schema: FOREIGN_SCHEMA,
              mappingSha256,
              fileIdentity: identity,
              scope: p.identity,
              ownerHome: foreign.ownerHome,
              ownerIdentity: foreign.ownerIdentity,
              run: foreign.run,
              attempt,
            })
          )
          .digest("hex");
  return {
    inspection: {
      schema: FOREIGN_SCHEMA,
      state: "foreign-home",
      ownerHome: foreign.ownerHome,
      owner: foreignOwnerState(gone, lifetime.state),
      ...(gone === "absent"
        ? await unmountedVolume(foreign.ownerHome).then((volume) =>
            volume === undefined ? {} : { missingVolume: volume }
          )
        : {}),
      ownerPid:
        lifetime.state === "live" || lifetime.state === "interrupted"
          ? lifetime.pid
          : null,
      run: foreign.run,
      mappingSha256,
      selectionSha256,
    },
    p,
    bytes,
    fileIdentity: identity,
    ownerScope,
    attempt,
    gone,
  };
}

function foreignOwnerState(
  gone: "absent" | "not-directory" | "replaced" | undefined,
  lifetime: "completed" | "live" | "interrupted" | "unproven"
): NativeProjectRunForeignHomeInspection["owner"] {
  if (gone !== undefined) {
    return "gone";
  }
  return lifetime === "completed" ? "stopped" : lifetime;
}

/** Mount bases whose direct children are disks (macOS `/Volumes`; Linux `/mnt`, `/media`). */
const MOUNT_BASE = /^\/(Volumes|mnt|media)$|^\/(run\/)?media\/[^/]+$/;

/**
 * The topmost missing directory of an absent home path when its parent is a mount
 * base: the home is then most likely on a disk that is not mounted, not deleted.
 */
async function unmountedVolume(home: string): Promise<string | undefined> {
  let missing = home;
  for (;;) {
    const parent = dirname(missing);
    if (parent === missing) {
      return undefined;
    }
    try {
      await lstat(parent);
      return MOUNT_BASE.test(parent) ? missing : undefined;
    } catch {
      missing = parent;
    }
  }
}

/**
 * What is at a recorded home path that no longer holds that home: nothing, something
 * that is not a directory, or a directory of another identity. Undefined when the
 * recorded directory is still there or the path cannot be read (never "gone" by doubt).
 */
async function homeGoneFromPath(
  home: string,
  identity: DirectoryIdentity
): Promise<"absent" | "not-directory" | "replaced" | undefined> {
  try {
    const info = await lstat(home);
    if (info.isSymbolicLink()) {
      return undefined;
    }
    if (!info.isDirectory()) {
      return "not-directory";
    }
    return info.dev === identity.dev && info.ino === identity.ino
      ? undefined
      : "replaced";
  } catch (error) {
    return isRecord(error) && error.code === "ENOENT" ? "absent" : undefined;
  }
}

/** The doctor command that releases a stopped foreign-home mapping from this home. */
export function nativeForeignHomeReleaseCommand(opts: {
  readonly selectionSha256: string;
  readonly branch: string | null;
}): string {
  const branch = opts.branch === null ? "" : ` --branch ${opts.branch}`;
  return `hack doctor --native-run-mapping release --expect-selection ${opts.selectionSha256}${branch}`;
}

/** The refusal sentence for a foreign-home mapping: names the owning home and the way out. */
export function describeNativeForeignHomeMapping(opts: {
  readonly inspection: NativeProjectRunForeignHomeInspection;
  readonly branch: string | null;
}): string {
  const { inspection } = opts;
  const where = `run ${inspection.run.run} in another native home (${inspection.ownerHome})`;
  const stopThere = "run hack down with the Hack version that owns that home";
  if (inspection.owner === "gone" && inspection.selectionSha256 !== null) {
    return (
      `Native project run mapping belongs to ${where}, which is not at that path any more. ` +
      (inspection.missingVolume === undefined
        ? "If that home is on a disk that is not mounted, mount it and stop the run there instead. "
        : `It was under ${inspection.missingVolume}, which looks like a disk that is not mounted: mount it and stop the run there instead. `) +
      `To start this instance from this native home, release the mapping with ${nativeForeignHomeReleaseCommand(
        { selectionSha256: inspection.selectionSha256, branch: opts.branch }
      )}; it first checks that no process of that home is still running. ` +
      "If that home was moved rather than deleted and started again from its new path, this check cannot see it: release again from the moved home afterwards."
    );
  }
  if (inspection.owner === "stopped" && inspection.selectionSha256 !== null) {
    return (
      `Native project run mapping belongs to ${where}, which stopped it cleanly; its retained data stays in that home. ` +
      `To start this instance from this native home, release the mapping with ${nativeForeignHomeReleaseCommand(
        {
          selectionSha256: inspection.selectionSha256,
          branch: opts.branch,
        }
      )}, or ${stopThere}.`
    );
  }
  if (inspection.owner === "live") {
    return (
      `Native project run mapping is owned by live ${where}, frontend pid ${inspection.ownerPid}. ` +
      `Stop it first: press Ctrl-C in that hack up, or ${stopThere}; then retry here.`
    );
  }
  if (inspection.owner === "interrupted") {
    return (
      `Native project run mapping belongs to ${where}, whose frontend (pid ${inspection.ownerPid}) exited without confirming cleanup. ` +
      "With the Hack version that owns that home, inspect it with hack doctor --native-cleanup inspect, then run hack down; then retry here."
    );
  }
  return (
    `Native project run mapping belongs to ${where}, and its clean stop cannot be proven from this home. ` +
    `Before using this home, ${stopThere}.`
  );
}

/**
 * The coded foreign-home refusal for this scope, or undefined when no mapping
 * from another native home is there. Read-only; never releases anything.
 */
export async function nativeForeignHomeRefusal(
  scope: NativeProjectRunScope
): Promise<Error | undefined> {
  return await foreignHomeRefusal(scope);
}

/** The stable code of a run-mapping refusal caused by another native home. */
export const NATIVE_FOREIGN_HOME_CODE = "E_NATIVE_RUN_MAPPING_FOREIGN_HOME";

/**
 * True for the refusal {@link foreignHomeRefusal} builds, so callers that
 * otherwise treat an unreadable mapping as "nothing to report" pass it on.
 */
export function isNativeForeignHomeRefusal(error: unknown): boolean {
  return (
    error instanceof HackCliError && error.code === NATIVE_FOREIGN_HOME_CODE
  );
}

async function foreignHomeRefusal(
  scope: NativeProjectRunScope
): Promise<Error | undefined> {
  try {
    const selected = await foreignHomeSelection({ scope });
    if (!selected) {
      return undefined;
    }
    const { inspection } = selected;
    const releaseCommand =
      (inspection.owner === "stopped" || inspection.owner === "gone") &&
      inspection.selectionSha256 !== null
        ? nativeForeignHomeReleaseCommand({
            selectionSha256: inspection.selectionSha256,
            branch: scope.branch,
          })
        : null;
    // HACK-2339: one stable code for every command that meets the mapping
    // (ps, down, up foreground and detached), with the way out as data too.
    return new HackCliError({
      code: NATIVE_FOREIGN_HOME_CODE,
      message: describeNativeForeignHomeMapping({
        inspection,
        branch: scope.branch,
      }),
      detail: {
        state: inspection.state,
        owner: inspection.owner,
        ownerHome: inspection.ownerHome,
        ownerPid: inspection.ownerPid,
        run: inspection.run.run,
        selectionSha256: inspection.selectionSha256,
        releaseCommand,
      },
    });
  } catch {
    return undefined;
  }
}

/** The kind tag of the value-free down-hook journal beside the run mapping. */
const DOWN_HOOK_KIND = "hack.native-project-down-hooks";

function pendingDownHooks(): Error {
  return new ClosedCliError(
    "Native project run mapping from another native home has down hooks that are owed, unknown or not this run's; it was not released. Run hack down with the Hack version that owns that home first."
  );
}

/**
 * No down hook is owed for the selected run: its journal is absent, or it is a
 * completed record of exactly this run (a successful stop keeps that terminal
 * record rather than removing it). An owed, started (unknown), failed, unreadable or
 * another run's record refuses. The journal's own writers hold its lock, which the
 * caller checks separately.
 */
async function downHooksSettled(path: string, run: string): Promise<void> {
  let value: unknown;
  try {
    value = (await readRecoveryFile(path)).value;
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return;
    }
    throw pendingDownHooks();
  }
  if (
    !(
      isRecord(value) &&
      Object.keys(value).sort().join() ===
        "generation,kind,run,state,version" &&
      value.version === 1 &&
      value.kind === DOWN_HOOK_KIND &&
      value.run === run &&
      typeof value.generation === "string" &&
      HEX32.test(value.generation) &&
      value.state === "complete"
    )
  ) {
    throw pendingDownHooks();
  }
}

/**
 * The selection a release acts on. No mapping (or no mapping storage) for this
 * instance is a closed refusal, never a raw filesystem error.
 */
async function selectForRelease(scope: NativeProjectRunScope) {
  try {
    return await foreignHomeSelection({ scope });
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      throw new ClosedCliError(
        "No native run mapping to release for this instance; nothing was changed. Run hack doctor --native-run-mapping inspect to see this instance's mapping."
      );
    }
    throw error;
  }
}

/**
 * Release a mapping that another native home left after a clean stop, so this home
 * can start the instance afresh. Ownership is proved, never assumed: the stored scope
 * differs only in its native home, that home is still the recorded directory, and
 * its frontend records show the run's latest lifetime acknowledged confirmed cleanup.
 * A down-hook journal must be absent or this run's completed record.
 * The owning home's finalization lock is held throughout, so it cannot begin a new
 * lifetime meanwhile. Pending restart or down-hook state refuses. The exact mapping
 * bytes are kept in an audit file; the owning home's graph and data are untouched.
 */
export async function releaseNativeProjectRunForeignHome(opts: {
  readonly scope: NativeProjectRunScope;
  readonly expectSelection: string;
  /** Test seam: the process scan of the recorded home (`nativeHomeProcesses`). */
  readonly scanHome?: typeof nativeHomeProcesses;
}): Promise<NativeProjectRunForeignHomeRelease> {
  if (!HEX64.test(opts.expectSelection)) {
    throw refused();
  }
  const initial = await selectForRelease(opts.scope);
  if (initial === undefined) {
    throw refused();
  }
  if (initial.inspection.owner === "gone") {
    return await releaseGoneHome({ ...opts, initial });
  }
  if (initial.attempt === null) {
    throw new ClosedCliError(
      describeNativeForeignHomeMapping({
        inspection: initial.inspection,
        branch: opts.scope.branch,
      })
    );
  }
  if (initial.inspection.selectionSha256 !== opts.expectSelection) {
    throw refused();
  }
  const attempt = initial.attempt;
  await recoveryLocksAbsent(initial.p);
  const base = initial.p.file.slice(0, -5);
  const restartLock = `${initial.p.lock.slice(0, -5)}.restart.lock.operation`;
  await mkdir(restartLock, { mode: 0o700 });
  const restartHeld = await heldDirectory(restartLock);
  try {
    await mkdir(initial.p.lock, { mode: 0o700 });
    const mappingHeld = await heldDirectory(initial.p.lock);
    try {
      return await withCompletedNativeProjectFinalization({
        scope: initial.ownerScope,
        run: initial.inspection.run,
        attempt,
        action: async () => {
          const selected = await selectForRelease(opts.scope);
          if (
            selected === undefined ||
            selected.inspection.selectionSha256 !== opts.expectSelection ||
            selected.p.file !== initial.p.file ||
            !selected.bytes.equals(initial.bytes) ||
            selected.fileIdentity.dev !== initial.fileIdentity.dev ||
            selected.fileIdentity.ino !== initial.fileIdentity.ino
          ) {
            throw refused();
          }
          await Promise.all([
            absentPath(`${base}.restart.json`),
            downHooksSettled(
              `${base}.down-hooks.json`,
              selected.inspection.run.run
            ),
            absentPath(`${base}.down-hooks.lock`),
          ]);
          const audit = `${base}.foreign-home-release-${selected.inspection.mappingSha256}.json`;
          await preserveRecoveryAudit(
            audit,
            JSON.stringify({
              version: 1,
              schema: FOREIGN_SCHEMA,
              selectionSha256: opts.expectSelection,
              mappingSha256: selected.inspection.mappingSha256,
              ownerHome: selected.inspection.ownerHome,
              mapping: selected.bytes.toString("utf8"),
            })
          );
          await sync(selected.p.root);
          await Promise.all([restartHeld.verify(), mappingHeld.verify()]);
          const closeMapping = await verifySelectedMappingPath(
            selected.p.file,
            selected.bytes,
            selected.fileIdentity
          );
          try {
            await unlink(selected.p.file);
          } finally {
            await closeMapping();
          }
          await sync(selected.p.root);
          await absentPath(selected.p.file);
          return { ...selected.inspection, released: true, auditPath: audit };
        },
      });
    } finally {
      await releaseHeldDirectory(initial.p.lock, mappingHeld);
    }
  } finally {
    await releaseHeldDirectory(restartLock, restartHeld);
  }
}

async function readIfPresent(path: string): Promise<string | null> {
  try {
    return await readFile(path, "utf8");
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return null;
    }
    throw refused();
  }
}

/**
 * Release a mapping whose native home is gone (HACK-2524): the recorded path no longer
 * holds it (absent, not a directory, or another identity) and no process of this user
 * names that path or works inside it. The home's records are not there, so this is the
 * only proof there is. Under the checkout's mapping and restart locks it rechecks the
 * exact selection and scans again, keeps the mapping, restart intent and down-hook
 * journal in one audit file (owed hooks are skipped: their services went with the
 * home), and removes them. A home moved and started again from its new path names the
 * new path only, so the scan cannot see it; the refusal text and docs say so.
 */
async function releaseGoneHome(opts: {
  readonly scope: NativeProjectRunScope;
  readonly expectSelection: string;
  readonly scanHome?: typeof nativeHomeProcesses;
  readonly initial: NonNullable<
    Awaited<ReturnType<typeof foreignHomeSelection>>
  >;
}): Promise<NativeProjectRunForeignHomeRelease> {
  const { initial } = opts;
  if (initial.inspection.selectionSha256 !== opts.expectSelection) {
    throw refused();
  }
  await recoveryLocksAbsent(initial.p);
  const base = initial.p.file.slice(0, -5);
  const restartLock = `${initial.p.lock.slice(0, -5)}.restart.lock.operation`;
  await mkdir(restartLock, { mode: 0o700 });
  const restartHeld = await heldDirectory(restartLock);
  try {
    await mkdir(initial.p.lock, { mode: 0o700 });
    const mappingHeld = await heldDirectory(initial.p.lock);
    try {
      const selected = await selectForRelease(opts.scope);
      if (
        selected === undefined ||
        selected.inspection.owner !== "gone" ||
        selected.inspection.selectionSha256 !== opts.expectSelection ||
        selected.p.file !== initial.p.file ||
        !selected.bytes.equals(initial.bytes) ||
        selected.fileIdentity.dev !== initial.fileIdentity.dev ||
        selected.fileIdentity.ino !== initial.fileIdentity.ino
      ) {
        throw refused();
      }
      const home = selected.inspection.ownerHome;
      const alive = await (opts.scanHome ?? nativeHomeProcesses)(home);
      if (alive.length > 0) {
        const list = alive
          .map(
            ({ pid, why }) =>
              `pid ${pid} (${why === "command" ? "names it" : "works in it"})`
          )
          .join(", ");
        throw new ClosedCliError(
          `Native project run mapping was not released: processes of the recorded native home ${home} are still running: ${list}. Stop them, then run the release again.`
        );
      }
      await absentPath(`${base}.down-hooks.lock`);
      const [restartIntent, downHooks] = await Promise.all([
        readIfPresent(`${base}.restart.json`),
        readIfPresent(`${base}.down-hooks.json`),
      ]);
      const audit = `${base}.gone-home-release-${selected.inspection.mappingSha256}.json`;
      await preserveRecoveryAudit(
        audit,
        JSON.stringify({
          version: 1,
          schema: FOREIGN_SCHEMA,
          kind: "gone-home",
          selectionSha256: opts.expectSelection,
          mappingSha256: selected.inspection.mappingSha256,
          ownerHome: home,
          gone: selected.gone,
          mapping: selected.bytes.toString("utf8"),
          restartIntent,
          downHooks,
        })
      );
      await sync(selected.p.root);
      await Promise.all([restartHeld.verify(), mappingHeld.verify()]);
      const closeMapping = await verifySelectedMappingPath(
        selected.p.file,
        selected.bytes,
        selected.fileIdentity
      );
      try {
        await unlink(selected.p.file);
      } finally {
        await closeMapping();
      }
      for (const [path, present] of [
        [`${base}.restart.json`, restartIntent],
        [`${base}.down-hooks.json`, downHooks],
      ] as const) {
        if (present !== null) {
          await unlink(path);
        }
      }
      await sync(selected.p.root);
      await absentPath(selected.p.file);
      return { ...selected.inspection, released: true, auditPath: audit };
    } finally {
      await releaseHeldDirectory(initial.p.lock, mappingHeld);
    }
  } finally {
    await releaseHeldDirectory(restartLock, restartHeld);
  }
}

/**
 * Private paths of the value-free down-hook journal beside the run mapping,
 * under the same scope, directory and ignore-file checks. Missing storage
 * surfaces as the raw ENOENT error; callers treat it as "no journal".
 */
export async function nativeProjectDownHookPaths(
  opts: NativeProjectRunScope,
  create: boolean
): Promise<{
  readonly root: string;
  readonly file: string;
  readonly lock: string;
}> {
  const p = await paths(opts, create, "down-hooks");
  return { root: p.root, file: p.file, lock: p.lock };
}
/** The run a lost-removal marker names. */
export type NativeLostRemovalRun = Pick<
  NativeProjectRun,
  "run" | "owner" | "namespace" | "planId"
>;

function lostRemovalMarker(run: NativeLostRemovalRun): string {
  return JSON.stringify({
    version: 1,
    lostRemoval: {
      run: run.run,
      owner: run.owner,
      namespace: run.namespace,
      planId: run.planId,
    },
  });
}

/**
 * Note that a retained start found containers a lost VM brought back for
 * `run` (HACK-2719): its receipt says they were removed, the guest lists them
 * again, and only `hack down --recover` on a running pool removes them. The
 * pool `hack up` booted may go idle and stop before the user runs that down;
 * this marker lets the down start it again (HACK-2731). It is advisory: it
 * grants nothing, the runtime revalidates the receipt and every container, and
 * a stale marker costs one pool start, after which a verified stop clears it.
 * A later marker replaces an earlier one.
 */
export async function recordNativeLostRemoval(
  opts: NativeProjectRunScope & { readonly run: NativeLostRemovalRun }
): Promise<void> {
  const p = await paths(opts, true, "lost-removal");
  // Named after the marker, so a removed mapping can sweep a leftover.
  const temp = `${p.file}.${randomUUID()}.tmp`;
  try {
    await write(temp, lostRemovalMarker(opts.run));
    await rename(temp, p.file);
    await sync(p.root);
  } finally {
    await unlink(temp).catch(() => undefined);
  }
}

/** Whether a lost-removal marker names exactly `run`; unreadable is false. */
export async function nativeLostRemovalRecorded(
  opts: NativeProjectRunScope & { readonly run: NativeLostRemovalRun }
): Promise<boolean> {
  try {
    const p = await paths(opts, false, "lost-removal");
    return JSON.stringify(await read(p.file)) === lostRemovalMarker(opts.run);
  } catch {
    return false;
  }
}

/**
 * Remove the lost-removal marker once a down verified the run stopped, or once
 * the run mapping it names is removed, with any temporary file an interrupted
 * {@link recordNativeLostRemoval} left beside it.
 */
export async function clearNativeLostRemoval(
  opts: NativeProjectRunScope
): Promise<void> {
  const p = await paths(opts, false, "lost-removal");
  const prefix = `${basename(p.file)}.`;
  const names = [
    basename(p.file),
    ...(await readdir(p.root)).filter(
      (name) => name.startsWith(prefix) && name.endsWith(".tmp")
    ),
  ];
  let removed = false;
  for (const name of names) {
    try {
      await unlink(join(p.root, name));
      removed = true;
    } catch (error) {
      if (!(isRecord(error) && error.code === "ENOENT")) {
        throw error;
      }
    }
  }
  if (removed) {
    await sync(p.root);
  }
}

/** Establish excluded metadata before source identity is reviewed. */
export async function prepareNativeProjectRunStorage(
  opts: NativeProjectRunScope
): Promise<void> {
  await paths(opts, true);
}

/** Advisory only: an unfinished frontend start is not evidence of runtime readiness.
 * A crash retains the marker; readers ignore an owner proven absent. PID reuse or
 * inaccessible owners remain uncertain, never readiness or effect authority.
 * Each invocation owns a distinct leaf and may remove only that unchanged leaf.
 */
export async function beginNativeProjectStartupObservation(
  opts: NativeProjectRunScope
) {
  const p = await paths(opts, true);
  const file = `${p.file}.starting-${randomUUID()}`;
  const handle = await open(
    file,
    constants.O_CREAT |
      constants.O_EXCL |
      constants.O_WRONLY |
      constants.O_NOFOLLOW,
    0o600
  );
  const original = await handle.stat().catch(async (error: unknown) => {
    await handle.close();
    throw error;
  });
  try {
    await handle.writeFile(JSON.stringify({ version: 1, pid: process.pid }));
    await handle.sync();
  } catch (error) {
    await handle.close();
    throw error;
  }
  let settled = false;
  const finish = async () => {
    if (settled) {
      return;
    }
    settled = true;
    try {
      const current = await lstat(file).catch(() => null);
      if (current?.dev === original.dev && current.ino === original.ino) {
        await unlink(file);
      }
    } finally {
      await handle.close();
    }
  };
  return Object.assign(finish, {
    select: async (startup: NativeStartupRun) => {
      if (settled) {
        return;
      }
      const value = JSON.stringify({ version: 1, pid: process.pid, startup });
      await handle.write(value, 0, "utf8");
      await handle.truncate(Buffer.byteLength(value));
    },
  });
}

export type NativeStartupRun = Pick<
  NativeProjectRun,
  "run" | "namespace" | "planId"
>;

/** A marker selects a read-only status query. Runtime receipt and socket proofs
 * still decide what can be displayed. Ambiguous startup markers select nothing. */
export async function loadNativeStartupRun(
  opts: NativeProjectRunScope
): Promise<NativeStartupRun | null> {
  try {
    const p = await paths(opts, false);
    const prefix = `${basename(p.file)}.starting-`;
    let selected: NativeStartupRun | null = null;
    for (const name of await readdir(p.root)) {
      if (!name.startsWith(prefix)) {
        continue;
      }
      const path = join(p.root, name);
      const value = await read(path).catch(() => null);
      const pid = startupMarkerPid(value);
      if (pid !== null && !startupPidMayExist(pid)) {
        continue;
      }
      const startup = isRecord(value) ? value.startup : null;
      if (
        selected ||
        pid === null ||
        !isRecord(startup) ||
        typeof startup.run !== "string" ||
        !HEX32.test(startup.run) ||
        typeof startup.namespace !== "string" ||
        !HEX64.test(startup.namespace) ||
        typeof startup.planId !== "string" ||
        !HEX64.test(startup.planId)
      ) {
        return null;
      }
      selected = {
        run: startup.run,
        namespace: startup.namespace,
        planId: startup.planId,
      };
    }
    return selected;
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return null;
    }
    throw error;
  }
}

/** Missing storage means no observed intent. Other filesystem refusals stay closed. */
export async function nativeProjectStartupPending(
  opts: NativeProjectRunScope
): Promise<boolean> {
  try {
    const p = await paths(opts, false);
    const prefix = `${basename(p.file)}.starting-`;
    for (const name of await readdir(p.root)) {
      if (
        name.startsWith(prefix) &&
        (await startupOwnerMayExist(join(p.root, name)))
      ) {
        return true;
      }
    }
    return false;
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return false;
    }
    throw error;
  }
}
/** ESRCH alone proves this PID is absent. Reuse/access failures are advisory uncertainty. */
async function startupOwnerMayExist(path: string): Promise<boolean> {
  const pid = startupMarkerPid(await read(path).catch(() => null));
  return pid === null || startupPidMayExist(pid);
}
function startupMarkerPid(value: unknown): number | null {
  if (
    !isRecord(value) ||
    value.version !== 1 ||
    !Number.isSafeInteger(value.pid) ||
    typeof value.pid !== "number" ||
    value.pid <= 1 ||
    value.pid > 2_147_483_647
  ) {
    return null;
  }
  return value.pid;
}
function startupPidMayExist(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return !(isRecord(error) && error.code === "ESRCH");
  }
}
/** Read a mapping only; callers must still query native authority with every recorded identity. */
export async function loadNativeProjectRun(
  opts: NativeProjectRunScope
): Promise<NativeProjectRun | null> {
  try {
    await scope(opts);
  } catch {
    // Before hack native setup the home does not exist and nothing can have
    // run: say so (HACK-2883) instead of reporting unsafe state.
    if (
      await nativeRuntimeFirstRun({
        home: opts.nativeHome,
        projectRoot: opts.projectRoot,
        projectDir: opts.projectDir,
      })
    ) {
      throw nativeRuntimeNotSetUpError();
    }
    throw refused();
  }
  let stored: { readonly value: unknown; readonly identity: RunScopeIdentity };
  try {
    const p = await paths(opts, false);
    stored = { value: await read(p.file), identity: p.identity };
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return null;
    }
    throw refused();
  }
  try {
    return record(stored.value, stored.identity);
  } catch {
    // Only a mapping that differs in nothing but its native home gets a named refusal.
    throw (await foreignHomeRefusal(opts)) ?? refused();
  }
}

/** Only the exact running selection can acknowledge its transition to idle.
 * The other CLI may serialize those same fields in a different order. */
export async function directRunStopped(
  opts: NativeProjectRunScope,
  run: NativeProjectRun,
  observation: StopObservation = {}
): Promise<boolean> {
  if (run.direct?.phase !== "running") {
    throw refused();
  }
  const idle = { ...run, direct: { phase: "idle", boot: null } };
  try {
    const p = await paths(opts, false);
    const current = record(await read(p.file, observation), p.identity);
    if (isDeepStrictEqual(current, run)) {
      return false;
    }
    if (
      isDeepStrictEqual(current, idle) &&
      isDeepStrictEqual(await paths(opts, false), p)
    ) {
      return true;
    }
  } catch {
    throw refused();
  }
  throw refused();
}

/** Publish a new owner once, or replace its exact stopped mapping after restore. */
export async function saveNativeProjectRun(
  opts: NativeProjectRunScope & {
    readonly run: NativeProjectRun;
    readonly expected?: NativeProjectRun;
  }
): Promise<void> {
  try {
    if (!validNativeProjectRun(opts.run)) {
      throw refused();
    }
    const p = await paths(opts, true);
    await sync(p.root);
    await mkdir(p.lock, { mode: 0o700 });
    const temp = join(p.root, `${randomUUID()}.tmp`);
    try {
      if (opts.expected) {
        const current = record(await read(p.file), p.identity);
        const newDirectRun =
          current.direct?.phase === "idle" &&
          opts.run.direct?.phase === "starting";
        if (
          JSON.stringify(current) !== JSON.stringify(opts.expected) ||
          Boolean(current.direct) !== Boolean(opts.run.direct) ||
          (!newDirectRun && current.run !== opts.run.run) ||
          current.owner !== opts.run.owner ||
          current.namespace !== opts.run.namespace ||
          (!newDirectRun && current.planId !== opts.run.planId)
        ) {
          throw refused();
        }
      }
      await write(
        temp,
        JSON.stringify({ version: 1, scope: p.identity, run: opts.run })
      );
      if (opts.expected) {
        await rename(temp, p.file);
      } else {
        await link(temp, p.file);
        await unlink(temp);
      }
      await sync(p.root);
    } finally {
      await unlink(temp).catch((error: unknown) => {
        if (!isRecord(error) || error.code !== "ENOENT") {
          throw error;
        }
      });
      await rmdir(p.lock);
    }
  } catch {
    throw refused();
  }
}
/** Remove only after native cleanup is confirmed, comparing the exact recorded run. */
export async function removeNativeProjectRun(
  opts: NativeProjectRunScope & { readonly expected: NativeProjectRun }
): Promise<void> {
  // Pool cleanup has no authority to retire a direct volume enrollment.
  if (opts.expected.direct) {
    throw refused();
  }
  try {
    const p = await paths(opts, false);
    await mkdir(p.lock, { mode: 0o700 });
    try {
      let current: NativeProjectRun;
      try {
        current = record(await read(p.file), p.identity);
      } catch (error) {
        // Another confirmed owner-side cleanup may already have retired this file.
        if (isRecord(error) && error.code === "ENOENT") {
          return;
        }
        throw error;
      }
      if (JSON.stringify(current) !== JSON.stringify(opts.expected)) {
        throw refused();
      }
      await unlink(p.file);
      await sync(p.root);
    } finally {
      await rmdir(p.lock);
    }
  } catch {
    throw refused();
  }
  // The lost-removal marker names this mapping's run; it is advisory, so a
  // marker that cannot be removed never refuses the removal (HACK-2731).
  await clearNativeLostRemoval(opts).catch(() => undefined);
}

/** Record completion of down hooks as well as backend cleanup before a retry can resume. */
export async function completeNativeRestartCleanup(
  opts: NativeProjectRunScope & { readonly expected: NativeRestartIntent }
): Promise<NativeRestartIntent> {
  const p = await paths(opts, false, "restart");
  await mkdir(p.lock, { mode: 0o700 });
  const temp = join(p.root, `${randomUUID()}.tmp`);
  try {
    const current = restartRecord(await read(p.file), p.identity);
    if (JSON.stringify(current) !== JSON.stringify(opts.expected)) {
      throw refused();
    }
    const intent: NativeRestartIntent = { ...current, phase: "cleaned" };
    await write(
      temp,
      JSON.stringify({ version: 1, scope: p.identity, ...intent })
    );
    await rename(temp, p.file);
    await sync(p.root);
    return intent;
  } finally {
    await unlink(temp).catch((error: unknown) => {
      if (!isRecord(error) || error.code !== "ENOENT") {
        throw error;
      }
    });
    await rmdir(p.lock);
  }
}
