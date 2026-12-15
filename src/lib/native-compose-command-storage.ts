import { HackCliError } from "./cli-result.ts";
import { resolveNativeStorageTimeoutMs } from "./compose-startup-budget.ts";
import { isRecord } from "./guards.ts";
import {
  type NativeComposeEffectRefusal,
  nativeComposeEffectReason,
  retainNativeComposeEffectRefusal,
} from "./native-compose-effect-diagnostics.ts";
import type { NativeComposeEngine } from "./native-compose-engine-binding.ts";
import { observeNativeComposeFileEngine } from "./native-compose-file-inventory.ts";
import {
  type NativeComposeGeneration,
  NativeComposeGenerationError,
  type NativeComposeGenerationStore,
  type NativeComposeMutation,
} from "./native-compose-generation.ts";
import { createNativeComposeProbe } from "./native-compose-ownership.ts";
import { nativeComposeStorageVolumeName } from "./native-compose-renderer.ts";
import {
  enrollNativeComposeStorageXattrWitness,
  prepareNativeComposeStorageXattrWitness,
  reconcileNativeComposeStorageWitnessCarrier,
  verifyNativeComposeStorageXattrWitness,
} from "./native-compose-storage-witness.ts";
import { createNativeComposeDockerStorageXattrCarrier } from "./native-compose-storage-witness-docker.ts";
import type { NativeComposeStorageXattrCarrier } from "./native-compose-storage-witness-xattr-carrier.ts";

type Selection = { readonly name: string; readonly storage: string };
type Document = Readonly<Record<string, unknown>>;
type Ports = {
  readonly engine: typeof observeNativeComposeFileEngine;
  readonly carrier: typeof createNativeComposeDockerStorageXattrCarrier;
  readonly volumeNames: (signal: AbortSignal) => Promise<readonly string[]>;
};
const VOLUME_NAME = /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,254}$/;

/** Image-only saved exec retains its read lease. Any content history or unknown
 * storage intent requires the mutation owner; a missing declaration is insufficient. */
export function nativeComposeSavedExecUsesReadLease(opts: {
  readonly selected: readonly Selection[];
  readonly current: Pick<
    Awaited<ReturnType<NativeComposeGenerationStore["loadCurrent"]>>,
    | "pending"
    | "beforeHooksPending"
    | "retainedStorage"
    | "storageWitnesses"
    | "storageWitnessesPending"
  >;
}): boolean {
  const { current, selected } = opts;
  return (
    selected.length === 0 &&
    (current.retainedStorage?.length ?? 0) === 0 &&
    (current.storageWitnesses?.length ?? 0) === 0 &&
    !current.storageWitnessesPending &&
    !current.beforeHooksPending &&
    current.pending === null
  );
}

function refuse(): never {
  throw new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message:
      "Native storage requires known enrolled content or an originally absent cold volume. Existing or interrupted storage is never enrolled or repaired automatically. Values omitted.",
  });
}

export function nativeComposeDocumentStorage(
  document: Document
): readonly Selection[] {
  if (!isRecord(document.volumes)) {
    return refuse();
  }
  return Object.entries(document.volumes).map(([storage, value]) => {
    if (!(isRecord(value) && typeof value.name === "string")) {
      return refuse();
    }
    return Object.freeze({ name: value.name, storage });
  });
}

export function nativeComposePlanStorage(opts: {
  readonly storage: unknown;
  readonly runtimeIdentity: string;
}): readonly Selection[] {
  if (opts.storage === undefined) {
    return [];
  }
  if (!isRecord(opts.storage)) {
    return refuse();
  }
  return Object.keys(opts.storage)
    .sort()
    .map((storage) =>
      Object.freeze({
        storage,
        name: nativeComposeStorageVolumeName({
          runtimeIdentity: opts.runtimeIdentity,
          storage,
        }),
      })
    );
}

