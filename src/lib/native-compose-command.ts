import { randomBytes, randomUUID } from "node:crypto";
import { realpath } from "node:fs/promises";
import { join, resolve } from "node:path";
import type { LogOutputFormat } from "../backends/log-backend.ts";
import { loadNativeAuthoredProjectRun } from "../backends/native-authored-project-run.ts";
import { NATIVE_RUN_EMPTY_SELECTION_REFUSAL } from "../backends/native-project-one-off.ts";
import {
  loadNativeStartupRun,
  nativeProjectStartupPending,
} from "../backends/native-project-run.ts";
import { resolveNativeRuntimeSelection } from "../backends/native-runtime-client.ts";
import { nativeRuntimeFirstRun } from "../backends/native-runtime-setup-state.ts";
import type { RuntimeBaseOptions } from "../backends/runtime-backend.ts";
import { CliUsageError } from "../cli/command.ts";
import { resolveRequestedEnvName } from "../cli/env-selection.ts";
import { psServiceState, renderPs } from "../ui/ps-output.ts";
import {
  writeStartBlocker,
  writeUpHookBlocker,
} from "../ui/start-refusal-output.ts";
import type { AutostartGlobalView } from "./autostart-view.ts";
import {
  emitCliResult,
  errorResult,
  HackCliError,
  okResult,
} from "./cli-result.ts";
import {
  createNativeComposeWorkloadPhases,
  DEFAULT_COMPOSE_IMAGE_TIMEOUT_MS,
  type NativeComposeWorkloadPhases,
  resolveComposeImageTimeoutMs,
  resolveComposeStartupTimeoutMs,
  resolveNativeStorageTimeoutMs,
  runNativeComposeWorkloadPhases,
} from "./compose-startup-budget.ts";
import {
  createProjectDockerExec,
  dockerDaemonIdentityFingerprint,
  dockerEngineSelectionFingerprint,
} from "./docker-helper-environment.ts";
import {
  type AdmittedDockerDaemon,
  assertDockerLaunchEngine,
  checkDockerLaunchIdentity,
} from "./docker-launch-identity.ts";
import { isRecord } from "./guards.ts";
import { warnLocalDirectoriesNotApplied } from "./local-directories-project.ts";
import { tryNativeAuthoredCommand } from "./native-authored-command.ts";
import { nativeComposeRuntimeMetadataSelection } from "./native-authored-runtime-metadata.ts";
import { tryLegacyComposeAdoptedCommand } from "./native-compose-adoption-command.ts";
import {
  assertNativeComposeAfterInputsUnchanged,
  prepareNativeComposeAfterHooks,
} from "./native-compose-after-hooks.ts";
import {
  assertNativeComposeBuildExecution,
  buildNativeComposeImages,
  NativeComposeBuildError,
  type NativeComposeBuildIntent,
  planNativeComposeBuilds,
  prepareNativeComposeBuildExecution,
} from "./native-compose-build.ts";
import {
  type NativeComposeCommandStorage,
  type NativeComposeCommandStorageVerifyOptions,
  nativeComposePlanStorage,
  nativeComposeSavedExecUsesReadLease,
  prepareNativeComposeCommandStorage,
  reconcileNativeComposeCommandStorage,
  runNativeComposeStorageVerifiedExec,
  nativeComposeDocumentStorage as volumeSelections,
} from "./native-compose-command-storage.ts";
import {
  nativeComposeCompletedOneoff,
  nativeComposeOnFailureServices,
  nativeComposeRunDependenciesReady,
  nativeComposeStartupJobFailed,
  nativeComposeWorkloadsReady as ready,
} from "./native-compose-completion.ts";
import {
  bindNativeComposeDownHooks,
  prepareNativeComposeDownHooks,
  readNativeComposeDownHookBinding,
} from "./native-compose-down-hooks.ts";
import {
  type NativeComposeEffectRefusal,
  nativeComposeEffectReason,
  nativeComposeEffectRefusal,
  retainNativeComposeEffectRefusal,
} from "./native-compose-effect-diagnostics.ts";
import {
  assertNativeComposeFileRunSupported,
  assertNativeComposeSavedFileEngines,
  type NativeComposeCommandFiles,
  nativeComposeSavedFilesPresent,
  prepareNativeComposeCommandFiles,
  prepareNativeComposeSavedFileStop,
  retireNativeComposeSavedFiles,
  runNativeComposeOwnedFileChild,
} from "./native-compose-file-command.ts";
import {
  expectedNativeComposeProject,
  type NativeComposeGeneration,
  NativeComposeGenerationError,
  type NativeComposeGenerationStore,
  type NativeComposeMutation,
  type NativeComposeReservation,
  type NativeComposeRunProjection,
  openNativeComposeGenerationStore,
  readNativeComposeNetworkTopology,
} from "./native-compose-generation.ts";
import {
  NativeComposeHostHookError,
  selectNativeComposeAfterHooks,
  selectNativeComposeBeforeHooks,
  selectNativeComposeDownHooks,
} from "./native-compose-host-contract.ts";
import {
  assertNativeComposeBeforeHookBindings,
  runNativeComposeBeforeHooks,
} from "./native-compose-host-hooks.ts";
import {
  acquireNativeComposeFilePlanningInputs,
  type NativeComposeExecutionInputs,
} from "./native-compose-inputs.ts";
import {
  NativeComposeNetworkError,
  type NativeComposeNetworks,
  prepareNativeComposeNetworks,
} from "./native-compose-networks.ts";
import {
  assertNativeComposeOwned,
  mergeNativeComposeNetworkPolicies,
  NativeComposeOwnershipError,
  type NativeComposeOwnershipObservation,
  type NativeComposeOwnershipOptions,
  nativeComposePreSpawnOwnershipTimeoutMs,
  nativeComposeStopChildReserveMs,
  nativeComposeStopOwnershipTimeoutMs,
  observeSavedNativeComposeOwned,
  waitForNativeComposeNetworkMembers,
  waitNativeComposeStartupOwned,
} from "./native-compose-ownership.ts";
import {
  measureNativeComposePhase,
  withNativeComposePhaseTrace,
} from "./native-compose-phase-trace.ts";
import { NativeComposeProxyAccessError } from "./native-compose-proxy-routes.ts";
import {
  type NativeComposeReadTimeout,
  reportNativeComposeReadRetry,
} from "./native-compose-read-timeout.ts";
import {
  assertNativeComposeSupported,
  NativeComposeRenderError,
  renderNativeCompose,
} from "./native-compose-renderer.ts";
import {
  mergeNativeComposeRetainedVolumes,
  type NativeComposeRetainedVolume,
  selectNativeComposeVolumePolicies,
} from "./native-compose-retained-storage.ts";
import { NativeComposeRouteClaimError } from "./native-compose-route-claims.ts";
import {
  type NativeComposeRoutingOwner,
  type NativeComposeSavedRunRouting,
  prepareNativeComposeRouteOwner,
  prepareNativeComposeSavedRunRouting,
  readNativeComposeRouteMetadata,
  releaseNativeComposeSavedRoutes,
  verifyNativeComposeSavedRoutesAbsent,
} from "./native-compose-route-owner.ts";
import { NativeComposeRoutingError } from "./native-compose-routing.ts";
import {
  assertNativeComposeOneOffUnexposed,
  nativeComposeRunContainerIdentity,
  nativeComposeRunSourceMatches,
} from "./native-compose-run-projection.ts";
import {
  requireNativeComposeBackend,
  selectNativeComposeProject,
} from "./native-compose-selection.ts";
import { NativeConfigCompilerError } from "./native-config-compiler.ts";
import { isNativeDetachedOwnerProcess } from "./native-detached-up.ts";
import { renderNativeEnvironmentNameError } from "./native-environment-name-error.ts";
import { nativeFilePlanningRequired } from "./native-file-plan-protocol.ts";
import { installedNativeAvailable } from "./native-runtime-availability.ts";
import { warnNativeSettingsNotApplied } from "./native-settings-not-applied.ts";
import {
  canPrintStartSelection,
  scopedHackCommand,
} from "./printed-shell-command.ts";
import { inspectProjectInputsAtRoot } from "./project-input-selection.ts";
import { enforceProjectPrerequisites } from "./project-prerequisites.ts";
import {
  confirmProjectRuntimeLaunchDaemon,
  markProjectRuntimeLaunchPostEffectUnconfirmed,
  markProjectRuntimeLaunchUnverified,
  type ProjectRuntimeStateEntry,
  readProjectRuntimeStateEntry,
  removeProjectRuntimeStateEntry,
  restoreUndispatchedRuntimeLaunch,
  stageProjectRuntimeLaunch,
} from "./project-runtime-state.ts";
import { readProjectSettings } from "./project-settings.ts";
import type { serializeProjectAutostart } from "./project-views.ts";
import {
  activeRuntimeEngine,
  type EngineSelection,
  type EngineSelectionReason,
  runWithEffectiveRuntimeEngine,
} from "./runtime-engine.ts";
import {
  decideNativeRefusalFallback,
  formatDockerUnreachableRefusal,
  isDockerComposeReachable,
  isPrestartNativeProjectUnsupported,
} from "./runtime-engine-fallback.ts";
import { run } from "./shell.ts";

type Operation = "up" | "restart" | "down" | "ps" | "logs" | "exec" | "run";
export type NativeComposeCommandOptions = {
  /** Set by the service view; status callers omit it. */
  readonly psWide?: boolean;
  /** Add machine policy only for status callers; ordinary ps keeps its existing shape. */
  readonly statusMetadata?: () => Promise<
    EngineSelection & {
      readonly provider: string | null;
      readonly autostart: ReturnType<typeof serializeProjectAutostart>;
      readonly autostart_global: AutostartGlobalView;
    }
  >;
  readonly cwd: string;
  readonly path?: string;
  readonly project?: string;
  readonly operation: Operation;
  readonly instance?: string;
  readonly profiles?: readonly string[];
  readonly overlay?: string | null;
  readonly json?: boolean;
  readonly detach?: boolean;
  readonly recover?: boolean;
  readonly services?: readonly string[];
  readonly service?: string;
  readonly command?: readonly string[];
  readonly workdir?: string;
  readonly follow?: boolean;
  readonly tail?: number;
  readonly since?: string;
  readonly timestamps?: boolean;
  readonly logFormat?: LogOutputFormat;
  readonly unsupportedOptions?: boolean;
  /**
   * A usage refusal the legacy Compose path raises right after project
   * selection (for example restart --wait). On the Compose backend the
   * authored path raises it at the same point, before prerequisites.
   */
  readonly composeUsageRefusal?: string;
};

type PrivateDocument = Readonly<Record<string, unknown>>;
function invalid(): never {
  throw new HackCliError({
    code: "E_CONFIG_INVALID",
    message: "The saved native Compose selection is invalid; values omitted.",
  });
}
function serviceMap(document: PrivateDocument): Record<string, unknown> {
  return isRecord(document.services) ? document.services : invalid();
}
async function savedRouteDocuments(store: NativeComposeGenerationStore) {
  const state = await store.loadCurrent();
  const pending = await store.loadPending();
  const generations = [state.generation, pending].filter(
    (value): value is NativeComposeGeneration => value !== null
  );
  return await Promise.all(
    generations.map(async (generation) => ({
      generation,
      generationId: generation.generationId,
      document: await store.readGenerationDocument(generation),
    }))
  );
}

function refuseRoutedRun(): never {
  throw new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message:
      "Routed native Compose run requires an already-ready saved instance. Run up first; no hook or engine operation ran.",
  });
}
function assertRoutedRunAvailable(
  options: NativeComposeCommandOptions,
  current: Awaited<ReturnType<NativeComposeGenerationStore["loadCurrent"]>>,
  previous: Awaited<ReturnType<typeof savedRouteDocuments>>,
  selected: boolean
): void {
  const retained = previous.some(
    (saved) => readNativeComposeRouteMetadata(saved) !== null
  );
  if (
    options.operation === "run" &&
    (selected || retained) &&
    (current.stopped || current.generation === null || !retained)
  ) {
    refuseRoutedRun();
  }
}

function retainedStorageCapture() {
  let storage: readonly NativeComposeRetainedVolume[] | null = null;
  return {
    captureStorage: () => storage ?? invalid(),
    observeStorage(observed: NativeComposeOwnershipObservation) {
      try {
        storage = mergeNativeComposeRetainedVolumes({
          retained: storage ?? [],
          observed: observed.volumes,
        });
      } catch {
        return invalid();
      }
    },
  };
}

function routedRunEffectOwnership(opts: {
  readonly selection: NativeComposeOwnershipOptions;
  readonly generation: NativeComposeGeneration;
  readonly document: PrivateDocument;
  readonly service: string;
  readonly routing: NativeComposeSavedRunRouting;
}) {
  let before: string | null = null;
  const storage = retainedStorageCapture();
  return {
    ...storage,
    assertOwned: async () => {
      const observed = await assertNativeComposeOwned(opts.selection);
      storage.observeStorage(observed);
      if (
        !(
          ready(opts.document, observed, opts.generation) &&
          nativeComposeRunDependenciesReady(
            opts.document,
            observed,
            opts.generation,
            opts.service
          )
        )
      ) {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message:
            "The routed native instance or run dependencies are not ready; values omitted.",
        });
      }
      const identity = nativeComposeRunContainerIdentity(observed);
      if (before !== null && before !== identity) {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message:
            "Retained native containers changed during the one-off command; values omitted.",
        });
      }
      before = identity;
      await opts.routing.assertContinuity({
        deadline: Date.now() + resolveComposeStartupTimeoutMs(),
      });
    },
  };
}

