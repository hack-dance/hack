import { createHash } from "node:crypto";
import {
  link,
  lstat,
  mkdir,
  readdir,
  realpath,
  unlink,
} from "node:fs/promises";
import { join } from "node:path";
import { isRecord } from "../lib/guards.ts";
import {
  type NativeAuthoredImagePins,
  validNativeAuthoredImagePins,
} from "../lib/native-authored-image-references.ts";
import {
  createNativeComposePrivateMutationLock,
  type HeldDirectory,
  hasCode,
  holdDirectory,
  keys,
  privateDirectory,
  privateIgnore,
  readPrivate,
  recheckDirectories,
  sameFile,
  synchronizeDirectories,
  token,
  writeExclusive,
} from "../lib/native-compose-private-state.ts";
import { isNativeOwnerStderrEntry } from "../lib/native-detached-stderr.ts";
import {
  type NativeEnvMetadata,
  parseNativeEnvMetadata,
} from "../lib/native-env-plan-protocol.ts";
import { isNativeEnvironmentNameError } from "../lib/native-environment-name-error.ts";
import {
  NativeRunStoreLockTimeoutError,
  nativeRunStoreIgnore,
} from "../lib/native-run-store-ignore.ts";
import {
  type NativeAuthoredArtifactPhase,
  nativeAuthoredArtifactError,
} from "./native-authored-artifact-error.ts";
import { readAuthoredDirect } from "./native-authored-direct.ts";
import {
  type NativeAuthoredReceipt,
  type NativeAuthoredReview,
  nativeAuthoredReceiptBinding,
  parseNativeAuthoredReceipt,
  parseNativeAuthoredReview,
} from "./native-authored-graph-protocol.ts";
import {
  createNativeAuthoredHookOwner,
  loadNativeAuthoredHookOwner,
  type NativeAuthoredHookOwner,
  type NativeAuthoredLostHookJournal,
  type NativeAuthoredSuccessorHooks,
  type NativeHookFilePin,
  nativeHookPermitIssued,
  nativeHookPermitVersion,
  openNativeAuthoredSuccessorHooks,
  readNativeAuthoredLostHookJournal,
  retireNativeAuthoredRecoveredHooks,
} from "./native-authored-hook-journal.ts";
import { requestNativeHookStop } from "./native-authored-hook-stop.ts";
import { retireNativeAuthoredHostProcesses } from "./native-authored-host-processes.ts";
import {
  type NativeAuthoredLiveStop,
  publishNativeAuthoredLiveStop,
  requestNativeAuthoredLiveStop,
} from "./native-authored-live-stop.ts";
import type { NativeAuthoredProcessIncarnation } from "./native-authored-process-incarnation.ts";
import {
  NativeAuthoredDownBeforeFailedError,
  NativeAuthoredHookChangedError,
  NativeAuthoredHookInputsUnavailableError,
  NativeAuthoredHookUnknownError,
  NativeAuthoredReservedStartError,
  NativeAuthoredStopOwnerExitedError,
  NativeAuthoredStopOwnerStillStoppingError,
  NativeAuthoredStopUnavailableError,
  NativeAuthoredTakeoverRequiredError,
} from "./native-authored-stop-errors.ts";
import {
  isNativeHttpsLeaseIdentity,
  type NativeHttpsLeaseIdentity,
} from "./native-https-owner-protocol.ts";
import type { NativeProjectRun } from "./native-project-run.ts";
import {
  NATIVE_GRAPH_UNRESERVED,
  NativeRuntimeRequestError,
} from "./native-runtime-client.ts";

const LIMIT = 64 * 1024;
const SOURCE_LIMIT = 1024 * 1024;
const CONTROL = /\p{Cc}/u;
const HEX64 = /^[a-f0-9]{64}$/;
const HEX32 = /^[a-f0-9]{32}$/;
export type NativeAuthoredProjectRunScope = {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly nativeHome: string;
  readonly branch: string | null;
};
/** Match Candidate::plan_with_branch without acquiring or resolving authored inputs. */
export function nativeAuthoredProjectNamespace(
  scope: NativeAuthoredProjectRunScope
): string {
  const hash = createHash("sha256");
  if (scope.branch !== null) {
    hash.update("hack-native-branch-namespace-v1\0");
  }
  hash.update(scope.projectRoot);
  if (scope.branch !== null) {
    hash.update("\0").update(scope.branch);
  }
  return hash.digest("hex");
}
export type NativeAuthoredProjectRun = {
  readonly detached?: true;
  readonly version: 2;
  readonly kind: "native-authored-project-run";
  readonly receipt: NativeAuthoredReceipt;
};
export type NativeAuthoredProjectRunSelection = {
  readonly record: NativeAuthoredProjectRun;
  readonly identity: {
    readonly dev: number;
    readonly ino: number;
    readonly sha256: string;
  };
};
export type NativeAuthoredProjectStart = {
  readonly version: 2;
  readonly kind: "native-authored-project-start";
  readonly review: NativeAuthoredReview;
};
export type NativeAuthoredProjectStartSelection = {
  readonly record: NativeAuthoredProjectStart;
  readonly identity: NativeAuthoredProjectRunSelection["identity"];
};
export type NativeAuthoredProjectSource = {
  readonly path: string;
  readonly assertFresh: () => Promise<void>;
  /** Start and ready must both be absent; retained attempts keep their source. */
  readonly remove: () => Promise<void>;
};
type SourceOptions = {
  readonly run: string;
  readonly metadata: NativeEnvMetadata;
  readonly profiles?: readonly string[];
  readonly overlay?: string | null;
  readonly hookPermit?: NativeHookFilePin;
  /**
   * The frontend takes an HTTPS lease for the project's one route, so the
   * runtime's owner may admit and publish it (HACK-2908). With a finite-hook
   * permit too (HACK-2947); never with a host-process permit (version 5).
   */
  readonly publishRoute?: boolean;
  /** The machine's routing domain the frontend's own compile received. */
  readonly globalDomain?: string;
  /**
   * The content ID each authored image reference resolved to (HACK-3008).
   * The runtime runs these IDs for the workloads that name the references and
   * binds the map into its review. Absent when every image is a content ID.
   */
  readonly imagePins?: NativeAuthoredImagePins;
};
export type NativeAuthoredProjectAdmission = {
  readonly assertHeld: () => Promise<void>;
  readonly loadStart: () => Promise<NativeAuthoredProjectStartSelection | null>;
  readonly hooksRetained: () => Promise<boolean>;
  readonly liveStopRetained: () => Promise<boolean>;
  readonly publishLiveStop: (opts: {
    readonly original?: NativeAuthoredProcessIncarnation;
    readonly expectedStart: NativeAuthoredProjectStartSelection;
    readonly expectedRun: NativeAuthoredProjectRunSelection;
    readonly source: NativeAuthoredProjectSource;
    readonly assertFresh: () => Promise<void>;
    readonly stop: () => Promise<boolean>;
  }) => Promise<NativeAuthoredLiveStop>;
  readonly createHooks: (opts: {
    readonly run: string;
    readonly selectionHash: string;
  }) => Promise<NativeAuthoredHookOwner>;
  readonly prepareSource: (
    opts: SourceOptions
  ) => Promise<NativeAuthoredProjectSource>;
  readonly reserve: (opts: {
    readonly review: NativeAuthoredReview;
  }) => Promise<NativeAuthoredProjectStartSelection>;
  readonly publish: (opts: {
    readonly expectedStart: NativeAuthoredProjectStartSelection;
    readonly record: NativeAuthoredProjectRun;
    /** Synchronous owner/cancellation guard at the final publication boundary. */
    readonly assertReady?: () => undefined;
  }) => Promise<NativeAuthoredProjectRunSelection>;
  readonly retire: (opts: {
    readonly expectedStart: NativeAuthoredProjectStartSelection;
    readonly expectedRun?: NativeAuthoredProjectRunSelection;
    readonly cleaned: NativeAuthoredReceipt;
  }) => Promise<void>;
  /**
   * Retire a start intent whose native consumer never reserved runtime state
   * (HACK-1272). `refusal` must be the fresh `native_graph_unreserved` inspection
   * refusal for this exact run, obtained while this admission is held and after
   * the caller proved no consumer for the run can still start. The ready mapping,
   * hook owner and live-stop owner must be absent. The run's retained source is
   * removed first (absence is accepted) so an interruption keeps the start
   * intent blocking. No receipt, journal or guest state is read or changed here.
   */
  readonly retireUnreserved: (opts: {
    readonly expectedStart: NativeAuthoredProjectStartSelection;
    readonly refusal: unknown;
  }) => Promise<void>;
  /**
   * The run's shared HTTPS lease identity (HACK-2908), recorded before the
   * lease request is delivered and cleared only after its release is
   * confirmed, so a recovery after a lost frontend can release it by
   * identity. Recording the same identity again is accepted. `pending` lists
   * every record still present: a lease whose release an earlier owner could
   * not confirm, which the next start releases before it begins.
   */
  readonly httpsLease: {
    readonly record: (
      run: string,
      identity: NativeHttpsLeaseIdentity
    ) => Promise<void>;
    readonly clear: (run: string) => Promise<void>;
    readonly pending: () => Promise<
      readonly {
        readonly run: string;
        readonly identity: NativeHttpsLeaseIdentity;
      }[]
    >;
  };
};
const HTTPS_LEASE_FILE = /^([a-f0-9]{64})\.([a-f0-9]{32})\.https-lease\.json$/;
function refused(): never {
  throw new Error(
    "Native authored run artifact is unsafe, changed, or owned by another run; inspect native state before retrying. Values omitted."
  );
}
/**
 * The per-run record of a shared HTTPS lease identity, beside the run's other
 * records. The store directory is shared by every instance of the project, so
 * the name starts with the instance's branch key, as its hook record does: an
 * instance lists and releases only its own leases.
 */