async function volumeNames(signal: AbortSignal): Promise<readonly string[]> {
  const text = await createNativeComposeProbe({ signal })([
    "volume",
    "ls",
    "--format",
    "{{json .Name}}",
  ]);
  const names =
    text.trim() === ""
      ? []
      : text
          .trim()
          .split("\n")
          .map((line) => {
            const value: unknown = JSON.parse(line);
            return typeof value === "string" && VOLUME_NAME.test(value)
              ? value
              : refuse();
          });
  if (new Set(names).size !== names.length) {
    return refuse();
  }
  return names;
}

export type NativeComposeCommandStorageVerifyOptions = {
  /** Only when nothing but read-only checks ran since this lease's previous proof. */
  readonly adjacentProof?: true;
  /**
   * Wraps each enrolled volume's carrier proof (fresh carrier creation and its
   * witness verification), which its `HACK_NATIVE_STORAGE_TIMEOUT_MS` carrier
   * deadline bounds. The surrounding freshness checks and saved-state reads stay
   * outside it. A native `up`/`restart` start deadline passes its storage
   * exclusion here, so only bounded carrier time extends that deadline.
   */
  readonly excludeProof?: <T>(proof: () => Promise<T>) => Promise<T>;
};

/** Command admission owns no helper process. Each proof gets a fresh finite carrier;
 * only the original startup effect can publish Expected and consume cold enrollment. */