/**
 * Active selection contains only proposed bridges after preserving every prior
 * physical policy. Generation finalization rechecks that exact inventory before
 * and after route completion; extra old networks cannot be forgotten.
 * Released old hostnames may now have a new owner.
 */
function preparedEffectOwnership(opts: {
  readonly selection: NativeComposeOwnershipOptions;
  readonly routing: NativeComposeRoutingOwner | null;
  readonly afterReadiness?: () => Promise<void>;
  readonly assertFiles?: () => Promise<void>;
  readonly assertFilesAfterCompletion?: () => Promise<void>;
  readonly retireFiles?: () => Promise<void>;
  readonly onObserved?: (observed: NativeComposeOwnershipObservation) => void;
}) {
  let completed = false;
  const storage = retainedStorageCapture();
  return {
    ...storage,
    assertOwned: async () => {
      const observed = await waitForNativeComposeNetworkMembers({
        read: () => assertNativeComposeOwned(opts.selection),
        signal: opts.selection.signal,
      });
      storage.observeStorage(observed);
      opts.onObserved?.(observed);
      if (completed) {
        await opts.assertFilesAfterCompletion?.();
      } else {
        await opts.assertFiles?.();
      }
      if (!completed) {
        await opts.routing?.assertBeforeEffects();
      }
    },
    ...(opts.routing || opts.afterReadiness || opts.retireFiles
      ? {
          beforeComplete: async () => {
            await opts.afterReadiness?.();
            await opts.retireFiles?.();
            await opts.routing?.complete({
              deadline: Date.now() + resolveComposeStartupTimeoutMs(),
            });
            completed = true;
          },
        }
      : {}),
  };
}

/** Only a verified private document may select engine resources. */
async function ownershipSelection(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly generation: NativeComposeGeneration;
  readonly document: PrivateDocument;
  readonly signal: AbortSignal;
  readonly operation: Operation;
  readonly recover?: boolean;
}): Promise<NativeComposeOwnershipOptions> {
  const state = await opts.store.loadCurrent();
  const pending = await opts.store.loadPending();
  const generations = [opts.generation, state.generation, pending].filter(
    (value): value is NativeComposeGeneration => value !== null
  );
  const documents = [{ document: opts.document, generation: opts.generation }];
  const loaded = new Set([opts.generation.generationId]);
  for (const generation of generations) {
    if (!loaded.has(generation.generationId)) {
      documents.push({
        document: await opts.store.readGenerationDocument(generation),
        generation,
      });
      loaded.add(generation.generationId);
    }
  }
  const services = new Set<string>();
  const legacyStorage =
    state.retainedStorage === null && state.generation
      ? new Set(
          volumeSelections(
            await opts.store.readGenerationDocument(state.generation)
          ).map((volume) => volume.name)
        )
      : new Set<string>();
  const topologies = documents
    .filter(
      ({ generation }) =>
        !(
          state.stopped &&
          generation.generationId === state.generation?.generationId &&
          generation.generationId !== opts.generation.generationId
        )
    )
    .map(({ document, generation }) => ({
      document,
      generation,
      topology: readNativeComposeNetworkTopology(document, opts.store.identity),
    }));
  const proposed = topologies.find(
    ({ generation }) => generation.generationId === opts.generation.generationId
  );
  if (!proposed) {
    return invalid();
  }
  const expectedNetworks = mergeNativeComposeNetworkPolicies({
    proposed: proposed.topology.networks,
    retained: topologies
      .filter((value) => value !== proposed)
      .map((value) => value.topology.networks),
    retiring: opts.operation === "down",
  });
  const expectedWorkloadNetworks = topologies.flatMap(
    ({ document, generation, topology }) => {
      const routing = readNativeComposeRouteMetadata({
        document,
        generationId: generation.generationId,
      });
      return topology.workloads.map((workload) => ({
        generationId: generation.generationId,
        service: workload.service,
        networks: workload.networks.map((attachment) => {
          if (attachment.external && !routing) {
            return invalid();
          }
          return {
            name: attachment.name,
            aliases: attachment.aliases,
            ...(attachment.external
              ? { externalId: routing?.binding.networkId }
              : {}),
          };
        }),
      }));
    }
  );
  for (const { document } of documents) {
    for (const name of Object.keys(serviceMap(document))) {
      services.add(name);
    }
  }
  const expectedVolumes = selectNativeComposeVolumePolicies({
    declared: documents.flatMap(({ document }) => volumeSelections(document)),
    retained: state.retainedStorage ?? [],
    legacyNames: legacyStorage,
  });
  return {
    composeProject: opts.store.identity.composeProject,
    runtimeIdentity: opts.store.identity.composeProject,
    ownerToken: opts.store.identity.ownerToken,
    generationIds: [...new Set(generations.map((value) => value.generationId))],
    expectedServices: [...services],
    expectedVolumes,
    expectedNetworks,
    expectedWorkloadNetworks,
    ...(opts.operation === "down" && opts.recover
      ? { recovery: "down" as const }
      : {}),
    ...(opts.operation === "down"
      ? {
          timeoutMs: nativeComposeStopOwnershipTimeoutMs(
            resolveComposeStartupTimeoutMs()
          ),
        }
      : {}),
    signal: opts.signal,
  };
}

function runtimeOptions(
  generation: NativeComposeGeneration
): RuntimeBaseOptions {
  return {
    composeFiles: [generation.composeFile],
    composeProject: generation.identity.composeProject,
    profiles: generation.profiles,
    cwd: generation.identity.checkoutRoot,
    env: {
      COMPOSE_DISABLE_ENV_FILE: "1",
      COMPOSE_ENV_FILES: "",
      COMPOSE_PROFILES: generation.profiles.join(","),
      COMPOSE_REMOVE_ORPHANS: "0",
    },
  };
}
function composeArgs(
  generation: NativeComposeGeneration,
  projection?: NativeComposeRunProjection
): string[] {
  return [
    "docker",
    "compose",
    "-p",
    generation.identity.composeProject,
    "-f",
    projection?.composeFile ?? generation.composeFile,
    ...generation.profiles.flatMap((profile) => ["--profile", profile]),
  ];
}

async function waitReady(opts: {
  readonly document: PrivateDocument;
  readonly ownership: NativeComposeOwnershipOptions;
  readonly deadline: number;
  readonly generation: NativeComposeGeneration;
  readonly observeStorage: (
    observed: NativeComposeOwnershipObservation
  ) => void;
}): Promise<NativeComposeOwnershipObservation | null> {
  let retried: NativeComposeReadTimeout | undefined;
  try {
    return await waitNativeComposeStartupOwned({
      ownership: opts.ownership,
      restartingServices: nativeComposeOnFailureServices(opts.document),
      deadline: opts.deadline,
      observed: opts.observeStorage,
      onReadRetry: (timeout) => {
        retried = timeout;
      },
      settleNetworkMembers: true,
      ready: (state) => ready(opts.document, state, opts.generation),
      failed: (state) =>
        nativeComposeStartupJobFailed(opts.document, state, opts.generation),
    });
  } finally {
    if (retried) {
      // Report after the wait so writing diagnostics cannot consume retry time.
      reportNativeComposeReadRetry(retried);
    }
  }
}
function requireService(
  document: PrivateDocument,
  name: string | undefined
): string {
  if (!(name && Object.hasOwn(serviceMap(document), name))) {
    throw new HackCliError({
      code: "E_SERVICE_NOT_FOUND",
      message:
        "The selected workload is not in the saved native Compose generation.",
    });
  }
  return name;
}

function assertRunNetworkSupported(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly document: PrivateDocument;
  readonly identity: NativeComposeGenerationStore["identity"];
}): void {
  if (opts.options.operation !== "run") {
    return;
  }
  const service = requireService(opts.document, opts.options.service);
  const topology = readNativeComposeNetworkTopology(
    opts.document,
    opts.identity
  );
  if (
    topology.workloads
      .find((workload) => workload.service === service)
      ?.networks.some(
        (network) => !network.external && network.logicalName !== "default"
      )
  ) {
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: RUN_CUSTOM_NETWORK_UNSUPPORTED,
    });
  }
}

const RUN_CUSTOM_NETWORK_UNSUPPORTED =
  "Native Compose run with custom networks requires qualified one-off attachment behavior. Use up or restart for this project; no engine operation ran. Values omitted.";

/** The plan-level one-off refusal precedes every engine probe, including the storage
 * dependency check; the saved-document check keeps refusing after rendering. */
function assertRunNetworkPlanSupported(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly plan: Readonly<Record<string, unknown>>;
}): void {
  const service = opts.options.service;
  if (opts.options.operation !== "run" || !service) {
    return;
  }
  const workloads: Record<string, Readonly<Record<string, unknown>>> = {};
  for (const group of [opts.plan.services, opts.plan.jobs]) {
    if (isRecord(group)) {
      for (const [name, workload] of Object.entries(group)) {
        if (isRecord(workload)) {
          workloads[name] = workload;
        }
      }
    }
  }
  if (!Object.hasOwn(workloads, service)) {
    return;
  }
  let networks: NativeComposeNetworks;
  try {
    networks = prepareNativeComposeNetworks({
      plan: opts.plan,
      workloads,
      runtimeIdentity: "native-preflight",
      labels: {},
    });
  } catch (error: unknown) {
    if (error instanceof NativeComposeNetworkError) {
      // The renderer owns authored network refusals; it runs before any engine probe too.
      return;
    }
    throw error;
  }
  const attachments = networks.workloads[service];
  if (
    attachments &&
    Object.keys(attachments).some(
      (name) => name !== "default" && name !== "ingress"
    )
  ) {
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: RUN_CUSTOM_NETWORK_UNSUPPORTED,
    });
  }
}

/** Saved bridge policies meet the authored plan before any engine probe; the verified
 * document selection repeats the same merge after rendering. */
function assertNetworkPolicyPlanTransition(opts: {
  readonly plan: Readonly<Record<string, unknown>>;
  readonly identity: NativeComposeGenerationStore["identity"];
  readonly previous: SavedRouteDocuments;
}): void {
  if (opts.previous.length === 0) {
    return;
  }
  const workloads: Record<string, Readonly<Record<string, unknown>>> = {};
  for (const group of [opts.plan.services, opts.plan.jobs]) {
    if (isRecord(group)) {
      for (const [name, workload] of Object.entries(group)) {
        if (isRecord(workload)) {
          workloads[name] = workload;
        }
      }
    }
  }
  let networks: NativeComposeNetworks;
  try {
    networks = prepareNativeComposeNetworks({
      plan: opts.plan,
      workloads,
      runtimeIdentity: opts.identity.composeProject,
      labels: {},
    });
  } catch (error: unknown) {
    if (error instanceof NativeComposeNetworkError) {
      // The renderer owns authored network refusals; it runs before any engine probe too.
      return;
    }
    throw error;
  }
  mergeNativeComposeNetworkPolicies({
    proposed: Object.values(networks.definitions).map((definition) => ({
      name: definition.name,
      driver: "bridge" as const,
      internal: definition.internal ?? false,
    })),
    retained: opts.previous.map(
      ({ document }) =>
        readNativeComposeNetworkTopology(document, opts.identity).networks
    ),
    retiring: false,
  });
}

async function runSavedProcess(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly generation: NativeComposeGeneration;
  readonly document: PrivateDocument;
  readonly base: RuntimeBaseOptions;
  readonly signal: AbortSignal;
}) {
  const { options, generation, document, base } = opts;
  if (options.operation === "exec") {
    return await run(
      [
        ...composeArgs(generation),
        "exec",
        ...(process.stdin.isTTY === true && process.stdout.isTTY === true
          ? []
          : ["-T"]),
        ...(options.workdir ? ["-w", options.workdir] : []),
        requireService(document, options.service),
        ...(options.command ?? []),
      ],
      {
        cwd: base.cwd,
        env: base.env,
        stdin: "inherit",
        forwardSignals: true,
        signal: opts.signal,
      }
    );
  }
  if (options.service) {
    requireService(document, options.service);
  }
  return await run(
    [
      ...composeArgs(generation),
      "logs",
      ...((options.follow ?? true) ? ["--follow"] : []),
      "--tail",
      String(options.tail ?? 200),
      "--timestamps",
      "--no-color",
      ...(options.service ? [options.service] : []),
    ],
    {
      cwd: base.cwd,
      env: base.env,
      stdin: "ignore",
      forwardSignals: true,
      ...((options.follow ?? true) ? {} : { timeoutMs: 15_000 }),
    }
  );
}

function nativeComposePsAddresses(input: {
  readonly document: PrivateDocument;
  readonly generationId: string;
}): ReadonlyMap<string, readonly string[]> {
  const addresses = new Map<string, readonly string[]>();
  const routing = readNativeComposeRouteMetadata(input);
  for (const route of routing?.routes ?? []) {
    addresses.set(route.service, [
      ...new Set([...(addresses.get(route.service) ?? []), ...route.origins]),
    ]);
  }
  return addresses;
}

