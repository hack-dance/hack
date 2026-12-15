import { createHash } from "node:crypto";
import { lstat, mkdir, readdir, rename, rm, unlink } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { isRecord } from "./guards.ts";
import {
  copyNativeComposeEffectRefusal,
  type NativeComposeEffectRefusal,
  nativeComposeEffectReason,
  retainNativeComposeEffectRefusal,
} from "./native-compose-effect-diagnostics.ts";
import type { NativeComposeEngine } from "./native-compose-engine-binding.ts";
import { readNativeComposeNetworkTopology } from "./native-compose-network-topology.ts";
import { measureNativeComposePhase } from "./native-compose-phase-trace.ts";
import {
  createNativeComposePrivateMutationLock,
  type HeldDirectory,
  hasCode,
  holdDirectory,
  holdProjectDirectory,
  jsonPrivate,
  keys,
  NativeComposeGenerationError,
  parsePrivateJson,
  privateDirectory,
  privateIgnore,
  readPrivate,
  recheckDirectories,
  sameFile,
  synchronizeDirectories,
  token,
  writeExclusive,
} from "./native-compose-private-state.ts";
import {
  mergeNativeComposeRetainedVolumes,
  type NativeComposeRetainedVolume,
  nativeComposeRetainedVolumesValid,
} from "./native-compose-retained-storage.ts";
import { projectNativeComposeOneOff } from "./native-compose-run-projection.ts";
import { nativeComposeStorageCarriersPending } from "./native-compose-storage-carrier-journal.ts";
import { createNativeComposeStorageWitnessReceiptProtocol } from "./native-compose-storage-witness-receipt.ts";
import {
  type NativeComposeStorageWitnessCompletionProof,
  type NativeComposeStorageWitnessIntent,
  type NativeComposeStorageWitnessReference,
  type NativeComposeStorageWitnessState,
  nativeComposeStorageWitnessIntentValid,
  nativeComposeStorageWitnessStatesValid,
} from "./native-compose-storage-witness-state.ts";
import type { NativeComposeStorageXattrCarrier } from "./native-compose-storage-witness-xattr-carrier.ts";

// biome-ignore lint/performance/noBarrelFile: Preserve the generation store's public topology contract after the single-parser extraction.
export {
  type NativeComposeSavedNetworkTopology,
  readNativeComposeNetworkTopology,
} from "./native-compose-network-topology.ts";

import { inspectProjectInputsAtRoot } from "./project-input-selection.ts";
import { resolveVerifiedPrimaryWorktreeRoot } from "./worktree-local-config.ts";

// Preserve the generation error's public import and constructor identity.
export { NativeComposeGenerationError } from "./native-compose-private-state.ts";

/**
 * A saved-mode open found no store folder for this checkout or instance: no
 * start was ever prepared there, so nothing runs and nothing is retained
 * (HACK-3020). It keeps the `E_NATIVE_COMPOSE_STATE` code and text, so
 * callers that do not know it refuse exactly as before; the lifecycle
 * commands report it as a project that was never started.
 */
export class NativeComposeNotStartedError extends NativeComposeGenerationError {
  constructor() {
    super("E_NATIVE_COMPOSE_STATE");
    this.name = "NativeComposeNotStartedError";
  }
}

const RECEIPT_LIMIT = 64 * 1024;
function refuse(): never {
  throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_STATE");
}

const TOKEN = /^[a-f0-9]{32}$/;
const HASH = /^[a-f0-9]{64}$/;
const PROFILE = /^[a-z0-9][a-z0-9._-]{0,62}$/;
const CONTROL = /[\x00-\x1f\x7f]/;
/** Matches the compiler output budget; this is an artifact bound, not a workload limit. */
export const NATIVE_COMPOSE_DOCUMENT_LIMIT = 8 * 1024 * 1024;

export type NativeComposeIdentity = {
  readonly checkoutRoot: string;
  readonly repositoryRoot: string;
  readonly instance: string | null;
  readonly instanceId: string;
  readonly composeProject: string;
  readonly ownerToken: string;
};

export type NativeComposeGeneration = {
  readonly identity: NativeComposeIdentity;
  readonly generationId: string;
  readonly composeFile: string;
  readonly profiles: readonly string[];
  /** Immutable private manifest binding; never include in public reports. */
  readonly inputRevision: string;
};

export type NativeComposeReservation = {
  readonly identity: NativeComposeIdentity;
  readonly generationId: string;
};

/** Opaque live authority. Copies of public identities or this empty object do not qualify. */
export type NativeComposeMaterialAuthority = Readonly<Record<never, never>>;
type MaterialSelection = {
  readonly phase:
    | "prepare"
    | "source"
    | "inspect"
    | "effect"
    | "storage-create"
    | "storage-recovery-observe"
    | "storage-recovery-finish"
    | "stop"
    | "retire";
  readonly reservation?: NativeComposeReservation;
  readonly generation?: NativeComposeGeneration;
};
/** Private binding: never serialize it into a public report, label or receipt. */
export type NativeComposeMaterialBinding = {
  readonly identity: NativeComposeIdentity;
  readonly generationId: string;
  readonly checkout: CheckoutAnchor;
  readonly receipt: {
    readonly dev: number;
    readonly ino: number;
    readonly hash: string;
  };
  readonly lease: {
    readonly token: string;
    readonly directory: { readonly dev: number; readonly ino: number };
    readonly owner: { readonly dev: number; readonly ino: number };
  };
  readonly generation: GenerationAnchor | null;
  readonly documentHash: string | null;
  readonly currentGenerationId: string | null;
  readonly pendingGenerationId: string | null;
  readonly pendingToken: string | null;
};
const materialAuthorities = new WeakMap<
  object,
  (selection: MaterialSelection) => Promise<NativeComposeMaterialBinding>
>();
const materialActions = new WeakMap<
  object,
  <T>(run: () => Promise<T>) => Promise<T>
>();
export type NativeComposeStorageWitnessPublication =
  | {
      readonly state: "expected";
      readonly intent: NativeComposeStorageWitnessIntent;
    }
  | {
      readonly state: "enrolled";
      readonly reference: NativeComposeStorageWitnessReference;
      readonly verify: () => Promise<void>;
    };
const witnessPublications = new WeakMap<
  object,
  (
    generation: NativeComposeGeneration,
    input: NativeComposeStorageWitnessPublication
  ) => Promise<void>
>();
/** Only the live generation owner can durably arm an expectation, before its private slot exists. */
export async function armNativeComposeStorageWitnessIntent(opts: {
  readonly authority: NativeComposeMaterialAuthority;
  readonly generation: NativeComposeGeneration;
  readonly intent: NativeComposeStorageWitnessIntent;
}): Promise<void> {
  const { authority, generation } = opts;
  if (!nativeComposeStorageWitnessIntentValid(opts.intent)) {
    refuse();
  }
  const intent = structuredClone(opts.intent);
  const publish = witnessPublications.get(authority) ?? refuse();
  await runNativeComposeMaterialAction({
    authority,
    run: async () => await publish(generation, { state: "expected", intent }),
  });
}
/** Append the exact completed extension; publication never repairs or reenrolls an Expected entry. */
export async function publishNativeComposeStorageWitnessEnrollment(opts: {
  readonly authority: NativeComposeMaterialAuthority;
  readonly generation: NativeComposeGeneration;
  readonly proof: NativeComposeStorageWitnessCompletionProof;
}): Promise<void> {
  const { authority, generation, proof } = opts;
  const publish = witnessPublications.get(authority) ?? refuse();
  await runNativeComposeMaterialAction({
    authority,
    run: async () => {
      const { consumeNativeComposeStorageWitnessCompletionProof } =
        await import("./native-compose-storage-witness.ts");
      const { reference, verify } =
        consumeNativeComposeStorageWitnessCompletionProof({
          authority,
          generation,
          proof,
        });
      await publish(generation, { state: "enrolled", reference, verify });
    },
  });
}
/** The generation lease remains held until owned material work has settled, even after revocation. */
export async function runNativeComposeMaterialAction<T>(opts: {
  readonly authority: NativeComposeMaterialAuthority;
  readonly run: () => Promise<T>;
}): Promise<T> {
  const action = materialActions.get(opts.authority);
  if (!action) {
    return refuse();
  }
  return await action(opts.run);
}
function frozenCheckout(anchor: CheckoutAnchor): CheckoutAnchor {
  return Object.freeze({
    ...anchor,
    projectDirectory: Object.freeze({ ...anchor.projectDirectory }),
    gitMarker:
      anchor.gitMarker === null ? null : Object.freeze({ ...anchor.gitMarker }),
  });
}
function frozenGeneration(anchor: GenerationAnchor): GenerationAnchor {
  return Object.freeze({
    ...anchor,
    manifest: Object.freeze({ ...anchor.manifest }),
  });
}
function receiptReferencesGeneration(
  state: Receipt,
  anchor: GenerationAnchor
): boolean {
  return [state.current, state.pending].some(
    (value) =>
      value !== null &&
      value.generationId === anchor.generationId &&
      value.manifestHash === anchor.manifestHash &&
      value.manifest.dev === anchor.manifest.dev &&
      value.manifest.ino === anchor.manifest.ino
  );
}
function materialEffectAllowed(
  phase: MaterialSelection["phase"],
  operation: NativeComposeOperation | null,
  state: Receipt,
  generationId: string,
  coldStoragePending: Receipt["pending"]
): boolean {
  if (phase === "inspect") {
    return true;
  }
  // Stopping owned resources remains allowed with unknown hooks. This phase only
  // journals a stop child; it cannot authorize material retirement.
  if (phase === "stop") {
    return operation === "down" && state.pending !== null;
  }
  if (
    phase === "storage-recovery-observe" ||
    phase === "storage-recovery-finish"
  ) {
    return operation === "down" && state.pending !== null;
  }
  if (state.beforeHooks !== null || state.pending === null) {
    return false;
  }
  if (phase === "retire" && witnessPending(state)) {
    return false;
  }
  const startup = operation === "up" || operation === "restart";
  if (phase === "storage-create") {
    return (
      state.pending.generationId === generationId &&
      (startup ||
        operation === "seed" ||
        (operation === "run" &&
          state.current === null &&
          coldStoragePending !== null &&
          JSON.stringify(state.pending) === JSON.stringify(coldStoragePending)))
    );
  }
  if (phase === "effect") {
    return startup && state.pending.generationId === generationId;
  }
  return (
    phase === "retire" &&
    (operation === "down" ||
      (startup &&
        state.current?.generationId === generationId &&
        state.pending.generationId !== generationId))
  );
}
function requireMaterialEffectLive(opts: {
  readonly selection: MaterialSelection;
  readonly state: Receipt;
  readonly effectOperation: NativeComposeOperation | null;
  readonly activePending: Receipt["pending"];
  readonly coldStoragePending: Receipt["pending"];
  readonly generationId: string;
}): void {
  const {
    selection,
    state,
    effectOperation,
    activePending,
    coldStoragePending,
    generationId,
  } = opts;
  if (["prepare", "source"].includes(selection.phase)) {
    return;
  }
  if (
    !materialEffectAllowed(
      selection.phase,
      effectOperation,
      state,
      generationId,
      coldStoragePending
    )
  ) {
    refuse();
  }
  if (
    selection.phase !== "inspect" &&
    (activePending === null ||
      JSON.stringify(state.pending) !== JSON.stringify(activePending))
  ) {
    refuse();
  }
}
function admitWitnessEffect(
  operation: NativeComposeOperation,
  recover: boolean | undefined,
  state: Receipt
): void {
  if (witnessPending(state) && !(operation === "down" && recover === true)) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
}
function materialPreparation(opts: {
  readonly selection: MaterialSelection;
  readonly state: Receipt;
  readonly saved: boolean;
  readonly liveAfterHook: boolean;
  readonly reservations: WeakSet<NativeComposeReservation>;
}): { readonly generationId: string; readonly anchor: null } {
  const { selection, state } = opts;
  if (
    opts.saved ||
    selection.generation !== undefined ||
    !selection.reservation ||
    !opts.reservations.has(selection.reservation) ||
    (state.pending !== null &&
      (selection.phase !== "source" ||
        state.pending.generationId !== selection.reservation.generationId)) ||
    (state.beforeHooks !== null && !opts.liveAfterHook)
  ) {
    return refuse();
  }
  return { generationId: selection.reservation.generationId, anchor: null };
}
function materialDocumentHash(
  selection: MaterialSelection,
  known: WeakMap<NativeComposeGeneration, Manifest>
): string | null {
  if (selection.generation === undefined) {
    return null;
  }
  return known.get(selection.generation)?.documentHash ?? refuse();
}
function materialSourceHookAllowed(
  selection: MaterialSelection,
  state: Receipt,
  operation: NativeComposeOperation | null,
  pending: Receipt["pending"]
): boolean {
  return (
    selection.phase === "source" &&
    state.beforeHooks?.phase === "after" &&
    (operation === "up" || operation === "restart") &&
    pending !== null &&
    JSON.stringify(state.pending) === JSON.stringify(pending)
  );
}
/** Check the actual generation-store mutation, including revocation and kernel-lock identity. */
export async function assertNativeComposeMaterialAuthority(
  opts: MaterialSelection & {
    readonly authority: NativeComposeMaterialAuthority;
  }
): Promise<NativeComposeMaterialBinding> {
  const { authority, ...selection } = opts;
  if (typeof authority !== "object" || authority === null) {
    return refuse();
  }
  const assert = materialAuthorities.get(authority);
  if (!assert) {
    return refuse();
  }
  return await assert(selection);
}
export type NativeComposeRunProjection = {
  readonly generation: NativeComposeGeneration;
  readonly projectionId: string;
  readonly service: string;
  readonly composeFile: string;
};
type ProjectionAnchor = {
  readonly projectionId: string;
  readonly manifestHash: string;
  readonly manifest: FileIdentity;
};
type ProjectionManifest = {
  readonly version: 1;
  readonly identity: NativeComposeIdentity;
  readonly generationId: string;
  readonly projectionId: string;
  readonly service: string;
  readonly source: GenerationAnchor;
  readonly documentHash: string;
  readonly document: FileIdentity;
};
type PendingReceipt = NativeComposePending &
  GenerationAnchor & {
    readonly projection?: ProjectionAnchor;
  };