function httpsLeasePath(
  store: { readonly root: { readonly path: string } },
  branch: unknown,
  run: string
): string {
  if (!HEX32.test(run)) {
    return refused();
  }
  return join(
    store.root.path,
    `${digest(JSON.stringify(branch))}.${run}.https-lease.json`
  );
}
function httpsLeaseText(
  run: string,
  identity: NativeHttpsLeaseIdentity
): string {
  if (!isNativeHttpsLeaseIdentity(identity) || identity.run !== run) {
    return refused();
  }
  return JSON.stringify({
    version: 1,
    kind: "native-authored-https-lease",
    identity,
  });
}
/** The recorded identity, `null` when the run recorded none; anything else refuses. */
async function readHttpsLease(
  path: string,
  run: string
): Promise<NativeHttpsLeaseIdentity | null> {
  let text: string;
  try {
    text = (await readPrivate(path, 4096)).text;
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return null;
    }
    throw error;
  }
  const value: unknown = JSON.parse(text);
  if (
    !(
      isRecord(value) &&
      keys(value, "identity,kind,version") &&
      value.version === 1 &&
      value.kind === "native-authored-https-lease" &&
      isNativeHttpsLeaseIdentity(value.identity) &&
      value.identity.run === run
    )
  ) {
    return refused();
  }
  return value.identity;
}
function selected(value: unknown): NativeAuthoredProjectRun {
  if (
    !(
      isRecord(value) &&
      (keys(value, "kind,receipt,version") ||
        (keys(value, "detached,kind,receipt,version") &&
          value.detached === true))
    ) ||
    value.version !== 2 ||
    value.kind !== "native-authored-project-run"
  ) {
    return refused();
  }
  const receipt = parseNativeAuthoredReceipt(value.receipt);
  if (
    receipt.phase !== "ready-observed" ||
    receipt.failure !== undefined ||
    Object.values(receipt.resources).some((resource) => resource.id === null)
  ) {
    return refused();
  }
  return {
    version: 2,
    kind: "native-authored-project-run",
    receipt,
    ...(value.detached === true ? { detached: true as const } : {}),
  };
}
function digest(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}
function started(value: unknown): NativeAuthoredProjectStart {
  if (
    !(isRecord(value) && keys(value, "kind,review,version")) ||
    value.version !== 2 ||
    value.kind !== "native-authored-project-start"
  ) {
    return refused();
  }
  return {
    version: 2,
    kind: "native-authored-project-start",
    review: parseNativeAuthoredReview(value.review),
  };
}
function selection<T>(value: unknown, parse: (value: unknown) => T) {
  if (
    !(
      isRecord(value) &&
      keys(value, "identity,record") &&
      isRecord(value.identity) &&
      keys(value.identity, "dev,ino,sha256")
    )
  ) {
    return refused();
  }
  const identity = value.identity;
  if (
    typeof identity.dev !== "number" ||
    !Number.isSafeInteger(identity.dev) ||
    identity.dev < 0 ||
    typeof identity.ino !== "number" ||
    !Number.isSafeInteger(identity.ino) ||
    identity.ino < 1 ||
    typeof identity.sha256 !== "string" ||
    !HEX64.test(identity.sha256)
  ) {
    return refused();
  }
  return {
    record: parse(value.record),
    identity: { dev: identity.dev, ino: identity.ino, sha256: identity.sha256 },
  };
}
function selectedFile(value: unknown): NativeAuthoredProjectRunSelection {
  return selection(value, selected);
}
/** Copied data selectors used by the separately tagged explicit recovery intent. */
export function parseNativeAuthoredProjectRunSelection(value: unknown) {
  return selectedFile(value);
}
export function parseNativeAuthoredProjectStartSelection(value: unknown) {
  return selection(value, started);
}
function validBranch(branch: string | null): boolean {
  return (
    branch === null ||
    (branch.length > 0 &&
      branch.isWellFormed() &&
      Buffer.byteLength(branch) <= 256 &&
      !CONTROL.test(branch))
  );
}
/** The `--env` selection a retained source was acquired with, as given. */
function selectedOverlay(
  overlay: "inherit" | "base" | { readonly named: string }
): string | null | undefined {
  if (overlay === "inherit") {
    return undefined;
  }
  if (overlay === "base") {
    return null;
  }
  return overlay.named;
}
function sourceOverlay(overlay: string | null | undefined) {
  if (overlay === undefined) {
    return "inherit";
  }
  if (overlay === null) {
    return "base";
  }
  return { named: overlay };
}
function validHookPin(value: unknown): value is NativeHookFilePin {
  return (
    isRecord(value) &&
    keys(value, "dev,ino,path,sha256") &&
    typeof value.path === "string" &&
    typeof value.dev === "number" &&
    Number.isSafeInteger(value.dev) &&
    typeof value.ino === "number" &&
    Number.isSafeInteger(value.ino) &&
    typeof value.sha256 === "string" &&
    HEX64.test(value.sha256)
  );
}
/** Absent, or a bounded string; the compiler owns its syntax. */
function validGlobalDomain(value: unknown): value is string | undefined {
  return (
    value === undefined ||
    (typeof value === "string" && value.length > 0 && value.length <= 253)
  );
}
/**
 * The exact key set of a stored source: the fixed keys plus the optional ones
 * present. A host-process source (version 5) never carries the route keys.
 */