function warnSavedPsPending(state: {
  readonly beforeHooksPending: boolean;
  readonly storageWitnessesPending: boolean;
}): void {
  if (state.beforeHooksPending) {
    process.stderr.write(
      "Native host hook completion remains uncertain; hook recovery is not supported in this slice.\n"
    );
  }
  if (state.storageWitnessesPending) {
    process.stderr.write(
      "Native storage continuity or helper completion remains uncertain; saved recovery retains its anchors. Values omitted.\n"
    );
  }
}

async function assertAuthoredComposeLaunchEngine(opts: {
  readonly projectRoot: string;
  readonly composeProject: string;
  readonly requireVerifiedWhenActive: boolean;
}): Promise<ProjectRuntimeStateEntry | null> {
  const projectDir = resolve(opts.projectRoot, ".hack");
  const record = await readProjectRuntimeStateEntry({
    projectDir,
    composeProject: opts.composeProject,
  }).catch(() => null);
  const hasEngineIdentity =
    record !== null &&
    (record.dockerDaemonIdentityState === "unverified" ||
      Boolean(
        record.launchId &&
          (record.dockerEngineSelection || record.dockerDaemonIdentity)
      ));
  if (hasEngineIdentity) {
    await assertDockerLaunchEngine({
      record,
      projectDir,
      cwd: opts.projectRoot,
      env: {},
      executeDocker: createProjectDockerExec(),
    });
    return record;
  }
  if (
    opts.requireVerifiedWhenActive &&
    activeRuntimeEngine().engine_reason === "compose_launch_unverified"
  ) {
    throw new CliUsageError(
      "Cannot verify that the current Docker daemon matches the daemon that started this authored Compose generation. Restore the launching Docker daemon before retrying (or force Compose with `HACK_RUNTIME_BACKEND=compose`)."
    );
  }
  return record;
}

type CapturedAuthoredComposeLaunch = {
  readonly launchId: string;
  readonly settings: string;
  readonly daemon: AdmittedDockerDaemon;
  readonly previous: readonly ProjectRuntimeStateEntry[];
};

function isNativeRolloutProtectedComposeReason(
  reason: EngineSelectionReason
): boolean {
  return (
    reason === "native_project_unsupported_fallback" ||
    reason === "compose_project_running" ||
    reason === "compose_launch_unverified"
  );
}

/**
 * Mint a fresh authored Compose generation per dispatch when a later unpinned
 * command on this host could transition to default-native if the Compose stack
 * is retired. Ordinary Compose defaults (`unsupported_platform`,
 * `bundled_native_missing`) and configured `runtime.engine = "compose"` keep
 * unchanged-`up` generation reuse so healthy containers are not recreated.
 */
function requiresDispatchBoundAuthoredGeneration(opts?: {
  readonly priorLaunch?: ProjectRuntimeStateEntry | null;
}): boolean {
  if (opts?.priorLaunch?.launchDefaultCompose) {
    return true;
  }
  const selection = activeRuntimeEngine();
  if (
    selection.engine_source === "default-compose" &&
    isNativeRolloutProtectedComposeReason(selection.engine_reason)
  ) {
    return true;
  }
  return (
    selection.engine_source === "environment" &&
    selection.engine === "compose" &&
    installedNativeAvailable()
  );
}

async function captureAuthoredComposeLaunchEngine(opts: {
  readonly projectRoot: string;
  readonly composeProject: string;
  readonly generationId: string;
  readonly reusedGeneration: boolean;
  readonly overlay: string | null;
}): Promise<CapturedAuthoredComposeLaunch> {
  const projectDir = resolve(opts.projectRoot, ".hack");
  const launchId = randomUUID();
  const settings = await dockerEngineSelectionFingerprint({
    env: {},
    cwd: opts.projectRoot,
    launchId,
  });
  const daemon = await checkDockerLaunchIdentity({
    cwd: opts.projectRoot,
    env: {},
    executeDocker: createProjectDockerExec(),
  });
  if (daemon.kind === "refused") {
    throw new CliUsageError(daemon.message);
  }
  const currentSettings = await dockerEngineSelectionFingerprint({
    env: {},
    cwd: opts.projectRoot,
    launchId,
  });
  if (currentSettings !== settings) {
    throw new CliUsageError(
      "Docker connection settings changed while verifying the Docker daemon before starting this copy. Retry the command."
    );
  }
  const dispatchBound = requiresDispatchBoundAuthoredGeneration();
  const previous = await stageProjectRuntimeLaunch({
    projectDir,
    composeProject: opts.composeProject,
    buildEntry: (prior) => ({
      composeProject: opts.composeProject,
      envName: opts.overlay,
      updatedAt: new Date().toISOString(),
      launchId,
      launchGenerationId: opts.generationId,
      ...(opts.reusedGeneration ? { launchGenerationReused: true } : {}),
      ...(dispatchBound || prior?.launchDefaultCompose
        ? { launchDefaultCompose: true }
        : {}),
      dockerEngineSelection: settings,
      ...(daemon.kind === "verified"
        ? {
            dockerDaemonIdentity: dockerDaemonIdentityFingerprint(
              daemon.id,
              launchId
            ),
          }
        : { dockerDaemonIdentityState: "unsupported" }),
    }),
  });
  return { launchId, settings, daemon, previous };
}

type AuthoredLaunchVerifyFailureReason =
  | "settings-mismatch"
  | "daemon-mismatch"
  | "probe-failed";

type AuthoredLaunchVerifyResult =
  | { readonly kind: "verified" }
  | {
      readonly kind: "refused";
      readonly reason: AuthoredLaunchVerifyFailureReason;
      readonly error: CliUsageError;
    };

async function verifyAuthoredComposeLaunchEngine(opts: {
  readonly projectRoot: string;
  readonly captured: CapturedAuthoredComposeLaunch;
}): Promise<AuthoredLaunchVerifyResult> {
  const checkSettings =
    async (): Promise<AuthoredLaunchVerifyResult | null> => {
      const currentSettings = await dockerEngineSelectionFingerprint({
        env: {},
        cwd: opts.projectRoot,
        launchId: opts.captured.launchId,
      });
      if (currentSettings !== opts.captured.settings) {
        return {
          kind: "refused",
          reason: "settings-mismatch",
          error: new CliUsageError(
            "This copy was started with different Docker connection settings. Restore those settings before changing the running copy."
          ),
        };
      }
      return null;
    };
  const beforeMismatch = await checkSettings();
  if (beforeMismatch) {
    return beforeMismatch;
  }
  if (opts.captured.daemon.kind === "verified") {
    const daemon = await checkDockerLaunchIdentity(
      {
        cwd: opts.projectRoot,
        env: {},
        executeDocker: createProjectDockerExec(),
      },
      {
        fingerprint: dockerDaemonIdentityFingerprint(
          opts.captured.daemon.id,
          opts.captured.launchId
        ),
        launchId: opts.captured.launchId,
      }
    );
    if (daemon.kind === "refused") {
      return {
        kind: "refused",
        reason:
          daemon.reason === "mismatch" ? "daemon-mismatch" : "probe-failed",
        error: new CliUsageError(daemon.message),
      };
    }
    const afterMismatch = await checkSettings();
    if (afterMismatch) {
      return afterMismatch;
    }
  }
  return { kind: "verified" };
}