/**
 * `seed` (HACK-2905) creates, enrolls and fills a first generation's storage
 * and commits it current and stopped. It never holds workload ("effect")
 * authority, so no workload can mount a target before the seed commits.
 */
export type NativeComposeOperation = "up" | "restart" | "run" | "down" | "seed";
export type NativeComposePending = {
  readonly token: string;
  readonly operation: NativeComposeOperation;
  readonly generationId: string;
  readonly recoveryToken?: string;
};

type HostHookIntent =
  | { readonly token: string; readonly phase: "before" }
  | {
      readonly token: string;
      readonly phase: "after";
      readonly pendingToken: string;
      readonly generationId: string;
      readonly operation: "up" | "restart";
    }
  | {
      readonly token: string;
      readonly phase: "down.before" | "down.after";
      readonly pendingToken: string;
      readonly generationId: string;
      readonly operation: "down";
    };
/** Private, per-instance HMACs. The engine ID and transport settings stay out of the receipt. */
export type NativeComposeEngineBinding = {
  readonly daemon: string;
  readonly selection: string;
};
type Receipt = {
  readonly version: 1 | 2 | 3;
  readonly engine?: NativeComposeEngineBinding;
  readonly identity: NativeComposeIdentity;
  readonly checkout: CheckoutAnchor;
  readonly current: GenerationAnchor | null;
  readonly stopped: boolean;
  readonly pending: PendingReceipt | null;
  /** No command, PID, environment, or content fingerprint. Interrupted finite hooks never replay. */
  readonly beforeHooks: HostHookIntent | null;
  /** Version two records monotonic engine birth facts; old readers refuse this receipt. */
  readonly storage?: readonly NativeComposeRetainedVolume[];
  /** Required v3 continuity state. Older readers must refuse, never silently ignore it. */
  readonly storageWitnesses?: readonly NativeComposeStorageWitnessState[];
};
function witnessPending(state: Receipt): boolean {
  return (
    state.storageWitnesses?.some((entry) => entry.state === "expected") ?? false
  );
}

/** Only an already enrolled, image-only ordinary startup can share a read phase. */
function witnessPhaseDocumentSupported(
  document: Readonly<Record<string, unknown>>,
  witnesses: readonly NativeComposeStorageWitnessState[]
): boolean {
  if (
    Object.keys(document).some((key) => key.startsWith("x-hack-native-")) ||
    !isRecord(document.services) ||
    Object.values(document.services).some(
      (service) => !isRecord(service) || Object.hasOwn(service, "build")
    ) ||
    !isRecord(document.volumes)
  ) {
    return false;
  }
  const volumes = Object.entries(document.volumes);
  return (
    volumes.length === witnesses.length &&
    volumes.every(
      ([storage, value]) =>
        isRecord(value) &&
        witnesses.some(
          (entry) => entry.storage === storage && entry.name === value.name
        )
    )
  );
}
type WitnessEffectPhase = "prepublication" | "effect-entry";
function witnessPhaseOptionsSupported<T>(
  input: NativeComposeEffectOptions<T>
): boolean {
  return (
    (input.operation === "up" || input.operation === "restart") &&
    input.storageWitnesses?.kind === "directory-xattr" &&
    input.captureStorage !== undefined &&
    input.projection === undefined &&
    input.recoverPending !== true &&
    input.afterHooks === undefined &&
    input.downHooks === undefined
  );
}
function witnessPhaseReceiptSupported<T>(
  state: Receipt,
  input: NativeComposeEffectOptions<T>,
  phase: WitnessEffectPhase,
  activePending: Receipt["pending"]
): boolean {
  const witnesses = state.storageWitnesses ?? [];
  return (
    state.version === 3 &&
    state.current !== null &&
    state.beforeHooks === null &&
    witnesses.length > 0 &&
    witnesses.every(
      (entry) =>
        entry.state === "enrolled" &&
        entry.reference.version === 3 &&
        entry.engineId === input.storageWitnesses?.engineId
    ) &&
    (phase === "prepublication"
      ? state.pending === null
      : activePending !== null &&
        state.pending?.generationId === input.generation.generationId &&
        JSON.stringify(state.pending) === JSON.stringify(activePending))
  );
}
function previewWitnessPhaseStorage<T>(
  input: NativeComposeEffectOptions<T>,
  state: Receipt
): readonly NativeComposeRetainedVolume[] {
  try {
    return mergeNativeComposeRetainedVolumes({
      retained: state.storage ?? [],
      observed: input.captureStorage?.() ?? refuse(),
    });
  } catch {
    return refuse();
  }
}
function coldRunStoragePending<T>(
  input: NativeComposeEffectOptions<T>,
  state: Receipt
): boolean {
  return (
    input.operation === "run" &&
    state.current === null &&
    state.pending === null &&
    input.projection === undefined &&
    (state.storage?.length ?? 0) === 0 &&
    (state.storageWitnesses?.length ?? 0) === 0
  );
}
async function witnessWorkPending(state: Receipt): Promise<boolean> {
  return (
    witnessPending(state) ||
    (await nativeComposeStorageCarriersPending({
      identity: state.identity,
      states: state.storageWitnesses,
    }))
  );
}
type FileIdentity = { readonly dev: number; readonly ino: number };
type CheckoutAnchor = FileIdentity & {
  readonly projectDirectory: FileIdentity;
  readonly gitMarker: FileIdentity | null;
};
type GenerationAnchor = {
  readonly generationId: string;
  readonly manifestHash: string;
  readonly manifest: { readonly dev: number; readonly ino: number };
};
type Manifest = {
  readonly version: 1;
  readonly identity: NativeComposeIdentity;
  readonly generationId: string;
  readonly profiles: readonly string[];
  readonly documentHash: string;
  readonly inputRevision: string;
  readonly document: { readonly dev: number; readonly ino: number };
};
function hash(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}
function nativeComposeInstanceId(opts: {
  readonly checkoutRoot: string;
  readonly dev: number;
  readonly ino: number;
  readonly instance: string | null;
}): string {
  return hash(
    JSON.stringify([opts.checkoutRoot, opts.dev, opts.ino, opts.instance])
  );
}
function nativeComposeProjectName(instanceId: string): string {
  return `hack-nc-${instanceId.slice(0, 32)}`;
}

/**
 * The Compose project name a store opened for this checkout and instance reports.
 * Read-only (one stat); it creates no state and grants no ownership. The opened
 * store's identity stays authoritative: callers that use this before opening must
 * compare it with `store.identity.composeProject` and refuse on a mismatch.
 */
export async function expectedNativeComposeProject(opts: {
  readonly projectRoot: string;
  readonly instance: string | null;
}): Promise<string> {
  const checkoutRoot = resolve(opts.projectRoot);
  const info = await lstat(checkoutRoot).catch(() => refuse());
  if (!info.isDirectory()) {
    refuse();
  }
  return nativeComposeProjectName(
    nativeComposeInstanceId({
      checkoutRoot,
      dev: info.dev,
      ino: info.ino,
      instance: opts.instance,
    })
  );
}
function identityMatches(left: unknown, right: NativeComposeIdentity): boolean {
  return (
    isRecord(left) &&
    keys(
      left,
      "checkoutRoot,composeProject,instance,instanceId,ownerToken,repositoryRoot"
    ) &&
    left.checkoutRoot === right.checkoutRoot &&
    left.repositoryRoot === right.repositoryRoot &&
    left.instance === right.instance &&
    left.instanceId === right.instanceId &&
    left.composeProject === right.composeProject &&
    left.ownerToken === right.ownerToken
  );
}
function anchorValid(
  value: unknown
): value is GenerationAnchor & Record<string, unknown> {
  return (
    isRecord(value) &&
    typeof value.generationId === "string" &&
    TOKEN.test(value.generationId) &&
    typeof value.manifestHash === "string" &&
    HASH.test(value.manifestHash) &&
    isRecord(value.manifest) &&
    keys(value.manifest, "dev,ino") &&
    typeof value.manifest.dev === "number" &&
    Number.isSafeInteger(value.manifest.dev) &&
    typeof value.manifest.ino === "number" &&
    Number.isSafeInteger(value.manifest.ino)
  );
}
function pendingValid(value: unknown): value is PendingReceipt {
  return (
    isRecord(value) &&
    [
      "generationId,manifest,manifestHash,operation,token",
      "generationId,manifest,manifestHash,operation,recoveryToken,token",
      "generationId,manifest,manifestHash,operation,projection,token",
      "generationId,manifest,manifestHash,operation,projection,recoveryToken,token",
    ].includes(Object.keys(value).sort().join()) &&
    anchorValid(value) &&
    typeof value.token === "string" &&
    TOKEN.test(value.token) &&
    ["up", "restart", "run", "down", "seed"].includes(
      String(value.operation)
    ) &&
    (!Object.hasOwn(value, "recoveryToken") ||
      (typeof value.recoveryToken === "string" &&
        TOKEN.test(value.recoveryToken))) &&
    (!Object.hasOwn(value, "projection") ||
      (value.operation === "run" && projectionAnchorValid(value.projection)))
  );
}
function projectionAnchorValid(value: unknown): value is ProjectionAnchor {
  return (
    isRecord(value) &&
    keys(value, "manifest,manifestHash,projectionId") &&
    typeof value.projectionId === "string" &&
    TOKEN.test(value.projectionId) &&
    typeof value.manifestHash === "string" &&
    HASH.test(value.manifestHash) &&
    isRecord(value.manifest) &&
    keys(value.manifest, "dev,ino") &&
    typeof value.manifest.dev === "number" &&
    Number.isSafeInteger(value.manifest.dev) &&
    typeof value.manifest.ino === "number" &&
    Number.isSafeInteger(value.manifest.ino)
  );
}
function beforeHooksValid(
  value: unknown
): value is
  | HostHookIntent
  | { readonly token: string; readonly phase?: "before" }
  | null {
  return (
    value === null ||
    (isRecord(value) &&
      typeof value.token === "string" &&
      TOKEN.test(value.token) &&
      (keys(value, "token") ||
        (keys(value, "phase,token") && value.phase === "before") ||
        (keys(value, "generationId,operation,pendingToken,phase,token") &&
          ((value.phase === "after" &&
            (value.operation === "up" || value.operation === "restart")) ||
            ((value.phase === "down.before" || value.phase === "down.after") &&
              value.operation === "down")) &&
          typeof value.pendingToken === "string" &&
          TOKEN.test(value.pendingToken) &&
          typeof value.generationId === "string" &&
          TOKEN.test(value.generationId))))
  );
}
function normalizeHostIntent(
  value:
    | HostHookIntent
    | { readonly token: string; readonly phase?: "before" }
    | null
    | undefined
): HostHookIntent | null {
  if (value == null) {
    return null;
  }
  if (
    value.phase === "after" ||
    value.phase === "down.before" ||
    value.phase === "down.after"
  ) {
    return value;
  }
  return { token: value.token, phase: "before" };
}
function afterHookOperation(
  operation: NativeComposeOperation
): "up" | "restart" {
  if (operation === "up" || operation === "restart") {
    return operation;
  }
  return refuse();
}
function requireBeforeHooksAdmission(
  state: Receipt,
  mode: "prepare" | "saved" | undefined
): void {
  if (
    mode === "saved" ||
    state.pending !== null ||
    state.beforeHooks !== null ||
    state.storageWitnesses !== undefined
  ) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
}
/**
 * `state` without the retained fact and witness of one removed volume. A
 * version 3 receipt needs at least one witness, so removing the last witness
 * steps the receipt down to version 2.
 */
function receiptWithoutVolume(state: Receipt, name: string): Receipt {
  const { storageWitnesses: _witnesses, ...rest } = state;
  const witnesses = (state.storageWitnesses ?? []).filter(
    (entry) => entry.name !== name
  );
  const storage = (state.storage ?? []).filter(
    (volume) => volume.name !== name
  );
  return witnesses.length === 0
    ? { ...rest, version: 2, storage }
    : { ...rest, version: 3, storage, storageWitnesses: witnesses };
}
function parseReceipt(
  value: unknown,
  identity: NativeComposeIdentity,
  checkout: CheckoutAnchor
): Receipt {
  if (isRecord(value) && value.version === 4) {
    // Keep the original storage protocol explicit. Losing a required witness
    // must never make a bound receipt look like an older storage format.
    const { engine, stateVersion, ...rest } = value;
    if (
      !(isRecord(engine) && keys(engine, "daemon,selection")) ||
      typeof engine.daemon !== "string" ||
      !HASH.test(engine.daemon) ||
      typeof engine.selection !== "string" ||
      !HASH.test(engine.selection) ||
      !Object.hasOwn(rest, "beforeHooks")
    ) {
      return refuse();
    }
    return {
      ...parseState({ ...rest, version: stateVersion }, identity, checkout),
      engine: Object.freeze({
        daemon: engine.daemon,
        selection: engine.selection,
      }),
    };
  }
  return parseState(value, identity, checkout);
}