function sourceKeys(value: Record<string, unknown>): boolean {
  const hook = value.version === 3 || value.version === 5;
  const optional = [
    "image_pins",
    ...(value.version === 5 ? [] : ["global_domain", "publish_route"]),
  ];
  const expected = [
    "branch",
    "env_metadata",
    "kind",
    "overlay",
    "profiles",
    "project",
    "run",
    "version",
    ...(hook ? ["hook_permit"] : []),
    ...optional.filter((key) => Object.hasOwn(value, key)),
  ];
  return (
    keys(value, expected.sort().join(",")) &&
    (value.publish_route === undefined || value.publish_route === true) &&
    validGlobalDomain(value.global_domain) &&
    (value.image_pins === undefined ||
      validNativeAuthoredImagePins(value.image_pins))
  );
}
function sourceText(store: Store, input: SourceOptions) {
  // Only envelope projection is done here; authored grammar and capability
  // admission remain in the compiler and native runtime plan request.
  const run = input.run;
  const profiles = input.profiles === undefined ? [] : [...input.profiles];
  const overlay = input.overlay;
  const metadata = parseNativeEnvMetadata(input.metadata);
  if (
    typeof run !== "string" ||
    !HEX32.test(run) ||
    profiles.length > 64 ||
    profiles.some(
      (profile) => typeof profile !== "string" || !validBranch(profile)
    ) ||
    !(
      overlay === undefined ||
      overlay === null ||
      (typeof overlay === "string" && validBranch(overlay))
    ) ||
    !metadata ||
    (input.hookPermit !== undefined &&
      !(
        validHookPin(input.hookPermit) &&
        nativeHookPermitIssued(input.hookPermit)
      )) ||
    !validGlobalDomain(input.globalDomain) ||
    !(
      input.imagePins === undefined ||
      validNativeAuthoredImagePins(input.imagePins)
    )
  ) {
    return refused();
  }
  const version =
    input.hookPermit === undefined
      ? 2
      : (nativeHookPermitVersion(input.hookPermit) ?? refused());
  // The runtime refuses both fields on a host-process source.
  if (
    version === 5 &&
    (input.publishRoute === true || input.globalDomain !== undefined)
  ) {
    return refused();
  }
  const text = JSON.stringify({
    version,
    kind: "native-graph-source",
    project: store.identity.projectRoot,
    branch: store.identity.branch,
    run,
    profiles,
    overlay: sourceOverlay(overlay),
    env_metadata: metadata,
    ...(input.hookPermit === undefined
      ? {}
      : { hook_permit: input.hookPermit }),
    // Present only when set, so every other source keeps its bytes.
    ...(input.publishRoute === true ? { publish_route: true } : {}),
    ...(input.globalDomain === undefined
      ? {}
      : { global_domain: input.globalDomain }),
    ...(input.imagePins === undefined ? {} : { image_pins: input.imagePins }),
  });
  if (Buffer.byteLength(text) > SOURCE_LIMIT) {
    return refused();
  }
  return { run, text };
}
async function storeDirectory(
  path: string,
  create: boolean,
  privateRoot: boolean
): Promise<HeldDirectory | undefined> {
  if (create) {
    if (privateRoot) {
      return await privateDirectory(path);
    }
    await mkdir(path, { mode: 0o700 }).catch((error: unknown) => {
      if (!hasCode(error, "EEXIST")) {
        throw error;
      }
    });
  } else {
    try {
      await lstat(path);
    } catch (error) {
      if (hasCode(error, "ENOENT")) {
        return undefined;
      }
      throw error;
    }
  }
  return await holdDirectory(path, privateRoot);
}
async function storage<T>(
  input: NativeAuthoredProjectRunScope,
  create: boolean,
  action: (
    store: Store | undefined,
    assertScope: () => Promise<void>
  ) => Promise<T>
): Promise<T> {
  const opts = {
    projectRoot: input.projectRoot,
    projectDir: input.projectDir,
    nativeHome: input.nativeHome,
    branch: input.branch,
  };
  const held: HeldDirectory[] = [];
  let phase: NativeAuthoredArtifactPhase = "scope";
  try {
    const projectRoot = await realpath(opts.projectRoot);
    const nativeHome = await realpath(opts.nativeHome);
    if (
      projectRoot !== opts.projectRoot ||
      nativeHome !== opts.nativeHome ||
      opts.projectDir !== join(projectRoot, ".hack") ||
      !validBranch(opts.branch)
    ) {
      return refused();
    }
    phase = "directories";
    for (const path of [projectRoot, opts.projectDir, nativeHome]) {
      held.push(await holdDirectory(path, false));
    }
    const identity = {
      projectRoot,
      projectDir: opts.projectDir,
      nativeHome,
      branch: opts.branch,
      directories: held.map(({ info }) => ({ dev: info.dev, ino: info.ino })),
    };
    phase = "private-store";
    for (const [path, privateRoot] of [
      [join(opts.projectDir, ".internal"), false],
      [join(opts.projectDir, ".internal", "native-authored-runs"), true],
    ] as const) {
      const directory = await storeDirectory(path, create, privateRoot);
      if (!directory) {
        await recheckDirectories(held);
        phase = "action";
        return await action(undefined, async () => {
          await recheckDirectories(held);
          await absent(path);
        });
      }
      held.push(directory);
    }
    const root = held.at(-1);
    if (!root) {
      return refused();
    }
    const ignore = join(root.path, ".gitignore");
    await nativeRunStoreIgnore({
      path: ignore,
      create,
      read: () => privateIgnore(ignore, false),
      initialize: () => privateIgnore(ignore, true),
    });
    const key = digest(JSON.stringify(opts.branch));
    const file = join(root.path, `${key}.json`);
    const check = () => recheckDirectories(held);
    const lock = createNativeComposePrivateMutationLock({
      lockPath: join(root.path, `${key}.lock`),
      recoveryPath: join(root.path, `${key}.recovery`),
      parent: root,
      check,
    });
    await check();
    phase = "action";
    return await action(
      {
        identity,
        root,
        held,
        file,
        mutationPath: join(root.path, `${key}.lock`),
        mutationRecovery: join(root.path, `${key}.recovery`),
        startFile: join(root.path, `${key}.start.json`),
        admissionPath: join(root.path, `${key}.admission.lock`),
        admissionRecovery: join(root.path, `${key}.admission.recovery`),
        check,
        withLock: lock.withLock,
        withHeldLock: lock.withHeldLock,
      },
      check
    );
  } catch (error) {
    // Preserve only closed, value-free routing hints across the redaction boundary.
    // Recovery must still acquire its leases and prove the selected state itself.
    // The owner-exited hint routes `hack down` to the dead-owner recovery in the
    // same command (HACK-2715); the live stop raises it inside this storage.
    // The still-stopping hint names the wait for a lost frontend's owner
    // (HACK-2775); the recovery raises it before any lock.
    if (
      error instanceof NativeRunStoreLockTimeoutError ||
      error instanceof NativeAuthoredStopUnavailableError ||
      error instanceof NativeAuthoredStopOwnerExitedError ||
      error instanceof NativeAuthoredStopOwnerStillStoppingError ||
      error instanceof NativeAuthoredDownBeforeFailedError ||
      error instanceof NativeAuthoredTakeoverRequiredError ||
      error instanceof NativeAuthoredHookChangedError ||
      error instanceof NativeAuthoredHookUnknownError ||
      error instanceof NativeAuthoredHookInputsUnavailableError ||
      error instanceof NativeAuthoredReservedStartError ||
      isNativeEnvironmentNameError(error)
    ) {
      throw error;
    }
    throw nativeAuthoredArtifactError(error, phase);
  } finally {
    await Promise.all(held.map(({ file }) => file.close()));
  }
}
type Store = {
  readonly identity: {
    readonly projectRoot: string;
    readonly projectDir: string;
    readonly nativeHome: string;
    readonly branch: string | null;
    readonly directories: readonly {
      readonly dev: number;
      readonly ino: number;
    }[];
  };
  readonly root: HeldDirectory;
  readonly held: readonly HeldDirectory[];
  readonly file: string;
  readonly mutationPath: string;
  readonly mutationRecovery: string;
  readonly startFile: string;
  readonly admissionPath: string;
  readonly admissionRecovery: string;
  readonly check: () => Promise<void>;
  readonly withLock: <T>(action: () => Promise<T>) => Promise<T>;
  readonly withHeldLock: <T>(
    action: (assertHeld: () => Promise<void>) => Promise<T>
  ) => Promise<T>;
};