async function savedCommand(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly store: NativeComposeGenerationStore;
  readonly signal: AbortSignal;
}): Promise<number> {
  const { options, store, signal } = opts;
  if (options.recover) {
    await store.recoverInterruptedLock();
  }
  const state = await store.loadCurrent();
  const pending = await store.loadPending();
  const generation =
    options.operation === "down" && options.recover && pending
      ? pending
      : (state.generation ??
        (options.operation === "ps" || options.operation === "logs"
          ? pending
          : null));
  if (!generation) {
    if (state.beforeHooksPending) {
      if (options.operation === "ps") {
        if (!options.json) {
          process.stderr.write(
            "native before-hook completion is uncertain · recovery unavailable\n"
          );
          return 0;
        }
        emitCliResult({
          result: okResult({
            data: {
              composeProject: store.identity.composeProject,
              stopped: true,
              pending: true,
              beforeHooksPending: true,
              hostHookPhase: state.hostHookPhase,
              services: [],
              ...(await options.statusMetadata?.()),
            },
          }),
        });
        return 0;
      }
      throw new HackCliError({
        code: "E_LIFECYCLE_FAILED",
        message:
          "Native host hook completion is uncertain; no saved engine generation is available. Hook recovery is not supported in this slice. Values omitted.",
      });
    }
    throw new HackCliError({
      code: "E_PROJECT_NOT_FOUND",
      message:
        "This native Compose instance has no saved generation. Run hack up first.",
    });
  }
  const document = await store.readGenerationDocument(generation);
  const selection = await ownershipSelection({
    store,
    generation,
    document,
    signal,
    operation: options.operation,
    recover: options.recover,
  });
  const base = {
    ...runtimeOptions(generation),
    routeStdoutToStderr: options.json === true,
  };
  if (options.operation === "down") {
    return await store.withMutation(async (mutation) => {
      const recoveryState = await store.loadCurrent();
      const generationActive =
        (recoveryState.generation !== null && !recoveryState.stopped) ||
        pending !== null ||
        recoveryState.pending !== null;
      const launchRecord = generationActive
        ? await assertAuthoredComposeLaunchEngine({
            projectRoot: store.identity.checkoutRoot,
            composeProject: generation.identity.composeProject,
            requireVerifiedWhenActive: true,
          })
        : null;
      if (launchRecord?.dockerDaemonPostEffectUnconfirmed) {
        if (launchRecord.launchGenerationReused) {
          throw new CliUsageError(
            "Cannot confirm which Docker daemon executed the last Compose startup because post-startup daemon verification was incomplete and that startup reused an existing generation ID. Inspect Docker manually before retiring this generation."
          );
        }
        const requiredGenerationIds = new Set<string>();
        if (launchRecord.launchGenerationId) {
          requiredGenerationIds.add(launchRecord.launchGenerationId);
        }
        if (pending) {
          requiredGenerationIds.add(pending.generationId);
        }
        if (recoveryState.pending) {
          requiredGenerationIds.add(recoveryState.pending.generationId);
        }
        if (requiredGenerationIds.size === 0) {
          requiredGenerationIds.add(generation.generationId);
        }
        const observedBeforeStop = await assertNativeComposeOwned(selection);
        const confirmedOnDaemon = [...requiredGenerationIds].every((genId) =>
          observedBeforeStop.containers.some(
            (container) => container.generationId === genId
          )
        );
        if (!confirmedOnDaemon) {
          throw new CliUsageError(
            "Cannot confirm that this Compose generation started on this Docker daemon because post-startup daemon verification was incomplete and no owned containers for the pending generation were found here. Restore the launching Docker daemon or inspect Docker manually before retiring this generation."
          );
        }
        await assertAuthoredComposeLaunchEngine({
          projectRoot: store.identity.checkoutRoot,
          composeProject: generation.identity.composeProject,
          requireVerifiedWhenActive: true,
        });
      }
      const saved = await savedRouteDocuments(store);
      const prepared = await prepareSavedStop({
        store,
        generation,
        document,
        selection,
        saved,
        options,
        signal,
      });
      const { assertAbsent, hooks, hasDownHooks } = prepared;
      const assertOwned = async () => {
        await prepared.assertOwned();
        await assertNativeComposeSavedFileEngines({ saved, store, signal });
      };
      let finalizationError: HackCliError | null = null;
      const result = await mutation
        .runEffect({
          generation,
          operation: "down",
          recoverPending:
            options.recover === true &&
            (pending !== null || recoveryState.storageWitnessesPending),
          assertOwned,
          captureStorage: prepared.captureStorage,
          assertFresh: hooks?.assertFresh,
          downHooks: hooks?.downHooks,
          beforeComplete: async () => {
            try {
              if (hooks) {
                await hooks.assertSelectionUnchanged();
                await assertAbsent();
              }
              await retireNativeComposeSavedFiles({
                mutation,
                store,
                saved,
                selection,
                signal,
              });
              await finalizeNativeComposeStop({
                store,
                saved,
                signal,
                recover: options.recover,
              });
            } catch (error) {
              if (error instanceof HackCliError) {
                finalizationError = error;
              }
              throw error;
            }
          },
          effect: async () => {
            if (
              launchRecord?.dockerDaemonPostEffectUnconfirmed &&
              launchRecord.launchId
            ) {
              await confirmProjectRuntimeLaunchDaemon({
                projectDir: resolve(store.identity.checkoutRoot, ".hack"),
                composeProject: generation.identity.composeProject,
                launchId: launchRecord.launchId,
              });
            }
            const stopping: {
              files: Awaited<
                ReturnType<typeof prepareNativeComposeSavedFileStop>
              >;
            } = { files: null };
            try {
              const stopBudgetMs = resolveComposeStartupTimeoutMs();
              const stopDeadline = Date.now() + stopBudgetMs;
              const code = await runNativeComposeOwnedFileChild({
                command: [
                  ...composeArgs(generation),
                  "down",
                  "--remove-orphans",
                ],
                signal,
                deadline: () => stopDeadline,
                minimumChildMs: nativeComposeStopChildReserveMs(stopBudgetMs),
                arm: async () => {
                  stopping.files = await prepareNativeComposeSavedFileStop({
                    mutation,
                    store,
                    saved,
                  });
                },
                assertOwned: async (admittedMs) => {
                  await prepared.assertOwned({
                    timeoutMs: nativeComposePreSpawnOwnershipTimeoutMs({
                      stopBudgetMs,
                      admittedMs,
                    }),
                  });
                  await assertNativeComposeSavedFileEngines({
                    saved,
                    store,
                    signal,
                  });
                },
                options: {
                  cwd: base.cwd,
                  env: base.env,
                  forwardSignals: true,
                  stdout: options.json ? "stderr" : "inherit",
                },
                hooks: () => stopping.files?.hooks ?? {},
              });
              const observed = await assertNativeComposeOwned(selection);
              if (generationActive) {
                await assertAuthoredComposeLaunchEngine({
                  projectRoot: store.identity.checkoutRoot,
                  composeProject: generation.identity.composeProject,
                  requireVerifiedWhenActive: true,
                });
              }
              prepared.setStopped(
                code === 0 &&
                  (stopping.files === null || stopping.files.known()) &&
                  observed.containers.length === 0 &&
                  observed.networks.length === 0
              );
              if (
                options.recover === true &&
                code === 0 &&
                (stopping.files === null || stopping.files.known()) &&
                observed.containers.length === 0 &&
                observed.networks.length === 0
              ) {
                await reconcileNativeComposeCommandStorage({
                  store,
                  mutation,
                  generation,
                  signal,
                });
              }
              return {
                value: code,
                outcome:
                  code === 0 &&
                  (stopping.files === null || stopping.files.known()) &&
                  observed.containers.length === 0 &&
                  observed.networks.length === 0
                    ? ("complete" as const)
                    : ("uncertain" as const),
              };
            } finally {
              await stopping.files?.close();
            }
          },
        })
        .catch((error: unknown) => {
          throw finalizationError ?? error;
        });
      if (result.outcome !== "complete") {
        return reportNativeStopIncomplete(hooks?.code(), options.json === true);
      }
      await removeProjectRuntimeStateEntry({
        projectDir: resolve(store.identity.checkoutRoot, ".hack"),
        composeProject: generation.identity.composeProject,
      }).catch(() => undefined);
      if (options.json) {
        emitCliResult({
          result: okResult({
            data: {
              status: "stopped",
              composeProject: generation.identity.composeProject,
              dataRetained: true,
              ...(hasDownHooks && options.recover
                ? { hostHooksSkipped: true }
                : {}),
            },
          }),
        });
      }
      if (hasDownHooks && options.recover && !options.json) {
        process.stderr.write(
          "Saved native Compose resources stopped; authored down hooks were skipped by explicit recovery.\n"
        );
      }
      return result.value;
    });
  }
  if (options.operation === "exec") {
    const selected = volumeSelections(document);
    if (nativeComposeSavedExecUsesReadLease({ selected, current: state })) {
      return await store.withLease({
        generation,
        run: async () => {
          const assertImageOnly = async () => {
            const current = await store.loadCurrent();
            assertStartupAvailable(current, options);
            if (
              current.stopped ||
              current.generation?.generationId !== generation.generationId ||
              !nativeComposeSavedExecUsesReadLease({ selected, current })
            ) {
              throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_STATE");
            }
          };
          await assertImageOnly();
          await store.readGenerationDocument(generation);
          await assertNativeComposeOwned(selection);
          await assertImageOnly();
          return await runSavedProcess({
            options,
            generation,
            document,
            base,
            signal,
          });
        },
      });
    }
    return await store.withMutation(async (mutation) => {
      const before = await store.loadCurrent();
      assertStartupAvailable(before, options);
      if (
        before.stopped ||
        before.generation?.generationId !== generation.generationId
      ) {
        throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_STATE");
      }
      const storage = await prepareNativeComposeCommandStorage({
        store,
        mutation,
        operation: "exec",
        selected,
        signal,
      });
      const assertSaved = async (
        proof: NativeComposeCommandStorageVerifyOptions
      ) => {
        const latest = await store.loadCurrent();
        assertStartupAvailable(latest, options);
        if (
          latest.stopped ||
          latest.generation?.generationId !== generation.generationId
        ) {
          throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_STATE");
        }
        await store.readGenerationDocument(generation);
        await assertNativeComposeOwned(selection);
        await storage?.verify(generation, proof);
      };
      return await runNativeComposeStorageVerifiedExec({
        signal,
        assertSaved,
        run: () =>
          runSavedProcess({ options, generation, document, base, signal }),
      });
    });
  }
  return await store.withLease({
    generation,
    run: async () => {
      const observed =
        options.operation === "ps" || options.operation === "logs"
          ? await observeSavedNativeComposeOwned(selection)
          : await assertNativeComposeOwned(selection);
      if (options.operation === "ps") {
        const addresses =
          options.psWide === undefined
            ? new Map<string, readonly string[]>()
            : nativeComposePsAddresses({
                document,
                generationId: generation.generationId,
              });
        if (options.json) {
          emitCliResult({
            result: okResult({
              data: {
                composeProject: generation.identity.composeProject,
                stopped: state.stopped,
                pending:
                  state.pending !== null || state.storageWitnessesPending,
                beforeHooksPending: state.beforeHooksPending,
                hostHookPhase: state.hostHookPhase,
                services: observed.containers.map(
                  ({ service, state: status, exitCode, health, oneoff }) => ({
                    service,
                    status,
                    exitCode,
                    health,
                    oneoff,
                  })
                ),
                ...(await options.statusMetadata?.()),
              },
            }),
          });
          return 0;
        }
        warnSavedPsPending(state);
        if (options.psWide !== undefined) {
          renderPs({
            wide: options.psWide,
            rows: observed.containers.map((item) => ({
              service: item.service,
              address: null,
              addresses: addresses.get(item.service),
              container: item.name,
              exitCode: item.state === "exited" ? item.exitCode : null,
              state: psServiceState(item),
            })),
          });
          return 0;
        }
        return await run([...composeArgs(generation), "ps"], {
          cwd: base.cwd,
          env: base.env,
          forwardSignals: true,
          timeoutMs: 15_000,
        });
      }
      return await runSavedProcess({
        options,
        generation,
        document,
        base,
        signal,
      });
    },
  });
}

async function prepareSavedStop(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly generation: NativeComposeGeneration;
  readonly document: PrivateDocument;
  readonly selection: NativeComposeOwnershipOptions;
  readonly saved: Awaited<ReturnType<typeof savedRouteDocuments>>;
  readonly options: NativeComposeCommandOptions;
  readonly signal: AbortSignal;
}) {
  const { store, generation, document, selection, saved, options, signal } =
    opts;
  const current = await store.loadCurrent();
  if (current.storageWitnessesPending && !options.recover) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  const hasDownHooks = Object.hasOwn(document, "x-hack-native-down-hooks");
  let engineStopped = false;
  let storage: readonly NativeComposeRetainedVolume[] | null = null;
  const assertOwned = async (bound?: { readonly timeoutMs: number }) => {
    const observed = await assertNativeComposeOwned({
      ...selection,
      ...bound,
    });
    storage = observed.volumes;
    if (
      engineStopped &&
      (observed.containers.length !== 0 || observed.networks.length !== 0)
    ) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
  };
  const assertAbsent = async () => {
    const observed = await assertNativeComposeOwned(selection);
    if (observed.containers.length !== 0 || observed.networks.length !== 0) {
      throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
    }
    for (const value of saved) {
      await store.readGenerationDocument(value.generation);
    }
    await verifyNativeComposeSavedRoutesAbsent({
      owner: store.identity,
      saved,
      signal,
      deadline: Date.now() + resolveComposeStartupTimeoutMs(),
    });
  };
  let hooks:
    | Awaited<ReturnType<typeof prepareNativeComposeDownHooks>>
    | undefined;
  if (
    hasDownHooks &&
    !options.recover &&
    !(
      current.stopped &&
      current.pending === null &&
      !current.beforeHooksPending
    )
  ) {
    // This check precedes compiler/environment acquisition and cannot replay an interrupted phase.
    assertStartupAvailable(current, options);
    if (current.generation?.generationId !== generation.generationId) {
      return invalid();
    }
    const binding = readNativeComposeDownHookBinding({
      generation,
      document,
    });
    if (!binding) {
      return invalid();
    }
    await assertOwned();
    hooks = await prepareNativeComposeDownHooks({
      binding,
      projectRoot: store.identity.checkoutRoot,
      signal,
      json: options.json === true,
      assertAbsent,
    });
  }
  return {
    assertOwned,
    captureStorage: () => storage ?? invalid(),
    assertAbsent,
    hooks,
    hasDownHooks,
    setStopped: (stopped: boolean) => {
      engineStopped = stopped;
    },
  };
}

function reportNativeStopIncomplete(
  code: number | undefined,
  json: boolean
): number {
  if (code === undefined || code === 0) {
    throw new HackCliError({
      code: "E_COMPOSE_FAILED",
      message:
        "Native Compose stop is incomplete; saved ownership and persistent data are retained.",
    });
  }
  const message =
    "Native host down hook failed; stop remains incomplete and saved ownership is retained. Values omitted.";
  if (json) {
    emitCliResult({
      result: errorResult({ code: "E_LIFECYCLE_FAILED", message }),
    });
  } else {
    process.stderr.write(`${message}\n`);
  }
  return code;
}

/** Retire routes before the stop receipt can forget its recovery generation. */
async function finalizeNativeComposeStop(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly saved: Awaited<ReturnType<typeof savedRouteDocuments>>;
  readonly signal: AbortSignal;
  readonly recover?: boolean;
}): Promise<void> {
  const current = await opts.store.loadCurrent();
  if (current.storageWitnessesPending) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  if (current.beforeHooksPending) {
    throw new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Owned native Compose containers stopped; host hook completion remains uncertain and recovery is not supported in this slice. Persistent data, routing claims and the recovery generation are retained. Values omitted.",
    });
  }
  try {
    for (const value of opts.saved) {
      await opts.store.readGenerationDocument(value.generation);
    }
    await releaseNativeComposeSavedRoutes({
      owner: opts.store.identity,
      saved: opts.saved,
      signal: opts.signal,
      deadline: Date.now() + resolveComposeStartupTimeoutMs(),
      recover: opts.recover,
    });
  } catch {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message:
        "Owned native Compose containers stopped; routing claims and the recovery generation remain retained because prior route effects or the exact ingress could not be verified. Retry down --recover after restoring the verified ingress. Values omitted.",
    });
  }
}

/**
 * The pre-spawn guard's storage proof in a native `up`/`restart` start phase.
 * Only each carrier proof (carrier creation and witness verification) runs in
 * the start deadline's storage exclusion, passed to `verify` as `excludeProof`.
 * The proof's freshness checks and saved-state reads around it consume the
 * start budget like any other start-phase work. `takeAdjacentProof` answers,
 * once per proof, whether this guard may reuse the immediately preceding proof.
 */
export function nativeComposeGuardStorageProof<G>(opts: {
  readonly verify: (
    generation: G,
    options: NativeComposeCommandStorageVerifyOptions
  ) => Promise<void>;
  readonly generation: G;
  readonly excludeStorage: <T>(work: () => Promise<T>) => Promise<T>;
  readonly takeAdjacentProof: () => boolean;
}): () => Promise<void> {
  return () => {
    const adjacentProof = opts.takeAdjacentProof();
    return opts.verify(opts.generation, {
      ...(adjacentProof ? { adjacentProof } : {}),
      excludeProof: opts.excludeStorage,
    });
  };
}

export async function assertNativeComposeEffectOwned(opts: {
  readonly assertFresh: () => Promise<void>;
  readonly assertOwned: () => Promise<void>;
  readonly verifyStorage?: () => Promise<void>;
}) {
  let stage: NativeComposeEffectRefusal["stage"] = "guard-fresh-before";
  try {
    await measureNativeComposePhase("guard.fresh-before", opts.assertFresh);
    stage = "guard-ownership";
    await measureNativeComposePhase("guard.ownership", opts.assertOwned);
    stage = "guard-storage";
    await measureNativeComposePhase("guard.storage", async () =>
      opts.verifyStorage?.()
    );
    stage = "guard-fresh-after";
    await measureNativeComposePhase("guard.fresh-after", opts.assertFresh);
  } catch (error) {
    retainNativeComposeEffectRefusal(error, {
      stage,
      reason: nativeComposeEffectReason(error),
    });
    throw error;
  }
}

function startupOperation(
  operation: NativeComposeCommandOptions["operation"]
): operation is "up" | "restart" | "run" {
  return operation === "up" || operation === "restart" || operation === "run";
}