function parseState(
  value: unknown,
  identity: NativeComposeIdentity,
  checkout: CheckoutAnchor
): Receipt {
  if (
    !(
      isRecord(value) &&
      ((value.version === 1 &&
        (keys(value, "checkout,current,identity,pending,stopped,version") ||
          keys(
            value,
            "beforeHooks,checkout,current,identity,pending,stopped,version"
          ))) ||
        (value.version === 2 &&
          keys(
            value,
            "beforeHooks,checkout,current,identity,pending,stopped,storage,version"
          ) &&
          nativeComposeRetainedVolumesValid(value.storage)) ||
        (value.version === 3 &&
          keys(
            value,
            "beforeHooks,checkout,current,identity,pending,stopped,storage,storageWitnesses,version"
          ) &&
          nativeComposeRetainedVolumesValid(value.storage) &&
          nativeComposeStorageWitnessStatesValid(value.storageWitnesses) &&
          receiptWitnessesCorrespond(value))) &&
      identityMatches(value.identity, identity) &&
      checkoutMatches(value.checkout, checkout) &&
      (value.current === null ||
        (isRecord(value.current) &&
          keys(value.current, "generationId,manifest,manifestHash") &&
          anchorValid(value.current))) &&
      typeof value.stopped === "boolean" &&
      (value.pending === null || pendingValid(value.pending)) &&
      (value.beforeHooks === undefined || beforeHooksValid(value.beforeHooks))
    )
  ) {
    return refuse();
  }
  let storage: readonly NativeComposeRetainedVolume[] | undefined;
  if (value.version === 2 || value.version === 3) {
    if (!nativeComposeRetainedVolumesValid(value.storage)) {
      return refuse();
    }
    storage = value.storage;
  }
  return {
    version: value.version,
    identity,
    checkout,
    current: value.current,
    stopped: value.stopped,
    pending: value.pending,
    beforeHooks: normalizeHostIntent(value.beforeHooks),
    ...(storage === undefined ? {} : { storage }),
    ...(value.version === 3
      ? {
          storageWitnesses:
            value.storageWitnesses as readonly NativeComposeStorageWitnessState[],
        }
      : {}),
  };
}
function expectedWitnessCorresponds(
  entry: Extract<NativeComposeStorageWitnessState, { state: "expected" }>,
  pending: unknown,
  storage: readonly NativeComposeRetainedVolume[]
): boolean {
  if (
    !pendingValid(pending) ||
    pending.generationId !== entry.generationId ||
    pending.token !== entry.pendingToken
  ) {
    return false;
  }
  const retained = storage.find((volume) => volume.name === entry.name);
  return (
    (!retained || retained.storage === entry.storage) &&
    (entry.originalVolume === null ||
      retained?.createdAt === entry.originalVolume.createdAt)
  );
}
function receiptWitnessesCorrespond(value: Record<string, unknown>): boolean {
  if (
    !(
      nativeComposeStorageWitnessStatesValid(value.storageWitnesses) &&
      nativeComposeRetainedVolumesValid(value.storage)
    )
  ) {
    return false;
  }
  for (const entry of value.storageWitnesses) {
    if (entry.state === "expected") {
      if (!expectedWitnessCorresponds(entry, value.pending, value.storage)) {
        return false;
      }
    } else {
      const retained = value.storage.find(
        (volume) => volume.name === entry.name
      );
      if (
        !retained ||
        retained.storage !== entry.storage ||
        retained.createdAt !== entry.reference.volume.createdAt
      ) {
        return false;
      }
    }
  }
  return true;
}
function checkoutMatches(value: unknown, expected: CheckoutAnchor): boolean {
  if (
    !(
      isRecord(value) &&
      keys(value, "dev,gitMarker,ino,projectDirectory") &&
      value.dev === expected.dev &&
      value.ino === expected.ino &&
      isRecord(value.projectDirectory) &&
      keys(value.projectDirectory, "dev,ino") &&
      value.projectDirectory.dev === expected.projectDirectory.dev &&
      value.projectDirectory.ino === expected.projectDirectory.ino
    )
  ) {
    return false;
  }
  if (expected.gitMarker === null) {
    return value.gitMarker === null;
  }
  return (
    isRecord(value.gitMarker) &&
    keys(value.gitMarker, "dev,ino") &&
    value.gitMarker.dev === expected.gitMarker.dev &&
    value.gitMarker.ino === expected.gitMarker.ino
  );
}
function profilesValid(value: unknown): value is readonly string[] {
  return (
    Array.isArray(value) &&
    value.every((name) => typeof name === "string" && PROFILE.test(name)) &&
    new Set(value).size === value.length
  );
}
function parseManifest(
  value: unknown,
  identity: NativeComposeIdentity,
  generationId: string
): Manifest {
  if (
    !(
      isRecord(value) &&
      keys(
        value,
        "document,documentHash,generationId,identity,inputRevision,profiles,version"
      ) &&
      value.version === 1 &&
      identityMatches(value.identity, identity) &&
      value.generationId === generationId &&
      profilesValid(value.profiles) &&
      typeof value.documentHash === "string" &&
      HASH.test(value.documentHash) &&
      typeof value.inputRevision === "string" &&
      HASH.test(value.inputRevision) &&
      isRecord(value.document) &&
      keys(value.document, "dev,ino") &&
      typeof value.document.dev === "number" &&
      Number.isSafeInteger(value.document.dev) &&
      typeof value.document.ino === "number" &&
      Number.isSafeInteger(value.document.ino)
    )
  ) {
    return refuse();
  }
  return {
    version: 1,
    identity,
    generationId,
    profiles: value.profiles,
    documentHash: value.documentHash,
    inputRevision: value.inputRevision,
    document: { dev: value.document.dev, ino: value.document.ino },
  };
}
function publicPending(value: Receipt["pending"]): NativeComposePending | null {
  return value === null
    ? null
    : {
        token: value.token,
        operation: value.operation,
        generationId: value.generationId,
        ...(value.recoveryToken === undefined
          ? {}
          : { recoveryToken: value.recoveryToken }),
      };
}
/** Check reserved delivery identity and closed saved topology; renderer owns authoring policy. */
function documentOwned(
  document: unknown,
  reservation: NativeComposeReservation
): boolean {
  if (
    !(
      isRecord(document) &&
      document.name === reservation.identity.composeProject &&
      isRecord(document.services)
    )
  ) {
    return false;
  }
  const labelsMatch = (item: unknown, generation: boolean, storage?: string) =>
    isRecord(item) &&
    isRecord(item.labels) &&
    item.labels["io.hack.native-config.version"] === "1" &&
    item.labels["io.hack.native-config.instance"] ===
      reservation.identity.composeProject &&
    item.labels["io.hack.native-config.owner"] ===
      reservation.identity.ownerToken &&
    (!generation ||
      (item.labels["io.hack.native-config.generation"] ===
        reservation.generationId &&
        (item.labels["io.hack.native-config.workload"] === "service" ||
          item.labels["io.hack.native-config.workload"] === "job"))) &&
    (storage === undefined ||
      item.labels["io.hack.native-config.storage"] === storage);
  if (
    !Object.values(document.services).every((service) =>
      labelsMatch(service, true)
    )
  ) {
    return false;
  }
  if (
    Object.hasOwn(document, "volumes") &&
    !(
      isRecord(document.volumes) &&
      Object.entries(document.volumes).every(([name, volume]) =>
        labelsMatch(volume, false, name)
      )
    )
  ) {
    return false;
  }
  try {
    readNativeComposeNetworkTopology(document, reservation.identity);
    return true;
  } catch {
    return false;
  }
}
function requireDocumentOwned(
  json: string,
  reservation: NativeComposeReservation
): void {
  let document: unknown;
  try {
    document = JSON.parse(json) as unknown;
  } catch {
    refuse();
  }
  if (!documentOwned(document, reservation)) {
    refuse();
  }
}

export type NativeComposeFiniteHookPhase<T> = {
  readonly prepare: () => Promise<
    () => Promise<{
      readonly outcome: "complete" | "uncertain";
      readonly value: T;
      readonly ready: boolean;
    }>
  >;
};
export type NativeComposeEffectOptions<T> = {
  readonly generation: NativeComposeGeneration;
  /** The selected daemon is journaled with intent, before any workload can run. */
  readonly engine?: NativeComposeEngine;
  readonly operation: NativeComposeOperation;
  readonly assertFresh?: () => Promise<void>;
  readonly assertOwned: () => Promise<void>;
  /** Reuse the exact preceding ownership observation; never perform extra probes here. */
  readonly captureStorage?: () => readonly NativeComposeRetainedVolume[];
  /** Required for enrolled v3 startup/run. A captured factory renews only the finite
   * read carrier budget; it grants no enrollment or repair authority. */
  readonly storageWitnesses?:
    | {
        readonly kind?: "file-ustar";
        readonly engineId: string;
        readonly observe: (selection: {
          readonly name: string;
          readonly storage: string;
          readonly markerName: string;
        }) => Promise<{
          readonly volume: NativeComposeRetainedVolume;
          readonly archive: Uint8Array;
        }>;
      }
    | {
        readonly kind: "directory-xattr";
        readonly engineId: string;
        readonly carrier:
          | NativeComposeStorageXattrCarrier
          | (() => Promise<NativeComposeStorageXattrCarrier>);
      };
  readonly recoverPending?: boolean;
  /** Store-derived immutable one-off delivery, verified before/after run effects. */
  readonly projection?: NativeComposeRunProjection;
  /**
   * Finalize dependent ownership after a reaped, verified complete effect and fresh
   * pending/ownership checks, before publishing the completed generation receipt.
   * Failure preserves the uncertain pending generation; this is not a cross-store
   * atomic commit, and the finalizer must retain its own crash recovery evidence.
   */
  readonly beforeComplete?: () => Promise<void>;
  /** Prepare private values after verified engine readiness, then journal a generation-bound finite phase before spawn. */
  readonly afterHooks?: NativeComposeFiniteHookPhase<T>;
  /** Fresh normal stop only: never replay a pending operation or unknown host intent. */
  readonly downHooks?: {
    readonly before?: NativeComposeFiniteHookPhase<T>;
    readonly after?: NativeComposeFiniteHookPhase<T>;
  };
  readonly effect: () => Promise<{
    readonly outcome: "complete" | "uncertain";
    readonly value: T;
  }>;
};
function captureEffectOptions<T>(options: NativeComposeEffectOptions<T>) {
  const downHooks = options.downHooks
    ? Object.freeze({
        before: options.downHooks.before
          ? Object.freeze({ ...options.downHooks.before })
          : undefined,
        after: options.downHooks.after
          ? Object.freeze({ ...options.downHooks.after })
          : undefined,
      })
    : undefined;
  return Object.freeze({
    ...options,
    downHooks,
    storageWitnesses: options.storageWitnesses
      ? Object.freeze({ ...options.storageWitnesses })
      : undefined,
  });
}

type PublishOptions = {
  readonly reservation: NativeComposeReservation;
  readonly composeJson: string;
  readonly profiles: readonly string[];
  readonly inputRevision: string;
  readonly assertFresh: () => Promise<void>;
};
function publishInputValid(input: PublishOptions): boolean {
  return (
    profilesValid(input.profiles) &&
    HASH.test(input.inputRevision) &&
    Buffer.byteLength(input.composeJson) <= NATIVE_COMPOSE_DOCUMENT_LIMIT
  );
}
function admitDownHooks<T>(
  input: NativeComposeEffectOptions<T>,
  state: Receipt
): void {
  if (input.downHooks) {
    if (
      input.operation !== "down" ||
      input.recoverPending ||
      !input.assertFresh
    ) {
      refuse();
    }
    if (
      state.pending !== null ||
      state.beforeHooks !== null ||
      state.stopped ||
      state.current?.generationId !== input.generation.generationId
    ) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
  }
}
function boundHookIntent(
  operation: NativeComposeOperation,
  pending: NonNullable<Receipt["pending"]>,
  phase: "after" | "down.before" | "down.after"
): HostHookIntent {
  const binding = {
    token: token(),
    pendingToken: pending.token,
    generationId: pending.generationId,
  };
  if (phase === "after") {
    return Object.freeze({
      ...binding,
      phase,
      operation: afterHookOperation(operation),
    });
  }
  if (
    operation !== "down" ||
    pending.operation !== "down" ||
    pending.recoveryToken !== undefined
  ) {
    refuse();
  }
  return Object.freeze({ ...binding, phase, operation: "down" });
}
function hookComplete<T>(result: {
  readonly outcome: "complete" | "uncertain";
  readonly ready: boolean;
  readonly value: T;
}): boolean {
  return result.outcome === "complete" && result.ready;
}
/**
 * A seed runs only on an instance that has never had a current generation, a
 * retained birth or a witness, or resumes its own interrupted seed. A pending
 * seed is never started, run, stopped or recovered by another operation: only
 * a seed resume or the abandon transition may end it, so an enrolled target
 * that may hold a partial copy is never adopted as current by `down --recover`.
 */