export async function prepareNativeComposeCommandStorage(opts: {
  readonly selectEngine?: () => Promise<NativeComposeEngine>;
  readonly store: NativeComposeGenerationStore;
  readonly mutation: NativeComposeMutation;
  readonly operation: "up" | "restart" | "run" | "exec";
  readonly selected: readonly Selection[];
  readonly signal: AbortSignal;
  readonly assertFresh?: () => Promise<void>;
  readonly ports?: Ports;
}) {
  const { store, mutation, operation, signal, assertFresh } = opts;
  const selected = opts.selected.map((value) =>
    Object.freeze({ name: value.name, storage: value.storage })
  );
  const engine = opts.ports?.engine ?? observeNativeComposeFileEngine;
  const createCarrier =
    opts.ports?.carrier ?? createNativeComposeDockerStorageXattrCarrier;
  const names = opts.ports?.volumeNames ?? volumeNames;
  const initial = await store.loadCurrent();
  if (
    initial.pending !== null ||
    initial.storageWitnessesPending ||
    initial.beforeHooksPending
  ) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  const history = [
    ...(initial.retainedStorage ?? []),
    ...(initial.generation
      ? nativeComposeDocumentStorage(
          await store.readGenerationDocument(initial.generation)
        )
      : []),
  ];
  const enrolled = initial.storageWitnesses ?? [];
  if (!(selected.length || history.length || enrolled.length)) {
    return null;
  }
  if (
    enrolled.some(
      (entry) => entry.state !== "enrolled" || entry.reference.version !== 3
    ) ||
    history.some(
      (volume) =>
        !enrolled.some(
          (entry) =>
            entry.name === volume.name && entry.storage === volume.storage
        )
    )
  ) {
    return refuse();
  }
  const selectedEngine = await opts.selectEngine?.();
  const engineId = await engine({ signal });
  selectedEngine?.assertId(engineId);
  // Each fresh carrier gets the named storage budget, never the start budget:
  // a short HACK_COMPOSE_STARTUP_TIMEOUT_MS must not starve helper proofs.
  const carrier = (): Promise<NativeComposeStorageXattrCarrier> =>
    createCarrier({
      store,
      authority: mutation.materialAuthority,
      engineId,
      signal,
      deadline: Date.now() + resolveNativeStorageTimeoutMs(),
      originalCommandRecords: true,
    });
  // Check the explicit dependency before any authored hook, intent or volume effect.
  await carrier();
  const newVolumes = selected.filter(
    (volume) =>
      !enrolled.some(
        (entry) =>
          entry.name === volume.name && entry.storage === volume.storage
      )
  );
  if (
    (operation === "exec" && (initial.stopped || newVolumes.length > 0)) ||
    (operation === "run" &&
      newVolumes.length > 0 &&
      initial.generation !== null)
  ) {
    return refuse();
  }
  const assertColdAbsent = async () => {
    if (newVolumes.length === 0) {
      return;
    }
    await assertFresh?.();
    await engine({ expected: engineId, signal });
    const observedNames = await names(signal);
    if (newVolumes.some((volume) => observedNames.includes(volume.name))) {
      return refuse();
    }
    await engine({ expected: engineId, signal });
    await assertFresh?.();
  };
  const verify = async (
    generation: NativeComposeGeneration,
    options: NativeComposeCommandStorageVerifyOptions = {}
  ) => {
    await assertFresh?.();
    const before = await store.loadCurrent();
    if (before.storageWitnessesPending) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
    const excludeProof =
      options.excludeProof ?? (<T>(proof: () => Promise<T>) => proof());
    for (const entry of before.storageWitnesses ?? []) {
      if (
        entry.state !== "enrolled" ||
        entry.reference.version !== 3 ||
        entry.engineId !== engineId
      ) {
        return refuse();
      }
      await excludeProof(async () =>
        verifyNativeComposeStorageXattrWitness({
          authority: mutation.materialAuthority,
          generation,
          engineId,
          reference: entry.reference,
          carrier: await carrier(),
          ...(options.adjacentProof === true
            ? { adjacentProof: true as const }
            : {}),
        })
      );
    }
    const after = await store.loadCurrent();
    if (
      after.storageWitnessesPending ||
      JSON.stringify(before.storageWitnesses) !==
        JSON.stringify(after.storageWitnesses)
    ) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
    await assertFresh?.();
  };
  await assertColdAbsent();
  if (initial.generation) {
    await verify(initial.generation);
  } else if (enrolled.length > 0) {
    return refuse();
  }
  return {
    effectWitnesses: Object.freeze({
      kind: "directory-xattr" as const,
      engineId,
      carrier,
    }),
    verify,
    async enroll(generation: NativeComposeGeneration, document: Document) {
      let stage: NativeComposeEffectRefusal["stage"] = "storage-selection";
      try {
        const actual = nativeComposeDocumentStorage(document);
        if (
          JSON.stringify(
            actual.slice().sort((a, b) => a.storage.localeCompare(b.storage))
          ) !==
          JSON.stringify(
            selected.slice().sort((a, b) => a.storage.localeCompare(b.storage))
          )
        ) {
          return refuse();
        }
        stage = "storage-cold-absence";
        await assertColdAbsent();
        if (operation === "exec") {
          return;
        }
        for (const volume of newVolumes) {
          stage = "storage-dependency";
          const enrollment = await prepareNativeComposeStorageXattrWitness({
            authority: mutation.materialAuthority,
            generation,
            engineId,
            volume,
            admission: "initial-create",
            assertAdmission: async () => {
              await assertFresh?.();
            },
            carrier: await carrier(),
          });
          await enrollNativeComposeStorageXattrWitness({ enrollment });
        }
        // A one-off run immediately verifies through its pre-spawn ownership
        // guard. Up and restart can arm other effects before that guard.
        if (operation !== "run") {
          stage = "storage-verify";
          // Warm enrollment (no new volume) performs only the read-only
          // selection compare and cold-absence check above, after the
          // effect-entry proof of this same generation under this lease. It
          // may reuse that proof; a receipt write since then changes the
          // material binding and forces a full proof. A new volume seeds and
          // always proves in full.
          await verify(
            generation,
            newVolumes.length === 0 ? { adjacentProof: true } : {}
          );
        }
      } catch (error) {
        retainNativeComposeEffectRefusal(error, {
          stage,
          reason: nativeComposeEffectReason(error),
        });
        throw error;
      }
    },
  };
}

export type NativeComposeCommandStorage = Awaited<
  ReturnType<typeof prepareNativeComposeCommandStorage>
>;