function liveStopPath(store: Store): string {
  return join(
    store.root.path,
    `${digest(JSON.stringify(store.identity.branch))}.live-stop.json`
  );
}
function liveStopStore(store: Store, run: string) {
  const key = digest(JSON.stringify(store.identity.branch));
  return {
    scope: JSON.stringify(store.identity),
    path: liveStopPath(store),
    ready: store.file,
    start: store.startFile,
    source: join(store.root.path, `${run}.source.json`),
    hookOwner: join(store.root.path, `${key}.hooks.json`),
    hookStop: join(store.root.path, `${run}.hook-stop.json`),
    blockers: [
      store.admissionRecovery,
      store.mutationPath,
      store.mutationRecovery,
      `${store.mutationPath}.recovery`,
    ],
    held: store.held,
    check: store.check,
  };
}

/** Internal frontend storage owner. The awaited callback retains the canonical
 * directory handles; no Rust journal/publication path is reconstructed here. */
export async function withNativeAuthoredProjectRecoveryStorage<T>(
  opts: NativeAuthoredProjectRunScope,
  action: (store: {
    readonly scope: string;
    readonly projectRoot: string;
    readonly root: HeldDirectory;
    readonly held: readonly HeldDirectory[];
    readonly ready: string;
    readonly start: string;
    readonly admission: string;
    readonly recovery: string;
    readonly mutation: string;
    readonly mutationRecovery: string;
    readonly liveStop: string;
    readonly check: () => Promise<void>;
    readonly readReady: () => Promise<NativeAuthoredProjectRunSelection>;
    readonly readStart: () => Promise<NativeAuthoredProjectStartSelection>;
    readonly sourcePath: (run: string) => string;
    readonly retireHooks: (run: string) => Promise<void>;
    readonly assertPreReadyHosts: (run: string) => Promise<void>;
    readonly readSource: (run: string) => Promise<{
      readonly dev: number;
      readonly ino: number;
      readonly sha256: string;
    }>;
    /** The run's retained selection: how its inputs were acquired (HACK-2780). */
    readonly readSourceSelection: (run: string) => Promise<{
      readonly profiles: readonly string[] | undefined;
      readonly overlay: string | null | undefined;
    }>;
    /** Read-only view of a lost frontend's hook journal (HACK-2780). */
    readonly lostHookJournal: (
      run: string
    ) => Promise<NativeAuthoredLostHookJournal | null>;
    /** The journal writer of a `hack down` that took over a lost stop. */
    readonly successorHooks: (
      run: string
    ) => Promise<NativeAuthoredSuccessorHooks>;
    /** Stop and retire the run's host processes, after native Removed. */
    readonly retireHostProcesses: (run: string) => Promise<void>;
    /**
     * The durable mark a takeover writes once the owner answered its cleanup
     * (HACK-2780), which the owner does only after retiring its publication:
     * only a run that carries it may resume a takeover from its removed
     * receipt, never one whose owner kept its publication.
     */
    /** The lost run's recorded HTTPS lease identity, if it held one (HACK-2908). */
    readonly httpsLease: {
      readonly read: (run: string) => Promise<NativeHttpsLeaseIdentity | null>;
      readonly remove: (run: string) => Promise<void>;
    };
    readonly takeoverMark: {
      readonly write: (run: string) => Promise<void>;
      readonly present: (run: string) => Promise<boolean>;
      readonly remove: (run: string) => Promise<void>;
    };
  }) => Promise<T>
): Promise<T> {
  return await storage(opts, false, async (store) => {
    if (!store) {
      return refused();
    }
    const sourcePath = (run: string) => {
      if (!HEX32.test(run)) {
        return refused();
      }
      return join(store.root.path, `${run}.source.json`);
    };
    const takeoverMarkPath = (run: string) => {
      if (!HEX32.test(run)) {
        return refused();
      }
      return join(store.root.path, `${run}.takeover.json`);
    };
    const hookStore = () => ({
      root: store.root,
      held: store.held,
      key: digest(JSON.stringify(opts.branch)),
      projectRoot: store.identity.projectRoot,
      branch: store.identity.branch,
      check: store.check,
    });
    return await action({
      scope: JSON.stringify(store.identity),
      projectRoot: store.identity.projectRoot,
      root: store.root,
      held: store.held,
      ready: store.file,
      start: store.startFile,
      admission: store.admissionPath,
      recovery: store.admissionRecovery,
      mutation: store.mutationPath,
      mutationRecovery: store.mutationRecovery,
      liveStop: liveStopPath(store),
      check: store.check,
      readReady: () => read(store),
      readStart: () => readRecord(store, store.startFile, started),
      sourcePath,
      assertPreReadyHosts: async (run) => {
        await retireNativeAuthoredHostProcesses({
          scope: opts,
          run,
          assertFresh: store.check,
          checkOnly: true,
        });
        await retireNativeAuthoredRecoveredHooks(
          {
            root: store.root,
            held: store.held,
            key: digest(JSON.stringify(opts.branch)),
            projectRoot: store.identity.projectRoot,
            branch: store.identity.branch,
            check: store.check,
          },
          run,
          true
        );
      },
      readSourceSelection: async (run) => {
        const current = await readRetainedSource(store, sourcePath(run), run);
        await store.check();
        const value = JSON.parse(current.text) as {
          readonly profiles: readonly string[];
          readonly overlay: "inherit" | "base" | { readonly named: string };
        };
        return {
          profiles: value.profiles.length === 0 ? undefined : value.profiles,
          overlay: selectedOverlay(value.overlay),
        };
      },
      lostHookJournal: (run) =>
        readNativeAuthoredLostHookJournal(hookStore(), run),
      successorHooks: (run) =>
        openNativeAuthoredSuccessorHooks(hookStore(), run),
      retireHostProcesses: (run) =>
        retireNativeAuthoredHostProcesses({
          scope: opts,
          run,
          assertFresh: store.check,
        }),
      httpsLease: {
        read: async (run) => {
          const identity = await readHttpsLease(
            httpsLeasePath(store, opts.branch, run),
            run
          );
          await store.check();
          return identity;
        },
        remove: async (run) => {
          await store.check();
          try {
            await unlink(httpsLeasePath(store, opts.branch, run));
          } catch (error) {
            if (hasCode(error, "ENOENT")) {
              return;
            }
            throw error;
          }
          await synchronizeDirectories(store.held);
        },
      },
      takeoverMark: {
        write: async (run) => {
          const path = takeoverMarkPath(run);
          const text = JSON.stringify({
            version: 1,
            kind: "native-authored-takeover-cleanup",
            run,
          });
          try {
            const current = await readPrivate(path, 1024);
            if (current.text === text) {
              return;
            }
            return refused();
          } catch (error) {
            if (!hasCode(error, "ENOENT")) {
              throw error;
            }
          }
          await store.check();
          await writeExclusive(path, text);
          await synchronizeDirectories(store.held);
          await store.check();
        },
        present: async (run) => {
          try {
            const current = await readPrivate(takeoverMarkPath(run), 1024);
            const value: unknown = JSON.parse(current.text);
            return (
              isRecord(value) &&
              keys(value, "kind,run,version") &&
              value.version === 1 &&
              value.kind === "native-authored-takeover-cleanup" &&
              value.run === run
            );
          } catch (error) {
            if (hasCode(error, "ENOENT")) {
              return false;
            }
            throw error;
          }
        },
        remove: async (run) => {
          try {
            await unlink(takeoverMarkPath(run));
          } catch (error) {
            if (hasCode(error, "ENOENT")) {
              return;
            }
            throw error;
          }
          await synchronizeDirectories(store.held);
        },
      },
      retireHooks: async (run) => {
        await retireNativeAuthoredHostProcesses({
          scope: opts,
          run,
          assertFresh: store.check,
        });
        await retireNativeAuthoredRecoveredHooks(
          {
            root: store.root,
            held: store.held,
            key: digest(JSON.stringify(opts.branch)),
            projectRoot: store.identity.projectRoot,
            branch: store.identity.branch,
            check: store.check,
          },
          run
        );
      },
      async readSource(run) {
        const current = await readRetainedSource(store, sourcePath(run), run);
        await store.check();
        return {
          dev: current.info.dev,
          ino: current.info.ino,
          sha256: digest(current.text),
        };
      },
    });
  });
}
/** Read one retained private source envelope and require its exact kind, scope and run. */
async function readRetainedSource(store: Store, path: string, run: string) {
  const current = await readPrivate(path, SOURCE_LIMIT);
  const value: unknown = JSON.parse(current.text);
  if (
    !(
      isRecord(value) &&
      sourceKeys(value) &&
      (value.version === 2 ||
        ((value.version === 3 || value.version === 5) &&
          validHookPin(value.hook_permit)))
    ) ||
    value.kind !== "native-graph-source" ||
    value.project !== store.identity.projectRoot ||
    value.branch !== store.identity.branch ||
    value.run !== run ||
    !Array.isArray(value.profiles) ||
    value.profiles.length > 64 ||
    value.profiles.some(
      (profile: unknown) => typeof profile !== "string" || !validBranch(profile)
    ) ||
    !(
      value.overlay === "inherit" ||
      value.overlay === "base" ||
      (isRecord(value.overlay) &&
        keys(value.overlay, "named") &&
        typeof value.overlay.named === "string" &&
        validBranch(value.overlay.named))
    ) ||
    !parseNativeEnvMetadata(value.env_metadata)
  ) {
    return refused();
  }
  return current;
}
/** Remove this run's exact validated source envelope; an absent source is accepted. */
async function removeRetainedSource(
  store: Store,
  path: string,
  run: string,
  check: () => Promise<void>
): Promise<void> {
  let source: Awaited<ReturnType<typeof readPrivate>>;
  try {
    source = await readRetainedSource(store, path, run);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return;
    }
    return refused();
  }
  await check();
  const current = await readPrivate(path, SOURCE_LIMIT);
  if (!sameFile(source.info, current.info) || current.text !== source.text) {
    return refused();
  }
  await unlink(path);
  await synchronizeDirectories(store.held);
}
async function read(store: Store): Promise<NativeAuthoredProjectRunSelection> {
  return await readRecord(store, store.file, selected);
}
async function readRecord<T>(
  store: Store,
  path: string,
  parse: (value: unknown) => T
) {
  const current = await readPrivate(path, LIMIT);
  const value: unknown = JSON.parse(current.text);
  if (
    !(isRecord(value) && keys(value, "record,scope")) ||
    JSON.stringify(value.scope) !== JSON.stringify(store.identity)
  ) {
    return refused();
  }
  const record = parse(value.record);
  await store.check();
  return {
    record,
    identity: {
      dev: current.info.dev,
      ino: current.info.ino,
      sha256: digest(current.text),
    },
  };
}
async function absent(path: string): Promise<void> {
  try {
    await lstat(path);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return;
    }
    throw error;
  }
  return refused();
}
async function publish<T>(
  store: Store,
  path: string,
  record: T,
  parse: (value: unknown) => T,
  check = store.check,
  assertReady?: () => undefined
) {
  const text = JSON.stringify({ scope: store.identity, record });
  if (Buffer.byteLength(text) > LIMIT) {
    return refused();
  }
  const temporary = join(store.root.path, `${token()}.pending`);
  let written: { readonly dev: number; readonly ino: number } | undefined;
  try {
    const info = await writeExclusive(temporary, text);
    written = info;
    await check();
    const current = await readPrivate(temporary, LIMIT);
    if (!sameFile(info, current.info) || current.text !== text) {
      return refused();
    }
    await check();
    const guarded: unknown = assertReady?.();
    if (guarded !== undefined) {
      // Refuse accidental asynchronous guards and consume their eventual rejection
      // without exposing application details as an unhandled Promise diagnostic.
      void Promise.resolve(guarded).catch(() => undefined);
      return refused();
    }
    await link(temporary, path);
    await unlink(temporary);
    written = undefined;
    await synchronizeDirectories(store.held);
    return await readRecord(store, path, parse);
  } finally {
    if (written) {
      await store.check();
      const current = await readPrivate(temporary, LIMIT);
      if (!sameFile(current.info, written) || current.text !== text) {
        refused();
      }
      await unlink(temporary);
    }
  }
}