function admitSeed<T>(
  input: NativeComposeEffectOptions<T>,
  state: Receipt
): void {
  if (input.operation !== "seed") {
    if (state.pending?.operation === "seed") {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
    return;
  }
  if (
    input.afterHooks !== undefined ||
    input.downHooks !== undefined ||
    input.projection !== undefined ||
    input.beforeComplete !== undefined ||
    input.captureStorage !== undefined ||
    input.storageWitnesses?.kind !== "directory-xattr"
  ) {
    refuse();
  }
  if (state.current !== null || state.beforeHooks !== null) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  if (input.recoverPending === true) {
    if (
      state.pending?.operation !== "seed" ||
      state.pending.generationId !== input.generation.generationId
    ) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
    return;
  }
  if (
    state.pending !== null ||
    (state.storage?.length ?? 0) !== 0 ||
    (state.storageWitnesses?.length ?? 0) !== 0
  ) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
}
/** An uncommitted seed and only the witness entries it armed itself. */
function unusedSeedTargets(state: Receipt): {
  readonly pending: PendingReceipt;
  readonly targets: readonly NativeComposeStorageWitnessState[];
} {
  const pending = state.pending;
  if (
    state.current !== null ||
    state.beforeHooks !== null ||
    pending === null ||
    pending.operation !== "seed"
  ) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  const targets = state.storageWitnesses ?? [];
  const names = new Set(targets.map((entry) => entry.name));
  const bound = targets.every(
    (entry) =>
      entry.generationId === pending.generationId &&
      entry.pendingToken === pending.token &&
      entry.admission === "initial-create" &&
      entry.originalVolume === null
  );
  if (!(bound && (state.storage ?? []).every((v) => names.has(v.name)))) {
    return refuse();
  }
  return { pending, targets };
}
function requireSeedTargetsDeclared(
  document: Readonly<Record<string, unknown>>,
  targets: readonly NativeComposeStorageWitnessState[]
): void {
  const declared = isRecord(document.volumes) ? document.volumes : {};
  for (const entry of targets) {
    const volume = declared[entry.storage];
    if (!(isRecord(volume) && volume.name === entry.name)) {
      refuse();
    }
  }
}
function admitEngine<T>(
  input: NativeComposeEffectOptions<T>,
  state: Receipt
): void {
  if (
    state.engine &&
    (state.engine.daemon !== input.engine?.binding.daemon ||
      state.engine.selection !== input.engine.binding.selection)
  ) {
    const replaces = input.engine?.replaces;
    if (
      !replaces ||
      state.current?.generationId !== replaces.generationId ||
      state.engine.daemon !== replaces.binding.daemon ||
      state.engine.selection !== replaces.binding.selection ||
      !state.stopped ||
      state.pending ||
      state.beforeHooks ||
      state.storage?.length ||
      state.storageWitnesses?.length
    ) {
      refuse();
    }
  }
  if (input.storageWitnesses) {
    input.engine?.assertId(input.storageWitnesses.engineId);
  }
  for (const entry of state.storageWitnesses ?? []) {
    input.engine?.assertId(entry.engineId);
  }
}
function admitEffect<T>(
  input: NativeComposeEffectOptions<T>,
  state: Receipt,
  mode: "prepare" | "saved" | undefined,
  admission: { readonly carrierRecovery: boolean }
): void {
  admitEngine(input, state);
  if (!["up", "restart", "run", "down", "seed"].includes(input.operation)) {
    refuse();
  }
  admitSeed(input, state);
  admitDownHooks(input, state);
  admitWitnessEffect(input.operation, input.recoverPending, state);
  if (
    input.afterHooks &&
    input.operation !== "up" &&
    input.operation !== "restart"
  ) {
    refuse();
  }
  if (input.projection !== undefined && input.operation !== "run") {
    refuse();
  }
  if (input.operation !== "down" && state.beforeHooks !== null) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  if (
    (mode === "saved" && input.operation !== "down") ||
    (input.operation !== "down" && input.assertFresh === undefined)
  ) {
    refuse();
  }
  if (
    input.operation === "run" &&
    state.current !== null &&
    input.generation.generationId !== state.current.generationId
  ) {
    refuse();
  }
  if (
    state.pending !== null &&
    !(
      (input.operation === "down" || input.operation === "seed") &&
      input.recoverPending === true &&
      input.generation.generationId === state.pending.generationId
    )
  ) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  if (
    input.recoverPending &&
    state.pending === null &&
    !admission.carrierRecovery
  ) {
    refuse();
  }
}
function completedReceipt(
  state: Receipt,
  anchor: GenerationAnchor,
  operation: NativeComposeOperation
): Receipt {
  if (operation === "up" || operation === "restart") {
    return { ...state, current: anchor, stopped: false, pending: null };
  }
  if (operation === "seed") {
    // Filled and re-proved storage becomes current with nothing running.
    return { ...state, current: anchor, stopped: true, pending: null };
  }
  if (operation === "run") {
    return {
      ...state,
      current: state.current ?? anchor,
      stopped: false,
      pending: null,
    };
  }
  return {
    ...state,
    current: state.current ?? anchor,
    stopped: operation === "down" || state.stopped,
    pending: null,
  };
}

export type NativeComposeMutation = {
  /** Nonenumerable, live only within this withMutation invocation. */
  readonly materialAuthority: NativeComposeMaterialAuthority;
  /** Journal finite host effects before spawning. Unknown completion permanently fences replay. */
  runBeforeHooks<T>(opts: {
    readonly assertFresh: () => Promise<void>;
    readonly effect: () => Promise<{
      readonly outcome: "complete" | "uncertain";
      readonly value: T;
    }>;
  }): Promise<{
    readonly outcome: "complete" | "uncertain";
    readonly value: T;
  }>;
  reserveGeneration(): NativeComposeReservation;
  publish(opts: PublishOptions): Promise<NativeComposeGeneration>;
  /** Derive inside this mutation owner; arbitrary Compose overrides are never accepted. */
  publishRunProjection(opts: {
    readonly generation: NativeComposeGeneration;
    readonly service: string;
    readonly assertFresh: () => Promise<void>;
  }): Promise<NativeComposeRunProjection>;
  /** Fence an existing projection across awaited sub-effects; never mint or modify it. */
  assertRunProjection(projection: NativeComposeRunProjection): Promise<void>;
  /** Only a caller-verified complete postcondition clears intent; engine exit alone is insufficient. */
  runEffect<T>(opts: NativeComposeEffectOptions<T>): Promise<{
    readonly outcome: "complete" | "uncertain";
    readonly value: T;
  }>;
  /**
   * Abandon an uncommitted seed (HACK-2905). Only a receipt whose current
   * generation was never set and whose pending operation is `seed` qualifies:
   * every other operation refuses while a seed is pending, so no workload can
   * have mounted its targets. Every witness entry must be bound to that exact
   * pending seed with `initial-create` admission. `remove` receives exactly
   * those targets and must leave each one absent; it proves on the engine that
   * each present volume is the one this seed provisioned and that no container
   * references it. The store then removes their private witness slots and
   * resets the receipt to a fresh instance. A crash at any point leaves the
   * pending seed in place, so the transition can be run again.
   */
  abandonUnusedSeed(opts: {
    readonly assertFresh: () => Promise<void>;
    readonly remove: (input: {
      readonly generation: NativeComposeGeneration;
      readonly targets: readonly NativeComposeStorageWitnessState[];
    }) => Promise<void>;
  }): Promise<void>;
  /**
   * Remove a stopped instance's retained data (HACK-3019). Only a receipt whose
   * stop completed and was saved qualifies: stopped, nothing pending, no host
   * hook intent and no storage witness work. The targets are the receipt's own
   * retained storage facts (name, storage key and engine birth), never a name
   * match. `verify` receives every target before any removal and refuses by
   * throwing; nothing is removed then. `remove` then receives one target at a
   * time and must leave it absent; after each one the store saves the receipt
   * without that fact and witness, and only then retires its witness slot
   * (a recorded witness with no slot would never settle). Slots an earlier,
   * interrupted run left unrecorded are retired first. Once every target is gone the
   * receipt is reset to a fresh instance, so the next `up` creates new volumes.
   * A failure part-way keeps the facts of the targets not yet removed. A
   * receipt that never recorded storage is unchanged; one with an empty list
   * (every fact forgotten) is reset like a full removal. Returns the number of
   * targets.
   */
  removeRetainedData(opts: {
    readonly verify: (
      targets: readonly NativeComposeRetainedVolume[]
    ) => Promise<void>;
    readonly remove: (target: NativeComposeRetainedVolume) => Promise<void>;
  }): Promise<number>;
  /**
   * `hack down --remove-data` retry (HACK-3019): drop the retained facts of
   * volumes the engine no longer lists, so the stop's ownership check, which
   * requires every retained volume, can run again after a removal whose
   * outcome was lost (a cancelled probe, or a crash before the receipt save).
   * Dropping a fact removes no data; the witness slots are retired after the
   * receipt is saved. Runs only on a settled, stopped receipt;
   * otherwise it changes nothing. `absent` returns the names of the given
   * targets that no volume has. Returns the names dropped.
   */
  forgetAbsentRetainedData(opts: {
    readonly absent: (
      targets: readonly NativeComposeRetainedVolume[]
    ) => Promise<readonly string[]>;
  }): Promise<readonly string[]>;
};
export type NativeComposeGenerationStore = {
  readonly identity: NativeComposeIdentity;
  loadCurrent(): Promise<{
    readonly generation: NativeComposeGeneration | null;
    /** Private and nonenumerable. Legacy, never-started and reset receipts have none. */
    readonly engine: NativeComposeEngineBinding | null;
    readonly stopped: boolean;
    readonly pending: NativeComposePending | null;
    readonly beforeHooksPending: boolean;
    readonly hostHookPhase: HostHookIntent["phase"] | null;
    /** Nonenumerable private provenance; null is an older receipt with no birth history. */
    readonly retainedStorage: readonly NativeComposeRetainedVolume[] | null;
    /** Private mandatory continuity state. No marker or reference is serialized publicly. */
    readonly storageWitnesses:
      | readonly NativeComposeStorageWitnessState[]
      | null;
    readonly storageWitnessesPending: boolean;
  }>;
  loadPending(): Promise<NativeComposeGeneration | null>;
  /** Private values: never serialize/log this object. Use within a saved-generation lease. */
  readGenerationDocument(
    generation: NativeComposeGeneration
  ): Promise<Readonly<Record<string, unknown>>>;
  /** Explicit same-boot recovery only; live/unknown owners, empty locks and recovery guards refuse. */
  recoverInterruptedLock(): Promise<void>;
  withMutation<T>(
    run: (mutation: NativeComposeMutation) => Promise<T>
  ): Promise<T>;
  withLease<T>(opts: {
    readonly generation: NativeComposeGeneration;
    readonly run: (generation: NativeComposeGeneration) => Promise<T>;
  }): Promise<T>;
  close(): Promise<void>;
};

/**
 * Owned private documents for cooperative writers. Saved mode reads/stops retained
 * identity without reading authored contents or managed env. It cannot publish/start.
 * Held directories and effect-time checks detect rebinding, but cannot freeze arbitrary
 * outside edits. Locks are never stolen; interrupted locks require explicit recovery.
 * No API removes generations or persistent engine data; only `abandonUnusedSeed`
 * hands an uncommitted seed's own targets to its caller's removal callback.
 */
export async function openNativeComposeGenerationStore(opts: {
  readonly projectRoot: string;
  readonly instance: string | null;
  readonly mode?: "prepare" | "saved";
}): Promise<NativeComposeGenerationStore> {
  return await openStore({ ...opts, absentWhenMissing: false });
}

/**
 * Saved mode, for a caller that treats "never started here" as an answer
 * rather than a refusal: `null` when this instance's private state path stops
 * at a missing entry (`.hack/.internal`, the store root, the instance
 * directory or its receipt). Anything present but unsafe still refuses. A
 * concurrent first `up` can create the state just after this answer; the
 * caller must only use `null` to report that nothing was done.
 */
export async function openSavedNativeComposeGenerationStoreIfPresent(opts: {
  readonly projectRoot: string;
  readonly instance: string | null;
}): Promise<NativeComposeGenerationStore | null> {
  try {
    return await openStore({ ...opts, mode: "saved", absentWhenMissing: true });
  } catch (error) {
    if (error instanceof NativeComposeStoreAbsent) {
      return null;
    }
    throw error;
  }
}

/** Missing saved state: a refusal everywhere except the open that asked. */
class NativeComposeStoreAbsent extends NativeComposeGenerationError {
  constructor() {
    super("E_NATIVE_COMPOSE_STATE");
  }
}

/** With `enabled`, a missing `path` ends the open as absent state. */
async function requireStatePresent(
  path: string,
  enabled: boolean
): Promise<void> {
  if (!enabled) {
    return;
  }
  const missing = await lstat(path).then(
    () => false,
    (error: unknown) => hasCode(error, "ENOENT")
  );
  if (missing) {
    throw new NativeComposeStoreAbsent();
  }
}

/** A stopped receipt with no pending operation, hook or witness work. */
async function isSettledStop(state: Receipt): Promise<boolean> {
  return (
    state.stopped &&
    state.pending === null &&
    state.beforeHooks === null &&
    !(await witnessWorkPending(state))
  );
}

/** Removal of retained data starts only from a settled, stopped receipt. */
async function requireSettledStop(state: Receipt): Promise<void> {
  if (!(await isSettledStop(state))) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
}

/** `state` without the facts and witnesses of `names`. */
function receiptWithoutVolumes(
  state: Receipt,
  names: readonly string[]
): Receipt {
  let next = state;
  for (const name of names) {
    next = receiptWithoutVolume(next, name);
  }
  return next;
}

const SLOT_NAME = /^[0-9a-f]{64}$/;

/**
 * Retire the witness slots of `names`. Call only after a saved receipt no
 * longer records them: a recorded v3 witness whose slot is gone reads as
 * pending carrier work, so the stop never settles again and the next retry
 * cannot forget or remove the volume. A slot left behind by an interruption
 * here is retired by `retireUnrecordedSlots` on the next removal.
 */
async function retireSlots(opts: {
  readonly slots: string;
  readonly names: readonly string[];
}): Promise<void> {
  for (const name of opts.names) {
    await rm(join(opts.slots, hash(name)), { recursive: true, force: true });
  }
}

/**
 * Retire every slot of this instance that `state` does not record. Call only
 * under the mutation lock from a settled stop: no seed is in progress, so an
 * unrecorded slot names no engine object, and left behind it would refuse
 * the next seed's exclusive slot creation for the same fixed name.
 */
async function retireUnrecordedSlots(opts: {
  readonly slots: string;
  readonly state: Receipt;
}): Promise<void> {
  const recorded = new Set(
    [...(opts.state.storage ?? []), ...(opts.state.storageWitnesses ?? [])].map(
      (entry) => hash(entry.name)
    )
  );
  const entries = await readdir(opts.slots, { withFileTypes: true }).catch(
    (error: unknown) => {
      if (hasCode(error, "ENOENT")) {
        return [];
      }
      throw error;
    }
  );
  for (const entry of entries) {
    if (
      entry.isDirectory() &&
      SLOT_NAME.test(entry.name) &&
      !recorded.has(entry.name)
    ) {
      await rm(join(opts.slots, entry.name), { recursive: true, force: true });
    }
  }
}

/** The retained names among `targets` that `absent` reports gone. */
function absentRetainedNames(
  targets: readonly NativeComposeRetainedVolume[],
  absent: readonly string[]
): string[] {
  const gone = new Set(absent);
  return targets.map((target) => target.name).filter((name) => gone.has(name));
}

async function openStore(opts: {
  readonly projectRoot: string;
  readonly instance: string | null;
  readonly mode?: "prepare" | "saved";
  /** Only with `mode: "saved"`: see `openSavedNativeComposeGenerationStoreIfPresent`. */
  readonly absentWhenMissing: boolean;
}): Promise<NativeComposeGenerationStore> {
  const directories: HeldDirectory[] = [];
  const requirePresent = (path: string) =>
    requireStatePresent(path, opts.absentWhenMissing);
  try {
    const checkoutRoot = resolve(opts.projectRoot);
    if (
      opts.mode !== undefined &&
      opts.mode !== "prepare" &&
      opts.mode !== "saved"
    ) {
      refuse();
    }
    if (
      opts.instance !== null &&
      (!opts.instance ||
        Buffer.byteLength(opts.instance) > 256 ||
        CONTROL.test(opts.instance))
    ) {
      refuse();
    }
    if (
      opts.mode !== "saved" &&
      (await inspectProjectInputsAtRoot({ projectRoot: checkoutRoot })).kind !==
        "native"
    ) {
      refuse();
    }
    directories.push(await holdProjectDirectory(checkoutRoot));
    const checkout = directories[0];
    if (!checkout) {
      refuse();
    }
    const repositoryRoot =
      (await resolveVerifiedPrimaryWorktreeRoot({
        projectRoot: checkoutRoot,
      })) ?? checkoutRoot;
    const gitMarker = join(checkoutRoot, ".git");
    const gitIdentity = await lstat(gitMarker).catch((error: unknown) => {
      if (hasCode(error, "ENOENT")) {
        return null;
      }
      throw error;
    });
    const projectDirectory = await holdProjectDirectory(
      join(checkoutRoot, ".hack")
    );
    directories.push(projectDirectory);
    const checkoutAnchor: CheckoutAnchor = {
      dev: checkout.info.dev,
      ino: checkout.info.ino,
      projectDirectory: {
        dev: projectDirectory.info.dev,
        ino: projectDirectory.info.ino,
      },
      gitMarker:
        gitIdentity === null
          ? null
          : { dev: gitIdentity.dev, ino: gitIdentity.ino },
    };
    const internal = join(checkoutRoot, ".hack", ".internal");
    // HACK-3020: in saved mode an absent store folder means no start was
    // ever prepared for this checkout or instance. That is not unsafe state,
    // so it gets its own error; anything else still refuses as before. An
    // open that asked for absent state as an answer gets it from
    // `requirePresent` instead.
    const requireSaved = async (path: string) => {
      if (opts.mode !== "saved" || opts.absentWhenMissing) {
        return;
      }
      const absent = await lstat(path).then(
        () => false,
        (error: unknown) => hasCode(error, "ENOENT")
      );
      if (absent) {
        throw new NativeComposeNotStartedError();
      }
    };
    await requireSaved(internal);
    if (opts.mode !== "saved") {
      try {
        await mkdir(internal, { mode: 0o700 });
      } catch (error) {
        if (!hasCode(error, "EEXIST")) {
          throw error;
        }
      }
    }
    await requirePresent(internal);
    directories.push(await holdDirectory(internal, false));
    const root = join(internal, "native-compose");
    await requireSaved(root);
    const ownedDirectory = async (path: string) =>
      opts.mode === "saved"
        ? await holdDirectory(path, true)
        : await privateDirectory(path);
    await requirePresent(root);
    directories.push(await ownedDirectory(root));
    const ignorePath = join(root, ".gitignore");
    const ignore = await privateIgnore(ignorePath, opts.mode !== "saved");
    const instanceId = nativeComposeInstanceId({
      checkoutRoot,
      dev: checkout.info.dev,
      ino: checkout.info.ino,
      instance: opts.instance,
    });
    const instanceRoot = join(root, instanceId);
    await requireSaved(instanceRoot);
    await requirePresent(instanceRoot);
    directories.push(await ownedDirectory(instanceRoot));
    const generationsRoot = join(instanceRoot, "generations");
    const leasesRoot = join(instanceRoot, "leases");
    directories.push(
      await ownedDirectory(generationsRoot),
      await ownedDirectory(leasesRoot)
    );
    const receiptPath = join(instanceRoot, "receipt.json");
    const lockPath = join(instanceRoot, "mutation.lock");
    const recoveryPath = join(instanceRoot, "recovery.lock");
    let closed = false;
    const check = async () => {
      if (closed) {
        refuse();
      }
      await recheckDirectories(directories);
      const currentIgnore = await readPrivate(ignorePath, 2);
      if (
        !sameFile(currentIgnore.info, ignore.info) ||
        currentIgnore.text !== ignore.text
      ) {
        refuse();
      }
      const currentGit = await lstat(gitMarker).catch((error: unknown) => {
        if (hasCode(error, "ENOENT")) {
          return null;
        }
        throw error;
      });
      if (
        gitIdentity === null
          ? currentGit !== null
          : currentGit === null ||
            !sameFile(currentGit, gitIdentity) ||
            (gitIdentity.isFile() && currentGit.ctimeMs !== gitIdentity.ctimeMs)
      ) {
        refuse();
      }
    };
    const { withLock, recoverInterruptedLock } =
      createNativeComposePrivateMutationLock({
        lockPath,
        recoveryPath,
        parent: directories[4],
        check,
      });
    const initialize = async () => {
      let value: unknown;
      try {
        value = await jsonPrivate(receiptPath);
      } catch (error) {
        if (!hasCode(error, "ENOENT")) {
          throw error;
        }
        if (opts.mode === "saved") {
          await requirePresent(receiptPath);
          refuse();
        }
        const initialIdentity = {
          checkoutRoot,
          repositoryRoot,
          instance: opts.instance,
          instanceId,
          composeProject: nativeComposeProjectName(instanceId),
          ownerToken: token(),
        };
        value = {
          version: 1,
          identity: initialIdentity,
          checkout: checkoutAnchor,
          current: null,
          stopped: true,
          pending: null,
          beforeHooks: null,
        };
        await writeExclusive(receiptPath, JSON.stringify(value));
        await synchronizeDirectories(directories);
      }
      if (
        !(isRecord(value) && isRecord(value.identity)) ||
        typeof value.identity.ownerToken !== "string" ||
        !TOKEN.test(value.identity.ownerToken)
      ) {
        refuse();
      }
      const identity = Object.freeze({
        checkoutRoot,
        repositoryRoot,
        instance: opts.instance,
        instanceId,
        composeProject: nativeComposeProjectName(instanceId),
        ownerToken: value.identity.ownerToken,
      });
      parseReceipt(value, identity, checkoutAnchor);
      return identity;
    };
    const ownedIdentity =
      opts.mode === "saved" ? await initialize() : await withLock(initialize);
    let mutationReceipt: {
      readonly dev: number;
      readonly ino: number;
      readonly text: string;
    } | null = null;
    const receipt = async () => {
      await check();
      const read = await readPrivate(receiptPath, RECEIPT_LIMIT);
      const result = parseReceipt(
        parsePrivateJson(read.text),
        ownedIdentity,
        checkoutAnchor
      );
      await check();
      return result;
    };
    const assertMutationReceipt = async () => {
      if (mutationReceipt === null) {
        return;
      }
      const read = await readPrivate(receiptPath, RECEIPT_LIMIT);
      if (
        !sameFile(read.info, mutationReceipt) ||
        read.text !== mutationReceipt.text
      ) {
        refuse();
      }
    };
    const save = async (state: Receipt, beforePublish?: () => void) => {
      await receipt();
      await assertMutationReceipt();
      const temporary = join(instanceRoot, `${token()}.receipt.tmp`);
      const text = JSON.stringify(
        state.engine
          ? { ...state, version: 4, stateVersion: state.version }
          : state
      );
      parseReceipt(parsePrivateJson(text), ownedIdentity, checkoutAnchor);
      const stagedInfo = await writeExclusive(temporary, text);
      await check();
      await receipt();
      const staged = await readPrivate(temporary, RECEIPT_LIMIT);
      if (!sameFile(staged.info, stagedInfo) || staged.text !== text) {
        refuse();
      }
      await assertMutationReceipt();
      beforePublish?.();
      await rename(temporary, receiptPath);
      if (mutationReceipt !== null) {
        mutationReceipt = { dev: stagedInfo.dev, ino: stagedInfo.ino, text };
      }
      await directories[4]?.file.sync();
      await receipt();
    };
    const known = new WeakMap<NativeComposeGeneration, Manifest>();
    const anchors = new WeakMap<NativeComposeGeneration, GenerationAnchor>();
    const reservations = new WeakSet<NativeComposeReservation>();
    const projections = new WeakMap<
      NativeComposeRunProjection,
      {
        readonly manifest: ProjectionManifest;
        readonly anchor: ProjectionAnchor;
      }
    >();
    /**
     * `bracketed` is only for a caller that completed a full store `check()`
     * earlier in the same proof step, with nothing but private reads since,
     * and that runs another full `check()` after this load before any write,
     * hook, engine or storage effect. Those caller checks then bracket the
     * generation reads, so this load's own leading and trailing store checks
     * would only repeat them. The generation directory's own hold and
     * recheck, and every manifest and document identity check, always run
     * (HACK-1440).
     */
    const load = async (
      generationId: string,
      expected?: GenerationAnchor,
      bracketed = false
    ): Promise<NativeComposeGeneration> => {
      if (!TOKEN.test(generationId)) {
        refuse();
      }
      if (!bracketed) {
        await check();
      }
      const generationRoot = join(generationsRoot, generationId);
      const held = await holdDirectory(generationRoot, true);
      try {
        const manifestRead = await readPrivate(
          join(generationRoot, "manifest.json"),
          RECEIPT_LIMIT
        );
        const anchor: GenerationAnchor = {
          generationId,
          manifestHash: hash(manifestRead.text),
          manifest: { dev: manifestRead.info.dev, ino: manifestRead.info.ino },
        };
        if (expected && JSON.stringify(expected) !== JSON.stringify(anchor)) {
          refuse();
        }
        let value: unknown;
        try {
          value = JSON.parse(manifestRead.text) as unknown;
        } catch {
          return refuse();
        }
        const manifest = parseManifest(value, ownedIdentity, generationId);
        const document = await readPrivate(
          join(generationRoot, "compose.json"),
          NATIVE_COMPOSE_DOCUMENT_LIMIT
        );
        if (
          !sameFile(document.info, manifest.document) ||
          hash(document.text) !== manifest.documentHash
        ) {
          refuse();
        }
        await recheckDirectories([held]);
        if (!bracketed) {
          await check();
        }
        const generation = Object.freeze(
          Object.defineProperty(
            {
              identity: ownedIdentity,
              generationId,
              composeFile: join(generationRoot, "compose.json"),
              profiles: Object.freeze([...manifest.profiles]),
              inputRevision: manifest.inputRevision,
            },
            "inputRevision",
            { enumerable: false }
          )
        );
        known.set(generation, manifest);
        anchors.set(generation, anchor);
        return generation;
      } finally {
        await held.file.close();
      }
    };
    /** `bracketed` has the same narrow contract as in `load`. */
    const verifyGeneration = async (
      generation: NativeComposeGeneration,
      bracketed = false
    ) => {
      const manifest = known.get(generation);
      if (!manifest) {
        refuse();
      }
      const anchor = anchors.get(generation);
      if (!anchor) {
        refuse();
      }
      const loaded = await load(generation.generationId, anchor, bracketed);
      if (JSON.stringify(known.get(loaded)) !== JSON.stringify(manifest)) {
        refuse();
      }
    };
    const knownAnchor = (generation: NativeComposeGeneration) => {
      const anchor = anchors.get(generation);
      if (!anchor) {
        return refuse();
      }
      return anchor;
    };
    const readGenerationDocument = async (
      generation: NativeComposeGeneration
    ) => {
      await verifyGeneration(generation);
      const manifest = known.get(generation);
      if (!manifest) {
        return refuse();
      }
      const read = await readPrivate(
        generation.composeFile,
        NATIVE_COMPOSE_DOCUMENT_LIMIT
      );
      if (
        !sameFile(read.info, manifest.document) ||
        hash(read.text) !== manifest.documentHash
      ) {
        refuse();
      }
      let value: unknown;
      try {
        value = JSON.parse(read.text) as unknown;
      } catch {
        return refuse();
      }
      if (
        !(
          isRecord(value) &&
          documentOwned(value, {
            identity: ownedIdentity,
            generationId: generation.generationId,
          })
        )
      ) {
        return refuse();
      }
      await check();
      return Object.freeze(value);
    };
    const verifyProjection = async (
      projection: NativeComposeRunProjection,
      generation: NativeComposeGeneration
    ) => {
      const owned = projections.get(projection);
      if (!owned || projection.generation !== generation) {
        return refuse();
      }
      await verifyGeneration(generation);
      const held = await holdDirectory(dirname(projection.composeFile), true);
      try {
        const manifestRead = await readPrivate(
          join(held.path, "manifest.json"),
          RECEIPT_LIMIT
        );
        if (
          !sameFile(manifestRead.info, owned.anchor.manifest) ||
          hash(manifestRead.text) !== owned.anchor.manifestHash ||
          manifestRead.text !== JSON.stringify(owned.manifest) ||
          JSON.stringify(owned.manifest.source) !==
            JSON.stringify(knownAnchor(generation))
        ) {
          refuse();
        }
        const read = await readPrivate(
          projection.composeFile,
          NATIVE_COMPOSE_DOCUMENT_LIMIT
        );
        if (
          !sameFile(read.info, owned.manifest.document) ||
          hash(read.text) !== owned.manifest.documentHash
        ) {
          refuse();
        }
        await recheckDirectories([held]);
        await check();
      } finally {
        await held.file.close();
      }
    };
    const requireFinalPending = async (
      latest: Receipt,
      pending: Receipt["pending"],
      operation: NativeComposeOperation,
      hasDownHooks: boolean
    ) => {
      if (
        JSON.stringify(latest.pending) !== JSON.stringify(pending) ||
        ((operation !== "down" || hasDownHooks) &&
          latest.beforeHooks !== null) ||
        (await witnessWorkPending(latest))
      ) {
        refuse();
      }
    };
    const rememberStorage = async <T>(input: NativeComposeEffectOptions<T>) => {
      if (!input.captureStorage) {
        return;
      }
      const state = await receipt();
      let storage: readonly NativeComposeRetainedVolume[];
      try {
        storage = mergeNativeComposeRetainedVolumes({
          retained: state.storage ?? [],
          observed: input.captureStorage(),
        });
      } catch {
        return refuse();
      }
      if (
        storage.length &&
        JSON.stringify(storage) !== JSON.stringify(state.storage)
      ) {
        await input.engine?.assertCurrent();
        await save({
          ...state,
          version: state.version === 3 ? 3 : 2,
          storage,
          engine: input.engine?.binding,
        });
      }
    };
    const finalizeEffect = async <T>(
      input: NativeComposeEffectOptions<T>,
      pending: Receipt["pending"],
      anchor: GenerationAnchor,
      assertWitnesses: () => Promise<void>
    ) => {
      if (input.assertFresh) {
        await measureNativeComposePhase("finalize.fresh", () =>
          assertFresh(input.assertFresh ?? refuse())
        );
      }
      await measureNativeComposePhase("finalize.generation", () =>
        verifyGeneration(input.generation)
      );
      if (input.projection) {
        await measureNativeComposePhase("finalize.projection", () =>
          verifyProjection(input.projection ?? refuse(), input.generation)
        );
      }
      await measureNativeComposePhase("finalize.owned", () =>
        input.assertOwned()
      );
      await measureNativeComposePhase("finalize.remember-storage", () =>
        rememberStorage(input)
      );
      await measureNativeComposePhase("finalize.witnesses", assertWitnesses);
      let latest = await measureNativeComposePhase("finalize.pending", receipt);
      await measureNativeComposePhase("finalize.pending-check", () =>
        requireFinalPending(
          latest,
          pending,
          input.operation,
          input.downHooks !== undefined
        )
      );
      if (input.beforeComplete) {
        await input.engine?.assertCompletion();
        const beforeComplete = input.beforeComplete;
        await measureNativeComposePhase("finalize.before-complete", () =>
          beforeComplete.call(input)
        );
        if (input.assertFresh) {
          await measureNativeComposePhase("finalize.fresh", () =>
            assertFresh(input.assertFresh ?? refuse())
          );
        }
        await measureNativeComposePhase("finalize.generation", () =>
          verifyGeneration(input.generation)
        );
        if (input.projection) {
          await measureNativeComposePhase("finalize.projection", () =>
            verifyProjection(input.projection ?? refuse(), input.generation)
          );
        }
        await measureNativeComposePhase("finalize.owned", () =>
          input.assertOwned()
        );
        await measureNativeComposePhase("finalize.remember-storage", () =>
          rememberStorage(input)
        );
        await measureNativeComposePhase("finalize.witnesses", assertWitnesses);
        latest = await measureNativeComposePhase("finalize.pending", receipt);
        await measureNativeComposePhase("finalize.pending-check", () =>
          requireFinalPending(
            latest,
            pending,
            input.operation,
            input.downHooks !== undefined
          )
        );
      }
      await input.engine?.assertCompletion();
      await measureNativeComposePhase("finalize.save", () =>
        save(
          completedReceipt(latest, anchor, input.operation),
          input.engine?.assertActive
        )
      );
    };
    const assertFresh = async (callback: () => Promise<void>) => {
      try {
        await callback();
      } catch {
        throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_STALE");
      }
      await check();
    };
    return {
      identity: ownedIdentity,
      async loadCurrent() {
        const state = await receipt();
        const result = {
          engine: state.engine ?? null,
          generation:
            state.current === null
              ? null
              : await load(state.current.generationId, state.current),
          stopped: state.stopped,
          pending: publicPending(state.pending),
          beforeHooksPending: state.beforeHooks !== null,
          hostHookPhase: state.beforeHooks?.phase ?? null,
          retainedStorage: state.storage
            ? mergeNativeComposeRetainedVolumes({
                retained: [],
                observed: state.storage,
              })
            : null,
          storageWitnesses: state.storageWitnesses
            ? structuredClone(state.storageWitnesses)
            : null,
          storageWitnessesPending: await witnessWorkPending(state),
        };
        Object.defineProperty(result, "engine", { enumerable: false });
        Object.defineProperty(result, "retainedStorage", { enumerable: false });
        Object.defineProperty(result, "storageWitnesses", {
          enumerable: false,
        });
        Object.defineProperty(result, "storageWitnessesPending", {
          enumerable: false,
        });
        return result;
      },
      async loadPending() {
        const state = await receipt();
        return state.pending === null
          ? null
          : await load(state.pending.generationId, {
              generationId: state.pending.generationId,
              manifestHash: state.pending.manifestHash,
              manifest: state.pending.manifest,
            });
      },
      readGenerationDocument,
      recoverInterruptedLock,
      async withMutation<T>(
        run: (mutation: NativeComposeMutation) => Promise<T>
      ) {
        return await withLock(async (lease) => {
          const guarded = await readPrivate(receiptPath, RECEIPT_LIMIT);
          parseReceipt(
            parsePrivateJson(guarded.text),
            ownedIdentity,
            checkoutAnchor
          );
          mutationReceipt = {
            dev: guarded.info.dev,
            ino: guarded.info.ino,
            text: guarded.text,
          };
          let active = true;
          let effectOperation: NativeComposeOperation | null = null;
          let effectRecovery = false;
          let activePending: Receipt["pending"] = null;
          // This owner-only grant exists solely during the original empty run.
          // Returning revokes it; a retained failed pending token cannot reissue it.
          let coldStoragePending: Receipt["pending"] = null;
          const materialReservations = new WeakSet<NativeComposeReservation>();
          const materialAuthority = Object.freeze({});
          const materialWork = new Set<Promise<unknown>>();
          let actionDone: Promise<void> | null = null;
          const requireActive = () => {
            if (!active) {
              refuse();
            }
          };
          const matchesMutationReceipt = (
            read: Awaited<ReturnType<typeof readPrivate>>
          ) =>
            mutationReceipt !== null &&
            sameFile(read.info, mutationReceipt) &&
            read.text === mutationReceipt.text;
          const sameReceiptRead = (
            left: Awaited<ReturnType<typeof readPrivate>>,
            right: Awaited<ReturnType<typeof readPrivate>>
          ) => sameFile(left.info, right.info) && left.text === right.text;
          materialActions.set(materialAuthority, async (run) => {
            requireActive();
            const work = run();
            materialWork.add(work);
            try {
              return await work;
            } finally {
              materialWork.delete(work);
            }
          });
          const runAction = async <T>(action: () => Promise<T>): Promise<T> => {
            requireActive();
            if (actionDone !== null) {
              throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_BUSY");
            }
            let done = () => {
              /* Assigned synchronously by the Promise constructor. */
            };
            actionDone = new Promise<void>((resolveDone) => {
              done = resolveDone;
            });
            try {
              return await action();
            } finally {
              done();
              actionDone = null;
            }
          };
          const selectMaterialGeneration = async (
            selection: MaterialSelection,
            state: Receipt
          ) => {
            if (["prepare", "source"].includes(selection.phase)) {
              return materialPreparation({
                selection,
                state,
                saved: opts.mode === "saved",
                liveAfterHook: materialSourceHookAllowed(
                  selection,
                  state,
                  effectOperation,
                  activePending
                ),
                reservations: materialReservations,
              });
            }
            if (
              !selection.generation ||
              selection.reservation !== undefined ||
              ![
                "inspect",
                "effect",
                "storage-create",
                "storage-recovery-observe",
                "storage-recovery-finish",
                "stop",
                "retire",
              ].includes(selection.phase)
            ) {
              return refuse();
            }
            // Bracketed by the material assertion's leading and closing
            // `lease.assertHeld()`, each of which runs a full store check.
            await verifyGeneration(selection.generation, true);
            const anchor = knownAnchor(selection.generation);
            if (
              !(
                receiptReferencesGeneration(state, anchor) &&
                materialEffectAllowed(
                  selection.phase,
                  effectOperation,
                  state,
                  selection.generation.generationId,
                  coldStoragePending
                )
              )
            ) {
              return refuse();
            }
            if (
              selection.phase !== "inspect" &&
              (activePending === null ||
                JSON.stringify(state.pending) !== JSON.stringify(activePending))
            ) {
              return refuse();
            }
            return { generationId: selection.generation.generationId, anchor };
          };
          materialAuthorities.set(materialAuthority, async (selection) => {
            requireActive();
            if (
              (selection.phase === "storage-recovery-observe" ||
                selection.phase === "storage-recovery-finish") &&
              !effectRecovery
            ) {
              return refuse();
            }
            await lease.assertHeld();
            const read = await readPrivate(receiptPath, RECEIPT_LIMIT);
            if (!matchesMutationReceipt(read)) {
              return refuse();
            }
            const state = parseReceipt(
              parsePrivateJson(read.text),
              ownedIdentity,
              checkoutAnchor
            );
            const { generationId, anchor } = await selectMaterialGeneration(
              selection,
              state
            );
            if (
              selection.phase === "retire" &&
              (await witnessWorkPending(state))
            ) {
              return refuse();
            }
            await lease.assertHeld();
            const latest = await readPrivate(receiptPath, RECEIPT_LIMIT);
            requireActive();
            if (!sameReceiptRead(read, latest)) {
              return refuse();
            }
            requireMaterialEffectLive({
              selection,
              state,
              effectOperation,
              activePending,
              coldStoragePending,
              generationId,
            });
            return Object.freeze({
              identity: ownedIdentity,
              generationId,
              checkout: frozenCheckout(checkoutAnchor),
              receipt: Object.freeze({
                dev: read.info.dev,
                ino: read.info.ino,
                hash: hash(read.text),
              }),
              lease: Object.freeze({
                token: lease.token,
                directory: lease.directory,
                owner: lease.owner,
              }),
              generation: anchor === null ? null : frozenGeneration(anchor),
              documentHash: materialDocumentHash(selection, known),
              currentGenerationId: state.current?.generationId ?? null,
              pendingGenerationId: state.pending?.generationId ?? null,
              pendingToken: state.pending?.token ?? null,
            });
          });
          const requireWitnessEffect = (
            generation: NativeComposeGeneration,
            intent?: NativeComposeStorageWitnessIntent
          ) => {
            requireActive();
            if (
              !(
                (effectOperation === "up" ||
                  effectOperation === "restart" ||
                  (effectOperation === "seed" &&
                    (!intent ||
                      (intent.admission === "initial-create" &&
                        intent.carrier === "directory-xattr"))) ||
                  (effectOperation === "run" &&
                    coldStoragePending !== null &&
                    JSON.stringify(activePending) ===
                      JSON.stringify(coldStoragePending) &&
                    (!intent ||
                      (intent.admission === "initial-create" &&
                        intent.carrier === "directory-xattr")))) &&
                activePending !== null &&
                activePending.generationId === generation.generationId &&
                (!intent ||
                  (intent.generationId === generation.generationId &&
                    intent.pendingToken === activePending.token))
              )
            ) {
              return refuse();
            }
          };
          const witnessProtocol =
            createNativeComposeStorageWitnessReceiptProtocol({
              authority: materialAuthority,
              read: receipt,
              save,
              requireActive,
              requireEffect: requireWitnessEffect,
              verifyAuthority: async (generation) => {
                await assertNativeComposeMaterialAuthority({
                  authority: materialAuthority,
                  generation,
                  phase: "storage-create",
                });
              },
              load: async (state) => {
                const saved = state.pending ?? state.current ?? refuse();
                return await load(saved.generationId, {
                  generationId: saved.generationId,
                  manifestHash: saved.manifestHash,
                  manifest: saved.manifest,
                });
              },
            });
          witnessPublications.set(materialAuthority, witnessProtocol.publish);
          let effectRefusalStage: NativeComposeEffectRefusal["stage"] =
            "effect-entry";
          const assertWitnesses = async <T>(
            input: NativeComposeEffectOptions<T>
          ) => {
            const enclosingStage = effectRefusalStage;
            try {
              effectRefusalStage = "effect-witness";
              await witnessProtocol.assert(
                input.operation,
                input.storageWitnesses
              );
            } catch (error) {
              retainNativeComposeEffectRefusal(error, {
                stage: effectRefusalStage,
                reason: nativeComposeEffectReason(error),
              });
              throw error;
            } finally {
              effectRefusalStage = enclosingStage;
            }
          };
          const fenceEffectSource = async <T>(
            input: NativeComposeEffectOptions<T>
          ) => {
            const enclosingStage = effectRefusalStage;
            try {
              effectRefusalStage = "effect-source";
              await verifyGeneration(input.generation);
              if (input.projection) {
                effectRefusalStage = "effect-projection";
                await verifyProjection(input.projection, input.generation);
              }
              if (input.assertFresh) {
                effectRefusalStage = "effect-freshness";
                await assertFresh(input.assertFresh);
              }
            } catch (error) {
              retainNativeComposeEffectRefusal(error, {
                stage: effectRefusalStage,
                reason: nativeComposeEffectReason(error),
              });
              throw error;
            } finally {
              effectRefusalStage = enclosingStage;
            }
          };
          const fenceEffectInputs = async <T>(
            input: NativeComposeEffectOptions<T>
          ) => {
            await fenceEffectSource(input);
            await assertWitnesses(input);
          };
          const checkEffect = async <T>(
            input: NativeComposeEffectOptions<T>
          ) => {
            const enclosingStage = effectRefusalStage;
            try {
              requireActive();
              await fenceEffectInputs(input);
              try {
                effectRefusalStage = "effect-ownership";
                await input.assertOwned();
                effectRefusalStage = "effect-storage-observation";
                await rememberStorage(input);
              } catch (error) {
                retainNativeComposeEffectRefusal(error, {
                  stage: effectRefusalStage,
                  reason: nativeComposeEffectReason(error),
                });
                if (error instanceof NativeComposeGenerationError) {
                  throw error;
                }
                const failure = new NativeComposeGenerationError(
                  "E_NATIVE_COMPOSE_STATE"
                );
                copyNativeComposeEffectRefusal(error, failure);
                retainNativeComposeEffectRefusal(failure, {
                  stage: effectRefusalStage,
                  reason: nativeComposeEffectReason(error),
                });
                throw failure;
              }
              // Engine observations can be slow. Fence the actual delivery again
              // after them, immediately before intent publication or effect entry.
              await fenceEffectInputs(input);
              effectRefusalStage = "effect-boundary";
              await check();
              requireActive();
            } catch (error) {
              retainNativeComposeEffectRefusal(error, {
                stage: effectRefusalStage,
                reason: nativeComposeEffectReason(error),
              });
              throw error;
            } finally {
              effectRefusalStage = enclosingStage;
            }
          };
          const assertEffectReceiptSnapshot = async (
            snapshot: Awaited<ReturnType<typeof readPrivate>>
          ) => {
            const enclosingStage = effectRefusalStage;
            try {
              effectRefusalStage = "effect-receipt";
              const current = await readPrivate(receiptPath, RECEIPT_LIMIT);
              if (
                !(
                  matchesMutationReceipt(current) &&
                  sameReceiptRead(snapshot, current)
                )
              ) {
                return refuse();
              }
            } catch (error) {
              retainNativeComposeEffectRefusal(error, {
                stage: effectRefusalStage,
                reason: nativeComposeEffectReason(error),
              });
              throw error;
            } finally {
              effectRefusalStage = enclosingStage;
            }
          };
          const assertSpeculativeEffectOwned = async <T>(
            input: NativeComposeEffectOptions<T>
          ) => {
            const enclosingStage = effectRefusalStage;
            try {
              try {
                effectRefusalStage = "effect-ownership";
                await input.assertOwned();
              } catch (error) {
                retainNativeComposeEffectRefusal(error, {
                  stage: effectRefusalStage,
                  reason: nativeComposeEffectReason(error),
                });
                if (error instanceof NativeComposeGenerationError) {
                  throw error;
                }
                const failure = new NativeComposeGenerationError(
                  "E_NATIVE_COMPOSE_STATE"
                );
                copyNativeComposeEffectRefusal(error, failure);
                retainNativeComposeEffectRefusal(failure, {
                  stage: effectRefusalStage,
                  reason: nativeComposeEffectReason(error),
                });
                throw failure;
              }
            } catch (error) {
              retainNativeComposeEffectRefusal(error, {
                stage: effectRefusalStage,
                reason: nativeComposeEffectReason(error),
              });
              throw error;
            } finally {
              effectRefusalStage = enclosingStage;
            }
          };
          const witnessPhaseSupported = async <T>(
            input: NativeComposeEffectOptions<T>,
            state: Receipt,
            phase: WitnessEffectPhase
          ) =>
            witnessPhaseReceiptSupported(state, input, phase, activePending) &&
            witnessPhaseDocumentSupported(
              await readGenerationDocument(input.generation),
              state.storageWitnesses ?? []
            );
          const retainUncertainEffect = async <T>(
            input: NativeComposeEffectOptions<T>,
            original: unknown
          ): Promise<never> => {
            const failure = new NativeComposeGenerationError(
              "E_NATIVE_COMPOSE_UNCERTAIN"
            );
            retainNativeComposeEffectRefusal(original, {
              stage: effectRefusalStage,
              reason: nativeComposeEffectReason(original),
            });
            copyNativeComposeEffectRefusal(original, failure);
            retainNativeComposeEffectRefusal(failure, {
              stage: effectRefusalStage,
              reason: nativeComposeEffectReason(original),
            });
            try {
              await rememberStorage(input);
            } catch {
              // Storage publication failure cannot clear engine uncertainty.
              throw failure;
            }
            throw failure;
          };
          /**
           * One invocation owns one read-only phase, never a reusable proof cache.
           * A speculative ownership read may qualify only an exact no-op storage
           * merge. A birth addition repeats the original fully fenced path; no
           * receipt write or effect can consume the speculative observation.
           */
          const checkEffectPhase = async <T>(
            input: NativeComposeEffectOptions<T>,
            phase: WitnessEffectPhase
          ) => {
            if (!witnessPhaseOptionsSupported(input)) {
              return await checkEffect(input);
            }
            requireActive();
            await fenceEffectSource(input);
            const snapshot = await readPrivate(receiptPath, RECEIPT_LIMIT);
            if (!matchesMutationReceipt(snapshot)) {
              return refuse();
            }
            const state = parseReceipt(
              parsePrivateJson(snapshot.text),
              ownedIdentity,
              checkoutAnchor
            );
            if (!(await witnessPhaseSupported(input, state, phase))) {
              return await checkEffect(input);
            }
            await assertEffectReceiptSnapshot(snapshot);
            await assertSpeculativeEffectOwned(input);
            const storage = JSON.stringify(
              previewWitnessPhaseStorage(input, state)
            );
            await fenceEffectSource(input);
            await assertEffectReceiptSnapshot(snapshot);
            if (storage !== JSON.stringify(state.storage)) {
              return await checkEffect(input);
            }
            await assertWitnesses(input);
            await fenceEffectSource(input);
            if (
              JSON.stringify(previewWitnessPhaseStorage(input, state)) !==
              storage
            ) {
              return refuse();
            }
            await check();
            await assertEffectReceiptSnapshot(snapshot);
            requireActive();
          };
          const performBoundHooks = async <T>(
            input: NativeComposeEffectOptions<T>,
            pending: NonNullable<Receipt["pending"]>,
            phase: "after" | "down.before" | "down.after",
            hooks: NativeComposeFiniteHookPhase<T>
          ) => {
            await checkEffect(input);
            const execute = await hooks.prepare();
            await checkEffect(input);
            const state = await receipt();
            if (
              state.beforeHooks !== null ||
              JSON.stringify(state.pending) !== JSON.stringify(pending)
            ) {
              return refuse();
            }
            const intent = boundHookIntent(input.operation, pending, phase);
            await input.engine?.assertCurrent();
            await save(
              { ...state, beforeHooks: intent },
              input.engine?.assertActive
            );
            await checkEffect(input);
            await input.engine?.assertCurrent();
            const result = await execute();
            if (result.outcome === "complete") {
              const latest = await receipt();
              if (
                JSON.stringify(latest.beforeHooks) !== JSON.stringify(intent) ||
                JSON.stringify(latest.pending) !== JSON.stringify(pending)
              ) {
                return refuse();
              }
              await save({ ...latest, beforeHooks: null });
            }
            return result;
          };
          const finishEffect = async <T>(
            input: NativeComposeEffectOptions<T>,
            pending: NonNullable<Receipt["pending"]>,
            anchor: GenerationAnchor,
            result: Awaited<ReturnType<NativeComposeEffectOptions<T>["effect"]>>
          ) => {
            if (
              result.outcome !== "complete" ||
              (await measureNativeComposePhase(
                "finish.witness-work",
                async () =>
                  witnessWorkPending(
                    await measureNativeComposePhase("finish.pending", receipt)
                  )
              ))
            ) {
              // Saved recovery may stop engine resources, but unresolved enrollment keeps its anchor.
              await rememberStorage(input);
              return { value: result.value, outcome: "uncertain" as const };
            }
            const hooks = input.afterHooks ?? input.downHooks?.after;
            if (hooks) {
              const after = await performBoundHooks(
                input,
                pending,
                input.afterHooks ? "after" : "down.after",
                hooks
              );
              if (!hookComplete(after)) {
                return { value: after.value, outcome: "uncertain" as const };
              }
            }
            await finalizeEffect(
              input,
              pending,
              anchor,
              async () => await assertWitnesses(input)
            );
            return result;
          };
          const effectPending = <T>(
            state: Receipt,
            input: NativeComposeEffectOptions<T>,
            anchor: GenerationAnchor
          ): PendingReceipt => {
            if (state.pending !== null) {
              return { ...state.pending, recoveryToken: token() };
            }
            const pending = {
              ...anchor,
              token: token(),
              operation: input.operation,
            };
            if (input.projection) {
              return {
                ...pending,
                projection:
                  projections.get(input.projection)?.anchor ?? refuse(),
              };
            }
            return pending;
          };
          const prepareEffectBoundary = async <T>(
            input: NativeComposeEffectOptions<T>,
            pending: NonNullable<Receipt["pending"]>
          ) => {
            await checkEffectPhase(input, "effect-entry");
            if (input.downHooks?.before) {
              const before = await performBoundHooks(
                input,
                pending,
                "down.before",
                input.downHooks.before
              );
              if (!hookComplete(before)) {
                return { value: before.value, outcome: "uncertain" as const };
              }
              await checkEffect(input);
            }
            if (input.downHooks) {
              const latest = await receipt();
              if (
                latest.beforeHooks !== null ||
                JSON.stringify(latest.pending) !== JSON.stringify(pending)
              ) {
                refuse();
              }
            }
            return null;
          };
          const mutation: NativeComposeMutation = {
            materialAuthority,
            async publishRunProjection(options) {
              const captured = Object.freeze({ ...options });
              return await runAction(async () => {
                if (
                  opts.mode === "saved" ||
                  (await receipt()).pending !== null
                ) {
                  throw new NativeComposeGenerationError(
                    "E_NATIVE_COMPOSE_UNCERTAIN"
                  );
                }
                await assertFresh(captured.assertFresh);
                const document = await readGenerationDocument(
                  captured.generation
                );
                const json = JSON.stringify(
                  projectNativeComposeOneOff({
                    document,
                    generationId: captured.generation.generationId,
                    service: captured.service,
                  })
                );
                if (Buffer.byteLength(json) > NATIVE_COMPOSE_DOCUMENT_LIMIT) {
                  refuse();
                }
                const opened: HeldDirectory[] = [];
                try {
                  const generationRoot = await holdDirectory(
                    dirname(captured.generation.composeFile),
                    true
                  );
                  opened.push(generationRoot);
                  const projectionRoot = await privateDirectory(
                    join(generationRoot.path, "oneoffs")
                  );
                  opened.push(projectionRoot);
                  const projectionId = token();
                  const held = await privateDirectory(
                    join(projectionRoot.path, projectionId)
                  );
                  opened.push(held);
                  const composeFile = join(held.path, "compose.json");
                  const written = await writeExclusive(composeFile, json);
                  const manifest: ProjectionManifest = {
                    version: 1,
                    identity: ownedIdentity,
                    generationId: captured.generation.generationId,
                    projectionId,
                    service: captured.service,
                    source: knownAnchor(captured.generation),
                    documentHash: hash(json),
                    document: { dev: written.dev, ino: written.ino },
                  };
                  const manifestJson = JSON.stringify(manifest);
                  const writtenManifest = await writeExclusive(
                    join(held.path, "manifest.json"),
                    manifestJson
                  );
                  await synchronizeDirectories([
                    held,
                    projectionRoot,
                    generationRoot,
                  ]);
                  await recheckDirectories([
                    held,
                    projectionRoot,
                    generationRoot,
                  ]);
                  await assertFresh(captured.assertFresh);
                  requireActive();
                  const projection = Object.freeze({
                    generation: captured.generation,
                    projectionId,
                    service: captured.service,
                    composeFile,
                  });
                  projections.set(projection, {
                    manifest,
                    anchor: {
                      projectionId,
                      manifestHash: hash(manifestJson),
                      manifest: {
                        dev: writtenManifest.dev,
                        ino: writtenManifest.ino,
                      },
                    },
                  });
                  await verifyProjection(projection, captured.generation);
                  return projection;
                } finally {
                  await Promise.all(
                    opened.map((directory) => directory.file.close())
                  );
                }
              });
            },
            async assertRunProjection(projection) {
              requireActive();
              await verifyProjection(projection, projection.generation);
              requireActive();
            },
            async runBeforeHooks<T>(input: {
              readonly assertFresh: () => Promise<void>;
              readonly effect: () => Promise<{
                readonly outcome: "complete" | "uncertain";
                readonly value: T;
              }>;
            }) {
              const captured = Object.freeze({ ...input });
              return await runAction(async () => {
                const state = await receipt();
                requireBeforeHooksAdmission(state, opts.mode);
                await assertFresh(captured.assertFresh);
                const beforeHooks = Object.freeze({
                  token: token(),
                  phase: "before" as const,
                });
                await save({ ...state, beforeHooks });
                try {
                  await assertFresh(captured.assertFresh);
                  const result = await captured.effect();
                  if (result.outcome !== "complete") {
                    return result;
                  }
                  const latest = await receipt();
                  if (
                    JSON.stringify(latest.beforeHooks) !==
                    JSON.stringify(beforeHooks)
                  ) {
                    refuse();
                  }
                  await save({ ...latest, beforeHooks: null });
                  return result;
                } catch {
                  throw new NativeComposeGenerationError(
                    "E_NATIVE_COMPOSE_UNCERTAIN"
                  );
                }
              });
            },
            reserveGeneration() {
              requireActive();
              if (opts.mode === "saved") {
                refuse();
              }
              const reservation = Object.freeze({
                identity: ownedIdentity,
                generationId: token(),
              });
              reservations.add(reservation);
              materialReservations.add(reservation);
              return reservation;
            },
            async publish(input) {
              const captured = Object.freeze({
                ...input,
                profiles: Object.freeze([...input.profiles]),
              });
              return await runAction(async () => {
                requireActive();
                if (
                  opts.mode === "saved" ||
                  !reservations.has(captured.reservation) ||
                  !publishInputValid(captured)
                ) {
                  refuse();
                }
                requireDocumentOwned(
                  captured.composeJson,
                  captured.reservation
                );
                const state = await receipt();
                if (state.pending !== null || state.beforeHooks !== null) {
                  throw new NativeComposeGenerationError(
                    "E_NATIVE_COMPOSE_UNCERTAIN"
                  );
                }
                await assertFresh(captured.assertFresh);
                const generationRoot = join(
                  generationsRoot,
                  captured.reservation.generationId
                );
                await mkdir(generationRoot, { mode: 0o700 });
                const held = await holdDirectory(generationRoot, true);
                try {
                  const path = join(generationRoot, "compose.json");
                  await writeExclusive(path, captured.composeJson);
                  const written = await readPrivate(
                    path,
                    NATIVE_COMPOSE_DOCUMENT_LIMIT
                  );
                  const manifest: Manifest = {
                    version: 1,
                    identity: ownedIdentity,
                    generationId: captured.reservation.generationId,
                    profiles: [...captured.profiles],
                    documentHash: hash(captured.composeJson),
                    inputRevision: captured.inputRevision,
                    document: { dev: written.info.dev, ino: written.info.ino },
                  };
                  await writeExclusive(
                    join(generationRoot, "manifest.json"),
                    JSON.stringify(manifest)
                  );
                  await held.file.sync();
                  await directories[5]?.file.sync();
                  await recheckDirectories([held]);
                  await assertFresh(captured.assertFresh);
                  requireActive();
                  reservations.delete(captured.reservation);
                  return await load(captured.reservation.generationId);
                } finally {
                  await held.file.close();
                }
              });
            },
            async runEffect<T>(options: NativeComposeEffectOptions<T>) {
              const input = captureEffectOptions(options);
              const admit = async (state: Receipt) => {
                const unknown = await witnessWorkPending(state);
                if (
                  unknown &&
                  !(input.operation === "down" && input.recoverPending === true)
                ) {
                  throw new NativeComposeGenerationError(
                    "E_NATIVE_COMPOSE_UNCERTAIN"
                  );
                }
                // A read-only preflight can leave required helper intent before a
                // main workload intent exists. Only exact saved down recovery may
                // arm its stop; all generic empty-pending recovery still refuses.
                const carrierRecovery =
                  unknown &&
                  state.pending === null &&
                  !witnessPending(state) &&
                  input.operation === "down" &&
                  input.recoverPending === true &&
                  state.current?.generationId ===
                    input.generation.generationId &&
                  (state.storageWitnesses?.some(
                    (entry) =>
                      entry.state === "enrolled" &&
                      entry.reference.version === 3
                  ) ??
                    false);
                admitEffect(input, state, opts.mode, { carrierRecovery });
              };
              let refusalStage: NativeComposeEffectRefusal["stage"] =
                "effect-entry";
              try {
                return await runAction(async () => {
                  effectRefusalStage = "effect-entry";
                  try {
                    requireActive();

                    effectRefusalStage = "effect-receipt";
                    let state = await receipt();
                    effectRefusalStage = "effect-admission";
                    await admit(state);
                    effectRefusalStage = "effect-prepublication";
                    await checkEffectPhase(input, "prepublication");
                    // Ownership can publish newly observed births. Never overwrite them
                    // with the pre-observation receipt when arming the effect intent.
                    effectRefusalStage = "effect-receipt";
                    state = await receipt();
                    effectRefusalStage = "effect-admission";
                    await admit(state);
                    const anchor = knownAnchor(input.generation);
                    const pending = effectPending(state, input, anchor);
                    const coldStorage = coldRunStoragePending(input, state);
                    effectRefusalStage = "effect-intent";
                    await input.engine?.assertCurrent();
                    await save(
                      {
                        ...state,
                        pending,
                        engine: input.engine?.binding,
                      },
                      input.engine?.assertActive
                    );
                    effectOperation = input.operation;
                    effectRecovery = input.recoverPending === true;
                    activePending = pending;
                    coldStoragePending = coldStorage ? pending : null;
                    try {
                      effectRefusalStage = "effect-entry";
                      const before = await prepareEffectBoundary(
                        input,
                        pending
                      );
                      if (before) {
                        return before;
                      }
                      effectRefusalStage = "effect-execution";
                      await input.engine?.assertCurrent();
                      const result = await input.effect();
                      effectRefusalStage = "effect-finalization";
                      return await finishEffect(input, pending, anchor, result);
                    } catch (error) {
                      return await retainUncertainEffect(input, error);
                    } finally {
                      effectOperation = null;
                      effectRecovery = false;
                      activePending = null;
                      coldStoragePending = null;
                    }
                  } finally {
                    // Snapshot this invocation before runAction releases serialization.
                    refusalStage = effectRefusalStage;
                  }
                });
              } catch (error) {
                retainNativeComposeEffectRefusal(error, {
                  stage: refusalStage,
                  reason: nativeComposeEffectReason(error),
                });
                throw error;
              }
            },
            async abandonUnusedSeed(options) {
              const captured = Object.freeze({ ...options });
              await runAction(async () => {
                requireActive();
                if (opts.mode === "saved") {
                  refuse();
                }
                const state = await receipt();
                const { pending, targets } = unusedSeedTargets(state);
                const generation = await load(pending.generationId, {
                  generationId: pending.generationId,
                  manifestHash: pending.manifestHash,
                  manifest: pending.manifest,
                });
                const document = await readGenerationDocument(generation);
                requireSeedTargetsDeclared(document, targets);
                await assertFresh(captured.assertFresh);
                await captured.remove({
                  generation,
                  targets: structuredClone(targets),
                });
                await assertFresh(captured.assertFresh);
                requireActive();
                const latest = await receipt();
                if (JSON.stringify(latest) !== JSON.stringify(state)) {
                  return refuse();
                }
                // The volumes are proven absent, so their slots no longer name
                // any engine object. A slot left behind would refuse the next
                // seed's exclusive slot creation for the same fixed name.
                const slots = join(instanceRoot, "storage-witnesses");
                for (const entry of targets) {
                  await rm(join(slots, hash(entry.name)), {
                    recursive: true,
                    force: true,
                  });
                }
                await check();
                await save({
                  version: 1,
                  identity: ownedIdentity,
                  checkout: checkoutAnchor,
                  current: null,
                  stopped: true,
                  pending: null,
                  beforeHooks: null,
                });
              });
            },
            async removeRetainedData(options) {
              const captured = Object.freeze({ ...options });
              return await runAction(async () => {
                requireActive();
                const state = await receipt();
                await requireSettledStop(state);
                // A receipt that never recorded storage is left as it is. One
                // whose facts were all forgotten still starts over below.
                if (state.storage === undefined) {
                  return 0;
                }
                const targets = state.storage;
                const slots = join(instanceRoot, "storage-witnesses");
                // An earlier run may have saved a receipt and stopped before
                // retiring the slot it no longer records.
                await retireUnrecordedSlots({ slots, state });
                await captured.verify(structuredClone(targets));
                let latest = state;
                for (const target of targets) {
                  requireActive();
                  if (
                    JSON.stringify(await receipt()) !== JSON.stringify(latest)
                  ) {
                    return refuse();
                  }
                  await captured.remove(structuredClone(target));
                  // The volume is gone: its fact and witness slot no longer
                  // name an engine object. A kept fact would refuse every
                  // later command, whose ownership check requires it. The
                  // receipt is saved first; see `retireSlots`.
                  await check();
                  await save(receiptWithoutVolume(latest, target.name));
                  latest = await receipt();
                  await retireSlots({ slots, names: [target.name] });
                }
                requireActive();
                await check();
                await save({
                  version: 1,
                  identity: ownedIdentity,
                  checkout: checkoutAnchor,
                  current: null,
                  stopped: true,
                  pending: null,
                  beforeHooks: null,
                });
                return targets.length;
              });
            },
            async forgetAbsentRetainedData(options) {
              const captured = Object.freeze({ ...options });
              return await runAction(async () => {
                requireActive();
                const state = await receipt();
                const targets = state.storage ?? [];
                if (targets.length === 0 || !(await isSettledStop(state))) {
                  return [];
                }
                const gone = absentRetainedNames(
                  targets,
                  await captured.absent(structuredClone(targets))
                );
                if (gone.length === 0) {
                  return [];
                }
                requireActive();
                if (JSON.stringify(await receipt()) !== JSON.stringify(state)) {
                  return refuse();
                }
                await check();
                await save(receiptWithoutVolumes(state, gone));
                await retireSlots({
                  slots: join(instanceRoot, "storage-witnesses"),
                  names: gone,
                });
                return gone;
              });
            },
          };
          Object.defineProperty(mutation, "materialAuthority", {
            enumerable: false,
          });
          Object.freeze(mutation);
          try {
            return await run(mutation);
          } finally {
            active = false;
            materialAuthorities.delete(materialAuthority);
            materialActions.delete(materialAuthority);
            witnessPublications.delete(materialAuthority);
            if (actionDone !== null) {
              await actionDone;
            }
            await Promise.allSettled(materialWork);
            mutationReceipt = null;
          }
        });
      },
      async withLease<T>(input: {
        readonly generation: NativeComposeGeneration;
        readonly run: (generation: NativeComposeGeneration) => Promise<T>;
      }) {
        await verifyGeneration(input.generation);
        const leasePath = join(leasesRoot, `${token()}.json`);
        const lease = JSON.stringify({
          version: 1,
          identity: ownedIdentity,
          generationId: input.generation.generationId,
        });
        const leaseInfo = await writeExclusive(leasePath, lease);
        await directories[6]?.file.sync();
        try {
          await verifyGeneration(input.generation);
          return await input.run(input.generation);
        } finally {
          await check();
          const latest = await readPrivate(leasePath, RECEIPT_LIMIT);
          if (!sameFile(latest.info, leaseInfo) || latest.text !== lease) {
            refuse();
          }
          await unlink(leasePath);
          await directories[6]?.file.sync();
        }
      },
      async close() {
        closed = true;
        await Promise.all(directories.map((held) => held.file.close()));
      },
    };
  } catch (error) {
    await Promise.all(directories.map((held) => held.file.close()));
    if (error instanceof NativeComposeGenerationError) {
      throw error;
    }
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_STATE");
  }
}