/** Saved exec does not publish a ready receipt. The opening check directly
 * follows command storage preparation under the same lease, with only read-only
 * source and ownership checks between, so it may reuse that adjacent proof. The
 * closing check after the process always performs a fresh proof and is
 * fail-closed: its refusal fails exec although the command already ran, and the
 * command's exit code is not returned (docs/reference/native-compose-commands.md).
 * Cancellation preserves its known exit and starts no late helper; every future
 * admission re-verifies content. */
export async function runNativeComposeStorageVerifiedExec(opts: {
  readonly signal: AbortSignal;
  readonly assertSaved: (
    options: NativeComposeCommandStorageVerifyOptions
  ) => Promise<void>;
  readonly run: () => Promise<number>;
}): Promise<number> {
  const { signal, assertSaved, run } = opts;
  await assertSaved({ adjacentProof: true });
  const code = await run();
  if (!signal.aborted) {
    await assertSaved({});
  }
  return code;
}

/** Saved down+recover only, after known compute absence. Reconciles only a
 * complete removed readonly original attempt. No effect replay or data removal. */
export async function reconcileNativeComposeCommandStorage(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly mutation: NativeComposeMutation;
  readonly generation: NativeComposeGeneration;
  readonly signal: AbortSignal;
}): Promise<void> {
  const current = await opts.store.loadCurrent();
  if (!current.storageWitnessesPending) {
    return;
  }
  const candidates = (current.storageWitnesses ?? []).filter(
    (state) => state.state === "enrolled" && state.reference.version === 3
  );
  if (candidates.length === 0) {
    return;
  }
  const engineId = await observeNativeComposeFileEngine({
    signal: opts.signal,
  });
  const deadline = Date.now() + resolveNativeStorageTimeoutMs();
  for (const state of candidates) {
    if (state.state !== "enrolled" || state.reference.version !== 3) {
      continue;
    }
    // A completed sibling journal is skipped without weakening the selected unknown one.
    const { nativeComposeStorageCarriersPending } = await import(
      "./native-compose-storage-carrier-journal.ts"
    );
    if (
      !(await nativeComposeStorageCarriersPending({
        identity: opts.store.identity,
        states: [state],
      }))
    ) {
      continue;
    }
    await reconcileNativeComposeStorageWitnessCarrier({
      ...opts,
      authority: opts.mutation.materialAuthority,
      engineId,
      reference: state.reference,
      deadline,
    });
  }
}

type SeedPorts = Ports & {
  /** Container IDs carrying this instance's Compose project label. */
  readonly workloads: (opts: {
    readonly composeProject: string;
    readonly signal: AbortSignal;
  }) => Promise<readonly string[]>;
};

async function projectContainers(opts: {
  readonly composeProject: string;
  readonly signal: AbortSignal;
}): Promise<readonly string[]> {
  const text = await createNativeComposeProbe({ signal: opts.signal })([
    "container",
    "ls",
    "-a",
    "--no-trunc",
    "--filter",
    `label=com.docker.compose.project=${opts.composeProject}`,
    "--format",
    "{{json .ID}}",
  ]);
  return text.trim() === "" ? [] : text.trim().split("\n");
}

/** One target of a seed. `resume` means it was enrolled by an interrupted
 * attempt of this same seed and was emptied before this fill. */
export type NativeComposeSeedTarget = {
  readonly name: string;
  readonly storage: string;
  readonly resume: boolean;
};

/**
 * Seed a first generation's storage without starting any workload (HACK-2905).
 *
 * The generation's every declared volume is created and witness-enrolled
 * exactly as a fresh native volume is: the same cold-absence check, the same
 * `initial-create` admission and the same Docker provision. `fill` then copies
 * data into each enrolled target, and the existing full re-proof runs on every
 * target before the receipt commits the generation current and stopped.
 *
 * The receipt's pending operation is `seed` throughout. Seed has no workload
 * ("effect") authority, and while it is pending every other operation refuses,
 * including `down --recover`, so an enrolled target that may hold a partial
 * copy is never mounted by a workload and never committed by another path.
 *
 * A crash leaves the pending seed. Running the seed again with the same
 * generation resumes it: each already enrolled target is re-proved, emptied
 * through `empty`, and filled again; a target never enrolled follows the fresh
 * path. A seed whose enrollment outcome is unknown (an Expected witness or an
 * unsettled helper journal) refuses to resume; only
 * `abandonNativeComposeUnusedSeed` can then end it.
 */