/** Validated, excluded run mapping location for adjacent per-attempt diagnostics. */
export async function nativeAuthoredRunMappingPath(
  scope: NativeAuthoredProjectRunScope,
  create: boolean
) {
  return await storage(scope, create, async (store) => store?.file);
}
/** Prepare excluded native-only storage before reviewing source; never a Compose v1 mapping. */
export async function prepareNativeAuthoredProjectRunStorage(
  opts: NativeAuthoredProjectRunScope
): Promise<void> {
  await storage(opts, true, () => Promise.resolve());
}
/** This artifact selects an owner; every runtime operation still authenticates its native authority. */
export async function loadNativeAuthoredProjectRun(
  opts: NativeAuthoredProjectRunScope
): Promise<NativeAuthoredProjectRunSelection | null> {
  return await storage(opts, false, async (store) => {
    if (!store) {
      return null;
    }
    try {
      return await read(store);
    } catch (error) {
      if (hasCode(error, "ENOENT")) {
        return null;
      }
      throw error;
    }
  });
}

/** Only status may read the Rust CLI's Direct envelope. In particular a
 * pool operation must never treat an idle Direct mapping as a vacant slot. */
export async function withAuthoredDirectStatus<T>(
  scope: NativeAuthoredProjectRunScope,
  observe: (run: NativeProjectRun, check: () => Promise<void>) => Promise<T>
): Promise<T | undefined> {
  return await storage(scope, false, async (store) => {
    if (!store) {
      return;
    }
    const record = await readPrivate(store.file, LIMIT).catch(
      (error: unknown) => {
        if (!hasCode(error, "ENOENT")) {
          throw error;
        }
      }
    );
    if (!record) {
      return;
    }
    const selected = readAuthoredDirect({
      scope,
      namespace: nativeAuthoredProjectNamespace(scope),
      file: store.file,
      held: store.held,
      record,
    });
    if (!selected) {
      return;
    }
    const check = async () => {
      await store.check();
      for (const path of [
        store.mutationPath,
        store.mutationRecovery,
        `${store.mutationPath}.recovery`,
        store.admissionRecovery,
        `${store.admissionRecovery}.recovery`,
        `${store.file}.recovery.json`,
        `${store.file}.recovery.json.pending`,
        store.startFile,
        liveStopPath(store),
        join(
          store.root.path,
          `${digest(JSON.stringify(scope.branch))}.hooks.json`
        ),
      ]) {
        await absent(path);
      }
      await privateIgnore(join(store.root.path, ".gitignore"), false);
      await selected.assertFresh();
      await store.check();
    };
    await check();
    const result = await observe(selected.run, check);
    await check();
    return result;
  });
}

/** Read-only status selection. Held directories and exact saved incarnations survive
 * the awaited observation; no lock, source acquisition, publication or repair occurs. */