export async function runOneOff(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly generation: NativeComposeGeneration;
  readonly document: PrivateDocument;
  readonly selection: NativeComposeOwnershipOptions;
  readonly base: RuntimeBaseOptions;
  readonly projection?: NativeComposeRunProjection;
  readonly observeStorage: (
    observed: NativeComposeOwnershipObservation
  ) => void;
  readonly beforeSpawn?: () => void;
  readonly assertOwned: () => Promise<void>;
  readonly assertFresh: () => Promise<void>;
  readonly signal: AbortSignal;
}) {
  const { options, generation, document, selection, base, projection } = opts;
  const service = requireService(document, options.service);
  const name = `${generation.identity.composeProject}-run-${projection?.projectionId ?? randomBytes(16).toString("hex")}`;
  await opts.assertFresh();
  await opts.assertOwned();
  const code = await run(
    [
      ...composeArgs(generation, projection),
      "run",
      ...(projection ? ["--no-deps"] : []),
      "--name",
      name,
      ...(options.workdir ? ["-w", options.workdir] : []),
      service,
      ...(options.command ?? []),
    ],
    {
      cwd: base.cwd,
      env: base.env,
      stdin: "inherit",
      forwardSignals: true,
      signal: opts.signal,
      beforeSpawn: opts.beforeSpawn,
      stdout: options.json ? "stderr" : "inherit",
    }
  );
  const observed = await assertNativeComposeOwned(selection);
  opts.observeStorage(observed);
  const completed = nativeComposeCompletedOneoff({
    observed,
    name,
    generationId: generation.generationId,
    service,
    exitCode: code,
  });
  if (!completed) {
    return { value: code || 1, outcome: "uncertain" as const };
  }
  if (projection) {
    await assertNativeComposeOneOffUnexposed({
      id: completed.id,
      signal: selection.signal,
    });
  }
  // Its exact stopped ID was just verified under the retained owner.
  // Never force removal, match a name alone, or infer completion from absence.
  const removed = await run(["docker", "container", "rm", completed.id], {
    cwd: base.cwd,
    env: base.env,
    forwardSignals: true,
    timeoutMs: 15_000,
    stdout: "stderr",
  });
  const after = await measureNativeComposePhase(
    "oneoff.post-remove-owned",
    () => assertNativeComposeOwned(selection)
  );
  opts.observeStorage(after);
  await measureNativeComposePhase("oneoff.post-remove-fresh", () =>
    opts.assertFresh()
  );
  await measureNativeComposePhase("oneoff.post-remove-guard", () =>
    opts.assertOwned()
  );
  return {
    value: code,
    outcome:
      removed !== 0 ||
      after.containers.some((container) => container.oneoff) ||
      !nativeComposeRunDependenciesReady(document, after, generation, service)
        ? ("uncertain" as const)
        : ("complete" as const),
  };
}

async function startNativeComposeWorkloads(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly generation: NativeComposeGeneration;
  readonly document: PrivateDocument;
  readonly selection: NativeComposeOwnershipOptions;
  readonly base: RuntimeBaseOptions;
  readonly routing: NativeComposeRoutingOwner | null;
  readonly files: NativeComposeCommandFiles;
  readonly signal: AbortSignal;
  readonly assertOwned: () => Promise<void>;
  readonly onComposeDispatch?: () => void;
  readonly builds: readonly NativeComposeBuildIntent[];
  /** Start-phase deadline; storage proofs in the pre-spawn guard extend it. */
  readonly deadline: () => number;
  readonly observeStorage: (
    observed: NativeComposeOwnershipObservation
  ) => void;
}) {
  const {
    options,
    generation,
    document,
    selection,
    base,
    routing,
    files,
    signal,
    assertOwned,
    deadline,
  } = opts;
  if (deadline() <= Date.now()) {
    return { value: 1, outcome: "uncertain" as const };
  }
  let stage: NativeComposeEffectRefusal["stage"] = "compose-child";
  try {
    const code = await runNativeComposeOwnedFileChild({
      signal,
      deadline,
      arm: async () => {
        await routing?.markEffectsPossible();
        await files?.arm(generation);
      },
      assertOwned,
      command: [
        ...composeArgs(generation),
        "up",
        ...(opts.builds.length > 0 ? ["--no-build"] : []),
        "-d",
        "--remove-orphans",
        ...(options.operation === "restart" ? ["--force-recreate"] : []),
      ],
      options: {
        cwd: base.cwd,
        env: base.env,
        stdout: options.json ? "stderr" : "inherit",
        forwardSignals: true,
      },
      hooks: () => {
        opts.onComposeDispatch?.();
        return files?.childHooks(generation) ?? {};
      },
    });
    stage = "compose-readiness";
    const observed =
      code === 0 && (files === null || files.childReaped())
        ? await waitReady({
            document,
            ownership: selection,
            deadline: deadline(),
            generation,
            observeStorage: opts.observeStorage,
          })
        : null;
    if (observed) {
      stage = "compose-file-readiness";
      await files?.assertReady(selection, generation);
      stage = "compose-routing-readiness";
      await routing?.verifyTransition({ deadline: deadline() });
    }
    return {
      value: observed ? 0 : code || 1,
      outcome: observed ? ("complete" as const) : ("uncertain" as const),
    };
  } catch (error) {
    retainNativeComposeEffectRefusal(error, {
      stage,
      reason: nativeComposeEffectReason(error),
    });
    throw error;
  }
}

async function executePreparedNativeWorkloads(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly generation: NativeComposeGeneration;
  readonly document: PrivateDocument;
  readonly selection: NativeComposeOwnershipOptions;
  readonly base: RuntimeBaseOptions;
  readonly routing: NativeComposeRoutingOwner | null;
  readonly files: NativeComposeCommandFiles;
  readonly builds: readonly NativeComposeBuildIntent[];
  readonly projection?: NativeComposeRunProjection;
  readonly projectRoot: string;
  readonly signal: AbortSignal;
  readonly assertFresh: () => Promise<void>;
  readonly assertOwned: () => Promise<void>;
  readonly onComposeDispatch?: () => void;
  readonly observeStorage: (
    observed: NativeComposeOwnershipObservation
  ) => void;
  /** Image phase, then start phase; each excludes its own guard proof time. */
  readonly phases: NativeComposeWorkloadPhases;
}) {
  return await runNativeComposeWorkloadPhases({
    phases: opts.phases,
    boundedBuilds: opts.options.operation !== "run",
    build:
      opts.builds.length > 0
        ? (deadline) =>
            buildNativeComposeImages({
              intents: opts.builds,
              projectRoot: opts.projectRoot,
              deadline,
              signal: opts.signal,
              env: opts.base.env,
              json: opts.options.json === true,
              assertFresh: opts.assertFresh,
              assertOwned: opts.assertOwned,
            })
        : null,
    // No separate post-build guard: the build ends with a full guard after its
    // last image read, so arming follows a guard directly, and the spawn
    // (Compose `up` or one-off `run`) still runs its own full guard first.
    start: (deadline) =>
      opts.options.operation === "run"
        ? runOneOff(opts)
        : startNativeComposeWorkloads({ ...opts, deadline }),
    failed: (code) => ({ value: code, outcome: "uncertain" as const }),
  });
}

async function publishPreparedGeneration(opts: {
  readonly existing: NativeComposeGeneration | null;
  readonly reservation: NativeComposeReservation | null;
  readonly mutation: NativeComposeMutation;
  readonly store: NativeComposeGenerationStore;
  readonly document: PrivateDocument;
  readonly profiles: readonly string[];
  readonly inputRevision: string;
  readonly assertFresh: () => Promise<void>;
}): Promise<NativeComposeGeneration> {
  if (opts.existing) {
    const saved = await opts.store.readGenerationDocument(opts.existing);
    if (JSON.stringify(saved) !== JSON.stringify(opts.document)) {
      throw new HackCliError({
        code: "E_CONFIG_INVALID",
        message:
          "Native Compose inputs differ from the running generation. Run hack up or restart before a one-off command. Values omitted.",
      });
    }
    return opts.existing;
  }
  if (!opts.reservation) {
    return invalid();
  }
  return await opts.mutation.publish({
    reservation: opts.reservation,
    composeJson: JSON.stringify(opts.document),
    profiles: opts.profiles,
    inputRevision: opts.inputRevision,
    assertFresh: opts.assertFresh,
  });
}

type SavedRouteDocuments = Awaited<ReturnType<typeof savedRouteDocuments>>;

async function prepareExecutionRouting(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly store: NativeComposeGenerationStore;
  readonly existingRun: NativeComposeGeneration | null;
  readonly generationId: string;
  readonly document: PrivateDocument;
  readonly inputs: AcquiredComposeInputs;
  readonly previous: SavedRouteDocuments;
  readonly signal: AbortSignal;
}) {
  const {
    options,
    store,
    existingRun,
    generationId,
    document,
    inputs,
    previous,
    signal,
  } = opts;
  let savedRun: PrivateDocument | null = null;
  if (existingRun) {
    savedRun = await store.readGenerationDocument(existingRun);
    if (
      !nativeComposeRunSourceMatches({
        saved: savedRun,
        rendered: document,
        generationId,
      })
    ) {
      throw new HackCliError({
        code: "E_CONFIG_INVALID",
        message:
          "Native Compose inputs differ from the saved run generation. Run up or restart first; values omitted.",
      });
    }
  }
  const routing =
    options.operation === "run"
      ? null
      : await prepareNativeComposeRouteOwner({
          owner: store.identity,
          generationId,
          document,
          plan: inputs.result.plan,
          resolution: inputs.result.routing_resolution,
          declared: inputs.result.declared_workloads,
          previous,
          signal,
        });
  const runRouting = savedRun
    ? await prepareNativeComposeSavedRunRouting({
        owner: store.identity,
        generationId,
        document: savedRun,
        signal,
      })
    : null;
  return {
    routing,
    runRouting,
    document: savedRun ?? routing?.document ?? document,
  };
}