export async function seedNativeComposeCommandStorage(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly mutation: NativeComposeMutation;
  readonly generation: NativeComposeGeneration;
  readonly signal: AbortSignal;
  readonly assertFresh: () => Promise<void>;
  /** Fill one enrolled, empty target; resolve only after the copy is verified. */
  readonly fill: (target: NativeComposeSeedTarget) => Promise<void>;
  /** Remove every entry below an enrolled target's root; the root and its
   * witness marker stay. Called only when resuming an interrupted seed. */
  readonly empty: (target: NativeComposeSeedTarget) => Promise<void>;
  readonly ports?: SeedPorts;
}): Promise<"complete" | "uncertain"> {
  const { store, mutation, generation, signal, assertFresh } = opts;
  const engine = opts.ports?.engine ?? observeNativeComposeFileEngine;
  const createCarrier =
    opts.ports?.carrier ?? createNativeComposeDockerStorageXattrCarrier;
  const names = opts.ports?.volumeNames ?? volumeNames;
  const workloads = opts.ports?.workloads ?? projectContainers;
  const initial = await store.loadCurrent();
  const resume = initial.pending?.operation === "seed";
  if (
    initial.generation !== null ||
    initial.beforeHooksPending ||
    (initial.pending !== null && !resume) ||
    (resume && initial.pending?.generationId !== generation.generationId)
  ) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  if (initial.storageWitnessesPending) {
    throw new HackCliError({
      code: "E_RECOVERY_REQUIRED",
      message:
        "An interrupted storage seed left a volume whose enrollment is unknown. Abandon the unused seed, then seed again. Values omitted.",
    });
  }
  const document = await store.readGenerationDocument(generation);
  const selected = nativeComposeDocumentStorage(document);
  const enrolled = initial.storageWitnesses ?? [];
  if (
    selected.length === 0 ||
    selected.some(
      (volume) =>
        volume.name !==
        nativeComposeStorageVolumeName({
          runtimeIdentity: store.identity.composeProject,
          storage: volume.storage,
        })
    ) ||
    (!resume &&
      (enrolled.length > 0 || (initial.retainedStorage?.length ?? 0) > 0)) ||
    enrolled.some(
      (entry) =>
        entry.state !== "enrolled" ||
        entry.reference.version !== 3 ||
        entry.admission !== "initial-create" ||
        entry.generationId !== generation.generationId ||
        !selected.some(
          (volume) =>
            volume.name === entry.name && volume.storage === entry.storage
        )
    )
  ) {
    return refuse();
  }
  const engineId = await engine({ signal });
  const carrier = (): Promise<NativeComposeStorageXattrCarrier> =>
    createCarrier({
      store,
      authority: mutation.materialAuthority,
      engineId,
      signal,
      deadline: Date.now() + resolveNativeStorageTimeoutMs(),
      originalCommandRecords: true,
    });
  // The pinned helper dependency is checked before any intent or volume.
  await carrier();
  const assertNoWorkload = async () => {
    await engine({ expected: engineId, signal });
    const found = await workloads({
      composeProject: store.identity.composeProject,
      signal,
    });
    if (found.length > 0) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_STATE");
    }
  };
  const assertAbsent = async (volume: Selection) => {
    await assertFresh();
    await engine({ expected: engineId, signal });
    if ((await names(signal)).includes(volume.name)) {
      return refuse();
    }
    await engine({ expected: engineId, signal });
    await assertFresh();
  };
  if (!resume) {
    for (const volume of selected) {
      await assertAbsent(volume);
    }
  }
  const proveAll = async () => {
    const current = await store.loadCurrent();
    if (current.storageWitnessesPending) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
    const witnesses = current.storageWitnesses ?? [];
    if (
      witnesses.length !== selected.length ||
      witnesses.some(
        (entry) =>
          entry.state !== "enrolled" ||
          entry.reference.version !== 3 ||
          entry.engineId !== engineId
      )
    ) {
      return refuse();
    }
    for (const entry of witnesses) {
      if (entry.state !== "enrolled") {
        return refuse();
      }
      await verifyNativeComposeStorageXattrWitness({
        authority: mutation.materialAuthority,
        generation,
        engineId,
        reference: entry.reference,
        carrier: await carrier(),
      });
    }
  };
  const result = await mutation.runEffect({
    generation,
    operation: "seed",
    ...(resume ? { recoverPending: true } : {}),
    assertFresh,
    assertOwned: assertNoWorkload,
    storageWitnesses: { kind: "directory-xattr", engineId, carrier },
    effect: async () => {
      let stage: NativeComposeEffectRefusal["stage"] = "storage-selection";
      try {
        for (const volume of selected) {
          const existing = enrolled.find(
            (entry) =>
              entry.name === volume.name && entry.storage === volume.storage
          );
          const target = Object.freeze({ ...volume, resume: !!existing });
          if (existing) {
            // Effect entry re-proved this target's marker; its content may be
            // a partial copy, so it is emptied before any fill.
            stage = "storage-seed";
            await opts.empty(target);
          } else {
            stage = "storage-cold-absence";
            await assertAbsent(volume);
            stage = "storage-dependency";
            const enrollment = await prepareNativeComposeStorageXattrWitness({
              authority: mutation.materialAuthority,
              generation,
              engineId,
              volume,
              admission: "initial-create",
              assertAdmission: assertFresh,
              carrier: await carrier(),
            });
            await enrollNativeComposeStorageXattrWitness({ enrollment });
          }
          stage = "storage-seed";
          await assertNoWorkload();
          await opts.fill(target);
          await assertNoWorkload();
        }
        // The fill ran with write access to the target roots. Re-prove every
        // marker before the receipt can name this generation current.
        stage = "storage-verify";
        await proveAll();
        return { value: undefined, outcome: "complete" as const };
      } catch (error) {
        retainNativeComposeEffectRefusal(error, {
          stage,
          reason: nativeComposeEffectReason(error),
        });
        throw error;
      }
    },
  });
  return result.outcome;
}