export async function withNativeAuthoredProjectStatus<T>(
  opts: NativeAuthoredProjectRunScope,
  action: (selected: {
    readonly ready: NativeAuthoredProjectRunSelection | null;
    readonly pending: boolean;
    /** Advisory routing only; actual unreserved retirement takes fresh admission. */
    readonly unreservedCandidate: boolean;
    readonly assertFresh: () => Promise<void>;
  }) => Promise<T>
): Promise<T> {
  const scope = { ...opts };
  const ready = await loadNativeAuthoredProjectRun(scope);
  return await storage(scope, false, async (store, assertScope) => {
    const readStart = async () => {
      if (!store) {
        return null;
      }
      try {
        return await readRecord(store, store.startFile, started);
      } catch (error) {
        if (hasCode(error, "ENOENT")) {
          return null;
        }
        throw error;
      }
    };
    const start = await readStart();
    if (
      ready &&
      start &&
      JSON.stringify(ready.record.receipt.review) !==
        JSON.stringify(start.record.review)
    ) {
      return refused();
    }
    const assertFresh = async () => {
      await assertScope();
      if (store) {
        await store.check();
        for (const path of [
          store.mutationPath,
          store.mutationRecovery,
          `${store.mutationPath}.recovery`,
          store.admissionRecovery,
          `${store.admissionRecovery}.recovery`,
          `${store.file}.recovery.json`,
          `${store.file}.recovery.json.pending`,
        ]) {
          await absent(path);
        }
        if (!(ready || start)) {
          await absent(store.admissionPath);
        }
      }
      if (
        JSON.stringify(await loadNativeAuthoredProjectRun(scope)) !==
          JSON.stringify(ready) ||
        JSON.stringify(await readStart()) !== JSON.stringify(start)
      ) {
        return refused();
      }
      await assertScope();
    };
    await assertFresh();
    let unreservedCandidate = !ready && start !== null;
    if (unreservedCandidate && store) {
      for (const path of [
        store.admissionPath,
        liveStopPath(store),
        join(
          store.root.path,
          `${digest(JSON.stringify(scope.branch))}.hooks.json`
        ),
      ]) {
        try {
          await lstat(path);
          unreservedCandidate = false;
        } catch (error) {
          if (!hasCode(error, "ENOENT")) {
            throw error;
          }
        }
      }
    }
    const result = await action({
      ready,
      pending: !ready && start !== null,
      unreservedCandidate,
      assertFresh,
    });
    await assertFresh();
    return result;
  });
}
/**
 * The run id this scope selects, read-only (HACK-2715): the saved Ready
 * mapping's run, else the start intent's, else null. Nothing is created,
 * locked or repaired, and it grants no authority; a caller uses it only to ask
 * the runtime a read-only question about that run.
 */
export async function nativeAuthoredSelectedRun(
  opts: NativeAuthoredProjectRunScope
): Promise<string | null> {
  const scope = { ...opts };
  const ready = await loadNativeAuthoredProjectRun(scope);
  if (ready) {
    return ready.record.receipt.review.provenance.run;
  }
  return await storage(scope, false, async (store) => {
    if (!store) {
      return null;
    }
    try {
      return (await readRecord(store, store.startFile, started)).record.review
        .provenance.run;
    } catch (error) {
      if (hasCode(error, "ENOENT")) {
        return null;
      }
      throw error;
    }
  });
}
/**
 * Read-only: whether this project instance still has a recorded shared HTTPS
 * lease (HACK-2959): a lease whose release an earlier owner could not
 * confirm. Nothing is created or locked; a missing directory means none.
 */
export async function nativeAuthoredLeaseRecordsPending(
  opts: NativeAuthoredProjectRunScope
): Promise<boolean> {
  const key = digest(JSON.stringify(opts.branch));
  try {
    return (
      await readdir(join(opts.projectDir, ".internal", "native-authored-runs"))
    ).some((name) => HTTPS_LEASE_FILE.exec(name)?.[1] === key);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return false;
    }
    throw error;
  }
}

/**
 * HACK-3034: read-only, true when the scope's native home does not exist (no
 * `hack native setup` has run for it) and the project keeps no native run
 * state: its run store is absent, or holds only its `.gitignore` and saved
 * stderr of failed launches. Then no owner, run, lease or recovery can be
 * retained for this selection, so `hack down` has nothing to stop. The home and
 * the store are only inspected; nothing is created, locked or repaired. A home
 * that exists, a store with any other entry, or a read that fails for another
 * reason returns false, and the normal stop or recovery owner decides.
 */
export async function nativeAuthoredHomeAbsentNothingRetained(
  opts: NativeAuthoredProjectRunScope
): Promise<boolean> {
  try {
    await lstat(opts.nativeHome);
    return false;
  } catch (error) {
    if (!hasCode(error, "ENOENT")) {
      return false;
    }
  }
  const internal = join(opts.projectDir, ".internal");
  const runs = join(internal, "native-authored-runs");
  try {
    // A file or link in place of either folder is not "no state": the stop
    // owner refuses it as an unsafe artifact (HACK-2997), so leave it to it.
    for (const path of [internal, runs]) {
      if (!(await lstat(path)).isDirectory()) {
        return false;
      }
    }
    return (await readdir(runs)).every(
      (name) => name === ".gitignore" || isNativeOwnerStderrEntry(name)
    );
  } catch (error) {
    return hasCode(error, "ENOENT");
  }
}

/**
 * Read-only selection for explicit `down --recover` (HACK-1312): true only when
 * this scope retains nothing a recovery owner could act on. That means no saved
 * Ready mapping, startup intent, unfinished frontend recovery intent, live-stop or hook
 * owner record, and none of the mutation, admission or recovery evidence the
 * saved-status owner checks. Authenticated completed recovery is history.
 * Nothing is created, locked or repaired. Any
 * refusal returns false, so the stored-generation owner keeps its own refusals.
 */
export async function nativeAuthoredProjectNothingToRecover(
  opts: NativeAuthoredProjectRunScope
): Promise<boolean> {
  const scope = { ...opts };
  try {
    const empty = await withNativeAuthoredProjectStatus(
      scope,
      async (saved) => await Promise.resolve(!(saved.ready || saved.pending))
    );
    if (!empty) {
      return false;
    }
    return await storage(scope, false, async (store) => {
      if (store) {
        const key = digest(JSON.stringify(store.identity.branch));
        await absent(liveStopPath(store));
        await absent(join(store.root.path, `${key}.hooks.json`));
      }
      return true;
    });
  } catch {
    try {
      const { nativeAuthoredCompletedRecoveryIsEmpty } = await import(
        "./native-authored-project-recovery.ts"
      );
      return await nativeAuthoredCompletedRecoveryIsEmpty(scope);
    } catch {
      return false;
    }
  }
}
/** Publish the authenticated admitted owner once. Interrupted publication never replaces an existing run. */
export async function saveNativeAuthoredProjectRun(
  opts: NativeAuthoredProjectRunScope & {
    readonly record: unknown;
  }
): Promise<NativeAuthoredProjectRunSelection> {
  const record = selected(opts.record);
  return await storage(opts, true, async (store) => {
    if (!store) {
      return refused();
    }
    return await store.withLock(async () => {
      await absent(store.startFile);
      return await publish(store, store.file, record, selected);
    });
  });
}
/** Retire only an unchanged selected file after the caller confirmed the exact durable Removed journal. */
export async function removeNativeAuthoredProjectRun(
  opts: NativeAuthoredProjectRunScope & {
    readonly expected: NativeAuthoredProjectRunSelection;
    readonly cleaned: NativeAuthoredReceipt;
  }
): Promise<void> {
  const expected = selectedFile(opts.expected);
  const cleaned = parseNativeAuthoredReceipt(opts.cleaned);
  if (
    cleaned.phase !== "removed" ||
    Object.values(cleaned.resources).some(
      (resource) => resource.phase !== "removed"
    ) ||
    nativeAuthoredReceiptBinding(cleaned) !==
      nativeAuthoredReceiptBinding(expected.record.receipt)
  ) {
    return refused();
  }
  await storage(opts, false, async (store) => {
    if (!store) {
      return refused();
    }
    await store.withLock(async () => {
      await absent(store.startFile);
      const current = await read(store);
      if (JSON.stringify(current) !== JSON.stringify(expected)) {
        return refused();
      }
      await store.check();
      await unlink(store.file);
      await synchronizeDirectories(store.held);
    });
  });
}