async function executePreparedGeneration(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly mutation: NativeComposeMutation;
  readonly store: NativeComposeGenerationStore;
  readonly inputs: AcquiredComposeInputs;
  readonly acquire: () => Promise<AcquiredComposeInputs>;
  readonly projectRoot: string;
  readonly generation: NativeComposeGeneration;
  readonly reusedGeneration: boolean;
  readonly document: PrivateDocument;
  readonly buildSource: PrivateDocument;
  readonly previous: SavedRouteDocuments;
  readonly routing: NativeComposeRoutingOwner | null;
  readonly runRouting: NativeComposeSavedRunRouting | null;
  readonly files: NativeComposeCommandFiles;
  readonly signal: AbortSignal;
  readonly storage: NativeComposeCommandStorage;
}): Promise<number> {
  const {
    options,
    mutation,
    store,
    inputs,
    acquire,
    projectRoot,
    generation,
    reusedGeneration,
    document,
    buildSource,
    previous,
    routing,
    runRouting,
    files,
    signal,
    storage,
  } = opts;
  const selection = await ownershipSelection({
    store,
    generation,
    document,
    signal,
    operation: options.operation,
  });
  const base = {
    ...runtimeOptions(generation),
    routeStdoutToStderr: options.json === true,
  };
  const projection = runRouting
    ? await mutation.publishRunProjection({
        generation,
        service: requireService(document, options.service),
        assertFresh: inputs.assertFresh,
      })
    : undefined;
  const operation = options.operation;
  if (operation !== "up" && operation !== "restart" && operation !== "run") {
    return invalid();
  }
  // Resolve the workload budgets before the journaled effect, so an invalid
  // value refuses before storage enrollment, builds or container start. A
  // one-off run never bounds its builds, so it does not read the image budget.
  const budgets = {
    imageTimeoutMs:
      operation === "run"
        ? DEFAULT_COMPOSE_IMAGE_TIMEOUT_MS
        : resolveComposeImageTimeoutMs(),
    startupTimeoutMs: resolveComposeStartupTimeoutMs(),
    storageTimeoutMs: resolveNativeStorageTimeoutMs(),
  };
  const after = preparedAfterHookPhase({
    inputs,
    acquire,
    projectRoot,
    signal,
    json: options.json === true,
    document,
    generation,
    selection,
    routing,
  });
  const buildOptions = {
    document: buildSource,
    projectRoot,
    composeProject: store.identity.composeProject,
    ownerToken: store.identity.ownerToken,
    service:
      operation === "run"
        ? requireService(document, options.service)
        : undefined,
    includeDependencies: runRouting === null,
  };
  const builds = planNativeComposeBuilds(buildOptions);
  const assertFresh = async () => {
    await inputs.assertFresh();
    const saved = await store.readGenerationDocument(generation);
    assertNativeComposeBuildExecution({
      ...buildOptions,
      executionDocument: saved,
      intents: builds,
    });
    if (projection) {
      await mutation.assertRunProjection(projection);
    }
    for (const prior of previous) {
      await store.readGenerationDocument(prior.generation);
    }
  };
  const launchState: {
    captured: CapturedAuthoredComposeLaunch | null;
    effectEntered: boolean;
    composeDispatched: boolean;
    effectCompleted: boolean;
    lastObserved: NativeComposeOwnershipObservation | null;
    identityError: CliUsageError | null;
    identityFailureReason: AuthoredLaunchVerifyFailureReason | null;
  } = {
    captured: null,
    effectEntered: false,
    composeDispatched: false,
    effectCompleted: false,
    lastObserved: null,
    identityError: null,
    identityFailureReason: null,
  };
  const ownership = runRouting
    ? routedRunEffectOwnership({
        selection,
        generation,
        document,
        service: requireService(document, options.service),
        routing: runRouting,
      })
    : preparedEffectOwnership({
        selection,
        routing,
        afterReadiness: after.afterReadiness,
        onObserved: (observed) => {
          launchState.lastObserved = observed;
        },
        assertFiles: async () => {
          await files?.assertBeforeEffects(generation);
          await assertNativeComposeSavedFileEngines({
            saved: previous,
            store,
            signal,
          });
        },
        assertFilesAfterCompletion: async () => {
          await files?.assertReady(selection, generation);
          await assertNativeComposeSavedFileEngines({
            saved: previous,
            store,
            signal,
          });
        },
        // Without new or saved file material the retirement only reads, so
        // leaving it out lets finalization take its single proof pass when no
        // route or after hook needs a completion step either.
        ...(files !== null || nativeComposeSavedFilesPresent(previous)
          ? {
              retireFiles: async () => {
                await files?.assertReady(selection, generation);
                await retireNativeComposeSavedFiles({
                  mutation,
                  store,
                  saved: previous,
                  selection,
                  signal,
                });
              },
            }
          : {}),
      });
  // Up/restart enrollment ends with a storage proof (a warm enrollment reuses
  // the effect-entry proof; a new volume proves in full). With no build,
  // routing or file material, the first pre-spawn guard follows it with only
  // read-only source and ownership checks (arming is a no-op), so that guard
  // may reuse the adjacent proof. Every later guard and the post-workload
  // finalization proof stay fresh.
  let adjacentGuardProof =
    (operation === "up" || operation === "restart") &&
    builds.length === 0 &&
    routing === null &&
    files === null;
  const reconcilePostEffectLaunchIdentity = async (): Promise<void> => {
    if (!launchState.captured) {
      return;
    }
    let failureReason = launchState.identityFailureReason;
    if (failureReason === null) {
      try {
        const verification = await verifyAuthoredComposeLaunchEngine({
          projectRoot,
          captured: launchState.captured,
        });
        if (verification.kind === "refused") {
          failureReason = verification.reason;
        }
      } catch {
        failureReason = "probe-failed";
      }
    }
    if (
      failureReason === "daemon-mismatch" ||
      failureReason === "settings-mismatch"
    ) {
      await markProjectRuntimeLaunchUnverified({
        projectDir: resolve(projectRoot, ".hack"),
        composeProject: store.identity.composeProject,
        launchId: launchState.captured.launchId,
      }).catch(() => undefined);
    } else if (
      failureReason === "probe-failed" ||
      launchState.composeDispatched
    ) {
      await markProjectRuntimeLaunchPostEffectUnconfirmed({
        projectDir: resolve(projectRoot, ".hack"),
        composeProject: store.identity.composeProject,
        launchId: launchState.captured.launchId,
      }).catch(() => undefined);
    }
  };
  const baseAssertOwned = ownership.assertOwned;
  const launchOwnership =
    operation === "up" || operation === "restart"
      ? {
          ...ownership,
          assertOwned: async () => {
            if (!launchState.captured) {
              await baseAssertOwned();
              try {
                launchState.captured = await captureAuthoredComposeLaunchEngine(
                  {
                    projectRoot,
                    composeProject: store.identity.composeProject,
                    generationId: generation.generationId,
                    reusedGeneration,
                    overlay: options.overlay ?? null,
                  }
                );
              } catch (error: unknown) {
                if (error instanceof CliUsageError) {
                  launchState.identityError = error;
                }
                throw error;
              }
              return;
            }
            const captured = launchState.captured;
            const verifyLaunch = async (): Promise<void> => {
              const verification = await verifyAuthoredComposeLaunchEngine({
                projectRoot,
                captured,
              });
              if (verification.kind === "refused") {
                launchState.identityError = verification.error;
                launchState.identityFailureReason = verification.reason;
                throw verification.error;
              }
            };
            if (launchState.effectCompleted && launchState.composeDispatched) {
              // Verify before and after the final ownership snapshot sequentially
              // so an overlapping identity probe can never pair daemon B's
              // containers with daemon A's ID after an endpoint switch-back.
              await verifyLaunch();
              const clearObserved = (): void => {
                launchState.lastObserved = null;
              };
              clearObserved();
              await baseAssertOwned();
              await verifyLaunch();
              const observed: NativeComposeOwnershipObservation | null =
                launchState.lastObserved;
              if (
                Object.keys(serviceMap(document)).length > 0 &&
                !(
                  observed?.containers.some(
                    (container) =>
                      container.generationId === generation.generationId
                  ) ?? false
                )
              ) {
                const missingError = new CliUsageError(
                  "The Docker daemon did not report owned containers for this Compose generation during startup finalization. Restore the launching Docker daemon and inspect Docker before retrying."
                );
                launchState.identityError = missingError;
                launchState.identityFailureReason = "probe-failed";
                throw missingError;
              }
              return;
            }
            const [ownedResult, verifyResult] = await Promise.allSettled([
              baseAssertOwned(),
              verifyLaunch(),
            ]);
            if (verifyResult.status === "rejected") {
              throw verifyResult.reason;
            }
            if (ownedResult.status === "rejected") {
              throw ownedResult.reason;
            }
          },
        }
      : ownership;
  const result = await (async () => {
    try {
      return await mutation.runEffect({
        generation,
        operation,
        ...(projection ? { projection } : {}),
        assertFresh,
        ...launchOwnership,
        afterHooks: after.afterHooks,
        storageWitnesses: storage?.effectWitnesses,
        effect: async () => {
          launchState.effectEntered = true;
          let stage: NativeComposeEffectRefusal["stage"] = "storage-enrollment";
          try {
            await measureNativeComposePhase("storage.enroll", async () =>
              storage?.enroll(generation, document)
            );
            stage = "workload-execution";
            // The image and start budgets begin after enrollment, one after the
            // other. Guard storage proofs are bounded by their own storage
            // carriers and do not consume either; their excluded total is capped
            // per phase by a multiple of the storage budget.
            const phases = createNativeComposeWorkloadPhases(budgets);
            const outcome = await executePreparedNativeWorkloads({
              options,
              generation,
              document,
              selection,
              base,
              routing,
              files,
              projection,
              builds,
              projectRoot,
              signal,
              assertFresh,
              phases,
              onComposeDispatch: () => {
                launchState.composeDispatched = true;
              },
              observeStorage: ownership.observeStorage,
              assertOwned: () =>
                assertNativeComposeEffectOwned({
                  assertFresh,
                  assertOwned: () => launchOwnership.assertOwned(),
                  verifyStorage: storage
                    ? nativeComposeGuardStorageProof({
                        verify: storage.verify,
                        generation,
                        excludeStorage: phases.excludeStorage,
                        takeAdjacentProof: () => {
                          const adjacentProof = adjacentGuardProof;
                          adjacentGuardProof = false;
                          return adjacentProof;
                        },
                      })
                    : undefined,
                }),
            });
            launchState.effectCompleted = outcome.outcome === "complete";
            return outcome;
          } catch (error) {
            retainNativeComposeEffectRefusal(error, {
              stage,
              reason: nativeComposeEffectReason(error),
            });
            throw error;
          }
        },
      });
    } catch (error: unknown) {
      if (launchState.captured) {
        if (launchState.effectEntered) {
          await reconcilePostEffectLaunchIdentity();
        } else {
          await restoreUndispatchedRuntimeLaunch({
            projectDir: resolve(projectRoot, ".hack"),
            composeProject: store.identity.composeProject,
            launchId: launchState.captured.launchId,
            previous: launchState.captured.previous,
          }).catch(() => undefined);
        }
      }
      throw launchState.identityError ?? error;
    }
  })();
  if (result.outcome === "uncertain") {
    if (
      (operation === "up" || operation === "restart") &&
      launchState.captured
    ) {
      await reconcilePostEffectLaunchIdentity();
    }
    return reportNativeStartupIncomplete({
      afterHookCode: after.code(),
      options,
    });
  }
  if (options.json) {
    emitCliResult({
      result: okResult({
        data: {
          status: "ready",
          composeProject: store.identity.composeProject,
        },
      }),
    });
  }
  return result.value;
}

async function prepareNativeComposeDelivery(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly mutation: NativeComposeMutation;
  readonly store: NativeComposeGenerationStore;
  readonly inputs: AcquiredComposeInputs;
  readonly acquire: () => Promise<AcquiredComposeInputs>;
  readonly projectRoot: string;
  readonly existing: NativeComposeGeneration | null;
  readonly existingRun: NativeComposeGeneration | null;
  readonly reservation: NativeComposeReservation | null;
  readonly generationId: string;
  readonly files: NativeComposeCommandFiles;
  readonly previous: SavedRouteDocuments;
  readonly signal: AbortSignal;
  readonly storage: NativeComposeCommandStorage;
}): Promise<number> {
  const {
    options,
    mutation,
    store,
    acquire,
    projectRoot,
    existing,
    existingRun,
    reservation,
    generationId,
    files,
    previous,
    signal,
  } = opts;
  const inputs = files?.inputs ?? opts.inputs;
  const values = await inputs.resolveManagedValues();
  const rendered = renderNativeCompose({
    plan: inputs.result.plan,
    environmentPlan: inputs.result.environment_plan,
    projectRoot,
    runtimeIdentity: store.identity.composeProject,
    generationIdentity: generationId,
    ownerToken: store.identity.ownerToken,
    managedValues: values,
    routingResolution: inputs.result.routing_resolution,
    declaredWorkloads: inputs.result.declared_workloads,
    filePlan: inputs.result.file_plan,
    fileProjection: files?.projection,
    beforeHooksOwned: true,
  });
  assertRunNetworkSupported({
    options,
    document: rendered.document,
    identity: store.identity,
  });
  const buildExecution = prepareNativeComposeBuildExecution({
    document: rendered.document,
    projectRoot,
    composeProject: store.identity.composeProject,
    ownerToken: store.identity.ownerToken,
  });
  const {
    routing,
    runRouting,
    document: routedDocument,
  } = await prepareExecutionRouting({
    options,
    store,
    existingRun,
    generationId,
    document: buildExecution.document,
    inputs,
    previous,
    signal,
  });
  try {
    const boundDocument = bindNativeComposeDownHooks({
      inputs,
      profiles: rendered.profiles,
      explicitOverlay: options.overlay,
      document: routedDocument,
    });
    const document = files?.document(boundDocument) ?? boundDocument;
    const generation = await publishPreparedGeneration({
      existing,
      reservation,
      mutation,
      store,
      document,
      profiles: rendered.profiles,
      inputRevision: inputs.inputRevision,
      assertFresh: inputs.assertFresh,
    });
    return await executePreparedGeneration({
      options,
      mutation,
      store,
      inputs,
      acquire,
      projectRoot,
      generation,
      reusedGeneration: existing !== null && options.operation === "up",
      document,
      buildSource: rendered.document,
      previous,
      routing,
      runRouting,
      files,
      signal,
      storage: opts.storage,
    });
  } finally {
    await runRouting?.close();
    await routing?.close();
  }
}