/** Engine side of abandoning an unused seed: see
 * `NativeComposeMutation.abandonUnusedSeed`. */
export type NativeComposeUnusedSeedRemoval = (input: {
  readonly identity: NativeComposeGenerationStore["identity"];
  readonly generation: NativeComposeGeneration;
  readonly targets: readonly {
    readonly name: string;
    readonly storage: string;
    /** Engine birth of an enrolled target; null while enrollment was unknown. */
    readonly createdAt: string | null;
  }[];
  readonly signal: AbortSignal;
}) => Promise<void>;

/**
 * Remove only the volumes an uncommitted seed provisioned and return the
 * instance to its fresh state (HACK-2905). The store proves from its journal
 * that the seed never committed and that no other operation ran since it
 * began; `remove` proves on the engine that each present target carries this
 * seed's private provision record and that no container references it.
 * Originals and every other volume are never selected. Rerunning after a
 * crash is safe: an already removed target is absent.
 */
export async function abandonNativeComposeUnusedSeed(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly mutation: NativeComposeMutation;
  readonly signal: AbortSignal;
  readonly assertFresh: () => Promise<void>;
  readonly remove: NativeComposeUnusedSeedRemoval;
}): Promise<void> {
  const { store, mutation, signal } = opts;
  await mutation.abandonUnusedSeed({
    assertFresh: opts.assertFresh,
    remove: async ({ generation, targets }) =>
      await opts.remove({
        identity: store.identity,
        generation,
        targets: targets.map((entry) =>
          Object.freeze({
            name: entry.name,
            storage: entry.storage,
            createdAt:
              entry.state === "enrolled"
                ? entry.reference.volume.createdAt
                : null,
          })
        ),
        signal,
      }),
  });
}