function removed(value: unknown): NativeAuthoredReceipt {
  const receipt = parseNativeAuthoredReceipt(value);
  if (
    receipt.phase !== "removed" ||
    Object.values(receipt.resources).some(
      (resource) => resource.phase !== "removed"
    )
  ) {
    return refused();
  }
  return receipt;
}
async function unchanged<T>(
  store: Store,
  path: string,
  expected: {
    readonly record: T;
    readonly identity: NativeAuthoredProjectRunSelection["identity"];
  },
  parse: (value: unknown) => T
) {
  if (
    JSON.stringify(await readRecord(store, path, parse)) !==
    JSON.stringify(expected)
  ) {
    return refused();
  }
}

/**
 * Hold native startup admission through foreground ownership and retirement. Reserve
 * the hash-only intent before spawning a provider consumer. An interrupted or failed
 * start retains its intent; no timeout, dead PID, or missing ready mapping permits
 * replay. The caller must authenticate the exact durable Removed journal before
 * retirement, including failures before ready publication. Compose v1 stays separate.
 */
export async function withNativeAuthoredProjectAdmission<T>(
  opts: NativeAuthoredProjectRunScope,
  action: (admission: NativeAuthoredProjectAdmission) => Promise<T>
): Promise<T> {
  return await storage(opts, true, async (store) => {
    if (!store) {
      return refused();
    }
    const admission = createNativeComposePrivateMutationLock({
      lockPath: store.admissionPath,
      recoveryPath: store.admissionRecovery,
      parent: store.root,
      check: store.check,
    });
    return await admission.withLock(async (admissionLease) => {
      const verifyLock = admissionLease.assertHeld;
      // A completed explicit recovery is history, while an incomplete or pending
      // intent must block startup before compiler or private value acquisition.
      const { archiveCompletedNativeAuthoredRecovery } = await import(
        "./native-authored-project-recovery.ts"
      );
      await archiveCompletedNativeAuthoredRecovery({
        scope: opts,
        admission: admissionLease,
      });
      let active = true;
      const assertHeld = async () => {
        if (!active) {
          return refused();
        }
        try {
          await verifyLock();
        } catch (error) {
          throw nativeAuthoredArtifactError(error, "action");
        }
      };
      const withMutation = async <R>(
        run: (check: () => Promise<void>) => Promise<R>
      ) => {
        try {
          await assertHeld();
          return await store.withHeldLock(async (verifyMutation) => {
            await assertHeld();
            return await run(async () => {
              await verifyMutation();
              await assertHeld();
            });
          });
        } catch (error) {
          throw nativeAuthoredArtifactError(error, "action");
        }
      };
      const loadStart = async () => {
        await assertHeld();
        try {
          return await readRecord(store, store.startFile, started);
        } catch (error) {
          if (hasCode(error, "ENOENT")) {
            return null;
          }
          return refused();
        }
      };
      const hookStore = {
        root: store.root,
        held: store.held,
        key: digest(JSON.stringify(opts.branch)),
        projectRoot: store.identity.projectRoot,
        branch: store.identity.branch,
        check: assertHeld,
      };
      const capability: NativeAuthoredProjectAdmission = {
        assertHeld,
        loadStart,
        async hooksRetained() {
          return (await loadNativeAuthoredHookOwner(hookStore)) !== null;
        },
        async liveStopRetained() {
          await assertHeld();
          try {
            await lstat(liveStopPath(store));
            return true;
          } catch (error) {
            if (hasCode(error, "ENOENT")) {
              return false;
            }
            return refused();
          }
        },
        async publishLiveStop(input) {
          const start = selection(input.expectedStart, started);
          const ready = selectedFile(input.expectedRun);
          const run = ready.record.receipt.review.provenance.run;
          if (
            JSON.stringify(start.record.review) !==
              JSON.stringify(ready.record.receipt.review) ||
            input.source.path !== join(store.root.path, `${run}.source.json`)
          ) {
            return refused();
          }
          const check = async () => {
            await assertHeld();
            await unchanged(store, store.startFile, start, started);
            await unchanged(store, store.file, ready, selected);
            await input.source.assertFresh();
            await input.assertFresh();
            await assertHeld();
          };
          await check();
          return await publishNativeAuthoredLiveStop({
            store: liveStopStore(store, run),
            run,
            receipt: ready.record.receipt,
            original: input.original,
            assertOwner: check,
            stop: input.stop,
          });
        },
        createHooks: (input) => createNativeAuthoredHookOwner(hookStore, input),
        async prepareSource(input) {
          const { run, text } = sourceText(store, input);
          const path = join(store.root.path, `${run}.source.json`);
          const info = await withMutation(async (check) => {
            await absent(store.file);
            await absent(store.startFile);
            await check();
            const written = await writeExclusive(path, text);
            await check();
            await synchronizeDirectories(store.held);
            return written;
          });
          const unchangedSource = async () => {
            const current = await readPrivate(path, SOURCE_LIMIT);
            if (!sameFile(info, current.info) || current.text !== text) {
              return refused();
            }
          };
          const assertFresh = async () => {
            try {
              await assertHeld();
              await unchangedSource();
              await assertHeld();
            } catch {
              return refused();
            }
          };
          await assertFresh();
          return Object.freeze({
            path,
            assertFresh,
            remove: async () => {
              await withMutation(async (check) => {
                await absent(store.file);
                await absent(store.startFile);
                await unchangedSource();
                await check();
                await unlink(path);
                await synchronizeDirectories(store.held);
              });
            },
          });
        },
        httpsLease: {
          record: async (run, identity) => {
            const path = httpsLeasePath(store, opts.branch, run);
            const text = httpsLeaseText(run, identity);
            await withMutation(async (check) => {
              const current = await readHttpsLease(path, run);
              if (current !== null) {
                if (httpsLeaseText(run, current) !== text) {
                  return refused();
                }
                return;
              }
              await check();
              await writeExclusive(path, text);
              await check();
              await synchronizeDirectories(store.held);
            });
          },
          clear: async (run) => {
            await withMutation(async (check) => {
              await check();
              try {
                await unlink(httpsLeasePath(store, opts.branch, run));
              } catch (error) {
                if (hasCode(error, "ENOENT")) {
                  return;
                }
                throw error;
              }
              await synchronizeDirectories(store.held);
            });
          },
          pending: async () => {
            await assertHeld();
            const found: {
              run: string;
              identity: NativeHttpsLeaseIdentity;
            }[] = [];
            for (const name of (await readdir(store.root.path)).sort()) {
              const [, key, run] = HTTPS_LEASE_FILE.exec(name) ?? [];
              if (
                run === undefined ||
                key !== digest(JSON.stringify(opts.branch))
              ) {
                continue;
              }
              const identity = await readHttpsLease(
                httpsLeasePath(store, opts.branch, run),
                run
              );
              if (identity !== null) {
                found.push({ run, identity });
              }
            }
            await assertHeld();
            return found;
          },
        },
        async reserve(input) {
          const record = started({
            version: 2,
            kind: "native-authored-project-start",
            review: input.review,
          });
          return await withMutation(async (check) => {
            await absent(store.file);
            await absent(store.startFile);
            return await publish(
              store,
              store.startFile,
              record,
              started,
              check
            );
          });
        },
        async publish(input) {
          const expected = selection(input.expectedStart, started);
          const record = selected(input.record);
          const assertReady = input.assertReady;
          if (
            JSON.stringify(expected.record.review) !==
            JSON.stringify(record.receipt.review)
          ) {
            return refused();
          }
          return await withMutation(async (check) => {
            await unchanged(store, store.startFile, expected, started);
            return await publish(
              store,
              store.file,
              record,
              selected,
              async () => {
                await unchanged(store, store.startFile, expected, started);
                await check();
              },
              assertReady
            );
          });
        },
        async retire(input) {
          const expected = selection(input.expectedStart, started);
          const run =
            input.expectedRun === undefined
              ? undefined
              : selectedFile(input.expectedRun);
          const cleaned = removed(input.cleaned);
          if (
            JSON.stringify(expected.record.review) !==
              JSON.stringify(cleaned.review) ||
            (run !== undefined &&
              nativeAuthoredReceiptBinding(run.record.receipt) !==
                nativeAuthoredReceiptBinding(cleaned))
          ) {
            return refused();
          }
          await withMutation(async (check) => {
            await unchanged(store, store.startFile, expected, started);
            if (run === undefined) {
              await absent(store.file);
            } else {
              await unchanged(store, store.file, run, selected);
              await check();
              await unlink(store.file);
              await synchronizeDirectories(store.held);
            }
            // If retirement stops here, the durable start continues to block a new run.
            await unchanged(store, store.startFile, expected, started);
            await check();
            await unlink(store.startFile);
            await synchronizeDirectories(store.held);
          });
        },
        async retireUnreserved(input) {
          const expected = selection(input.expectedStart, started);
          const run = expected.record.review.provenance.run;
          if (
            !(
              input.refusal instanceof NativeRuntimeRequestError &&
              input.refusal.nativeCode === NATIVE_GRAPH_UNRESERVED &&
              HEX32.test(run)
            ) ||
            (await loadNativeAuthoredHookOwner(hookStore)) !== null
          ) {
            return refused();
          }
          const sourcePath = join(store.root.path, `${run}.source.json`);
          await withMutation(async (check) => {
            await unchanged(store, store.startFile, expected, started);
            await absent(store.file);
            await absent(liveStopPath(store));
            await removeRetainedSource(store, sourcePath, run, check);
            // If retirement stops here, the durable start continues to block a new run.
            await unchanged(store, store.startFile, expected, started);
            await absent(store.file);
            await check();
            await unlink(store.startFile);
            await synchronizeDirectories(store.held);
          });
        },
      };
      try {
        return await action(Object.freeze(capability));
      } finally {
        active = false;
      }
    });
  });
}