async function prepareCommand(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly projectRoot: string;
  readonly signal: AbortSignal;
}): Promise<number> {
  const { options, projectRoot, signal } = opts;
  // Generated runtime host metadata reports the instance's actual Compose project.
  // The opened store's identity is authoritative and is compared below.
  const composeProject = await expectedNativeComposeProject({
    projectRoot,
    instance: options.instance ?? null,
  });
  const runtimeMetadata = nativeComposeRuntimeMetadataSelection({
    instance: options.instance ?? null,
    composeProject,
  });
  const acquire = () =>
    acquireNativeComposeFilePlanningInputs({
      projectRoot,
      profiles: options.profiles,
      explicitOverlay: options.overlay,
      runtimeMetadata,
      signal,
    });
  let inputs = await acquire();
  assertSelectedWorkloads(inputs);
  assertNativeComposeSupported({
    plan: inputs.result.plan,
    environmentPlan: inputs.result.environment_plan,
    projectRoot,
    runtimeIdentity: "native-preflight",
    generationIdentity: "0".repeat(32),
    ownerToken: "0".repeat(32),
    routingResolution: inputs.result.routing_resolution,
    declaredWorkloads: inputs.result.declared_workloads,
    filePlan: inputs.result.file_plan,
    beforeHooksOwned: true,
  });
  const hooks = [
    ...selectNativeComposeBeforeHooks(inputs.result.plan),
    ...selectNativeComposeAfterHooks(inputs.result.plan),
    ...selectNativeComposeDownHooks(inputs.result.plan).before,
    ...selectNativeComposeDownHooks(inputs.result.plan).after,
  ];
  assertNativeComposeFileRunSupported({
    operation: options.operation,
    plan: inputs.result.plan,
  });
  assertNativeComposeBeforeHookBindings({
    hooks,
    environmentPlan: inputs.result.environment_plan,
  });
  if (options.operation === "run" && hooks.length > 0) {
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message:
        "Native Compose run with authored host hooks is not supported in this slice. No hook or engine operation ran. Values omitted.",
    });
  }
  assertRunNetworkPlanSupported({ options, plan: inputs.result.plan });
  const store = await openNativeComposeGenerationStore({
    projectRoot,
    instance: options.instance ?? null,
    mode: "prepare",
  });
  try {
    if (store.identity.composeProject !== composeProject) {
      return invalid();
    }
    return await store.withMutation(async (mutation) => {
      const current = await store.loadCurrent();
      assertStartupAvailable(current, options);
      const previous = current.stopped ? [] : await savedRouteDocuments(store);
      assertNativeComposeFileRunSupported({
        operation: options.operation,
        plan: inputs.result.plan,
        previous,
      });
      assertRoutedRunAvailable(
        options,
        current,
        previous,
        inputs.result.plan.routes !== undefined ||
          inputs.result.plan.open !== undefined
      );
      const operation = options.operation;
      if (!startupOperation(operation)) {
        return invalid();
      }
      if (operation !== "run") {
        if (
          (current.generation !== null && !current.stopped) ||
          current.pending !== null
        ) {
          await assertAuthoredComposeLaunchEngine({
            projectRoot,
            composeProject: store.identity.composeProject,
            requireVerifiedWhenActive: true,
          });
        }
        assertNetworkPolicyPlanTransition({
          plan: inputs.result.plan,
          identity: store.identity,
          previous,
        });
      }
      const storage = await prepareNativeComposeCommandStorage({
        store,
        mutation,
        operation,
        signal,
        selected: nativeComposePlanStorage({
          storage: inputs.result.plan.storage,
          runtimeIdentity: store.identity.composeProject,
        }),
        assertFresh: async () => {
          await inputs.assertFresh();
        },
      });
      const prepared = await prepareBeforeHooks({
        inputs,
        acquire,
        mutation,
        store,
        options,
        projectRoot,
        signal,
      });
      if (prepared.code !== 0) {
        return prepared.code;
      }
      inputs = prepared.inputs;
      const reusableUp = await unchangedUnroutedUp({
        options,
        current,
        inputs,
        store,
        projectRoot,
      });
      const existingRun =
        options.operation === "run" ? current.generation : null;
      const existing = existingRun ?? reusableUp?.generation ?? null;
      const reservation = existing ? null : mutation.reserveGeneration();
      const generationId = existing?.generationId ?? reservation?.generationId;
      if (!generationId) {
        return invalid();
      }
      const files = reservation
        ? await prepareNativeComposeCommandFiles({
            mutation,
            store,
            reservation,
            inputs,
            profiles: options.profiles,
            explicitOverlay: options.overlay,
            runtimeMetadata,
            signal,
          })
        : null;
      try {
        return await prepareNativeComposeDelivery({
          options,
          mutation,
          store,
          inputs,
          acquire,
          projectRoot,
          existing,
          existingRun,
          reservation,
          generationId,
          files,
          previous,
          signal,
          storage,
        });
      } catch (error) {
        await files?.rollback().catch(() => {
          /* Unproved rollback retains material; preserve the original failure. */
        });
        throw error;
      } finally {
        await files?.close();
      }
    });
  } finally {
    await store.close();
  }
}

type AcquiredComposeInputs = NativeComposeExecutionInputs;

/** Exact private correspondence permits reuse; it never bypasses effects or readiness. */
async function unchangedUnroutedUp(opts: {
  readonly options: NativeComposeCommandOptions;
  readonly current: Awaited<
    ReturnType<NativeComposeGenerationStore["loadCurrent"]>
  >;
  readonly inputs: AcquiredComposeInputs;
  readonly store: NativeComposeGenerationStore;
  readonly projectRoot: string;
}) {
  const generation = opts.current.generation;
  if (
    opts.options.operation !== "up" ||
    opts.current.stopped ||
    !generation ||
    generation.inputRevision !== opts.inputs.inputRevision ||
    nativeFilePlanningRequired(opts.inputs.result.plan) ||
    opts.inputs.result.plan.routes !== undefined ||
    opts.inputs.result.plan.open !== undefined
  ) {
    return null;
  }
  if (requiresDispatchBoundAuthoredGeneration()) {
    return null;
  }
  const priorLaunch = await readProjectRuntimeStateEntry({
    projectDir: resolve(opts.projectRoot, ".hack"),
    composeProject: opts.store.identity.composeProject,
  }).catch(() => null);
  if (requiresDispatchBoundAuthoredGeneration({ priorLaunch })) {
    return null;
  }
  const saved = await opts.store.readGenerationDocument(generation);
  if (
    readNativeComposeRouteMetadata({
      generationId: generation.generationId,
      document: saved,
    })
  ) {
    return null;
  }
  const values = await opts.inputs.resolveManagedValues();
  const rendered = renderNativeCompose({
    plan: opts.inputs.result.plan,
    environmentPlan: opts.inputs.result.environment_plan,
    projectRoot: opts.projectRoot,
    runtimeIdentity: opts.store.identity.composeProject,
    generationIdentity: generation.generationId,
    ownerToken: opts.store.identity.ownerToken,
    managedValues: values,
    routingResolution: opts.inputs.result.routing_resolution,
    declaredWorkloads: opts.inputs.result.declared_workloads,
    filePlan: opts.inputs.result.file_plan,
    beforeHooksOwned: true,
  });
  const buildExecution = prepareNativeComposeBuildExecution({
    document: rendered.document,
    projectRoot: opts.projectRoot,
    composeProject: opts.store.identity.composeProject,
    ownerToken: opts.store.identity.ownerToken,
  });
  const document = bindNativeComposeDownHooks({
    inputs: opts.inputs,
    profiles: rendered.profiles,
    explicitOverlay: opts.options.overlay,
    document: buildExecution.document,
  });
  return JSON.stringify(generation.profiles) ===
    JSON.stringify(rendered.profiles) &&
    JSON.stringify(saved) === JSON.stringify(document)
    ? { generation, rendered }
    : null;
}

/**
 * An uncertain effect keeps its pending generation, so a plain `down` has no
 * saved generation to stop and a retried `up` refuses the pending one. The
 * printed recovery is therefore the explicit owned stop, `down --recover`.
 * JSON keeps the closed codes and messages; text uses the shared blocker.
 */
function reportNativeStartupIncomplete(opts: {
  readonly afterHookCode: number | undefined;
  readonly options: NativeComposeCommandOptions;
}): number {
  const command = nativeComposeHookCommand("down", opts.options);
  if (opts.afterHookCode === undefined || opts.afterHookCode === 0) {
    throw new HackCliError({
      code: "E_STARTUP_INCOMPLETE",
      message:
        "Native Compose execution is incomplete; inspect saved state and use explicit owned stop recovery before retrying.",
      // The engine effect is unknown: no workload may be running, so the
      // blocker names what is certainly retained, the pending start.
      startBlocker: {
        thing: "project",
        problem: "startup incomplete · pending start retained",
        needs: "this start needs the pending start stopped first",
        command,
      },
    });
  }
  if (opts.options.json) {
    emitCliResult({
      result: errorResult({
        code: "E_LIFECYCLE_FAILED",
        message:
          "Native host after hook failed; startup remains incomplete and saved ownership is retained. Values omitted.",
      }),
    });
  } else {
    writeStartBlocker({
      thing: "lifecycle",
      problem: "hook failed",
      which: `after, exit ${opts.afterHookCode}`,
      needs:
        "stop the retained services, then fix the failing hook and retry this start",
      command,
    });
  }
  return opts.afterHookCode;
}

function preparedAfterHookPhase(opts: {
  readonly inputs: AcquiredComposeInputs;
  readonly acquire: () => Promise<AcquiredComposeInputs>;
  readonly projectRoot: string;
  readonly signal: AbortSignal;
  readonly json: boolean;
  readonly document: PrivateDocument;
  readonly generation: NativeComposeGeneration;
  readonly selection: NativeComposeOwnershipOptions;
  readonly routing: NativeComposeRoutingOwner | null;
}) {
  let code: number | undefined;
  if (selectNativeComposeAfterHooks(opts.inputs.result.plan).length === 0) {
    return {
      afterHooks: undefined,
      afterReadiness: undefined,
      code: () => code,
    };
  }
  return {
    code: () => code,
    afterHooks: {
      prepare: async () => {
        const execute = await prepareNativeComposeAfterHooks(opts);
        return async () => {
          const result = await execute();
          code = result.value;
          return result;
        };
      },
    },
    afterReadiness: async () => {
      await assertNativeComposeAfterInputsUnchanged(opts);
      const observed = await assertNativeComposeOwned(opts.selection);
      if (!ready(opts.document, observed, opts.generation)) {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message:
            "Native workloads are no longer ready after host hooks; startup remains incomplete. Values omitted.",
        });
      }
      await opts.routing?.verifyTransition({
        deadline: Date.now() + resolveComposeStartupTimeoutMs(),
      });
    },
  };
}

function assertSelectedWorkloads(inputs: AcquiredComposeInputs): void {
  if (Object.keys(inputs.result.environment_plan.workloads).length === 0) {
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message:
        "The selected native Compose profile has no workloads to execute.",
    });
  }
}

function nativeComposeHookCommand(
  action: "down" | "ps" | "up",
  options: NativeComposeCommandOptions
): string | undefined {
  if (
    !canPrintStartSelection({
      path: options.path,
      project: options.project,
      branch: options.instance,
      services: options.services,
    })
  ) {
    return;
  }
  const flags: string[] = [];
  if (action === "down") {
    flags.push("--recover");
  }
  if (action === "up") {
    if (options.detach) {
      flags.push("--detach");
    }
    if (options.overlay !== undefined) {
      flags.push(`--env=${options.overlay ?? "base"}`);
    }
    if (options.profiles?.length) {
      flags.push(`--profile=${options.profiles.join(",")}`);
    }
    if (options.services?.length) {
      flags.push("--", ...options.services);
    }
  }
  return scopedHackCommand(
    action,
    {
      path: options.path,
      project: options.project,
      branch: options.instance,
    },
    flags
  );
}

function uncertainNativeHookBlocker(options: NativeComposeCommandOptions) {
  return {
    thing: "lifecycle",
    problem: "native hook may have run",
    which: "recovery unavailable",
    needs: "startup is blocked without replay · inspect the saved state",
    command: nativeComposeHookCommand("ps", options),
  };
}

function assertStartupAvailable(
  current: Awaited<ReturnType<NativeComposeGenerationStore["loadCurrent"]>>,
  options: NativeComposeCommandOptions
) {
  if (current.storageWitnessesPending) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
  if (current.beforeHooksPending) {
    throw new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native host hook completion remains uncertain; startup is blocked without replay. Hook recovery is not supported in this slice. Values omitted.",
      startBlocker: uncertainNativeHookBlocker(options),
    });
  }
  if (current.pending !== null) {
    throw new NativeComposeGenerationError("E_NATIVE_COMPOSE_UNCERTAIN");
  }
}

async function prepareBeforeHooks(opts: {
  readonly inputs: AcquiredComposeInputs;
  readonly acquire: () => Promise<AcquiredComposeInputs>;
  readonly mutation: NativeComposeMutation;
  readonly store: NativeComposeGenerationStore;
  readonly options: NativeComposeCommandOptions;
  readonly projectRoot: string;
  readonly signal: AbortSignal;
}) {
  let inputs = opts.inputs;
  const { acquire, mutation, options, projectRoot, signal } = opts;
  const hooks = selectNativeComposeBeforeHooks(inputs.result.plan);
  if (hooks.length === 0) {
    return { inputs, code: 0 };
  }
  const admitted = hookSelectionIdentity(inputs);
  // Credential approval and private delivery precede the effect journal: a rejected
  // approval must not leave ambiguous hook effects when no command could have spawned.
  const managedValues = new Map<string, Readonly<Record<string, string>>>();
  for (const hook of hooks) {
    managedValues.set(hook.name, await inputs.resolveHostValues(hook.name));
  }
  assertNativeComposeBeforeHookBindings({
    hooks,
    environmentPlan: inputs.result.environment_plan,
    managedValues,
  });
  const result = await mutation.runBeforeHooks({
    assertFresh: inputs.assertFresh,
    effect: () =>
      runNativeComposeBeforeHooks({
        hooks,
        projectRoot,
        environmentPlan: inputs.result.environment_plan,
        resolveHostValues: (name) => {
          const values = managedValues.get(name);
          if (!values) {
            throw new NativeComposeHostHookError();
          }
          return Promise.resolve(values);
        },
        signal,
        timeoutMs: resolveComposeStartupTimeoutMs(),
        json: options.json === true,
      }),
  });
  if (result.outcome !== "complete") {
    throw new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native host hook completion is uncertain; startup is blocked without replay. Hook recovery is not supported in this slice. Values omitted.",
      startBlocker: uncertainNativeHookBlocker(options),
    });
  }
  if (result.value !== 0) {
    const message =
      "Native host before hook failed; no engine startup ran. Values omitted.";
    if (options.json) {
      emitCliResult({
        result: errorResult({ code: "E_LIFECYCLE_FAILED", message }),
      });
    } else {
      writeUpHookBlocker(
        "before",
        result.value,
        undefined,
        nativeComposeHookCommand("up", options)
      );
    }
    return { inputs, code: result.value };
  }
  // Hooks may deliberately write managed env/local bindings. Reacquire every owner;
  // changed identity or hook selection must not skip a newly authored sequence.
  inputs = await acquire();
  assertSelectedWorkloads(inputs);
  if (hookSelectionIdentity(inputs) !== admitted) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message:
        "Native project identity or hook selection changed during before hooks; no engine startup ran. Values omitted.",
    });
  }
  assertNativeComposeSupported({
    plan: inputs.result.plan,
    environmentPlan: inputs.result.environment_plan,
    projectRoot,
    runtimeIdentity: opts.store.identity.composeProject,
    generationIdentity: "0".repeat(32),
    ownerToken: opts.store.identity.ownerToken,
    beforeHooksOwned: true,
    routingResolution: inputs.result.routing_resolution,
    declaredWorkloads: inputs.result.declared_workloads,
    filePlan: inputs.result.file_plan,
  });
  assertNativeComposeBeforeHookBindings({
    hooks: selectNativeComposeBeforeHooks(inputs.result.plan),
    environmentPlan: inputs.result.environment_plan,
  });
  return { inputs, code: 0 };
}