/** Read-only client of the still-live foreground owner. Does not acquire/replay inputs. */
function stopSelectionMatches(
  file: Awaited<ReturnType<typeof readPrivate>>,
  identity: NativeAuthoredProjectRunSelection["identity"]
): boolean {
  return (
    file.info.dev === identity.dev &&
    file.info.ino === identity.ino &&
    digest(file.text) === identity.sha256
  );
}

async function assertStopFiles(
  files: readonly (readonly [string, Awaited<ReturnType<typeof readPrivate>>])[]
): Promise<void> {
  for (const [target, captured] of files) {
    const fresh = await readPrivate(target, LIMIT);
    if (
      !sameFile(captured.info, fresh.info) ||
      captured.info.mtimeMs !== fresh.info.mtimeMs ||
      captured.info.ctimeMs !== fresh.info.ctimeMs ||
      captured.text !== fresh.text
    ) {
      return refused();
    }
  }
}

async function requireStopPath(path: string): Promise<void> {
  try {
    await lstat(path);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      throw new NativeAuthoredStopUnavailableError();
    }
    throw error;
  }
}

/**
 * HACK-2997: a project that was never started has no run folder. For a stop
 * that is the same fact as a folder with no Ready or start file: no owner
 * could be asked, and no stop request was dispatched. Raise the same routing
 * hint, so `hack down` answers from its own read-only check of what is
 * retained instead of the catch-all refusal. A folder that exists but cannot
 * be held safely keeps its refusal.
 */
async function requireRunStore(
  scope: NativeAuthoredProjectRunScope
): Promise<void> {
  await storage(scope, false, (store) => {
    if (!store) {
      throw new NativeAuthoredStopUnavailableError();
    }
    return Promise.resolve();
  });
}

export async function stopNativeAuthoredProject(input: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
  /** Advisory observation after admission, before the stop request; grants no authority. */
  readonly onStopping?: (input: { remainingMs: number }) => Promise<void>;
}): Promise<void> {
  const opts = { ...input, scope: { ...input.scope } };
  const deadline = performance.now() + opts.timeoutMs;
  const remaining = () => {
    const budget = Math.ceil(deadline - performance.now());
    if (
      !Number.isSafeInteger(opts.timeoutMs) ||
      budget < 1 ||
      opts.signal?.aborted
    ) {
      return refused();
    }
    return budget;
  };
  remaining();
  let observed = false;
  const onStopping = opts.onStopping
    ? async () => {
        const remainingMs = remaining();
        if (observed) {
          return;
        }
        observed = true;
        try {
          await opts.onStopping?.({ remainingMs });
        } catch {
          // Advisory observation must not change the stop owner's result.
        }
      }
    : undefined;
  await requireRunStore(opts.scope);
  await withNativeAuthoredProjectRecoveryStorage(opts.scope, async (store) => {
    for (const path of [store.ready, store.start]) {
      await requireStopPath(path);
    }
    const ready = await store.readReady();
    const start = await store.readStart();
    const run = ready.record.receipt.review.provenance.run;
    const readyFile = await readPrivate(store.ready, LIMIT);
    const startFile = await readPrivate(store.start, LIMIT);
    if (
      !(
        stopSelectionMatches(readyFile, ready.identity) &&
        stopSelectionMatches(startFile, start.identity)
      )
    ) {
      return refused();
    }
    if (
      start.record.review.review_id !== ready.record.receipt.review.review_id
    ) {
      return refused();
    }
    const key = digest(JSON.stringify(opts.scope.branch));
    if (
      await requestNativeAuthoredLiveStop({
        store: {
          scope: store.scope,
          path: store.liveStop,
          ready: store.ready,
          start: store.start,
          source: store.sourcePath(run),
          hookOwner: join(store.root.path, `${key}.hooks.json`),
          hookStop: join(store.root.path, `${run}.hook-stop.json`),
          blockers: [
            store.recovery,
            store.mutation,
            store.mutationRecovery,
            `${store.mutation}.recovery`,
          ],
          held: store.held,
          check: store.check,
        },
        run,
        remaining,
        signal: opts.signal,
        onStopping,
      })
    ) {
      return;
    }
    const path = join(store.root.path, `${run}.hook-stop.json`);
    await requireStopPath(path);
    const current = await readPrivate(path, 8192);
    const value: unknown = JSON.parse(current.text);
    if (
      !(isRecord(value) && keys(value, "kind,owner,port,run,token,version")) ||
      value.version !== 1 ||
      value.kind !== "native-authored-hook-stop" ||
      value.run !== run ||
      !validHookPin(value.owner) ||
      value.owner.path !==
        join(
          store.root.path,
          `${digest(JSON.stringify(opts.scope.branch))}.hooks.json`
        ) ||
      typeof value.port !== "number" ||
      !Number.isInteger(value.port) ||
      value.port < 1 ||
      value.port > 65_535 ||
      typeof value.token !== "string" ||
      !HEX64.test(value.token)
    ) {
      return refused();
    }
    const owner = await readPrivate(value.owner.path, 8192);
    if (
      owner.info.dev !== value.owner.dev ||
      owner.info.ino !== value.owner.ino ||
      digest(owner.text) !== value.owner.sha256
    ) {
      return refused();
    }
    await store.check();
    await assertStopFiles([
      [store.ready, readyFile],
      [store.start, startFile],
      [path, current],
      [value.owner.path, owner],
    ]);
    await store.check();
    remaining();
    if (onStopping) {
      await onStopping();
      await store.check();
      await assertStopFiles([
        [store.ready, readyFile],
        [store.start, startFile],
        [path, current],
        [value.owner.path, owner],
      ]);
      await store.check();
    }
    await requestNativeHookStop({
      run,
      port: value.port,
      token: value.token,
      timeoutMs: remaining(),
      signal: opts.signal,
    });
    await store.check();
    // The trusted foreground owner only responds after its exact native absence/retirement.
    for (const path of [store.ready, store.start, value.owner.path]) {
      await absent(path);
    }
    await store.check();
  });
}