function hookSelectionIdentity(inputs: NativeComposeExecutionInputs): string {
  const plan = inputs.result.plan;
  return JSON.stringify({
    name: plan.name,
    source: plan.source,
    worktree: plan.worktree,
    profiles: plan.selected_profiles,
    host: plan.host,
  });
}

function validateNativeOptions(options: NativeComposeCommandOptions): boolean {
  if (
    options.unsupportedOptions ||
    options.services?.length ||
    (options.operation === "logs" &&
      options.logFormat !== undefined &&
      options.logFormat !== "plain") ||
    (options.operation === "up" && !(options.detach || options.json))
  ) {
    throw new CliUsageError(
      "This native Compose slice requires whole-project detached startup and refuses unsupported lifecycle, pruning, browser or log options."
    );
  }
  const prepare = ["up", "restart", "run"].includes(options.operation);
  if (!prepare && (options.overlay !== undefined || options.profiles?.length)) {
    throw new CliUsageError(
      "Saved native Compose operations use the retained generation; env/profile changes require up or restart."
    );
  }
  if (options.recover && options.operation !== "down") {
    throw new CliUsageError(
      "Native Compose interrupted ownership recovery currently requires down --recover."
    );
  }
  return prepare;
}

function canAuthoredComposeAcceptUp(
  options: NativeComposeCommandOptions
): boolean {
  if (options.composeUsageRefusal !== undefined) {
    return false;
  }
  try {
    validateNativeOptions(options);
    return true;
  } catch {
    return false;
  }
}

/**
 * An authored project's `run` refuses an empty `--env` or `--profile` with the
 * same closed E_USAGE line as a native-backend run, so every native run agrees.
 * Without this, the Compose-backend authored path would read `--env ""` as the
 * base env and `--profile ""` as no profiles. `input` carries the raw `--env`
 * text and the parsed `--profile` list, where an all-empty list is `[]`. The
 * native backend refuses earlier, before any dispatch; legacy Compose
 * projects never reach this, and there an empty `--env` still means base.
 */
function refuseEmptyAuthoredRunSelection(
  input: NativeComposeCommandOptions
): void {
  if (input.operation !== "run") {
    return;
  }
  const emptyEnv =
    typeof input.overlay === "string" && input.overlay.trim() === "";
  if (emptyEnv || input.profiles?.length === 0) {
    throw new HackCliError({
      code: "E_USAGE",
      message: NATIVE_RUN_EMPTY_SELECTION_REFUSAL,
    });
  }
}

/** The backend `requireNativeComposeBackend` accepts: compose, or unset. */
function isComposeBackend(): boolean {
  const backend = activeRuntimeEngine().engine;
  return backend === undefined || backend === "compose";
}

/**
 * `tools`, `requires` and `min_cli_version` for a native-format project on
 * the Compose backend: checked before up/restart/run after usage errors and
 * before any other output, with the legacy codes and messages (HACK-2854). Legacy projects
 * check these only on the Compose path, so the native backend is left as it
 * is for both formats. Native projects have no remotes, so as in a legacy
 * project without selected remotes, `requires` checks run no host commands.
 * Returns false when the check refused (already reported).
 */
async function composeBackendPrerequisitesMet(
  options: NativeComposeCommandOptions,
  projectRoot: string
): Promise<boolean> {
  if (
    !(
      (options.operation === "up" ||
        options.operation === "restart" ||
        options.operation === "run") &&
      isComposeBackend()
    )
  ) {
    return true;
  }
  let read: Awaited<ReturnType<typeof readProjectSettings>>;
  try {
    read = await readProjectSettings(
      await inspectProjectInputsAtRoot({ projectRoot })
    );
  } catch (error: unknown) {
    return throwNativeComposeCommandError(error);
  }
  return await enforceProjectPrerequisites(
    read?.settings.prerequisites,
    options.json === true,
    projectRoot
  );
}

export async function hasExistingAuthoredNativeState(opts: {
  readonly projectRoot: string;
  readonly instance: string | null;
}): Promise<boolean> {
  const runtime = resolveNativeRuntimeSelection();
  if (!runtime) {
    return false;
  }
  try {
    const root = await realpath(opts.projectRoot);
    const projectDir = join(root, ".hack");
    if (
      await nativeRuntimeFirstRun({
        home: runtime.home,
        projectRoot: root,
        projectDir,
      })
    ) {
      return false;
    }
    const scope = {
      projectRoot: root,
      projectDir,
      branch: opts.instance,
      nativeHome: runtime.home,
    };
    if ((await loadNativeAuthoredProjectRun(scope)) !== null) {
      return true;
    }
    if ((await loadNativeStartupRun(scope)) !== null) {
      return true;
    }
    return await nativeProjectStartupPending(scope);
  } catch {
    return true;
  }
}

/** Dispatch native authored inputs before any legacy context or registry mutation. */
export async function tryNativeComposeCommand(
  input: NativeComposeCommandOptions
): Promise<number | null> {
  return await withNativeComposePhaseTrace(() =>
    dispatchNativeComposeCommand(input)
  );
}

async function dispatchNativeComposeCommand(
  input: NativeComposeCommandOptions
): Promise<number | null> {
  // Capture the CLI selection once: explicit base is null, omission inherits.
  // Adoption still checks the original request before authored dispatch.
  const options = {
    ...input,
    overlay:
      input.overlay === null
        ? null
        : resolveRequestedEnvName({ envOption: input.overlay }),
  };
  const adopted = await tryLegacyComposeAdoptedCommand(input);
  if (adopted !== null) {
    return adopted;
  }
  const selected = await selectNativeComposeProject(options);
  if (!selected) {
    return null;
  }
  const composeBackend = isComposeBackend();
  const warnLocalDirectories = async () => {
    if (options.operation === "up" || options.operation === "restart") {
      const warn = (line: string) => process.stderr.write(`${line}\n`);
      await warnLocalDirectoriesNotApplied({
        projectRoot: selected.projectRoot,
        kind: "authored or imported",
        warn,
      });
      // A detached native owner's output is not shown: its launcher reports
      // these instead, once.
      if (composeBackend || !isNativeDetachedOwnerProcess()) {
        await warnNativeSettingsNotApplied({
          projectRoot: selected.projectRoot,
          backend: composeBackend ? "compose" : "native",
          warn,
        });
      }
    }
  };
  if (composeBackend && options.composeUsageRefusal !== undefined) {
    throw new CliUsageError(options.composeUsageRefusal);
  }
  if (!composeBackend) {
    await warnLocalDirectories();
  }
  refuseEmptyAuthoredRunSelection(input);
  let native: number | null;
  try {
    native = await tryNativeAuthoredCommand({ options, selected });
  } catch (error: unknown) {
    const selection = activeRuntimeEngine();
    if (
      options.operation === "up" &&
      !isNativeDetachedOwnerProcess() &&
      selection.engine_source === "default-native" &&
      isPrestartNativeProjectUnsupported(error) &&
      canAuthoredComposeAcceptUp(options) &&
      !(await hasExistingAuthoredNativeState({
        projectRoot: selected.projectRoot,
        instance: options.instance ?? null,
      }))
    ) {
      const dockerReachable = await isDockerComposeReachable({
        cwd: selected.projectRoot,
      });
      const decision = decideNativeRefusalFallback({
        selection,
        error,
        dockerReachable,
      });
      if (decision.action === "fallback-compose") {
        process.stderr.write(`${decision.notice}\n`);
        return await runWithEffectiveRuntimeEngine(decision.selection, () =>
          dispatchNativeComposeCommand(input)
        );
      }
      if (
        decision.reason === "docker_unreachable" &&
        error instanceof HackCliError
      ) {
        throw formatDockerUnreachableRefusal(error);
      }
    }
    throw error;
  }
  if (native !== null) {
    return native;
  }
  requireNativeComposeBackend({ backend: activeRuntimeEngine().engine });
  const prepare = validateNativeOptions(options);
  // Usage errors first, then prerequisites, then any other output: the
  // legacy Compose order.
  if (!(await composeBackendPrerequisitesMet(options, selected.projectRoot))) {
    return 1;
  }
  await warnLocalDirectories();
  const controller = new AbortController();
  let signalExit: number | undefined;
  const cancel = (code: number) => {
    signalExit ??= code;
    controller.abort();
  };
  const interrupt = () => cancel(130);
  const terminate = () => cancel(143);
  process.on("SIGINT", interrupt);
  process.on("SIGTERM", terminate);
  try {
    if (prepare) {
      return await prepareCommand({
        options,
        projectRoot: selected.projectRoot,
        signal: controller.signal,
      });
    }
    const store = await openNativeComposeGenerationStore({
      projectRoot: selected.projectRoot,
      instance: options.instance ?? null,
      mode: "saved",
    });
    try {
      return await savedCommand({ options, store, signal: controller.signal });
    } finally {
      await store.close();
    }
  } catch (error: unknown) {
    if (
      signalExit !== undefined &&
      options.operation === "ps" &&
      options.psWide !== undefined &&
      !options.json
    ) {
      return signalExit;
    }
    return throwNativeComposeCommandError(error);
  } finally {
    process.off("SIGINT", interrupt);
    process.off("SIGTERM", terminate);
  }
}

function nativeComposeCommandFailureCode(
  error:
    | NativeComposeGenerationError
    | NativeComposeOwnershipError
    | NativeComposeBuildError,
  diagnostic: NativeComposeEffectRefusal | undefined
): HackCliError["code"] {
  switch (error.code) {
    case "E_NATIVE_COMPOSE_UNCERTAIN":
      return diagnostic?.stage === "compose-readiness" &&
        diagnostic.reason === "probe-timeout"
        ? "E_RECOVERY_REQUIRED"
        : "E_CONFIG_INVALID";
    case "E_NATIVE_COMPOSE_PROBE_TIMEOUT":
      return "E_COMPOSE_FAILED";
    default:
      return "E_CONFIG_INVALID";
  }
}

function throwNativeComposeCommandError(error: unknown): never {
  if (error instanceof NativeConfigCompilerError) {
    throw new HackCliError({
      code:
        error.code === "E_NATIVE_PROJECT_UNSUPPORTED"
          ? error.code
          : "E_CONFIG_INVALID",
      message: error.message,
    });
  }
  if (error instanceof NativeComposeProxyAccessError) {
    throw new HackCliError({ code: error.code, message: error.message });
  }
  const environmentName = renderNativeEnvironmentNameError(error);
  if (environmentName) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: environmentName,
      detail: { reason: "environment_name_not_portable" },
    });
  }
  if (error instanceof NativeComposeHostHookError) {
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: error.message,
    });
  }
  if (
    error instanceof NativeComposeGenerationError ||
    error instanceof NativeComposeOwnershipError ||
    error instanceof NativeComposeBuildError
  ) {
    const diagnostic = nativeComposeEffectRefusal(error);
    throw new HackCliError({
      code: nativeComposeCommandFailureCode(error, diagnostic),
      message: error.message,
      ...(diagnostic
        ? { detail: { native_compose_effect_refusal: diagnostic } }
        : {}),
    });
  }
  if (error instanceof NativeComposeRenderError) {
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message:
        "Native Compose does not yet support this selected workload contract; no engine operation ran. Values omitted.",
    });
  }
  if (
    error instanceof NativeComposeRoutingError ||
    error instanceof NativeComposeRouteClaimError
  ) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message:
        "Native Compose routing admission or verification failed; routing claims and owned state are preserved as required. Values omitted.",
    });
  }
  if (error instanceof HackCliError || error instanceof CliUsageError) {
    throw error;
  }
  // An unclassified failure (for example a storage-carrier refusal) keeps the
  // closed boundary its owner issued; the code and fixed text are unchanged.
  const diagnostic = nativeComposeEffectRefusal(error);
  throw new HackCliError({
    code: "E_COMPOSE_FAILED",
    message:
      "Native Compose operation failed; saved ownership and persistent data are retained. Values omitted.",
    ...(diagnostic
      ? { detail: { native_compose_effect_refusal: diagnostic } }
      : {}),
  });
}
