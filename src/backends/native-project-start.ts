import { createHash, randomBytes } from "node:crypto";
import { rm, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { noteActivityFailedServices } from "../lib/activity-log.ts";
import type { BranchDroppedSites } from "../lib/branch-hosts.ts";
import { currentLauncherCommand } from "../lib/candidate-launcher.ts";
import { ClosedCliError, HackCliError } from "../lib/cli-result.ts";
import { beginUpTiming } from "../lib/command-timings.ts";
import {
  type ComposeEnvFingerprintRecord,
  withComposeServiceEnvFingerprints,
} from "../lib/compose-env-fingerprint.ts";
import { isRecord } from "../lib/guards.ts";
import { appendLifecycleLogRecord } from "../lib/lifecycle-runtime.ts";
import {
  type NativeAppendRollback,
  nativeAppendRollback,
} from "../lib/native-append-cancellation.ts";
import { nativeAppendNotices } from "../lib/native-append-notices.ts";
import {
  isNativeDetachedOwnerProcess,
  nativeDetachedUnitFinished,
  nativeDetachedUpAppendCancelled,
  nativeDetachedUpBranchDropped,
  nativeDetachedUpFailedServices,
  nativeDetachedUpHotReload,
  nativeDetachedUpProfileNotice,
  nativeDetachedUpShellVariables,
  nativeDetachedUpSupersededFailure,
  nativeShellForwardingNotice,
  reportNativeImageDownloadWait,
  reportNativeImageNotice,
  reportNativeImageWork,
  reportNativeStartLeaseWait,
} from "../lib/native-detached-up.ts";
import { NativeInPlaceRestartFailedError } from "../lib/native-in-place-restart-failure.ts";
import {
  describeNativeProcessRefusals,
  type NativeProcessRefusal,
  requireWrappableNativeProcesses,
} from "../lib/native-process-wrappers.ts";
import {
  nativeCombinedTempDirectory,
  nativeRuntimeTempDirectory,
  sweepAbandonedNativeCombinedDirectories,
} from "../lib/native-runtime-temp.ts";
import {
  type NativeExitedService,
  NativeServiceExitedError,
  nativeExitedServices,
} from "../lib/native-service-exited.ts";
import { nativeStartOutcomeUnknown } from "../lib/native-up-refusals.ts";
import { adaptNativeAwsEnvironment } from "./native-aws-environment.ts";
import { scheduleNativeAwsExpiryWarnings } from "./native-aws-expiry.ts";
import {
  type NativeReadyLossWithheld,
  nativeCrossBootRecoverable,
  nativeReadyLossWithheld,
  parseNativeForegroundOwner,
} from "./native-cross-boot-recovery.ts";
import type { NativeDependencyOwnerResolver } from "./native-dependency-owners.ts";
import { emptyNativeDependencyPlanId } from "./native-dependency-plan.ts";
import {
  awaitNativeEndedBootOwner,
  NATIVE_ENDED_BOOT_OWNER_WAIT_MS,
  nativePoolBootProvenEnded,
} from "./native-ended-boot-owner.ts";
import { nativeExecutableDigests } from "./native-executable-hash.ts";
import {
  adaptNativeGcloudEnvironment,
  hasNativeGcloudCredentialMount,
  type NativeGcloudSelection,
} from "./native-gcloud-environment.ts";
import {
  NATIVE_START_FRONTEND_SLACK_MS,
  NATIVE_START_STATUS_INTERVAL_MS,
  NATIVE_START_STATUS_STALE_MS,
  nativeGraphTimeoutDetail,
  nativeReadinessGoals,
  nativeStartBudgetSeconds,
  watchNativeStartupStatus,
} from "./native-graph-start-budget.ts";
import {
  emitPoolHotReloadIgnoreWarnings,
  nativeHotReloadNoticeFromPool,
  renderNativeHotReloadNotice,
} from "./native-hot-reload-notice.ts";
import {
  admitNativeHttpProbe,
  isInferredNativeRouteProbe,
} from "./native-http-probe-admission.ts";
import {
  acquireNativeHttpsLease,
  NativeHttpsLeaseAcquisitionError,
  type NativeHttpsLeaseIdentity,
  recoverNativeHttpsLease,
} from "./native-https-owner.ts";
import { readNativePoolRecord } from "./native-https-pool-boot.ts";
import { reportNativeIgnoredSettingNotices } from "./native-ignored-setting-notices.ts";
import {
  batchImageFailure,
  NATIVE_IMAGE_ENSURE_TIMEOUT_MS,
  NativeImageBatchError,
  nativeImagePolicyArgs,
  nativeImageRegistryReason,
} from "./native-image-policy.ts";
import { nativeImageBlocker, offlineTagNotice } from "./native-image-tags.ts";
import {
  type NativePreparedBase,
  preparedBaseArguments,
} from "./native-prepared-base.ts";
import { nativePrivateEnvironmentPayload } from "./native-private-environment-payload.ts";
import {
  type NativeProfileNotice,
  type NativeProfileNoticeSource,
  type NativeProfileSelection,
  nativeInactiveServices,
  nativeNoticeProfileNames,
  renderNativeProfileNotice,
} from "./native-profile-selection.ts";
import { prepareNativeProjectAdaptation } from "./native-project-adaptation.ts";
import {
  admitNativeProjectBuilds,
  buildNativeProjectImages,
  invokeNativeBuild,
  NativeBuildRegistryError,
  type NativeBuildRequest,
  type NativeBuildSettlement,
  type NativeVerifiedBuild,
  nativeBuildsEnabled,
  nativeRebuildRequested,
  nativeServiceActive,
  pinVerifiedNativeBuilds,
  reclaimNativeBuildImagesAfterRebuild,
  refuseEmulatedBuilds,
  refuseManagedSecretBuildArguments,
} from "./native-project-builds.ts";
import {
  nativeSharedSourceFlags,
  nativeStartCacheSource,
} from "./native-project-cache.ts";
import {
  discoverNativeHostDependency,
  discoverNativeOwnedHostDependency,
  type NativeDependencyWaitProgress,
  type NativeHostDependency,
  nativeDependencyStartupWait,
  prepareNativeDependencyServices,
  readNativeHostDependencies,
} from "./native-project-dependencies.ts";
import {
  admitNativeDownHookGeneration,
  createNativeForegroundDownHooks,
} from "./native-project-down-hooks.ts";
import { discardUnpublishedNativeStart } from "./native-project-failed-start.ts";
import {
  admitNativeProjectFinalization,
  beginNativeProjectFinalization,
  captureNativeProjectFinalization,
  waitNativeProjectFinalization,
} from "./native-project-finalization.ts";
import {
  createNativeForegroundStop,
  type NativeForegroundStop,
  type NativeForegroundStopCommands,
  nativeForegroundStopSignals,
} from "./native-project-foreground-stop.ts";
import {
  activeNativeHttpsFrontend,
  inspectActiveNativeHttpsOwner,
  isNativeHttpsProbePath,
} from "./native-project-https.ts";
import { admitNativeProjectImages } from "./native-project-image-admission.ts";
import {
  mergeNativeShellEnvironment,
  type NativeProjectInput,
  nativeReviewedActiveServices,
  prepareNativeProjectInput,
  requireNativeShellDeliveryFits,
  selectActiveNativeProjectInput,
} from "./native-project-input.ts";
import {
  inspectNativeProjectGraph,
  isNativeProviderBusy,
  observeStartingNativeProjectGraph,
} from "./native-project-inspect.ts";
import {
  applyNativeInternalHostAliases,
  type NativeHostAliasSource,
  nativeServiceHostAliases,
  requireNativeHostAliasBindings,
} from "./native-project-internal-hosts.ts";
import {
  NativePartialShutdownError,
  recoverNativeInterruptedStartupCleanup,
} from "./native-project-interrupted-cleanup.ts";
import { validateNativeAllowedHosts } from "./native-project-network.ts";
import {
  describeNativeFailureAfterStarted,
  nativeFailedServicesLabel,
  nativeFailureAfterStarted,
  nativeFailureRetryNotice,
  nativeProjectPs,
} from "./native-project-observe.ts";
import {
  ensuredPlatformAccepted,
  type NativeEmulationPolicy,
  nativeAmd64EmulationUpArgs,
  nativeEmulationPolicy,
  nativeEnsureImageArgs,
} from "./native-project-platform.ts";
import {
  checkNativeLoopbackPorts,
  nativeBridgeSocketCount,
  nativeClosingPortAddresses,
  nativePortPublicationCount,
  reviewedNativeLoopbackPorts,
} from "./native-project-ports.ts";
import { serveNativeProjectGraph } from "./native-project-process.ts";
import { selectNativeProjectRestore } from "./native-project-restore.ts";
import { selectNativeRetainedImages } from "./native-project-retained-images.ts";
import {
  confirmRunningRetainedGraph,
  preflightAfterFailedStart,
  preflightNativeRetainedStartup,
  recordLostRemovalOf,
  reselectNativeRetainedStartup,
  runtimeUpJoiningChangedPool,
  verifyNativeResumedRetainedGraph,
  verifyNativeRetainedMapping,
} from "./native-project-retained-startup.ts";
import {
  type NativeProjectReview,
  prepareNativeReviewBranch,
  selectNativeProjectReviewIdentity,
  withNativeProjectReview,
} from "./native-project-review.ts";
import {
  hasOnlyNativeSupportedLabels,
  hasOnlyNativeSupportedLogging,
  nativeBridgeCapacity,
  reviewedNativeRoutes,
  unsupportedNativeLabelKeys,
} from "./native-project-routing.ts";
import {
  beginNativeProjectStartupObservation,
  describeNativeRunEnvironmentChange,
  loadNativeProjectRun,
  loadNativeRestartIntent,
  type NativeProjectRun,
  type NativeProjectRunScope,
  type NativeRunEnvironmentMarkers,
  nativeRunEnvironmentAvailable,
  nativeRunEnvironmentChange,
  nativeRunEnvironmentMarkers,
  nativeRunEnvironmentRemedy,
  normalizeNativeProfiles,
  prepareNativeProjectRunStorage,
  removeNativeProjectRun,
  saveNativeProjectRun,
} from "./native-project-run.ts";
import {
  nativeProjectRuntimeUpArgs,
  nativeRuntimeStatusStopped,
} from "./native-project-runtime-up.ts";
import { selectNativeEnvFile } from "./native-project-selection.ts";
import {
  classifyWokenServices,
  extractWokenContainerIdentity,
  isNativeWakeContainersChangedError,
  isSleepingReceiptPhase,
  matchesWokenContainerIdentity,
  type WokenContainerIdentity,
  waitForWokenReadiness,
  wakeNativeProjectRun,
} from "./native-project-sleep.ts";
import { preflightNativeProjectSource } from "./native-project-source-preflight.ts";
import {
  requireCapturedNativeSourceWithinLimit,
  requireNativeSourceWithinLimit,
} from "./native-project-source-size.ts";
import {
  type NativeVerifiedStaticStartReview,
  requireNativeStaticStartReview,
} from "./native-project-start-preflight.ts";
import {
  nativePublishedPortReached,
  waitPublishedPortsForward,
} from "./native-published-port-ready.ts";
import { recordNativeResourceOwner } from "./native-resource-runs.ts";
import {
  reportNativeManagedRestartNotices,
  reportNativeRestartPolicyNotices,
} from "./native-restart-policy-notices.ts";
import {
  invokeNativeRuntime,
  isNativeRuntimeStopError,
  NATIVE_BUILD_RETENTION_TIMEOUT_MS,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
  nativeIdlePoolNote,
  retainNativeRuntimeFailure,
} from "./native-runtime-client.ts";
import {
  applyNativeRuntimeMetadata,
  type NativeRuntimeMetadataSelection,
  verifyNativeRuntimeMetadataRoutes,
} from "./native-runtime-metadata.ts";
import { recoverExitedNativeRuntime } from "./native-runtime-preflight.ts";
import {
  monitorNativeServiceExits,
  type NativeServiceExit,
} from "./native-service-exit-monitor.ts";
import {
  markNativeStartLeaseRefusal,
  NATIVE_START_LEASE_WAIT_SECONDS,
  nativeStartLeaseRefusal,
} from "./native-start-lease.ts";
import {
  classifyNativeLostProvider,
  NATIVE_START_POOL_GRACE_MS,
  type NativeForegroundLossStage,
  type NativeStartPoolEnd,
  nativeForegroundPoolEndMessage,
  nativeLostVmCauseLine,
  watchNativeStartPool,
} from "./native-start-pool-watch.ts";
import { formatNativeStartupLogReport } from "./native-startup-logs.ts";

const SHA = /^[a-f0-9]{64}$/;
const OWNER = /^[a-f0-9]{32}$/;
const RUN = OWNER;
const IMAGE = /^sha256:[a-f0-9]{64}$/;
const BOOT_ID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
export type NativeHttpsSelection = {
  readonly caddyBinary: string;
  readonly caddySha256: string;
  readonly httpsPort: number;
};
export function validateHttpsSelection(
  selection: NativeHttpsSelection | undefined
): void {
  if (
    selection &&
    (!(
      isAbsolute(selection.caddyBinary) &&
      SHA.test(selection.caddySha256) &&
      Number.isInteger(selection.httpsPort)
    ) ||
      selection.httpsPort < 1 ||
      selection.httpsPort > 65_535)
  ) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message:
        "Native HTTPS requires an absolute HACK_NATIVE_CADDY_BINARY, SHA256 pin and explicit HTTPS port; values omitted.",
    });
  }
}
export function parseNativeHttpsSelection(
  env: Readonly<Record<string, string | undefined>>
): NativeHttpsSelection | undefined {
  const binary = env.HACK_NATIVE_CADDY_BINARY,
    hash = env.HACK_NATIVE_CADDY_SHA256,
    port = env.HACK_NATIVE_HTTPS_PORT;
  if (binary === undefined && hash === undefined && port === undefined) {
    return undefined;
  }
  if (
    binary === undefined ||
    hash === undefined ||
    port === undefined ||
    String(Number(port)) !== port
  ) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message:
        "Native HTTPS selection requires binary, SHA256 and port together; values omitted.",
    });
  }
  const selection = {
    caddyBinary: binary,
    caddySha256: hash,
    httpsPort: Number(port),
  };
  validateHttpsSelection(selection);
  return selection;
}
function runningNativePoolBootId(pool: unknown): string | undefined {
  return isRecord(pool) &&
    pool.phase === "running" &&
    pool.process_alive === true &&
    typeof pool.guest_boot_id === "string" &&
    BOOT_ID.test(pool.guest_boot_id)
    ? pool.guest_boot_id
    : undefined;
}

/** Bind shared ingress only after the native graph has an authoritative owner. */
async function acquireReadyHttps(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly selection: NativeHttpsSelection;
  readonly run: NativeProjectRun;
  readonly signal: AbortSignal;
  readonly invoke: typeof invokeNativeRuntime;
  readonly acquire: typeof acquireNativeHttpsLease;
  readonly expectedBoot?: string;
  /** The frontend lifetime's attempt, so the lease is recorded on that lifetime. */
  readonly attempt?: string;
  readonly onIntent: (identity: NativeHttpsLeaseIdentity) => Promise<void>;
}): Promise<Awaited<ReturnType<typeof acquireNativeHttpsLease>>> {
  const pool = await opts.invoke({
    runtime: opts.runtime,
    cwd: opts.runtime.home,
    args: ["runtime", "status", "--json"],
    timeoutMs: 5000,
    signal: opts.signal,
  });
  const bootId = runningNativePoolBootId(pool);
  if (
    !bootId ||
    (opts.expectedBoot !== undefined && bootId !== opts.expectedBoot)
  ) {
    throw new ClosedCliError(
      "Native HTTPS requires a verified running pool incarnation."
    );
  }
  requireActiveStartup(opts.signal);
  return await opts.acquire({
    runtime: opts.runtime,
    ...opts.selection,
    pool: { owner: opts.run.owner, bootId },
    lease: {
      run: opts.run.run,
      attempt: opts.attempt ?? randomBytes(16).toString("hex"),
      namespace: opts.run.namespace,
      planId: opts.run.planId,
    },
    onIntent: opts.onIntent,
  });
}
/**
 * Routes from the reviewed runtime plan. A plan that lacks the routed service
 * or its hostname list is malformed runtime output, refused as unconfirmed; a
 * routed service without an enabled reviewed HTTP probe, or one hostname with
 * conflicting probes, is the configuration refusal.
 */
function reviewedHttpsProbe(
  healthcheck: unknown,
  port: unknown
): { path: string; inferred?: true } {
  if (
    !(
      isRecord(healthcheck) &&
      healthcheck.disabled !== true &&
      isRecord(healthcheck.native_http) &&
      isNativeHttpsProbePath(healthcheck.native_http.path)
    )
  ) {
    throw refused();
  }
  const probe = healthcheck.native_http;
  const path = healthcheck.native_http.path;
  const inferred = isInferredNativeRouteProbe(probe, port);
  if (probe.policy !== undefined && !inferred) {
    throw refused();
  }
  return { path, ...(inferred ? { inferred: true as const } : {}) };
}
export function reviewedNativeHttpsRoutes(
  plan: unknown,
  services: ReadonlySet<string>
): readonly {
  hostname: string;
  path: string;
  service: string;
  inferred?: true;
}[] {
  if (!(isRecord(plan) && isRecord(plan.services))) {
    throw unconfirmed("the reviewed runtime plan");
  }
  const names = new Map<
    string,
    { path: string; service: string; inferred?: true }
  >();
  for (const name of services) {
    const service = plan.services[name];
    if (
      !(
        isRecord(service) &&
        isRecord(service.routing) &&
        Array.isArray(service.routing.hostnames)
      )
    ) {
      throw unconfirmed("the reviewed runtime plan");
    }
    const probe = reviewedHttpsProbe(service.healthcheck, service.routing.port);
    for (const hostname of service.routing.hostnames) {
      if (typeof hostname !== "string") {
        throw unconfirmed("the reviewed runtime plan");
      }
      const path = probe.path;
      if (
        names.has(hostname) &&
        (names.get(hostname)?.path !== path ||
          names.get(hostname)?.service !== name)
      ) {
        throw refused();
      }
      names.set(hostname, {
        path,
        service: name,
        ...(probe.inferred ? { inferred: true as const } : {}),
      });
    }
  }
  return [...names]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([hostname, route]) => ({ hostname, ...route }));
}
type Hooks = {
  readonly cleanup: () => Promise<void>;
  readonly ready?: (signal: AbortSignal) => Promise<void>;
  /**
   * The project's `down.before`/`down.after` commands, present only when it
   * declares them. Each resolves to the exit status after its child exited;
   * the signal cancels a running phase (a second interrupt).
   */
  readonly stop?: NativeForegroundStopCommands;
  /**
   * Names of the persistent `up.before` hooks and lifecycle processes that
   * may start host dependency listeners; a discovery-deadline refusal lists them.
   */
  readonly listenerHooks?: readonly string[];
};
type Dependencies = {
  directAvailable: (runtime: NativeRuntimeSelection) => Promise<boolean>;
  prepare: typeof prepareNativeProjectInput;
  prepareStorage: typeof prepareNativeProjectRunStorage;
  adaptAws: typeof adaptNativeAwsEnvironment;
  adaptGcloud: typeof adaptNativeGcloudEnvironment;
  /** Value-free operator notices (for example credential expiry); stderr by default. */
  warn: (line: string) => void;
  review: typeof withNativeProjectReview;
  /** May return the original-input identity the final review reuses. */
  staticReview: typeof requireNativeStaticStartReview;
  selectReview: typeof selectNativeProjectReviewIdentity;
  retainedImages: typeof selectNativeRetainedImages;
  serve: typeof serveNativeProjectGraph;
  https: typeof acquireNativeHttpsLease;
  recoverHttps: typeof recoverNativeHttpsLease;
  cleanupTemporary: (directory: string) => Promise<void>;
  invoke: typeof invokeNativeRuntime;
  /** Refuses captured source over the native source limit before any runtime work. */
  sourceSize: typeof requireNativeSourceWithinLimit;
  build: typeof invokeNativeBuild;
  load: typeof loadNativeProjectRun;
  loadRestart: typeof loadNativeRestartIntent;
  save: typeof saveNativeProjectRun;
  remove: typeof removeNativeProjectRun;
  finalization: typeof beginNativeProjectFinalization;
  admitFinalization: typeof admitNativeProjectFinalization;
  captureFinalization: typeof captureNativeProjectFinalization;
  waitFinalization: typeof waitNativeProjectFinalization;
  discardFailedStart: typeof discardUnpublishedNativeStart;
  admitDownHooks: typeof admitNativeDownHookGeneration;
  downHooks: typeof createNativeForegroundDownHooks;
  /** Poll interval of the ready graph's service exit monitor. */
  exitMonitorIntervalMs: number;
  /** How often a waiting start reads its graph status (HACK-2351). */
  startupStatusIntervalMs: number;
  /** Whether the pool record proves the run's owner's boot ended (HACK-2572). */
  poolBootEnded: (home: string) => Promise<boolean>;
  watchPool: typeof watchNativeStartPool;
  /** Whether a failed start lost its VM (HACK-2096); the pool record and the error. */
  classifyLostProvider: typeof classifyNativeLostProvider;
  /** How long a start waits for such an owner to go (HACK-2572). */
  endedBootOwnerWaitMs: number;
  /** Bound the wait for a failed start's own stop before retrying (HACK-2774). */
  failedStartDeadline: () => AbortSignal;
  /**
   * Whether a connection through one published loopback port reaches its
   * service now, from the guest relay's acknowledgement; the ready line and
   * `--wait` wait for it on every port (HACK-2860).
   */
  publishedPortReached: typeof nativePublishedPortReached;
};
const DEFAULTS: Dependencies = {
  directAvailable: async (runtime) => {
    if (process.platform !== "darwin" || process.arch !== "arm64") {
      return false;
    }
    const { directProjectAvailable } = await import(
      "./native-direct-project.ts"
    );
    return directProjectAvailable(runtime);
  },
  prepare: prepareNativeProjectInput,
  prepareStorage: prepareNativeProjectRunStorage,
  adaptAws: adaptNativeAwsEnvironment,
  adaptGcloud: adaptNativeGcloudEnvironment,
  warn: (line) => {
    process.stderr.write(`${line}\n`);
  },
  review: withNativeProjectReview,
  staticReview: requireNativeStaticStartReview,
  selectReview: selectNativeProjectReviewIdentity,
  retainedImages: selectNativeRetainedImages,
  serve: serveNativeProjectGraph,
  https: acquireNativeHttpsLease,
  recoverHttps: recoverNativeHttpsLease,
  cleanupTemporary: (directory) =>
    rm(directory, { recursive: true, force: true }),
  invoke: invokeNativeRuntime,
  sourceSize: requireNativeSourceWithinLimit,
  build: invokeNativeBuild,
  load: loadNativeProjectRun,
  loadRestart: loadNativeRestartIntent,
  save: saveNativeProjectRun,
  remove: removeNativeProjectRun,
  finalization: beginNativeProjectFinalization,
  admitFinalization: admitNativeProjectFinalization,
  captureFinalization: captureNativeProjectFinalization,
  waitFinalization: waitNativeProjectFinalization,
  discardFailedStart: discardUnpublishedNativeStart,
  admitDownHooks: admitNativeDownHookGeneration,
  downHooks: createNativeForegroundDownHooks,
  exitMonitorIntervalMs: 2000,
  startupStatusIntervalMs: NATIVE_START_STATUS_INTERVAL_MS,
  poolBootEnded: nativePoolBootProvenEnded,
  watchPool: watchNativeStartPool,
  classifyLostProvider: classifyNativeLostProvider,
  endedBootOwnerWaitMs: NATIVE_ENDED_BOOT_OWNER_WAIT_MS,
  failedStartDeadline: () =>
    AbortSignal.timeout(NATIVE_START_LEASE_WAIT_SECONDS * 1000),
  publishedPortReached: nativePublishedPortReached,
};
/**
 * Reports forwarded source names and unset-reference notices for active services.
 * Detached launchers receive only validated names over IPC; values stay private.
 */
function reportNativeEnvironmentNotices(
  input: NativeProjectInput,
  reviewedPlan: unknown,
  warn: (line: string) => void
): void {
  const active = nativeReviewedActiveServices(reviewedPlan);
  const names = [
    ...new Set(
      Object.entries(input.forwardedShellVariables ?? {})
        .filter(([service]) => active.has(service))
        .flatMap(([, names]) => names)
    ),
  ].sort();
  if (
    !nativeDetachedUpShellVariables(names, input.ignoredRootDotenv === true)
  ) {
    warn(nativeShellForwardingNotice(names));
  }
  for (const notice of input.environmentNotices ?? []) {
    if (notice.service === undefined || active.has(notice.service)) {
      warn(notice.line);
    }
  }
}

/**
 * The input about to be delivered: the services the reviewed plan marks
 * active, checked against the runtime's delivery limits. The check comes
 * last, after the credential adapters added theirs and after the profile
 * filter, because the runtime receives nothing for an inactive service.
 */
function activeNativeDeliveryInput(opts: {
  readonly input: NativeProjectInput;
  readonly reviewedPlan: unknown;
}): NativeProjectInput {
  const active = selectActiveNativeProjectInput(opts);
  requireNativeShellDeliveryFits(active);
  return active;
}

/** Fixed text of the native foreground configuration refusal. */
export const NATIVE_CONFIGURATION_REFUSAL =
  "Native foreground up cannot admit this configuration: routing, host dependencies, builds or unsupported runtime settings require explicit native support; configuration was not dropped. Run `hack doctor --native-preflight` to list every blocker with its fix.";
/** Known configuration refusal: a stable code and a closed message, no stack. */
function refused(): Error {
  return new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message: NATIVE_CONFIGURATION_REFUSAL,
  });
}

/**
 * A runtime reply or saved ownership record that does not match this start.
 * This is an integrity or ownership refusal, not a configuration refusal: it
 * is closed (no stack) and carries no configuration code.
 */
function unconfirmed(subject: string): Error {
  return new ClosedCliError(
    `Native foreground up could not confirm ${subject}; inspect owned state before retrying.`
  );
}

/** Fixed classifications from reviewed-route verification; peer values are never echoed. */
function httpsVerificationFailed(code: string): Error {
  return new ClosedCliError(
    `Native HTTPS verification failed (${code}); peer values omitted.`
  );
}

/** Cancellation is not a configuration refusal: it carries no refusal code. */
/**
 * A foreground start ended by a stop request. `beforeServices` is set only when
 * the request arrived after the start's own stop handling was installed and
 * before any service of the run was requested, and the start's cleanup (hooks,
 * finalization) then completed: nothing of the new run was admitted.
 */
/**
 * An experimental in-place restart (HACK-3478) did not run: either its
 * selection failed before any request was sent, or the live owner refused it
 * with `graph_restart_in_place_refused` before any effect. Nothing changed,
 * so the caller may run the full restart. No other error permits that.
 */
export class NativeInPlaceRestartIneligibleError extends Error {
  constructor() {
    super("Native in-place restart is not applicable; nothing was changed.");
    this.name = "NativeInPlaceRestartIneligibleError";
  }
}

/** The owner's code for an in-place restart refused before any effect. */
export const NATIVE_IN_PLACE_RESTART_REFUSED = "graph_restart_in_place_refused";
/** The owner's code for a failure after the stop whose rollback settled. */
export const NATIVE_IN_PLACE_RESTART_ROLLED_BACK = "graph_restart_rolled_back";

const OWNER_CODE = /^[a-z0-9_]{1,64}$/;

/**
 * An in-place restart that was sent and did not succeed. Never a fallback:
 * the services were stopped, so the report names what is known and the way
 * back, under the strict contract (`--wait`'s failure model: services stopped,
 * data retained, nonzero exit).
 * - `graph_restart_rolled_back`: the owner confirmed its rollback settled
 *   (for example a service did not become ready in the start budget): the
 *   services are stopped again, data retained.
 * - `graph_extend_incomplete`: the owner could not confirm its rollback.
 * - anything else (another owner code, or a lost reply): the outcome is not
 *   confirmed, so no state is claimed.
 */
/**
 * The live HTTPS owner as a verification frontend, without a lease: each
 * response must come from that owner's exact receipted listener, as for a
 * leased frontend. The owner's port must be the selected one.
 */
async function nativeInPlaceHttpsFrontend(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly httpsPort: number;
  readonly invoke: typeof invokeNativeRuntime;
}) {
  const owner = await inspectActiveNativeHttpsOwner({
    runtime: opts.runtime,
    invoke: opts.invoke,
  });
  if (owner.httpsPort !== opts.httpsPort) {
    throw httpsVerificationFailed("OWNER_PORT");
  }
  return activeNativeHttpsFrontend({
    runtime: opts.runtime,
    owner,
    invoke: opts.invoke,
  });
}

export function nativeInPlaceRestartFailure(
  error: unknown
): NativeInPlaceRestartFailedError {
  const cause =
    error instanceof NativeRuntimeRequestError &&
    error.nativeCauseCode !== undefined &&
    OWNER_CODE.test(error.nativeCauseCode)
      ? error.nativeCauseCode
      : undefined;
  if (cause === NATIVE_IN_PLACE_RESTART_ROLLED_BACK) {
    return new NativeInPlaceRestartFailedError("rolled_back");
  }
  if (cause === "graph_extend_incomplete") {
    return new NativeInPlaceRestartFailedError("incomplete");
  }
  return new NativeInPlaceRestartFailedError("unconfirmed");
}

export class NativeStartupCanceledError extends ClosedCliError {
  readonly interruptedExit: number;
  readonly beforeServices: boolean;
  constructor(interruptedExit = 130, beforeServices = false) {
    super("Native foreground up was canceled; values omitted.");
    this.interruptedExit = interruptedExit;
    this.beforeServices = beforeServices;
  }
}
/**
 * The error a failed foreground start reports. A stop request before any service
 * was requested is a confirmed cancellation: the run was never admitted. The
 * caller's cleanup must still complete, or its own failure replaces this outcome.
 */
function foregroundStartFailure(opts: {
  readonly error: unknown;
  readonly stopRequested: boolean;
  readonly servicesRequested: boolean;
  readonly httpsAcquisitionFailure: unknown;
  readonly interruptedExit: number;
}): unknown {
  if (
    opts.stopRequested &&
    !opts.servicesRequested &&
    opts.httpsAcquisitionFailure === undefined
  ) {
    return new NativeStartupCanceledError(opts.interruptedExit, true);
  }
  return httpsCleanupFailure(opts.httpsAcquisitionFailure, opts.error);
}
/**
 * The stop request a failed foreground start ended with, if any. This start's
 * own recorded request wins, with its exit code. A runtime request child that
 * the same terminal signal ended can report before this process has run its
 * own signal handler (HACK-3042): that child's stop signal is then the stop
 * request, with the signal's exit code. The controller is left as it is, so a
 * handler that runs later still counts as the first request, not as a forced
 * stop.
 */
function foregroundStartStop(opts: {
  readonly error: unknown;
  readonly aborted: boolean;
  readonly interruptedExit: number;
}): { readonly requested: boolean; readonly interruptedExit: number } {
  if (opts.aborted) {
    return { requested: true, interruptedExit: opts.interruptedExit };
  }
  if (isNativeRuntimeStopError(opts.error)) {
    return {
      requested: true,
      interruptedExit: opts.error.stopSignal === "SIGTERM" ? 143 : 130,
    };
  }
  return { requested: false, interruptedExit: opts.interruptedExit };
}
function canceled(): Error {
  return new NativeStartupCanceledError();
}

function requireActiveStartup(signal: AbortSignal | undefined): void {
  if (signal?.aborted) {
    throw canceled();
  }
}
function admitStartBuilds(
  input: NativeProjectInput,
  opts: {
    readonly scope: { readonly projectRoot: string };
    readonly composeFile: string;
  }
): ReadonlyMap<string, NativeBuildRequest> {
  const builds = admitNativeProjectBuilds({
    services: composeServices(input),
    projectRoot: opts.scope.projectRoot,
    composeFile: opts.composeFile,
    enabled: nativeBuildsEnabled(),
  });
  refuseManagedSecretBuildArguments({
    builds,
    managedSecretValues: input.managedSecretValues ?? [],
  });
  // Native builds produce linux/arm64 images; amd64 emulation cannot apply to them.
  refuseEmulatedBuilds({ builds, amd64Emulation: input.amd64Emulation });
  return builds;
}

/** A service names an image, or is an admitted build that names none yet. */
function imageOrAdmittedBuild(
  name: string,
  value: Readonly<Record<string, unknown>>,
  builds: ReadonlySet<string>
): boolean {
  if (value.build === undefined) {
    return typeof value.image === "string";
  }
  return builds.has(name) && value.image === undefined;
}

/** The normalized Compose services, or the closed configuration refusal. */
function composeServices(
  input: NativeProjectInput
): Record<string, Record<string, unknown>> {
  const compose: unknown = JSON.parse(input.normalizedComposeJson);
  if (!(isRecord(compose) && isRecord(compose.services))) {
    throw refused();
  }
  const services: Record<string, Record<string, unknown>> = {};
  for (const [name, value] of Object.entries(compose.services)) {
    if (!isRecord(value)) {
      throw refused();
    }
    services[name] = value;
  }
  return services;
}

/** Why native service preparation refuses one service; closed names, no values. */
export const NATIVE_SERVICE_PREPARATION_PROBLEMS = [
  "invalid_service",
  "missing_image",
  "extra_hosts_without_dependencies",
  "unsupported_logging",
  "invalid_restart",
  "unsupported_label",
] as const;
export type NativeServicePreparationProblem =
  (typeof NATIVE_SERVICE_PREPARATION_PROBLEMS)[number];

/**
 * Every reason {@link prepareNativeProjectServices} refuses one service. The
 * start path refuses on the first non-empty answer; the native preflight
 * report lists them all, so both read this one rule.
 */
export function nativeServicePreparationProblems(opts: {
  readonly name: string;
  readonly service: unknown;
  readonly hasHostDependencies: boolean;
  /** Services whose Compose `build` was admitted. */
  readonly builds: ReadonlySet<string>;
}): NativeServicePreparationProblem[] {
  const value = opts.service;
  if (!isRecord(value)) {
    return ["invalid_service"];
  }
  const problems: NativeServicePreparationProblem[] = [];
  if (!imageOrAdmittedBuild(opts.name, value, opts.builds)) {
    problems.push("missing_image");
  }
  if (value.extra_hosts !== undefined && !opts.hasHostDependencies) {
    problems.push("extra_hosts_without_dependencies");
  }
  if (!hasOnlyNativeSupportedLogging(value.logging)) {
    problems.push("unsupported_logging");
  }
  // Restart policies are admitted (or refused with a fixed reason) by the
  // runtime graph, which owns stop/restart interaction; only the type is checked here.
  if (value.restart !== undefined && typeof value.restart !== "string") {
    problems.push("invalid_restart");
  }
  if (!hasOnlyNativeSupportedLabels(value.labels)) {
    problems.push("unsupported_label");
  }
  return problems;
}

/**
 * `builds` names the services whose Compose `build` was admitted
 * (`admitNativeProjectBuilds`); only those may omit `image` until they are built.
 */
export function prepareNativeProjectServices(
  input: NativeProjectInput,
  hasHostDependencies = false,
  builds: ReadonlySet<string> = new Set()
): Record<string, Record<string, unknown>> {
  const compose: unknown = JSON.parse(input.normalizedComposeJson);
  if (!(isRecord(compose) && isRecord(compose.services))) {
    throw refused();
  }
  const result: Record<string, Record<string, unknown>> = {};
  for (const [name, value] of Object.entries(compose.services)) {
    if (isRecord(value)) {
      const unsupported = unsupportedNativeLabelKeys(value.labels).filter(
        (key) => key.startsWith("caddy") || key.startsWith("traefik")
      );
      if (unsupported.length) {
        throw new HackCliError({
          code: "E_NATIVE_PROJECT_UNSUPPORTED",
          message: `Native service labels are unsupported: ${unsupported.join(", ")}. Remove the unsupported router directive; run hack doctor --native-preflight for every blocker. Label values were omitted; nothing was started.`,
        });
      }
    }
    if (
      !isRecord(value) ||
      nativeServicePreparationProblems({
        name,
        service: value,
        hasHostDependencies,
        builds,
      }).length > 0
    ) {
      throw refused();
    }
    admitNativeHttpProbe(name, value);
    result[name] = value;
  }
  return result;
}
/** Fixed text of the refusal when the project share was not granted. */
export const NATIVE_SHARED_SOURCE_REFUSAL =
  "Native foreground up requires HACK_NATIVE_SHARED_SOURCE=1 or sharedSource in the native machine settings to share this exact project, including ignored files. Grant that share and run the command again.";
const SERVICE_NAME = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/;
/**
 * Pin every active build service: to the image a restart preflight verified, or to
 * what the runtime returns for its build (an unchanged build key reuses its image).
 * Returns the pinned services; retained images never stand in for them (HACK-2533).
 */
async function resolveNativeBuildImages(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly branch: string | null | undefined;
  readonly profiles: readonly string[];
  readonly builds: ReadonlyMap<string, NativeBuildRequest>;
  readonly specs: Record<string, Record<string, unknown>>;
  readonly verified: ReadonlyMap<string, NativeVerifiedBuild> | undefined;
  readonly imageTagMode?: "refresh" | "offline";
  readonly signal: AbortSignal;
  readonly guestCpus?: number;
  readonly onBuildSettled?: (settlement: NativeBuildSettlement) => void;
  readonly invoke: typeof invokeNativeBuild | undefined;
  readonly onBuilt: () => void;
  readonly onImageWait: (reference: string | null) => void;
  readonly onNotice: (line: string) => void;
}): Promise<ReadonlySet<string>> {
  const remaining = pinVerifiedNativeBuilds(opts);
  const built = await buildNativeProjectImages({
    ...opts,
    builds: remaining,
    rebuild: nativeRebuildRequested(),
  });
  return new Set([
    ...built,
    ...[...opts.builds.keys()].filter((service) => !remaining.has(service)),
  ]);
}
const PINNED_IMAGE_REFERENCE = /^[^@\s]+@sha256:[a-f0-9]{64}$/;
/** Acquire one image and accept only a confirmed content ID for the requested policy. */
async function ensureNativeProjectImage(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly reference: string;
  readonly imageTagMode?: "refresh" | "offline";
  readonly affectedServices: () => readonly string[];
  readonly commandPin?: string;
  readonly waitReference: string;
  readonly signal: AbortSignal;
  readonly policy: NativeEmulationPolicy | undefined;
  readonly invoke: typeof invokeNativeRuntime;
}) {
  const ensured = await opts
    .invoke({
      runtime: opts.runtime,
      cwd: opts.projectRoot,
      args: [
        ...nativeEnsureImageArgs(opts.reference, opts.policy),
        ...nativeImagePolicyArgs(),
        ...(opts.commandPin ? ["--command-image-pin", opts.commandPin] : []),
        ...(opts.imageTagMode ? ["--image-tag-mode", opts.imageTagMode] : []),
      ],
      timeoutMs: NATIVE_IMAGE_ENSURE_TIMEOUT_MS,
      signal: opts.signal,
      onImageWait: (waiting, subject) =>
        reportNativeImageDownloadWait(
          waiting ? (subject ?? opts.waitReference) : null
        ),
    })
    .catch((error: unknown) => {
      if (
        error instanceof NativeRuntimeRequestError &&
        error.nativeCode === "registry_image_not_found"
      ) {
        const names = opts
          .affectedServices()
          .map((name) => (SERVICE_NAME.test(name) ? name : "(name omitted)"));
        const label =
          names.length === 1
            ? `service ${names[0]}`
            : `services ${names.join(", ")}`;
        throw new ClosedCliError(
          `Native image acquisition failed for ${label} field image (registry_image_not_found); the selected image ${opts.reference} was not found.`
        );
      }
      throw error;
    });
  if (
    !isRecord(ensured) ||
    typeof ensured.image_id !== "string" ||
    !IMAGE.test(ensured.image_id) ||
    !ensuredPlatformAccepted(ensured.platform, opts.policy)
  ) {
    throw unconfirmed("the runtime image selection");
  }
  return {
    imageId: ensured.image_id,
    reference: ensured.pinned_reference,
    offline: offlineTagNotice(ensured),
  };
}
/** Feed independent references to the runtime cache coordinator. */
async function pinNativeImageBatch(
  opts: Parameters<typeof pinNativeProjectImages>[0]
): Promise<void> {
  const report = (line: string) => {
    if (!reportNativeImageNotice(line)) {
      opts.warn(line);
    }
  };
  const jobs = new Map<
    string,
    {
      reference: string;
      input: string;
      names: string[];
      policy: NativeEmulationPolicy | undefined;
      specs: Record<string, unknown>[];
    }
  >();
  for (const [name, spec] of Object.entries(opts.specs)) {
    if (!nativeServiceActive(spec, opts.profiles)) {
      continue;
    }
    if (
      typeof spec.image !== "string" ||
      IMAGE.test(spec.image) ||
      spec.build !== undefined
    ) {
      continue;
    }
    const reference = opts.canonicalImages.get(spec.image) ?? spec.image;
    const policy = nativeEmulationPolicy(opts.amd64Emulation, name);
    const job = jobs.get(reference);
    if (job && job.policy !== policy) {
      // The existing path binds both platform policies to one command pin.
      return;
    }
    if (job) {
      job.specs.push(spec);
      job.names.push(name);
    } else {
      jobs.set(reference, {
        reference,
        input: spec.image,
        policy,
        specs: [spec],
        names: [name],
      });
    }
  }
  if (jobs.size < 2 || opts.imageTagMode) {
    return;
  }
  const pending = [...jobs.values()];
  for (let offset = 0; offset < pending.length; offset += 3) {
    const wave = pending.slice(offset, offset + 3);
    const waiting = new Set<string>();
    const working = new Set<string>();
    const reply = await opts
      .invoke({
        runtime: opts.runtime,
        cwd: opts.projectRoot,
        args: [
          "runtime",
          "ensure-images",
          "--json",
          ...nativeImagePolicyArgs(),
        ],
        privateInput: new TextEncoder().encode(
          JSON.stringify(wave.map((job) => [job.input, job.policy ?? "native"]))
        ),
        signal: opts.signal,
        onImageWait: (active, reference, work) => {
          if (work) {
            const image = wave[Number(reference)]?.reference;
            if (image) {
              if (active) {
                working.add(image);
              } else {
                working.delete(image);
              }
              reportNativeImageWork([...working]);
            }
            return;
          }
          if (
            !(
              reference &&
              (reference === "image-cache" ||
                reference === "image-reclaim" ||
                wave.some((job) => job.reference === reference))
            )
          ) {
            return;
          }
          if (active) {
            waiting.add(reference);
          } else {
            waiting.delete(reference);
          }
          reportNativeImageDownloadWait(waiting.values().next().value ?? null);
        },
        timeoutMs: Math.min(
          3_600_000,
          wave.length * NATIVE_IMAGE_ENSURE_TIMEOUT_MS
        ),
      })
      .catch((error: unknown) => {
        // Older bundled runtimes reject the command before doing any work.
        if (
          error instanceof NativeRuntimeRequestError &&
          error.nativeCode === "unsupported_command"
        ) {
          return null;
        }
        throw error;
      });
    if (reply === null) {
      return;
    }

    if (!Array.isArray(reply) || reply.length !== wave.length) {
      throw unconfirmed("the runtime image batch");
    }
    const failures: ReturnType<typeof batchImageFailure>[] = [];
    const seen = new Set<number>();
    for (const pair of reply) {
      if (
        !(Array.isArray(pair) && Number.isInteger(pair[0])) ||
        seen.has(pair[0])
      ) {
        throw unconfirmed("the runtime image batch");
      }
      const [index, result, elapsed] = pair;
      const job = wave[index];
      if (
        !(
          job &&
          isRecord(result) &&
          Number.isSafeInteger(elapsed) &&
          elapsed >= 0
        )
      ) {
        throw unconfirmed("the runtime image batch");
      }
      seen.add(index);
      const image = result.Ok;
      if (
        !(
          isRecord(image) &&
          typeof image.image_id === "string" &&
          IMAGE.test(image.image_id) &&
          ensuredPlatformAccepted(image.platform, job.policy)
        )
      ) {
        report(`${job.reference} · image preparation failed · ${elapsed} ms`);
        failures.push(batchImageFailure(job.reference, result.Err, job.names));
        continue;
      }
      if (isNativeDetachedOwnerProcess()) {
        nativeDetachedUnitFinished({
          kind: "image-ready",
          reference: job.reference,
        });
      } else {
        report(`${job.reference} · image verified in guest · ${elapsed} ms`);
      }
      const notice = offlineTagNotice(image);
      if (notice && !reportNativeImageNotice(notice)) {
        report(notice);
      }
      for (const spec of job.specs) {
        spec.image = image.image_id;
      }
    }
    if (failures.length) {
      throw new NativeImageBatchError(failures);
    }
  }
}

/** Keep image acquisition separate from graph admission and preserve cancellation between requests. */
async function pinNativeProjectImages(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly specs: Record<string, Record<string, unknown>>;
  readonly retainedImages: ReadonlyMap<string, string>;
  readonly canonicalImages: ReadonlyMap<string, string>;
  /** The selected Compose profiles: a service outside them is never pulled. */
  readonly profiles: readonly string[];
  /** Opted-in services' platform policies; every other service resolves Linux arm64. */
  readonly amd64Emulation?: Readonly<Record<string, NativeEmulationPolicy>>;
  readonly signal: AbortSignal;
  readonly imageTagMode?: "refresh" | "offline";
  readonly warn: (line: string) => void;
  readonly invoke: typeof invokeNativeRuntime;
}): Promise<void> {
  await pinNativeImageBatch(opts);
  const reportedOffline = new Set<string>();
  const confirmed = new Set<string>();
  const references = [...new Set(opts.canonicalImages.values())];
  const offlineReferences = new Set<string>();
  const pinnedImages = new Map<string, string>();
  const immutableReferences = new Map<string, string | null>();
  const canonical = (image: string) => opts.canonicalImages.get(image) ?? image;
  for (const [name, spec] of Object.entries(opts.specs)) {
    if (opts.signal.aborted) {
      throw canceled();
    }
    const retainedImage = opts.retainedImages.get(name);
    if (retainedImage && spec.build !== undefined) {
      spec.image = retainedImage;
      continue;
    }
    // As Compose does, a service outside the selected profiles is not
    // acquired; the graph requires a pinned image only for active services
    // (HACK-2338 item 4).
    if (!nativeServiceActive(spec, opts.profiles)) {
      continue;
    }
    // A build service left unbuilt here is outside the selected profiles.
    if (spec.image === undefined && spec.build !== undefined) {
      continue;
    }
    const image = String(spec.image);
    if (IMAGE.test(image)) {
      continue;
    }
    const policy = nativeEmulationPolicy(opts.amd64Emulation, name);
    // The same tag may select different images under different platform policies.
    const reference = canonical(image);
    const key = JSON.stringify([reference, policy]);
    const pinned = pinnedImages.get(key);
    if (pinned !== undefined) {
      spec.image = pinned;
      continue;
    }
    const immutableReference = immutableReferences.get(reference);
    if (immutableReference === null) {
      throw unconfirmed("the runtime image reference");
    }
    const ensured = await ensureNativeProjectImage({
      runtime: opts.runtime,
      projectRoot: opts.projectRoot,
      reference: image,
      waitReference: reference,
      signal: opts.signal,
      commandPin: reference.includes("@") ? undefined : immutableReference,
      affectedServices: () =>
        Object.entries(opts.specs)
          .filter(
            ([service, candidate]) =>
              !opts.retainedImages.has(service) &&
              nativeServiceActive(candidate, opts.profiles) &&
              typeof candidate.image === "string" &&
              canonical(candidate.image) === reference
          )
          .map(([service]) => service),
      policy,
      imageTagMode: offlineReferences.has(reference)
        ? "offline"
        : opts.imageTagMode,
      invoke: opts.invoke,
    }).catch(async (error: unknown) => {
      if (
        error instanceof NativeRuntimeRequestError &&
        (error.nativeCode === "image_tag_download_busy" ||
          error.nativeCode === "image_tag_offline_missing" ||
          error.nativeCode === "image_archive_offline_missing")
      ) {
        throw await nativeImageBlocker({
          runtime: opts.runtime,
          projectRoot: opts.projectRoot,
          missing: reference,
          downloading: error.nativeCode === "image_tag_download_busy",
          reason: error.nativeCauseCode,
          references,
          confirmed,
          invoke: opts.invoke,
        });
      }
      if (
        error instanceof NativeRuntimeRequestError &&
        error.nativeCode?.startsWith("registry_")
      ) {
        const reason =
          nativeImageRegistryReason(error.nativeCauseCode) ?? error.message;
        throw new ClosedCliError(`Image unavailable: ${reference}: ${reason}`);
      }
      throw error;
    });
    nativeDetachedUnitFinished({ kind: "image-ready", reference });
    confirmed.add(reference);
    if (ensured.offline) {
      offlineReferences.add(reference);
    }
    const noticeKey = `${reference}\n${ensured.imageId}`;
    if (ensured.offline && !reportedOffline.has(noticeKey)) {
      if (!reportNativeImageNotice(ensured.offline)) {
        opts.warn(ensured.offline);
      }
      reportedOffline.add(noticeKey);
    }
    if (immutableReference === undefined) {
      immutableReferences.set(
        reference,
        typeof ensured.reference === "string" &&
          PINNED_IMAGE_REFERENCE.test(ensured.reference)
          ? ensured.reference
          : null
      );
    }
    pinnedImages.set(key, ensured.imageId);
    spec.image = ensured.imageId;
  }
}
/** Services whose review carries Hack's exact one-shot marker as `one_shot: true`. */
function reviewedOneShots(
  reviewed: Readonly<Record<string, unknown>>
): string[] {
  return Object.entries(reviewed)
    .filter(([, service]) => isRecord(service) && service.one_shot === true)
    .map(([name]) => name);
}

/**
 * Build `--ready` goals for exactly the services the reviewed plan marks active.
 *
 * Compose services outside the selected profiles stay in the normalized specs (they are
 * still reviewed and pinned), but the runtime does not schedule them and refuses readiness
 * goals for inactive or unknown services. Dependency edges declared by inactive services
 * are ignored so they cannot raise an active service's readiness goal. A service the
 * review marks `one_shot` (Hack's exact `hack.service.one-shot: "true"` label) must
 * finish successfully, so its goal is completion, as for dependency cache initializers.
 */
export function nativeReadinessArgs(opts: {
  readonly specs: Readonly<Record<string, Readonly<Record<string, unknown>>>>;
  readonly plan: unknown;
  readonly initializers: ReadonlySet<string>;
  readonly routed: ReadonlySet<string>;
}): string[] {
  const reviewed =
    isRecord(opts.plan) && isRecord(opts.plan.services)
      ? opts.plan.services
      : {};
  const active = (name: string): boolean => {
    const service = reviewed[name];
    return isRecord(service) && service.active === true;
  };
  const specs = Object.entries(opts.specs).filter(([name]) => active(name));
  const ready: Record<string, string> = Object.fromEntries(
    specs.map(([name, spec]) => [
      name,
      spec.healthcheck ? "healthy" : "started",
    ])
  );
  for (const [, spec] of specs) {
    if (!isRecord(spec.depends_on)) {
      continue;
    }
    for (const [name, edge] of Object.entries(spec.depends_on)) {
      if (
        isRecord(edge) &&
        edge.condition === "service_completed_successfully"
      ) {
        ready[name] = "completed";
      }
      if (isRecord(edge) && edge.condition === "service_healthy") {
        ready[name] = "healthy";
      }
    }
  }
  for (const name of [...reviewedOneShots(reviewed), ...opts.initializers]) {
    ready[name] = "completed";
  }
  for (const name of opts.routed) {
    ready[name] = "healthy";
  }
  return Object.entries(ready)
    .filter(([name]) => active(name))
    .flatMap(([name, condition]) => ["--ready", `${name}=${condition}`]);
}
function authoritative(
  value: unknown,
  run: string,
  namespace: string,
  planId: string
): NativeProjectRun {
  if (
    !isRecord(value) ||
    value.journal_incomplete !== false ||
    !isRecord(value.receipt)
  ) {
    throw unconfirmed("the startup receipt");
  }
  const receipt = value.receipt;
  if (
    receipt.run !== run ||
    receipt.namespace !== namespace ||
    receipt.plan_id !== planId ||
    typeof receipt.owner !== "string" ||
    !OWNER.test(receipt.owner)
  ) {
    throw unconfirmed("the startup receipt");
  }
  return { run, owner: receipt.owner, namespace, planId };
}
function requireEnrollmentCompatible(plan: unknown): void {
  if (!isRecord(plan) || plan.enrollment_compatible !== true) {
    throw refused();
  }
}
const HTTPS_REDIRECTS = new Set([301, 302, 303, 307, 308]);
type HttpsRoute = ReturnType<typeof reviewedNativeHttpsRoutes>[number];
function httpsResponseReady(
  route: HttpsRoute,
  response: { statusCode: number; upstreamVerified?: true }
): boolean {
  if (route.inferred && response.upstreamVerified !== true) {
    throw httpsVerificationFailed("UPSTREAM_RESPONSE_UNCONFIRMED");
  }
  return (
    response.statusCode >= 200 &&
    response.statusCode < (route.inferred ? 500 : 300)
  );
}
function redirectHostname(
  location: string,
  hostname: string,
  port: number,
  route: HttpsRoute,
  routes: readonly HttpsRoute[]
): string {
  let target: URL;
  try {
    target = new URL(location, `https://${hostname}:${port}${route.path}`);
  } catch {
    throw httpsVerificationFailed("REDIRECT_TARGET_REFUSED");
  }
  const reviewed = routes.find((entry) => entry.hostname === target.hostname);
  if (
    target.protocol !== "https:" ||
    target.username ||
    target.password ||
    target.search ||
    target.hash ||
    (target.port && target.port !== "443" && target.port !== String(port)) ||
    !reviewed ||
    reviewed.service !== route.service ||
    reviewed.path !== route.path ||
    target.pathname !== route.path
  ) {
    throw httpsVerificationFailed("REDIRECT_TARGET_REFUSED");
  }
  return target.hostname;
}
export async function verifyHttpsRoutes(
  frontend:
    | Pick<
        Awaited<ReturnType<typeof acquireNativeHttpsLease>>,
        "httpsPort" | "verifyHostname"
      >
    | undefined,
  plan: unknown,
  services: ReadonlySet<string>
): Promise<void> {
  if (!frontend) {
    return;
  }
  const routes = reviewedNativeHttpsRoutes(plan, services);
  const results = new Map<
    string,
    Awaited<ReturnType<typeof frontend.verifyHostname>>
  >();
  for (const route of routes) {
    results.set(
      route.hostname,
      await frontend.verifyHostname(route.hostname, route.path)
    );
  }
  for (const route of routes) {
    const visited = new Set<string>();
    let hostname = route.hostname;
    while (true) {
      if (visited.has(hostname)) {
        throw httpsVerificationFailed("REDIRECT_CYCLE");
      }
      visited.add(hostname);
      const response = results.get(hostname);
      if (!(response && Number.isInteger(response.statusCode))) {
        throw httpsVerificationFailed("NO_RESPONSE");
      }
      if (httpsResponseReady(route, response)) {
        break;
      }
      if (!(HTTPS_REDIRECTS.has(response.statusCode) && response.location)) {
        throw httpsVerificationFailed(`HTTP_STATUS_${response.statusCode}`);
      }
      hostname = redirectHostname(
        response.location,
        hostname,
        frontend.httpsPort,
        route,
        routes
      );
    }
  }
}

const PRINTABLE_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const PRINTABLE_HOST = /^[a-z0-9](?:[a-z0-9.-]{0,251}[a-z0-9])?$/;
function nativeReadyRouteHosts(opts: {
  readonly plan: unknown;
  readonly routed: ReadonlySet<string>;
}): readonly { readonly service: string; readonly hosts: readonly string[] }[] {
  const services =
    isRecord(opts.plan) && isRecord(opts.plan.services)
      ? opts.plan.services
      : {};
  return [...opts.routed].sort().flatMap((service) => {
    const entry = services[service];
    const hosts =
      isRecord(entry) &&
      isRecord(entry.routing) &&
      Array.isArray(entry.routing.hostnames)
        ? entry.routing.hostnames.filter(
            (host): host is string =>
              typeof host === "string" && PRINTABLE_HOST.test(host)
          )
        : [];
    return PRINTABLE_NAME.test(service) && hosts.length > 0
      ? [{ service, hosts }]
      : [];
  });
}

function nativeReadyRouteUrls(
  hosts: readonly string[],
  httpsPort: number
): string[] {
  const suffix = httpsPort === 443 ? "" : `:${httpsPort}`;
  return hosts.map((host) => `https://${host}${suffix}`);
}

function missingNativeHttpsNotice(): string {
  return `Routes are not served on this host: the native HTTPS frontend is not selected. Run ${currentLauncherCommand(["native", "setup", "--accept-downloads"])} to install pinned Caddy, then restart the project.`;
}

/**
 * What a ready foreground graph serves on this host, from the reviewed plan
 * only: each routed service's reviewed hostnames as HTTPS URLs when the
 * native HTTPS frontend runs (with its port unless 443), and the published
 * loopback ports. Names that fail their closed patterns are skipped.
 */
export function nativeReadySummary(opts: {
  readonly plan: unknown;
  readonly routed: ReadonlySet<string>;
  readonly httpsPort: number | null;
}): string[] {
  const routes = nativeReadyRouteHosts(opts);
  const port = opts.httpsPort;
  const lines =
    port === null
      ? []
      : routes.map(
          ({ service, hosts }) =>
            `  ${service}: ${nativeReadyRouteUrls(hosts, port).join(" ")}`
        );
  if (port === null && routes.length > 0) {
    lines.push(`  ${missingNativeHttpsNotice()}`);
  }
  const ports = reviewedNativeLoopbackPorts(opts.plan);
  if (ports.length > 0) {
    lines.push(
      `  Published ports: ${ports.map((port) => `127.0.0.1:${port}`).join(" ")}`
    );
  }
  return lines;
}
/** One confirmed-stop line for an interrupted ready graph, from its final receipt. */
export function nativeStoppedNotice(final: unknown): string {
  const removed =
    isRecord(final) &&
    isRecord(final.receipt) &&
    final.receipt.phase === "removed";
  return removed
    ? "Native project stopped; owned cleanup confirmed and no runtime data was retained."
    : "Native project stopped; owned cleanup confirmed. Named volumes and the stopped run mapping are kept for the next hack up.";
}
function foregroundExitCode(opts: {
  aborted: boolean;
  interruptedExit: number;
  failure: unknown;
  infrastructureFailure?: Error;
  code: number;
}): number {
  if (opts.infrastructureFailure) {
    throw opts.infrastructureFailure;
  }
  if (opts.aborted) {
    return opts.interruptedExit;
  }
  if (opts.failure) {
    throw opts.failure;
  }
  return opts.code;
}
/**
 * Credential adapters run after lifecycle hooks so a login hook can refresh
 * host credentials first. Returns the same input object when none is selected.
 * AWS values are a startup snapshot, so expiry warnings are scheduled; the
 * caller cancels them when the foreground exits.
 */
async function adaptNativeCredentials(opts: {
  readonly input: NativeProjectInput;
  readonly selection: {
    readonly aws?: { readonly profile: string; readonly region?: string };
    readonly gcloud?: NativeGcloudSelection;
  };
  readonly deps: Pick<Dependencies, "adaptAws" | "adaptGcloud" | "warn">;
}): Promise<{
  readonly input: NativeProjectInput;
  readonly cancelExpiry?: () => void;
}> {
  let { input } = opts;
  let cancelExpiry: (() => void) | undefined;
  if (opts.selection.aws) {
    const adapted = await opts.deps.adaptAws({
      input,
      ...opts.selection.aws,
    });
    input = adapted.input;
    cancelExpiry = scheduleNativeAwsExpiryWarnings({
      expiry: adapted.receipt.expiry,
      services: adapted.receipt.services.length,
      write: opts.deps.warn,
    });
  }
  if (opts.selection.gcloud) {
    try {
      input = (
        await opts.deps.adaptGcloud({
          input,
          mode: opts.selection.gcloud.mode,
        })
      ).input;
    } catch (error) {
      cancelExpiry?.();
      throw error;
    }
  }
  return { input, ...(cancelExpiry ? { cancelExpiry } : {}) };
}

/**
 * Private envelope for `graph serve --environment-stdin`. Version 1 carries values
 * only; version 2 adds service-scoped file members and is sent only when files
 * exist, so a runtime without file support refuses instead of dropping them.
 *
 * Adapters normalize every authored service, including those outside the selected
 * profiles, so public Compose stays identical across profile selections. File
 * members are delivered only for services the reviewed plan marks active: the
 * runtime refuses file ownership for inactive services, so an optional disabled
 * service must not block the selected graph.
 */
export function nativeEnvironmentDelivery(opts: {
  readonly input: NativeProjectInput;
  readonly planId: string;
  readonly reviewedPlan: unknown;
  readonly run: string;
}): { flags: string[]; payload?: Buffer } {
  const { input, planId: plan, run } = opts;
  const reviewed =
    isRecord(opts.reviewedPlan) && isRecord(opts.reviewedPlan.services)
      ? opts.reviewedPlan.services
      : {};
  const files = Object.entries(input.managedFiles ?? {}).filter(
    ([service, members]) => {
      const reviewedService = reviewed[service];
      return (
        members.length > 0 &&
        isRecord(reviewedService) &&
        reviewedService.active === true
      );
    }
  );
  if (
    Object.keys(input.managedEnvironment).length === 0 &&
    files.length === 0
  ) {
    return { flags: [] };
  }
  return {
    flags: ["--environment-stdin"],
    payload: nativePrivateEnvironmentPayload({
      services: input.managedEnvironment,
      files: Object.fromEntries(files),
      planId: plan,
      run,
    }),
  };
}
/**
 * Append the redacted output of failed services to the final startup failure
 * report. Applied after diagnostics that parse the original closed message; the
 * error keeps its class so recovery handling is unchanged.
 */
/**
 * A `graph_timeout` failure, replaced by one whose fixed runtime detail names
 * the services that had not reached their readiness goal. Any other failure,
 * or a snapshot that names none, is returned unchanged.
 */
function withGraphTimeoutDetail(opts: {
  readonly failure: unknown;
  readonly nativeCode: string | undefined;
  /** The latest startup-phase status snapshot, if one was read. */
  readonly status:
    | { readonly snapshot: unknown; readonly takenAt: number }
    | undefined;
  /** When serve settled after the deadline, on the same monotonic clock. */
  readonly deadlineAt: number;
  readonly goals: Readonly<Record<string, string>>;
  readonly waitedMs: number;
  readonly budgetSeconds: number;
}): unknown {
  if (opts.nativeCode !== "graph_timeout" || !(opts.failure instanceof Error)) {
    return opts.failure;
  }
  // Without a recent startup view, keep the runtime's generic message rather
  // than describe services from stale or missing evidence.
  const ageMs = opts.status
    ? Math.max(0, opts.deadlineAt - opts.status.takenAt)
    : Number.POSITIVE_INFINITY;
  if (!opts.status || ageMs > NATIVE_START_STATUS_STALE_MS) {
    return opts.failure;
  }
  const detail = nativeGraphTimeoutDetail({
    snapshot: opts.status.snapshot,
    goals: opts.goals,
    waitedMs: opts.waitedMs,
    budgetSeconds: opts.budgetSeconds,
    snapshotAgeMs: ageMs,
  });
  if (!detail) {
    return opts.failure;
  }
  return new NativeRuntimeRequestError({
    message: `Native graph startup was interrupted or failed (graph_timeout); inspect owned state before retrying. Runtime: ${detail}`,
    nativeCode: "graph_timeout",
    nativeMessage: detail,
  });
}

/**
 * HACK-2194: a start that failed because a service's own process exited is
 * reported as `E_SERVICE_EXITED` with each service and exit code, not as the
 * runtime's code (which may name a later engine call). Only for the startup
 * failure itself, after its cleanup was confirmed and without a stop request:
 * a cleanup or infrastructure failure, an unconfirmed cleanup, a stop or a
 * cancellation keeps its own error, its exit code and its retained-state
 * guidance.
 *
 * Only when the exit is the startup failure: the runtime's tails list the
 * recorded startup failure first, then other failed services by name. When the
 * runtime's error names a service, that service must have exited; otherwise the
 * first tail must have. A service that exited because another service failed
 * first (for example an API whose database never became healthy) is a
 * consequence, so the runtime's error stays.
 */
export function serviceExitedFailure(opts: {
  readonly error: unknown;
  readonly startupFailure: unknown;
  readonly cleanupConfirmed: boolean;
  readonly aborted: boolean;
  readonly exited: readonly NativeExitedService[];
  /** Every failed service's name, in the runtime's tail order. */
  readonly failed: readonly string[];
  readonly nativeCode: string | undefined;
}): unknown {
  const runtime =
    opts.error instanceof NativeRuntimeRequestError ? opts.error : undefined;
  if (
    opts.exited.length === 0 ||
    opts.error !== opts.startupFailure ||
    !opts.cleanupConfirmed ||
    opts.aborted ||
    isNativeRuntimeStopError(opts.error) ||
    opts.nativeCode === "graph_cancelled" ||
    runtime?.nativeCode === "graph_cancelled"
  ) {
    return opts.error;
  }
  const named = runtime?.nativeService;
  const first = opts.exited[0];
  let lead: NativeExitedService | undefined;
  if (named !== undefined) {
    lead = opts.exited.find((one) => one.service === named);
  } else if (first?.service === opts.failed[0]) {
    lead = first;
  }
  if (!lead) {
    return opts.error;
  }
  const nativeCode = opts.nativeCode ?? runtime?.nativeCode;
  return new NativeServiceExitedError({
    exited: [lead, ...opts.exited.filter((one) => one !== lead)],
    alsoFailed: opts.failed,
    ...(nativeCode ? { nativeCode } : {}),
    detached: false,
    original: opts.error,
  });
}
function withStartupLogReport(error: unknown, report: string): unknown {
  if (report !== "" && error instanceof Error) {
    error.message = `${error.message}\n${report}`;
  }
  return error;
}
const SAFE_STARTUP_DIAGNOSTIC =
  /^(Native (?:graph startup (?:failed|was interrupted or failed)|HTTPS verification failed)) \(([A-Za-z0-9_]{1,80})\); (?:inspect owned state before retrying\.|peer values omitted\.)( Service [A-Za-z0-9_.-]{1,128}: [\x20-\x7e]{1,400}| Runtime: [\x20-\x7e]{1,400}| Service: [A-Za-z0-9_.-]{1,128}\.)?$/;
/**
 * Preserve only the fixed diagnostic envelope emitted by the native clients,
 * including the value-free runtime note they append (see `nativeFailureNote`).
 */
function startupDiagnostic(startupFailure: unknown): string {
  if (startupFailure === undefined) {
    return "";
  }
  const message = startupFailure instanceof Error ? startupFailure.message : "";
  const diagnostic = SAFE_STARTUP_DIAGNOSTIC.exec(message);
  if (!diagnostic) {
    return " Startup diagnostic: STARTUP_FAILURE (details omitted).";
  }
  return ` Startup diagnostic: ${diagnostic[1]} (${diagnostic[2]}).${diagnostic[3] ?? ""}`;
}
function cleanupUnconfirmed(
  startupFailure?: unknown,
  nativeCode?: string,
  recordedRun?: string
): Error {
  const recorded =
    recordedRun !== undefined && RUN.test(recordedRun)
      ? ` The failed run ${recordedRun} is recorded as this project's run mapping.`
      : "";
  return retainNativeRuntimeFailure({
    error: new ClosedCliError(
      `Native foreground exit cleanup is unconfirmed; runtime and bridge state may be retained. Run hack down --recover to resume this run's confirmed cleanup with data retained.${startupDiagnostic(startupFailure)}${nativeCode ? ` Native exit diagnostic: ${nativeCode}.` : ""}${recorded}`
    ),
    original: startupFailure,
  });
}
/** Runtime process-wrapper refusals: service names and closed fields only. */
function refusedProcesses(
  refusals: readonly NativeProcessRefusal[] | undefined
): string {
  return refusals && refusals.length > 0
    ? ` Native cannot wrap these services' processes: ${describeNativeProcessRefusals(refusals)}.`
    : "";
}
/**
 * A fresh startup whose graph owner exited before reserving any runtime state.
 * `graph inspect` refuses `graph_unreserved` only when the run's journals are
 * exactly absent and no foreground owner is published; deps.serve settles only
 * after the owned child exited, so nothing can still reserve state.
 */
const GRAPH_UNRESERVED = "graph_unreserved";
/**
 * The report when final inspection of a settled startup fails. For a fresh run
 * that failed, never attempted a mapping and whose inspection reports
 * {@link GRAPH_UNRESERVED}, nothing was created: report the startup failure
 * itself (with its runtime reason) and mark graph cleanup confirmed. Every
 * other case keeps the unconfirmed-cleanup report.
 */
function finalInspectionFailure(opts: {
  readonly serveFailure: unknown;
  readonly inspectionFailure: unknown;
  readonly restored: boolean;
  readonly mappingAttempted: boolean;
  readonly nativeCode: string | undefined;
  readonly processRefusals?: readonly NativeProcessRefusal[];
}): { readonly error: Error; readonly nothingReserved: boolean } {
  if (
    opts.serveFailure === undefined ||
    opts.restored ||
    opts.mappingAttempted ||
    !(opts.inspectionFailure instanceof NativeRuntimeRequestError) ||
    opts.inspectionFailure.nativeCode !== GRAPH_UNRESERVED
  ) {
    return {
      error: cleanupUnconfirmed(
        opts.serveFailure ?? opts.inspectionFailure,
        opts.nativeCode
      ),
      nothingReserved: false,
    };
  }
  return {
    error: retainNativeRuntimeFailure({
      error: new ClosedCliError(
        `Native graph startup failed before any runtime state was reserved; nothing was created and no cleanup is needed.${startupDiagnostic(opts.serveFailure)}${refusedProcesses(opts.processRefusals)} ${nativeIdlePoolNote()}`
      ),
      original: opts.serveFailure,
    }),
    nothingReserved: true,
  };
}
/** The ready line's event: run id and what the ready graph serves on this host. */
function readyProgress(opts: {
  readonly services: readonly string[];
  readonly run: string;
  readonly plan: unknown;
  readonly routed: ReadonlySet<string>;
  readonly httpsPort: number | null;
}): Extract<NativeStartupProgress, { readonly phase: "ready" | "started" }> {
  return {
    phase: "ready",
    services: opts.services,
    run: RUN.test(opts.run) ? opts.run : "unknown",
    endpoints: nativeReadySummary(opts),
  };
}

/**
 * The started envelope, from what each container is observed doing (not from its
 * configured goal): a completion job counts as completed only once it exited 0, a
 * health goal only once healthy; anything not there yet is warming.
 */
export function startedServiceSummary(
  readinessArgs: readonly string[],
  inspected: unknown
): {
  readonly started: readonly string[];
  readonly completed: readonly string[];
  readonly warming: readonly string[];
} {
  const observations =
    isRecord(inspected) && isRecord(inspected.observations)
      ? inspected.observations
      : {};
  const by = {
    started: [] as string[],
    completed: [] as string[],
    warming: [] as string[],
  };
  for (const [service, goal] of Object.entries(
    nativeReadinessGoals(readinessArgs)
  )) {
    const seen = observations[`container:${service}`];
    const state = isRecord(seen) ? seen.state : undefined;
    const done = isRecord(seen) && state === "exited" && seen.code === 0;
    if (goal === "completed") {
      (done ? by.completed : by.warming).push(service);
    } else if (goal === "healthy") {
      (isRecord(seen) && state === "running" && seen.health === "healthy"
        ? by.started
        : by.warming
      ).push(service);
    } else {
      by.started.push(service);
    }
  }
  return by;
}
/** Started summary plus routes not verified yet; `warming` until every goal is met. */
function startedEnvelope(
  summary: ReturnType<typeof startedServiceSummary>,
  routed: ReadonlySet<string>
) {
  const warming = [...new Set([...summary.warming, ...routed])].sort();
  return {
    started: summary.started.filter((service) => !warming.includes(service)),
    completed: summary.completed,
    readiness: "warming" as const,
    warming,
  };
}
/** Ready completion goals have succeeded; keep jobs separate in lifecycle JSON. */
function readyServiceSummary(readinessArgs: readonly string[]): {
  readonly started: readonly string[];
  readonly completed: readonly string[];
} {
  const goals = readinessArgs.filter((arg) => arg !== "--ready");
  const name = (goal: string) => goal.slice(0, goal.lastIndexOf("="));
  return {
    started: goals.filter((goal) => !goal.endsWith("=completed")).map(name),
    completed: goals.filter((goal) => goal.endsWith("=completed")).map(name),
  };
}
/** The HTTPS port routes are served on: only while the frontend lease runs. */
function servedHttpsPort(
  lease: unknown,
  selection: NativeHttpsSelection | undefined
): number | null {
  return lease === undefined ? null : (selection?.httpsPort ?? null);
}
function requireConfirmedCleanup(
  final: unknown,
  startupFailure?: unknown,
  nativeCode?: string
): void {
  if (
    !(
      isRecord(final) &&
      isRecord(final.receipt) &&
      ["stopped-data-retained", "removed"].includes(
        String(final.receipt.phase)
      ) &&
      isRecord(final.observations)
    ) ||
    Object.entries(final.observations).some(
      ([key, value]) =>
        key.startsWith("container:") &&
        (!isRecord(value) || value.state !== "absent")
    )
  ) {
    throw cleanupUnconfirmed(startupFailure, nativeCode);
  }
}

async function confirmForegroundCleanup(opts: {
  readonly final: unknown;
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly run: string;
  readonly namespace: string;
  readonly planId: string;
  readonly invoke: typeof invokeNativeRuntime;
  readonly startupFailure: unknown;
  readonly nativeCode: string | undefined;
}): Promise<{ final: unknown; owned: NativeProjectRun }> {
  let final = opts.final;
  let owned = authoritative(final, opts.run, opts.namespace, opts.planId);
  try {
    const recovered = await recoverNativeInterruptedStartupCleanup({
      runtime: opts.runtime,
      projectRoot: opts.projectRoot,
      run: owned,
      snapshot: final,
      invoke: opts.invoke,
    });
    if (recovered !== null) {
      final = recovered;
      owned = authoritative(final, opts.run, opts.namespace, opts.planId);
    }
  } catch (error) {
    if (error instanceof NativePartialShutdownError) {
      throw error;
    }
    throw cleanupUnconfirmed(opts.startupFailure, opts.nativeCode);
  }
  requireConfirmedCleanup(final, opts.startupFailure, opts.nativeCode);
  return { final, owned };
}

/**
 * HACK-1917: a fresh startup that failed after the graph started resources, and
 * whose cleanup this frontend cannot confirm, must not leave them without a
 * project owner. Publish the authenticated receipt identity as the project's
 * run mapping, with a frontend finalization lifetime exactly as readiness
 * publishes one, so ps, down and `doctor --native-cleanup inspect` select the
 * retained run instead of reporting the project as not started. Nothing is
 * stopped or replayed here. A receipt that cannot be authenticated, an existing
 * or retained mapping, or any refusal records nothing and keeps the original
 * failure; the runtime journal still holds the graph for explicit recovery.
 */
async function recordFailedStartupOwner(opts: {
  readonly final: unknown;
  readonly run: string;
  readonly namespace: string;
  readonly planId: string;
  readonly scope: NativeProjectRunScope;
  readonly selection: Omit<Parameters<typeof selectedMapping>[0], "ready">;
  readonly finalization:
    | Awaited<ReturnType<typeof beginNativeProjectFinalization>>
    | undefined;
  readonly deps: Pick<Dependencies, "finalization" | "save">;
}): Promise<
  | {
      readonly mapping: NativeProjectRun;
      readonly finalization: Awaited<
        ReturnType<typeof beginNativeProjectFinalization>
      >;
    }
  | undefined
> {
  let owned: NativeProjectRun;
  try {
    owned = authoritative(opts.final, opts.run, opts.namespace, opts.planId);
  } catch {
    return undefined;
  }
  const mapping = selectedMapping({ ...opts.selection, ready: owned });
  try {
    const finalization =
      opts.finalization ??
      (await opts.deps.finalization({
        scope: opts.scope,
        run: mapping,
        httpsPort: null,
      }));
    await opts.deps.save({ ...opts.scope, run: mapping });
    return { mapping, finalization };
  } catch {
    return undefined;
  }
}

type FailedStartupOwner = NonNullable<
  Awaited<ReturnType<typeof recordFailedStartupOwner>>
>;
/** Confirm foreground cleanup; when it is unconfirmed, record an unowned fresh run. */
async function confirmCleanupOrRecordOwner(opts: {
  readonly confirm: Parameters<typeof confirmForegroundCleanup>[0];
  /** A published or retained mapping already owns the run; nothing is recorded. */
  readonly existing: NativeProjectRun | undefined;
  readonly scope: NativeProjectRunScope;
  readonly selection: Parameters<
    typeof recordFailedStartupOwner
  >[0]["selection"];
  readonly finalization: Parameters<
    typeof recordFailedStartupOwner
  >[0]["finalization"];
  readonly deps: Pick<Dependencies, "finalization" | "save">;
  readonly onRecorded: (recorded: FailedStartupOwner) => void;
}): Promise<Awaited<ReturnType<typeof confirmForegroundCleanup>>> {
  try {
    return await confirmForegroundCleanup(opts.confirm);
  } catch (cleanupFailure) {
    const recorded = opts.existing
      ? undefined
      : await recordFailedStartupOwner({
          final: opts.confirm.final,
          run: opts.confirm.run,
          namespace: opts.confirm.namespace,
          planId: opts.confirm.planId,
          scope: opts.scope,
          selection: opts.selection,
          finalization: opts.finalization,
          deps: opts.deps,
        });
    if (!recorded) {
      throw cleanupFailure;
    }
    opts.onRecorded(recorded);
    throw cleanupFailure instanceof NativePartialShutdownError
      ? cleanupFailure
      : cleanupUnconfirmed(
          opts.confirm.startupFailure,
          opts.confirm.nativeCode,
          opts.confirm.run
        );
  }
}

/**
 * HACK-1952: admit a retained startup in its native home before its last mapping
 * check, so another home's release of the mapping either finished first (the check
 * refuses) or sees this admission and refuses. The caller retires it once it
 * registers its own frontend lifetime; it is retired here if startup ends before any
 * runtime effect.
 */
async function admitRetainedStartup(opts: {
  readonly retained: NativeProjectRun | null;
  readonly scope: NativeProjectRunScope;
  readonly deps: Pick<Dependencies, "admitFinalization" | "load">;
  readonly signal: AbortSignal;
}): Promise<{ readonly retire: () => Promise<void> } | undefined> {
  const admission = opts.retained
    ? await opts.deps.admitFinalization({
        scope: opts.scope,
        run: opts.retained,
      })
    : undefined;
  try {
    await verifyNativeRetainedMapping({
      run: opts.retained,
      scope: opts.scope,
      load: opts.deps.load,
    });
    requireActiveStartup(opts.signal);
  } catch (error) {
    await admission?.retire();
    throw error;
  }
  return admission;
}
async function refusePendingFreshStart(
  restore: NativeProjectRun | undefined,
  scope: NativeProjectRunScope,
  load: typeof loadNativeRestartIntent
): Promise<void> {
  if (!restore && (await load(scope))) {
    throw new ClosedCliError(
      "Native project has a pending restart; use hack restart to resume retained data."
    );
  }
}
function retainedStartupSelection(opts: {
  readonly run: NativeProjectRun;
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
  readonly aws?: { readonly profile: string; readonly region?: string };
  readonly gcloud?: NativeGcloudSelection;
  readonly gcloudWithheld?: boolean;
}) {
  const { run } = opts;
  if (
    run.effectiveEnvName === undefined ||
    run.profiles === undefined ||
    run.aws === undefined ||
    (opts.envName !== undefined && opts.envName !== run.effectiveEnvName) ||
    (opts.profiles !== undefined &&
      JSON.stringify(normalizeNativeProfiles(opts.profiles)) !==
        JSON.stringify(run.profiles)) ||
    (opts.aws !== undefined &&
      (opts.aws.profile !== run.aws?.profile ||
        opts.aws.region !== run.aws?.region)) ||
    // Like the AWS selector, an omitted gcloud selection keeps the retained one
    // (which delivers a fresh file); a different explicit selection refuses,
    // and so does an explicitly withheld one, so the file is never delivered.
    (opts.gcloud !== undefined && opts.gcloud.mode !== run.gcloud?.mode) ||
    (opts.gcloudWithheld === true && run.gcloud != null)
  ) {
    throw new ClosedCliError(
      "Native up cannot change the retained run's environment, profiles, AWS profile or gcloud selection; data was not replaced. Omit the option to keep the retained selection, or stop the instance with hack down --remove-data (this deletes its data volumes) to start it with another."
    );
  }
  return {
    envName: run.effectiveEnvName,
    profiles: run.profiles,
    aws: run.aws ?? undefined,
    gcloud: run.gcloud ?? undefined,
  };
}
async function selectNativeStartup(opts: {
  readonly failedStartDeadline: () => AbortSignal;
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly restore?: NativeProjectRun;
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
  readonly requestedProfiles: readonly string[];
  readonly targets?: readonly string[];
  readonly aws?: { readonly profile: string; readonly region?: string };
  readonly gcloud?: NativeGcloudSelection;
  readonly gcloudWithheld?: boolean;
  readonly load: typeof loadNativeProjectRun;
  readonly invoke: typeof invokeNativeRuntime;
  readonly signal?: AbortSignal;
  /** Experimental in-place restart of exactly this live run (HACK-3478). */
  readonly inPlaceRestart?: NativeProjectRun;
}) {
  if (opts.inPlaceRestart) {
    return await selectNativeInPlaceRestart({
      ...opts,
      run: opts.inPlaceRestart,
    });
  }
  const retained = await opts.load(opts.scope);
  const selection =
    retained && !opts.restore
      ? retainedStartupSelection({
          run: retained,
          envName: opts.envName,
          profiles: opts.profiles,
          aws: opts.aws,
          gcloud: opts.gcloud,
          gcloudWithheld: opts.gcloudWithheld,
        })
      : {
          envName: opts.envName,
          profiles: opts.requestedProfiles,
          aws: opts.aws,
          gcloud: opts.gcloud,
        };
  if (retained?.direct) {
    return {
      retained,
      selection,
      retainedFlags: [],
      restore: undefined,
      extension: undefined,
      wakeSleeping: undefined,
    };
  }
  const extend = async (
    run: NativeProjectRun,
    onSleeping?: (sleeping: {
      readonly services: string[];
      readonly containers: WokenContainerIdentity | null;
    }) => void,
    onFailedStop?: () => void
  ) => {
    const extension = await selectNativeGraphExtension({
      ...opts,
      run,
      onSleeping,
      onFailedStop,
    });
    return extension
      ? {
          retained: run,
          restore: undefined,
          selection,
          retainedFlags: [],
          extension,
          wakeSleeping: undefined,
        }
      : undefined;
  };
  if (retained && !opts.restore && opts.targets?.length) {
    const selected = await extend(retained).catch((error: unknown) => {
      if (
        error instanceof NativeRuntimeRequestError &&
        error.nativeCode === "runtime_not_running"
      ) {
        return undefined;
      }
      throw error;
    });
    if (selected) {
      return selected;
    }
  }
  let retainedFlags: string[] = [];
  if (retained) {
    if (
      opts.restore &&
      JSON.stringify(opts.restore) !== JSON.stringify(retained)
    ) {
      throw new ClosedCliError(
        "Native retained run mapping changed before restore."
      );
    }
    const preflight = await preflightNativeRetainedStartup({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      run: retained,
      invoke: opts.invoke,
      signal: opts.signal,
    }).catch(async (error: unknown) => {
      if (
        opts.restore ||
        opts.targets?.length ||
        !(error instanceof NativeRuntimeRequestError) ||
        error.nativeCode !== "graph_foreground_owner_running"
      ) {
        throw error;
      }
      let sleepingInfo:
        | {
            readonly services: string[];
            readonly containers: WokenContainerIdentity | null;
          }
        | undefined;
      let failedStop = false;
      const selected = await extend(
        retained,
        (sleeping) => {
          sleepingInfo = sleeping;
        },
        error.nativeCauseCode === undefined && error.stopSignal === undefined
          ? () => {
              failedStop = true;
            }
          : undefined
      ).catch((refusal: unknown) => {
        if (refusal instanceof HackCliError) {
          throw refusal;
        }
        return undefined;
      });
      if (failedStop) {
        return await preflightAfterFailedStart({
          ...opts,
          run: retained,
          expiry: opts.failedStartDeadline(),
        });
      }
      if (sleepingInfo !== undefined) {
        return {
          retained,
          restore: undefined,
          selection,
          retainedFlags: [] as string[],
          extension: undefined,
          wakeSleeping: {
            run: retained,
            services: sleepingInfo.services,
            containers: sleepingInfo.containers,
          },
        };
      }
      if (selected) {
        return { ...selected, wakeSleeping: undefined };
      }
      throw error;
    });
    if ("wakeSleeping" in preflight && preflight.wakeSleeping !== undefined) {
      return preflight;
    }
    if ("extension" in preflight) {
      return { ...preflight, wakeSleeping: undefined };
    }
    retainedFlags = preflight.flags;
    await confirmRunningRetainedGraph({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      run: retained,
      invoke: opts.invoke,
      runtimePhase: preflight.runtimePhase,
      onLostRemoval: recordLostRemovalOf(opts.scope, retained),
    });
  }
  const restore = opts.restore ?? retained ?? undefined;
  return {
    retained,
    restore,
    selection,
    retainedFlags,
    extension: undefined,
    wakeSleeping: undefined,
  };
}

/**
 * Select the live graph of exactly `run` for an in-place restart. Every
 * failure here happens before any request that could change the graph, so it
 * is reported as ineligible (a stop request keeps its own error).
 */
async function selectNativeInPlaceRestart(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly run: NativeProjectRun;
  readonly load: typeof loadNativeProjectRun;
  readonly invoke: typeof invokeNativeRuntime;
  readonly signal?: AbortSignal;
}) {
  try {
    const retained = await opts.load(opts.scope);
    if (!(retained && isDeepStrictEqual(retained, opts.run))) {
      throw new NativeInPlaceRestartIneligibleError();
    }
    const selection = retainedStartupSelection({ run: retained });
    const extension = await selectNativeGraphExtension({
      runtime: opts.runtime,
      scope: opts.scope,
      run: retained,
      invoke: opts.invoke,
      signal: opts.signal,
      onSleeping: () => undefined,
    });
    // A sleeping, stopped or still starting graph returns no extension.
    if (!extension) {
      throw new NativeInPlaceRestartIneligibleError();
    }
    return {
      retained,
      restore: undefined,
      selection,
      retainedFlags: [] as string[],
      extension,
      wakeSleeping: undefined,
    };
  } catch (error) {
    if (
      opts.signal?.aborted ||
      (error instanceof NativeRuntimeRequestError &&
        error.stopSignal !== undefined)
    ) {
      throw error;
    }
    throw new NativeInPlaceRestartIneligibleError();
  }
}

function nativeGraphStillStarting() {
  return new HackCliError({
    code: "E_NATIVE_STILL_STARTING",
    message:
      "The native project is still starting. Retry after hack ps reports it ready.",
  });
}

// The runtime writes the failure against the attempt's container generation
// before replacing started-observed. A lease-free read can see either update.
const FAILED_START_PHASES = new Set([
  "started-observed",
  "failed-retained",
  "cleanup-intent",
  "stopped-data-retained",
]);
function stoppingAfterFailedStart(value: unknown): boolean {
  return (
    isRecord(value) &&
    isRecord(value.receipt) &&
    typeof value.receipt.phase === "string" &&
    FAILED_START_PHASES.has(value.receipt.phase) &&
    nativeFailureAfterStarted(value) !== undefined
  );
}

async function selectNativeGraphExtension(opts: {
  readonly onFailedStop?: () => void;
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly run: NativeProjectRun;
  readonly invoke: typeof invokeNativeRuntime;
  readonly signal?: AbortSignal;
  readonly onSleeping?: (sleeping: {
    readonly services: string[];
    readonly containers: WokenContainerIdentity | null;
  }) => void;
}) {
  const { run, planId, namespace } = opts.run;
  const askOwner = (timeoutMs: number) =>
    opts.invoke({
      runtime: opts.runtime,
      cwd: opts.scope.projectRoot,
      args: ["graph", "owner-status", "--run-id", run, "--json"],
      timeoutMs,
      signal: opts.signal,
    });
  const rejectStarting = (owner: unknown) => {
    if (
      isRecord(owner) &&
      owner.ok === true &&
      owner.run === run &&
      owner.plan === planId &&
      owner.runtime_error === "graph_starting"
    ) {
      throw nativeGraphStillStarting();
    }
  };
  const inspect = (busyWaitMs?: number) =>
    inspectNativeProjectGraph({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      run,
      invoke: opts.invoke,
      signal: opts.signal,
      busyWaitMs,
    });
  const snapshot = await inspect(0).catch(async (error: unknown) => {
    if (!isNativeProviderBusy(error)) {
      throw error;
    }
    // A failed start can hold the lease for the whole stop. Only use a
    // lease-free status to recognize that wait, never to select a live graph.
    if (opts.onFailedStop) {
      const status = await observeStartingNativeProjectGraph({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        run,
        invoke: opts.invoke,
        signal: opts.signal,
      }).catch(() => undefined);
      if (stoppingAfterFailedStart(status)) {
        return status;
      }
    }
    // The append holds the mutation lease while its owner answers controls.
    rejectStarting(await askOwner(2000).catch(() => undefined));
    return await inspect();
  });
  const owned = authoritative(snapshot, run, namespace, planId);
  if (
    owned.owner !== opts.run.owner ||
    !isRecord(snapshot) ||
    !isRecord(snapshot.receipt)
  ) {
    throw unconfirmed("the targeted start owner");
  }
  // The owner may already have finished while the inspection was waiting.
  if (opts.onFailedStop && stoppingAfterFailedStart(snapshot)) {
    opts.onFailedStop();
    return undefined;
  }
  if (snapshot.receipt.phase === "stopped-data-retained") {
    return undefined;
  }
  if (
    snapshot.receipt.phase === "preparing" ||
    snapshot.receipt.phase === "restoring" ||
    snapshot.receipt.phase === "restarting" ||
    snapshot.receipt.phase === "started-observed"
  ) {
    throw nativeGraphStillStarting();
  }
  if (isSleepingReceiptPhase(snapshot.receipt.phase)) {
    const owner = await askOwner(15_000);
    rejectStarting(owner);
    if (
      !(
        isRecord(owner) &&
        owner.ok === true &&
        owner.run === run &&
        owner.plan === planId &&
        owner.phase === snapshot.receipt.phase &&
        owner.foreground_alive === true &&
        owner.runtime_verified === true &&
        typeof owner.generation === "string" &&
        SHA.test(owner.generation)
      )
    ) {
      throw unconfirmed("a live foreground owner for the sleeping graph");
    }
    if (opts.onSleeping) {
      const services: string[] = [];
      const containerItems: { service: string; container: string | null }[] =
        [];
      if (isRecord(snapshot.receipt.resources)) {
        for (const resource of Object.values(snapshot.receipt.resources)) {
          if (
            isRecord(resource) &&
            resource.kind === "container" &&
            typeof resource.key === "string"
          ) {
            services.push(resource.key);
            containerItems.push({
              service: resource.key,
              container: typeof resource.id === "string" ? resource.id : null,
            });
          }
        }
      }
      services.sort();
      opts.onSleeping({
        services,
        containers: extractWokenContainerIdentity(containerItems),
      });
    }
    return undefined;
  }
  if (snapshot.receipt.phase !== "ready-observed") {
    return undefined;
  }
  const owner = await askOwner(15_000);
  rejectStarting(owner);
  if (
    isRecord(owner) &&
    owner.run === run &&
    owner.runtime_error === "graph_extend_incomplete"
  ) {
    throw new HackCliError({
      code: "E_RECOVERY_REQUIRED",
      message:
        "A previous targeted native start is incomplete. Inspect it with hack ps and run hack down before trying again.",
    });
  }
  if (
    !(
      isRecord(owner) &&
      owner.ok === true &&
      owner.run === run &&
      owner.plan === planId &&
      owner.phase === "ready-observed" &&
      owner.runtime_verified === true &&
      typeof owner.generation === "string" &&
      SHA.test(owner.generation) &&
      isRecord(owner.service_images)
    )
  ) {
    throw unconfirmed("a ready foreground owner for targeted start");
  }
  const images = new Map<string, string>();
  for (const [name, image] of Object.entries(owner.service_images)) {
    if (
      !(
        PRINTABLE_NAME.test(name) &&
        typeof image === "string" &&
        IMAGE.test(image)
      )
    ) {
      throw unconfirmed("the foreground owner's service identities");
    }
    images.set(name, image);
  }
  const ready = new Set<string>();
  const observations = isRecord(snapshot.observations)
    ? snapshot.observations
    : {};
  const readiness = isRecord(snapshot.receipt.readiness)
    ? snapshot.receipt.readiness
    : {};
  for (const name of images.keys()) {
    const observed = observations[`container:${name}`];
    if (
      isRecord(observed) &&
      (observed.state === "running" ||
        (readiness[name] === "completed" &&
          observed.state === "exited" &&
          observed.code === 0))
    ) {
      ready.add(name);
    }
  }
  return { run: opts.run, generation: owner.generation, images, ready };
}

/**
 * HACK-2456: the pool stopped (or was stopped) under a running project, so
 * the retained preflight refuses `graph_foreground_owner_exited` and nothing
 * can recover the run without a running pool. When `runtime status` shows the
 * pool stopped, `recover` (`hack down --recover` for this instance) starts it
 * and recovers the run with data retained; the selection then runs once more.
 * On a running pool (another project's command started it again, HACK-2715
 * review round 6) `recover` recovers the run the same way without a start. An
 * unreadable status or any other refusal keeps the original error.
 */
async function selectNativeStartupRecoveringStoppedPool(opts: {
  readonly select: () => ReturnType<typeof selectNativeStartup>;
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly invoke: typeof invokeNativeRuntime;
  readonly recover: (() => Promise<void>) | undefined;
  readonly warn: (line: string) => void;
  readonly signal?: AbortSignal;
  /** Set on the one retry after an exited provider was recovered (HACK-2579). */
  readonly exitedProviderRecovered?: true;
  readonly poolBootEnded: (home: string) => Promise<boolean>;
  readonly endedBootOwnerWaitMs: number;
}): ReturnType<typeof selectNativeStartup> {
  let failure: unknown;
  try {
    return await opts.select();
  } catch (error) {
    // HACK-2579: the pool's provider exited while its record still says running.
    // The retained preflight then sees a live owner that has not noticed yet, or a
    // running record with a dead provider. `runtime recover` records the pool
    // stopped (under the lease, identity checked), then selection runs once more.
    if (
      error instanceof NativeRuntimeRequestError &&
      EXITED_PROVIDER_REFUSALS.has(error.nativeCode ?? "") &&
      !opts.exitedProviderRecovered &&
      !opts.signal?.aborted &&
      (await recoverExitedNativeRuntime({
        runtime: opts.runtime,
        cwd: opts.projectRoot,
        invoke: opts.invoke,
        signal: opts.signal,
        notice: imageNoticeOr(opts.warn),
      }))
    ) {
      return await selectNativeStartupRecoveringStoppedPool({
        ...opts,
        exitedProviderRecovered: true,
      });
    }
    failure = error;
  }
  // HACK-2572: the owner of a pool boot that has ended is still exiting. Wait,
  // bounded, for its refusal to change, then decide as before. A live owner on a
  // running pool never satisfies the proof and keeps its refusal at once.
  if (
    isForegroundOwnerRunning(failure) &&
    !opts.signal?.aborted &&
    (await opts.poolBootEnded(opts.runtime.home))
  ) {
    let selected: Awaited<ReturnType<typeof selectNativeStartup>> | undefined;
    await awaitNativeEndedBootOwner({
      home: opts.runtime.home,
      notice: opts.warn,
      signal: opts.signal,
      waitMs: opts.endedBootOwnerWaitMs,
      read: async (home) =>
        (await opts.poolBootEnded(home)) ? ENDED_RECORD : undefined,
      ownerRunning: async () => {
        try {
          selected = await opts.select();
          return false;
        } catch (error) {
          failure = error;
          return isForegroundOwnerRunning(error);
        }
      },
    });
    if (selected) {
      return selected;
    }
  }
  const pool =
    opts.recover &&
    failure instanceof NativeRuntimeRequestError &&
    failure.nativeCode === NATIVE_FOREGROUND_OWNER_EXITED &&
    !opts.signal?.aborted
      ? await ownerExitedPool(opts)
      : undefined;
  if (!(opts.recover && pool)) {
    throw failure;
  }
  await opts.recover();
  requireActiveStartup(opts.signal);
  opts.warn(
    pool === "stopped"
      ? "The native runtime had stopped under this run. It was started and the run was recovered with data retained; starting it again."
      : NATIVE_EXITED_OWNER_RECOVERED_NOTE
  );
  return await opts.select();
}

/**
 * HACK-2715 review round 6 (seen on a real VM at 2d0d6b08): after `runtime down
 * --force`, another project's `hack down` may start the pool again before this
 * project's `hack up`. Its run's owner had exited with the old boot, and the
 * refusal used to name `hack down --recover` then `hack up` only in that order,
 * while the forced-stop line said `hack up`. `hack up` now recovers the exited
 * owner's run (with data retained) on a running pool as on a stopped one, so the
 * named command works whichever project goes first.
 */
export const NATIVE_EXITED_OWNER_RECOVERED_NOTE =
  "The earlier owner of this run had exited (for example when the native runtime stopped under it), so its services that were still running were stopped with data retained; starting them again.";

/** The pool state `runtime status` reports for an owner-exited refusal: a
 * proven stopped pool, a running pool, or undefined when it cannot tell. */
async function ownerExitedPool(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly invoke: typeof invokeNativeRuntime;
}): Promise<"stopped" | "running" | undefined> {
  const status = await opts
    .invoke({
      runtime: opts.runtime,
      cwd: opts.projectRoot,
      args: ["runtime", "status", "--json"],
      timeoutMs: 30_000,
    })
    .catch(() => undefined);
  if (nativeRuntimeStatusStopped(status)) {
    return "stopped";
  }
  return isRecord(status) &&
    status.phase === "running" &&
    status.process_alive === true
    ? "running"
    : undefined;
}
/** Shown when `runtime recover` for an exited provider failed before `runtime up`. */
export const NATIVE_EXITED_RUNTIME_RECOVERY_FAILED =
  "The native runtime's provider looked exited, but recovering it failed; the original refusal follows.";

/** A notice line: an image notice is reported as one, anything else is a warning. */
function imageNoticeOr(warn: (line: string) => void): (line: string) => void {
  return (line) => {
    if (!reportNativeImageNotice(line)) {
      warn(line);
    }
  };
}

/**
 * `runtime up` that first recovers a pool whose provider exited while its
 * record still says `running` (HACK-2579), once. Real-VM row 7 at c624229e:
 * a fresh `hack up` (no retained run, so no retained preflight to trigger the
 * recovery in `selectNativeStartupRecoveringStoppedPool`) after a lost VM got
 * `process_identity_unavailable` from `runtime up` at once, so the `hack up`
 * that the lost-VM message names failed. `recoverExitedNativeRuntime` acts only
 * when `runtime status` reports `process-exited`, and `runtime recover` proves
 * the recorded provider gone by its identity under the provider lease; any
 * other refusal is left as it is. A start can recover twice, once in selection
 * and once here, each at most once per start, so the recovery stays bounded.
 */
function runtimeUpRecoveringExitedProvider(opts: {
  readonly invoke: typeof invokeNativeRuntime;
  readonly warn: (line: string) => void;
  readonly signal: AbortSignal;
}): typeof invokeNativeRuntime {
  return async (request) => {
    try {
      return await opts.invoke(request);
    } catch (error) {
      if (
        !(
          error instanceof NativeRuntimeRequestError &&
          error.nativeCode === "process_identity_unavailable" &&
          !opts.signal.aborted &&
          (await recoverExitedNativeRuntime({
            runtime: request.runtime,
            cwd: request.cwd,
            invoke: opts.invoke,
            signal: opts.signal,
            notice: imageNoticeOr(opts.warn),
          }).catch(() => {
            // The original refusal follows; say the recovery was tried.
            opts.warn(NATIVE_EXITED_RUNTIME_RECOVERY_FAILED);
            return false;
          }))
        )
      ) {
        throw error;
      }
      requireActiveStartup(opts.signal);
      return await opts.invoke(request);
    }
  };
}
const NATIVE_FOREGROUND_OWNER_EXITED = "graph_foreground_owner_exited";
/** Retained-preflight refusals a pool with an exited provider can give (HACK-2579). */
const EXITED_PROVIDER_REFUSALS = new Set([
  "graph_foreground_owner_running",
  "graph_foreground_owner_uncertain",
  "graph_retained_startup",
  "process_identity_unavailable",
]);
/** A pool record that proves an ended boot, for the wait's own recheck. */
const ENDED_RECORD = { token: "", phase: "stopped" };
/**
 * Refusals of an owner that may still be alive: running, or ending (its process
 * exited but not yet reaped, or its publication read mid-change; HACK-2572).
 */
function isForegroundOwnerRunning(error: unknown): boolean {
  return (
    error instanceof NativeRuntimeRequestError &&
    (error.nativeCode === "graph_foreground_owner_running" ||
      error.nativeCode === "graph_foreground_owner_uncertain")
  );
}
/**
 * Before any hook, refuse a retained run whose recorded env selection changed: its
 * env must resolve the same, and it keeps the managed env files it started with. Only
 * a run recorded as started without them may still find none, and a retained run never
 * becomes unmanaged or base-only after the fact. A legacy restore without a recorded
 * selection keeps its earlier behavior. Returns the environment markers the new mapping
 * records: a fresh run's from its files, a retained run's unchanged.
 */
function requireRetainedEnvironment(opts: {
  /** The retained env a resumed (not restored) run must still resolve to. */
  readonly retainedSelection: string | null | undefined;
  readonly restore: NativeProjectRun | undefined;
  readonly input: NativeProjectInput;
  readonly scope: NativeProjectRunScope;
}): NativeRunEnvironmentMarkers {
  const { restore, input } = opts;
  const change =
    restore &&
    nativeRunEnvironmentChange({
      run: restore,
      environmentFiles: input.environmentFiles,
      projectRoot: opts.scope.projectRoot,
      projectDir: opts.scope.projectDir,
    });
  if (change) {
    throw new ClosedCliError(
      `Native up refused: ${describeNativeRunEnvironmentChange(change)}. ${nativeRunEnvironmentRemedy({ change, retry: "hack up" })}; retained data was not replaced.`
    );
  }
  if (
    (opts.retainedSelection !== undefined &&
      input.effectiveEnvName !== opts.retainedSelection) ||
    (restore?.effectiveEnvName !== undefined &&
      !nativeRunEnvironmentAvailable({
        run: restore,
        environmentFiles: input.environmentFiles,
      }))
  ) {
    throw new ClosedCliError(
      "Native retained environment selection changed; data was not replaced."
    );
  }
  if (restore === undefined) {
    return nativeRunEnvironmentMarkers({
      effectiveEnvName: input.effectiveEnvName,
      environmentFiles: input.environmentFiles,
    });
  }
  return {
    ...(restore.unmanagedEnvironment === true
      ? { unmanagedEnvironment: true as const }
      : {}),
    ...(restore.baseOnlyEnvironment === true
      ? { baseOnlyEnvironment: true as const }
      : {}),
  };
}
function selectedMapping(opts: {
  readonly ready: NativeProjectRun;
  readonly effectiveEnvName: string | null;
  readonly profiles: readonly string[];
  readonly aws?: { readonly profile: string; readonly region?: string };
  readonly gcloud?: NativeGcloudSelection;
  readonly runtimeMetadata: boolean;
  /** Which managed env files startup found; see {@link nativeRunEnvironmentMarkers}. */
  readonly environmentMarkers: NativeRunEnvironmentMarkers;
}): NativeProjectRun {
  return {
    ...opts.ready,
    ...(isNativeDetachedOwnerProcess() ? { detached: true as const } : {}),
    effectiveEnvName: opts.effectiveEnvName,
    profiles: opts.profiles,
    aws: opts.aws
      ? {
          profile: opts.aws.profile,
          ...(opts.aws.region ? { region: opts.aws.region } : {}),
        }
      : null,
    // Written only when selected, so mappings without it stay readable by
    // earlier candidates; a mapping that carries it refuses there.
    ...(opts.gcloud ? { gcloud: { mode: opts.gcloud.mode } } : {}),
    ...(opts.runtimeMetadata ? { runtimeMetadata: true as const } : {}),
    // Only a named env needs the distinction; a base selection delivers base values.
    ...(opts.effectiveEnvName === null ? {} : opts.environmentMarkers),
  };
}
/**
 * Fresh graphs receive runtime host metadata when the caller selects it. A
 * retained graph is restored exactly as admitted: only graphs that recorded
 * metadata get it again, so legacy retained data stays restorable.
 */
export function nativeRuntimeMetadataSelected(opts: {
  readonly selection?: NativeRuntimeMetadataSelection;
  readonly restore?: NativeProjectRun;
}): NativeRuntimeMetadataSelection | undefined {
  if (opts.restore && opts.restore.runtimeMetadata !== true) {
    return undefined;
  }
  if (opts.restore && !opts.selection) {
    throw new ClosedCliError(
      "Native retained graph requires its runtime metadata selection; no hooks, runtime start or HTTPS owner were requested."
    );
  }
  return opts.selection;
}
async function retireRemovedMapping(opts: {
  readonly final: unknown;
  readonly mapping: NativeProjectRun | undefined;
  readonly owned: NativeProjectRun;
  readonly scope: NativeProjectRunScope;
  readonly remove: typeof removeNativeProjectRun;
}): Promise<void> {
  if (!opts.mapping) {
    return;
  }
  if (opts.mapping.owner !== opts.owned.owner) {
    throw new ClosedCliError(
      "Native run mapping is owned by another run; it was not removed. Inspect owned state before retrying."
    );
  }
  if (
    isRecord(opts.final) &&
    isRecord(opts.final.receipt) &&
    opts.final.receipt.phase === "removed"
  ) {
    await opts.remove({ ...opts.scope, expected: opts.mapping });
  }
}
function httpsCleanupFailure(acquisition: unknown, cleanup: unknown): unknown {
  if (
    acquisition instanceof NativeHttpsLeaseAcquisitionError &&
    acquisition !== cleanup
  ) {
    return new NativeHttpsLeaseAcquisitionError(acquisition.identity, {
      startupFailure: acquisition.startupFailure,
      cleanupUnconfirmed: true,
    });
  }
  return cleanup;
}
async function acknowledgeFinalization(
  finalization:
    | Awaited<ReturnType<typeof beginNativeProjectFinalization>>
    | undefined,
  graph: boolean,
  https: boolean
): Promise<void> {
  if (graph && https) {
    await finalization?.complete();
  }
}
async function requireAcknowledgedRetainedFinalization(opts: {
  readonly scope: NativeProjectRunScope;
  readonly run: NativeProjectRun;
  readonly capture: typeof captureNativeProjectFinalization;
  readonly wait: typeof waitNativeProjectFinalization;
}): Promise<void> {
  try {
    const token = await opts.capture({ scope: opts.scope, run: opts.run });
    await opts.wait({
      scope: opts.scope,
      run: opts.run,
      token,
      timeoutMs: 1,
    });
  } catch {
    // HACK-2456, seen on a real VM: what is wrong, what needs it, the command.
    throw new HackCliError({
      code: "E_RECOVERY_REQUIRED",
      message: [
        "This project's last native run has no confirmed shutdown: its owner exited before finishing it, or another start of this instance replaced it.",
        "hack up needs that cleanup to finish before it starts the project again; nothing was started.",
        "Run hack down --recover: it finishes the cleanup with your data kept, starting the native runtime if it needs to.",
      ].join("\n"),
    });
  }
}
/** Explicit unfiltered project sharing; foreground only. Native refusal never falls back to Compose. */
/**
 * Value-free foreground progress for the terminal. `services` are the reviewed
 * service names. Observation only: a throwing observer never changes startup.
 */
export type NativeStartupProgress =
  | {
      readonly phase:
        | "input"
        | "runtime"
        | "images"
        /** Image work is done; review and plan work follow (detached clocks only). */
        | "plan"
        | "all-stopped";
    }
  | {
      readonly phase: "stopping";
      readonly appendRollback?: NativeAppendRollback;
    }
  | {
      readonly phase: "stopped";
      /** The confirmed-stop retention line when a run mapping was published. */
      readonly summary?: string;
    }
  | {
      readonly phase: "services";
      readonly services: readonly string[];
      readonly appendRollback?: NativeAppendRollback;
    }
  | ({ readonly phase: "dependency-wait" } & NativeDependencyWaitProgress)
  | {
      /** Every goal met and every route answering, after a started return. */
      readonly phase: "all-ready";
      readonly elapsedMs: number;
    }
  | {
      /** The owner reported ready, but a route check failed; the run keeps running. */
      readonly phase: "routes-not-answering";
      readonly detail: string;
    }
  | {
      /** `ready` (with `--wait`), or `started`: every container started. */
      readonly phase: "ready" | "started";
      readonly services: readonly string[];
      /** The run id, or `unknown` when it fails the run-id pattern. */
      readonly run: string;
      /** Indented route, unserved-route and published-port lines. */
      readonly endpoints: readonly string[];
    }
  | ({ readonly phase: "service-exited" } & NativeServiceExit)
  | ({ readonly phase: "build-settled" } & NativeBuildSettlement)
  | {
      /** After a started return: this service met its goal (published, if routed). */
      readonly phase: "service-ready";
      readonly service: string;
      readonly elapsedMs: number;
    }
  | {
      /** After a started return the run failed: this service, and why (value-free). */
      readonly phase: "service-failed";
      /** The first failed service, for its `hack logs` command. */
      readonly service: string | null;
      /** All of them: `api`, or `api (and 1 more)`. */
      readonly label: string;
      readonly reason: string;
    };

function progressReporter(
  observe: ((event: NativeStartupProgress) => void) | undefined
): (event: NativeStartupProgress) => void {
  return (event) => {
    try {
      observe?.(event);
    } catch {
      // Progress is advisory terminal output.
    }
  };
}

/**
 * Watch a ready foreground graph for stopped services, as attached Compose `up`
 * does. When every service has stopped, `up` ends like Compose: request the
 * ordinary owned stop and exit 0. Returns the monitor's stop function.
 */
function watchServiceExits(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly run: string;
  readonly intervalMs: number;
  readonly invoke: typeof invokeNativeRuntime;
  readonly progress: (event: NativeStartupProgress) => void;
  readonly onAllStopped: () => void;
}): () => Promise<void> {
  const controller = new AbortController();
  const monitoring = monitorNativeServiceExits({
    ...opts,
    signal: controller.signal,
    onExit: (exit) => opts.progress({ phase: "service-exited", ...exit }),
    onAllStopped: () => {
      opts.progress({ phase: "all-stopped" });
      opts.onAllStopped();
    },
  }).catch(() => undefined);
  return async () => {
    controller.abort();
    await monitoring;
  };
}

/** After confirmed cleanup, an interrupted foreground graph has stopped. */
function reportStopped(opts: {
  readonly progress: (event: NativeStartupProgress) => void;
  readonly signal: AbortSignal;
  readonly infrastructureFailure: Error | undefined;
  /** Whether this run's mapping was published; only then is retention reported. */
  readonly published: boolean;
  readonly final: unknown;
}): void {
  if ((opts.signal.aborted || opts.published) && !opts.infrastructureFailure) {
    opts.progress(
      opts.published
        ? { phase: "stopped", summary: nativeStoppedNotice(opts.final) }
        : { phase: "stopped" }
    );
  }
}

export type NativeProjectStartOptions = {
  /** A direct restart keeps the enrolled VM, shares and port bindings. */
  readonly directRestart?: boolean;
  /** Complete any deferred provider setup before starting pool work. */
  readonly requirePoolSetup?: () => Promise<number>;
  /**
   * Experimental (HACK-3478): restart exactly this live run in place through
   * its owner instead of starting a new one. Refusals before any effect throw
   * {@link NativeInPlaceRestartIneligibleError}; nothing else may fall back.
   */
  readonly inPlaceRestart?: NativeProjectRun;
  /**
   * Called immediately before the in-place restart request is sent. Until
   * then nothing could have changed the graph; from then on no failure may
   * fall back to a full restart.
   */
  readonly onInPlaceDispatch?: () => void;
  /** The owner confirmed an in-place restart, before ready is reported. */
  readonly onInPlaceApplied?: () => void;
  /**
   * Build images a restart preflight verified before it stopped the old graph:
   * those services are pinned as they are and never built again (HACK-2533).
   */
  readonly verifiedBuildImages?: ReadonlyMap<string, NativeVerifiedBuild>;
  /**
   * Strictly invalidated static review witness verified by restart preflight
   * before stopping the old graph. Reused only if the freshly prepared start
   * input matches its digest byte-for-byte.
   */
  readonly verifiedStaticReview?: NativeVerifiedStaticStartReview;
  readonly runtime: NativeRuntimeSelection;
  /** Test seams for the pool watch: whether it runs (default on), and how the start ends. */
  readonly watchPool?: boolean;
  readonly exitOnPoolEnd?: () => void;
  /**
   * Runs once a start that lost its VM has finished its startup observation,
   * just before it ends the process (HACK-2096). `hack restart` releases its
   * operation lock here, which the process exit would otherwise leave held, so
   * the pending restart stays resumable. Its failure never blocks the exit.
   *
   * The release does not wait for `up.after` commands still running (HACK-2096
   * review, L8). They run without a cancel signal, in this process's group, so
   * a stop during startup lets them settle; `process.exit` neither signals nor
   * reaps them, and one can outlive this process until it ends or its next
   * write hits the closed output pipe. That is accepted, not prevented: the
   * hook acts on services of the lost VM, which are gone; a plain `hack up`
   * lost at the same point leaves the same orphan with no lock at all; and
   * holding the lock past the exit leaves it held for good,
   * since no command removes it, so every later restart, filesystem recovery
   * and data removal would refuse. Waiting for the hook instead would give up
   * the bounded exit of a lost foreground start.
   */
  readonly beforeLostExit?: () => Promise<void>;
  readonly scope: NativeProjectRunScope;
  readonly composeFile: string;
  readonly targets?: readonly string[];
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
  /**
   * With `profiles` omitted, resolves Compose's own profile sources
   * (`COMPOSE_PROFILES` in the managed env of `envName`, then the shell) for
   * the effective env: the requested one for a fresh start, the retained
   * run's for a retained start (HACK-2338 item 8).
   */
  readonly resolveProfiles?: (
    envName: string | null | undefined
  ) => Promise<NativeProfileSelection>;
  readonly sharedSource: boolean;
  readonly imageTagMode?: "refresh" | "offline";
  readonly restore?: NativeProjectRun;
  readonly onReady?: (
    services: {
      readonly started: readonly string[];
      readonly warnings?: readonly string[];
      readonly completed: readonly string[];
      /**
       * `warming` after a started return (the owner has not reported every goal
       * met yet), `ready` with `--wait`. One field a script can read.
       */
      readonly readiness: "warming" | "ready";
      /** Routed services whose routes are not checked yet; empty when ready. */
      readonly warming: readonly string[];
      /**
       * Experimental in-place restart (HACK-3478): strict contract, reported
       * only with `ready` after the owner confirmed every service ready.
       */
      readonly restart?: "in-place";
    },
    addresses: readonly string[]
  ) => void | Promise<void>;
  readonly dependencyFile?: string;
  /** Per-env dependency files; the entry for the run's effective env replaces `dependencyFile`. */
  readonly dependencyFileByEnv?: Readonly<Record<string, string>>;
  /**
   * Resolves `host_lifecycle` / `host_shared_helper` owners after lifecycle
   * hooks; without it such selections refuse.
   */
  readonly dependencyOwners?: NativeDependencyOwnerResolver;
  readonly adaptationFile?: string;
  /** Per-env adaptations; the entry for the run's effective env replaces `adaptationFile`. */
  readonly adaptationFileByEnv?: Readonly<Record<string, string>>;
  /**
   * Effective project-wide host aliases (`internal.extra_hosts` and
   * checkout-local entries). Declared on every service like the Compose
   * override; each active pair then requires a reviewed dependency binding.
   */
  readonly internalExtraHosts?: Readonly<Record<string, string>>;
  /** Where each project-wide alias comes from, for refusal text only. */
  readonly internalExtraHostSources?: Readonly<
    Record<string, NativeHostAliasSource>
  >;
  readonly allowedHosts?: readonly string[];
  readonly preparedBase?: NativePreparedBase;
  readonly https?: NativeHttpsSelection;
  readonly aws?: { readonly profile: string; readonly region?: string };
  /** Explicit gcloud Application Default Credentials adapter selection. */
  readonly gcloud?: NativeGcloudSelection;
  /**
   * The gcloud consent was explicitly withheld for this command (an empty
   * `HACK_NATIVE_GCLOUD_ADC=`). A retained run that recorded a selection then
   * refuses instead of restoring it.
   */
  readonly gcloudWithheld?: boolean;
  /** Public instance identity delivered as runtime host metadata; omitted delivers none. */
  readonly runtimeMetadata?: NativeRuntimeMetadataSelection;
  readonly before: (
    input: NativeProjectInput,
    signal: AbortSignal
  ) => Promise<Hooks>;
  /**
   * Advisory stale-env bookkeeping (HACK-1140): after the run mapping is
   * published, receives the run id and value-free digests of the env
   * selection resolved for delivery, before adaptation, AWS or runtime
   * metadata. `hack exec` resolves the same selection again to compare. A
   * failure here never fails startup.
   */
  readonly onEnvironmentReady?: (selection: {
    readonly run: string;
    readonly fingerprint: ComposeEnvFingerprintRecord;
    readonly overlay?: string | null;
  }) => Promise<void>;
  readonly signal?: AbortSignal;
  /** A second stop request: cancels a running down hook and forces cleanup. */
  readonly forceSignal?: AbortSignal;
  /**
   * Called once this start's own SIGINT/SIGTERM handling is installed, before any
   * hook, runtime start or service. A caller that handled stop requests until
   * now (such as `hack restart`) removes its handlers here; `signal` still
   * carries a request that arrived earlier.
   */
  readonly onStopSignals?: () => void;
  /** Foreground progress and the ready line; see {@link NativeStartupProgress}. */
  readonly onProgress?: (event: NativeStartupProgress) => void;
  /**
   * The graph start budget in seconds (see `native-graph-start-budget.ts`);
   * 300 when omitted.
   */
  readonly startTimeoutSeconds?: number;
  /**
   * `hack up --wait` (see `native-up-wait.ts`): return once every goal is met and
   * every route answers, as before. Otherwise the start returns once every
   * service has started: the mapping, hooks, down-hook debt and the detached
   * release happen then, and route checks follow when the owner reports ready.
   */
  readonly waitForReady?: boolean;
  readonly dependencies?: Partial<Dependencies>;
  /**
   * Recovers this instance's run when the pool stopped under it (HACK-2456):
   * `hack down --recover`, which starts the pool and stops the run with data
   * retained. Called at most once, only when the retained preflight refuses
   * `graph_foreground_owner_exited` and `runtime status` reads the pool
   * stopped or running (HACK-2715 review round 6). Omitted keeps that refusal.
   */
  readonly recoverStoppedPool?: () => Promise<void>;
};

/**
 * The credential adapter replaces its recognized mounts after lifecycle hooks.
 * The pre-hook static review sees the input it will produce: the same mount
 * removal, with nothing read (HACK-2324; the review refused those
 * home-relative mounts). Without a recognized mount the input is unchanged.
 */
async function staticReviewInput(opts: {
  readonly input: NativeProjectInput;
  readonly gcloud: NativeGcloudSelection | undefined;
  readonly adapt: Dependencies["adaptGcloud"];
}): Promise<NativeProjectInput> {
  if (!(opts.gcloud && hasNativeGcloudCredentialMount(opts.input))) {
    return opts.input;
  }
  return (
    await opts.adapt({
      input: opts.input,
      mode: opts.gcloud.mode,
      deliver: false,
    })
  ).input;
}

/**
 * The services the reviewed plan leaves out by profile. Selected profile
 * names are shown only when the Compose file declares them; COMPOSE_PROFILES
 * may come from decrypted managed env, so any other name is only counted.
 */
function emitNativeLeftOutNotice(opts: {
  readonly plan: unknown;
  readonly compose: string;
  readonly profiles: readonly string[];
  /** Undeclared COMPOSE_PROFILES names already dropped; counted with the rest. */
  readonly ignored: number;
  readonly source: NativeProfileNoticeSource;
  readonly warn: (line: string) => void;
}): void {
  const names = nativeNoticeProfileNames({
    profiles: opts.profiles,
    source: opts.source,
  });
  emitNativeProfileNotice(
    {
      kind: "left-out",
      services: nativeInactiveServices(opts.plan),
      profiles: names.shown,
      hiddenProfiles: names.hidden + opts.ignored,
      source: opts.source,
    },
    opts.warn
  );
}

/** Guest CPU allocation is fixed by the runtime profile (provider/profile.rs). */
function nativePoolBuildCpus(pool: unknown): number {
  if (isRecord(pool)) {
    if (pool.profile === "development") {
      return 4;
    }
    if (pool.profile === "research") {
      return 2;
    }
  }
  return 1;
}

/**
 * Once per start, when the pool runs with hot reload on shared source off, or
 * forced on over a large share: printed, or handed to a detached launcher.
 */
function emitNativeHotReloadNotice(
  pool: unknown,
  warn: (line: string) => void
): void {
  const notice = nativeHotReloadNoticeFromPool(pool);
  if (notice && !nativeDetachedUpHotReload(notice)) {
    warn(renderNativeHotReloadNotice(notice));
  }
}

/** Prints a profile notice, or hands it to the launcher of a detached owner. */
function emitNativeProfileNotice(
  notice: NativeProfileNotice,
  warn: (line: string) => void
): void {
  if (nativeDetachedUpProfileNotice(notice)) {
    return;
  }
  const line = renderNativeProfileNotice(notice);
  if (line) {
    warn(line);
  }
}

/**
 * The profiles this start uses and where they came from (HACK-2338 item 8).
 * An explicit `--profile` is used as selected. Otherwise a fresh start uses
 * the profiles Compose would (managed env, then shell), and a retained or
 * restored run keeps its recorded profiles: up and restart never replace its
 * data with another selection. When the environment now selects different
 * ones, a notice says so and how to change them, instead of refusing.
 */
async function chooseNativeStartupProfiles(opts: {
  readonly requested: readonly string[] | undefined;
  readonly selected: readonly string[];
  /** A restore (restart) or a retained run keeps its recorded profiles. */
  readonly restore: NativeProjectRun | undefined;
  readonly retained: NativeProjectRun | null | undefined;
  readonly envName: string | null | undefined;
  readonly resolve:
    | ((envName: string | null | undefined) => Promise<NativeProfileSelection>)
    | undefined;
  readonly notify: (notice: NativeProfileNotice) => void;
}): Promise<{
  readonly profiles: readonly string[];
  readonly source: NativeProfileNoticeSource;
  /** Undeclared COMPOSE_PROFILES names dropped before use; counted only. */
  readonly ignored: number;
}> {
  const kept = opts.restore !== undefined || Boolean(opts.retained);
  if (opts.requested !== undefined) {
    return {
      profiles: opts.selected,
      source: kept ? "retained" : "cli",
      ignored: 0,
    };
  }
  const fromEnv = opts.resolve ? await opts.resolve(opts.envName) : undefined;
  if (fromEnv?.secretIgnored) {
    opts.notify({ kind: "secret-selector" });
  }
  if (!kept) {
    return fromEnv && fromEnv.source !== "none"
      ? {
          profiles: normalizeNativeProfiles(fromEnv.profiles),
          source: fromEnv.source,
          ignored: fromEnv.ignoredUndeclared ?? 0,
        }
      : { profiles: opts.selected, source: "none", ignored: 0 };
  }
  if (
    fromEnv &&
    (fromEnv.source === "managed-env" || fromEnv.source === "shell")
  ) {
    const selected = normalizeNativeProfiles(fromEnv.profiles);
    if (JSON.stringify(selected) !== JSON.stringify(opts.selected)) {
      // Environment-selected and retained names are counted, never shown.
      const shownSelected = nativeNoticeProfileNames({
        profiles: selected,
        source: fromEnv.source,
      });
      const shownRetained = nativeNoticeProfileNames({
        profiles: opts.selected,
        source: "retained",
      });
      opts.notify({
        kind: "retained",
        ...((opts.restore ?? opts.retained)?.direct ? { direct: true } : {}),
        retained: shownRetained.shown,
        hiddenRetained: shownRetained.hidden,
        selected: shownSelected.shown,
        hiddenSelected: shownSelected.hidden,
        source: fromEnv.source,
      });
    }
  }
  return { profiles: opts.selected, source: "retained", ignored: 0 };
}

/**
 * A dropped branch site: printed in full in the foreground (as Compose
 * does); a detached owner hands its launcher names and a count only.
 */
function emitNativeBranchDroppedNotice(
  notice: string,
  details: BranchDroppedSites,
  warn: (line: string) => void
): void {
  if (!nativeDetachedUpBranchDropped(details)) {
    warn(notice);
  }
}

/** Request the extension from the pinned owner and confirm its combined receipt. */
function nativeExtensionServiceSet(
  value: unknown,
  selected: readonly string[]
): string[] {
  if (
    !Array.isArray(value) ||
    value.some(
      (name: unknown) => typeof name !== "string" || !selected.includes(name)
    ) ||
    new Set(value).size !== value.length
  ) {
    throw unconfirmed("the targeted start service set");
  }
  return value;
}

/** Review the same full normalized model a later plain up will review.
 * Only pin images already owned or resolved by this attempt. An unrelated,
 * unsupported or absent service cannot block the requested start.
 */
async function nativeCombinedExtensionInput(opts: {
  readonly start: NativeProjectStartOptions;
  readonly deps: Pick<
    Dependencies,
    "prepare" | "review" | "adaptAws" | "adaptGcloud" | "warn" | "invoke"
  >;
  readonly pinned: NativeProjectInput;
  readonly selection: Awaited<
    ReturnType<typeof selectNativeStartup>
  >["selection"];
  readonly metadata?: NativeRuntimeMetadataSelection;
  readonly adaptationFile?: string;
  readonly dependencyFile?: string;
  readonly profiles: readonly string[];
  readonly hostDependencies: readonly NativeHostDependency[];
  readonly currentImages: ReadonlyMap<string, string>;
  readonly specs: Readonly<Record<string, Record<string, unknown>>>;
}): Promise<{
  readonly planId: string;
  readonly normalized: string;
  readonly normalizedComposeJson: string;
} | null> {
  const { start, deps, selection, profiles } = opts;
  try {
    let full = await deps.prepare({
      ...start.scope,
      composeFile: start.composeFile,
      envName: selection.envName,
      profiles,
      env: process.env,
    });
    if (full.originalSha256 !== opts.pinned.originalSha256) {
      return null;
    }
    full = await prepareNativeProjectAdaptation({
      input: full,
      path: opts.adaptationFile,
    });
    full = applyNativeInternalHostAliases({
      input: full,
      hosts: start.internalExtraHosts,
      sources: start.internalExtraHostSources,
      hasDependencySelection: start.dependencyFile !== undefined,
    });
    full = (
      await prepareNativeReviewBranch({
        runtime: start.runtime,
        scope: start.scope,
        composeFile: start.composeFile,
        input: full,
      })
    ).input;
    const credentials = await adaptNativeCredentials({
      input: full,
      selection,
      deps,
    });
    credentials.cancelExpiry?.();
    full = credentials.input;
    if (opts.metadata) {
      full = applyNativeRuntimeMetadata({
        input: full,
        selection: opts.metadata,
        branch: start.scope.branch,
        httpsPort: start.https?.httpsPort ?? null,
      }).input;
    }
    const compose: unknown = JSON.parse(full.normalizedComposeJson);
    if (!(isRecord(compose) && isRecord(compose.services))) {
      return null;
    }
    const current = new Set(opts.currentImages.keys());
    const active = new Set<string>();
    for (const [name, spec] of Object.entries(compose.services)) {
      if (!isRecord(spec)) {
        return null;
      }
      if (!nativeServiceActive(spec, profiles)) {
        continue;
      }
      const image = opts.currentImages.get(name) ?? opts.specs[name]?.image;
      if (typeof image !== "string" || !IMAGE.test(image)) {
        return null;
      }
      current.delete(name);
      active.add(name);
      spec.image = image;
    }
    // A targeted profile outside plain up, or a service removed from the file,
    // needs a later reconciliation rather than exact restore.
    if (
      current.size > 0 ||
      Object.keys(opts.specs).some((name) => !active.has(name))
    ) {
      return null;
    }
    full = { ...full, normalizedComposeJson: JSON.stringify(compose) };
    const services = prepareNativeProjectServices(
      full,
      opts.dependencyFile !== undefined,
      new Set(
        Object.entries(compose.services)
          .filter(([, spec]) => isRecord(spec) && spec.build !== undefined)
          .map(([name]) => name)
      )
    );
    prepareNativeDependencyServices({
      dependencies: opts.hostDependencies,
      services,
    });
    const normalizedComposeJson = JSON.stringify({ ...compose, services });
    const normalized = createHash("sha256")
      .update(normalizedComposeJson)
      .digest("hex");
    return await deps.review({
      runtime: start.runtime,
      projectRoot: start.scope.projectRoot,
      composeFile: start.composeFile,
      profiles,
      branch: start.scope.branch,
      input: { ...full, normalizedComposeJson },
      invoke: deps.invoke,
      run: async (review) =>
        isRecord(review.report.plan) &&
        review.report.plan.compose_sha256 === normalized
          ? { planId: review.planId, normalized, normalizedComposeJson }
          : null,
    });
  } catch {
    return null;
  }
}

/**
 * What an in-place restart changes in a targeted-start request: every service
 * may be stopped by a cancel, the owner's flag, the stop's own allowance
 * (`STOP_ALLOWANCE`, 45 s, as a full restart's stop has its own budget), and
 * the result's contract marker.
 */
function nativeInPlaceRequest(inPlace: boolean) {
  return inPlace
    ? {
        ready: new Set<string>(),
        flags: ["--restart-in-place"],
        stopAllowanceMs: 45_000,
        result: { restart: "in-place" as const },
      }
    : { ready: undefined, flags: [], stopAllowanceMs: 0, result: {} };
}

/**
 * The strict contract after the owner's ok reply: routes and published ports
 * answer, as `--wait` proves them, before anything reports ready.
 */
async function confirmNativeInPlaceRestart(opts: {
  readonly opts: NativeProjectStartOptions;
  readonly verifyInPlace: (() => Promise<void>) | undefined;
  readonly signal: AbortSignal;
}): Promise<void> {
  try {
    await opts.verifyInPlace?.();
  } catch (error) {
    if (opts.signal.aborted) {
      throw error;
    }
    throw new NativeInPlaceRestartFailedError("unverified");
  }
  opts.opts.onInPlaceApplied?.();
}

/**
 * Only the owner's explicit refusal before any effect permits a fallback; a
 * request that was sent and not confirmed is reported, never as success or a
 * fallback. A stop request keeps the start's own cancellation handling.
 */
function nativeInPlaceDispatchError(opts: {
  readonly error: unknown;
  readonly dispatched: boolean;
  readonly aborted: boolean;
}): Error | undefined {
  const { error, dispatched, aborted } = opts;
  if (aborted || error instanceof NativeInPlaceRestartFailedError) {
    return;
  }
  if (
    error instanceof NativeRuntimeRequestError &&
    error.nativeCauseCode === NATIVE_IN_PLACE_RESTART_REFUSED
  ) {
    return new NativeInPlaceRestartIneligibleError();
  }
  return dispatched ? nativeInPlaceRestartFailure(error) : undefined;
}

async function extendNativeProjectGraph({
  opts,
  deps,
  extension,
  input,
  review,
  cacheFlags,
  routeFlags,
  readinessArgs,
  combined,
  budgetSeconds,
  progress,
  signal,
  forceSignal,
  admitted,
  verifyInPlace,
}: {
  readonly opts: NativeProjectStartOptions;
  readonly deps: Pick<Dependencies, "invoke" | "warn">;
  readonly extension: NonNullable<
    Awaited<ReturnType<typeof selectNativeGraphExtension>>
  >;
  readonly input: NativeProjectInput;
  readonly review: NativeProjectReview;
  readonly cacheFlags: readonly string[];
  readonly routeFlags: readonly string[];
  readonly readinessArgs: readonly string[];
  readonly combined: Awaited<ReturnType<typeof nativeCombinedExtensionInput>>;
  readonly budgetSeconds: number;
  readonly progress: ReturnType<typeof progressReporter>;
  readonly signal: AbortSignal;
  readonly forceSignal: AbortSignal;
  readonly admitted: (rollback: NativeAppendRollback) => void;
  /** In-place restart: the strict readiness checks after the owner's reply. */
  readonly verifyInPlace?: () => Promise<void>;
}): Promise<number> {
  const run = extension.run.run;
  const services = [...nativeReviewedActiveServices(review.report.plan)].sort();
  const inPlace = opts.inPlaceRestart !== undefined;
  const request = nativeInPlaceRequest(inPlace);
  let dispatched = false;
  const appendRollback = nativeAppendRollback({
    plan: review.report.plan,
    selected: services,
    // An in-place restart stops every service, so a cancel may stop them all.
    ready: request.ready ?? extension.ready,
    owned: extension.images,
  });
  const delivery = nativeEnvironmentDelivery({
    input: activeNativeDeliveryInput({
      input,
      reviewedPlan: review.report.plan,
    }),
    planId: review.planId,
    reviewedPlan: review.report.plan,
    run,
  });
  let combinedDirectory: string | undefined;
  try {
    const combinedArgs: string[] = [];
    if (combined) {
      // A CLI killed mid-append leaves its directory; remove abandoned ones.
      await sweepAbandonedNativeCombinedDirectories();
      combinedDirectory = await nativeCombinedTempDirectory();
      const path = join(combinedDirectory, "compose.json");
      await writeFile(path, combined.normalizedComposeJson, {
        mode: 0o600,
        flag: "wx",
      });
      combinedArgs.push(
        "--combined-plan",
        combined.planId,
        "--combined-normalized-sha256",
        combined.normalized,
        "--combined-normalized-file",
        path
      );
    }
    requireActiveStartup(signal);
    progress({ phase: "services", services, appendRollback });
    admitted(appendRollback);
    if (inPlace) {
      dispatched = true;
      opts.onInPlaceDispatch?.();
    }
    const response = await deps.invoke({
      runtime: opts.runtime,
      cwd: opts.scope.projectRoot,
      args: [
        "graph",
        "extend",
        "--run-id",
        run,
        ...review.projectArgs,
        "--expect-plan",
        review.planId,
        "--expect-generation",
        extension.generation,
        ...combinedArgs,
        ...nativeSharedSourceFlags(review.report.plan),
        ...cacheFlags,
        ...readinessArgs,
        ...routeFlags,
        ...delivery.flags,
        "--timeout-seconds",
        String(budgetSeconds),
        ...request.flags,
        "--json",
      ],
      privateInput: delivery.payload,
      // An in-place restart's stop has its own allowance in the owner
      // (`STOP_ALLOWANCE`, 45 s), as a full restart's stop has its own budget.
      timeoutMs: budgetSeconds * 1000 + 15_000 + request.stopAllowanceMs,
      signal,
      appendCancellation: { waitMs: appendRollback.waitMs, forceSignal },
    });
    requireActiveStartup(signal);
    const selected = authoritative(
      {
        journal_incomplete: false,
        receipt: isRecord(response) ? response.receipt : undefined,
      },
      run,
      extension.run.namespace,
      extension.run.planId
    );
    if (
      !(
        selected.owner === extension.run.owner &&
        isRecord(response) &&
        response.ok === true &&
        response.phase === "ready-observed" &&
        isRecord(response.receipt) &&
        isRecord(response.receipt.readiness)
      )
    ) {
      throw unconfirmed("the targeted start result");
    }
    if (inPlace) {
      await confirmNativeInPlaceRestart({ opts, verifyInPlace, signal });
    }
    const readiness = response.receipt.readiness;
    const started = nativeExtensionServiceSet(response.started, services);
    const changed = nativeExtensionServiceSet(response.changed, services);
    const warnings = nativeAppendNotices({
      changed,
      response,
      combinedOffered: Boolean(combined),
    });
    if (!opts.onReady) {
      warnings.forEach(deps.warn);
    }
    await opts.onReady?.(
      {
        started: started.filter((name) => readiness[name] !== "completed"),
        completed: started.filter((name) => readiness[name] === "completed"),
        ...(warnings.length ? { warnings } : {}),
        readiness: "ready",
        warming: [],
        ...request.result,
      },
      nativeClosingPortAddresses(review.report.plan)
    );
    progress({ phase: "ready", services, run, endpoints: [] });
    return 0;
  } catch (error) {
    if (inPlace) {
      const report = nativeInPlaceDispatchError({
        error,
        dispatched,
        aborted: signal.aborted,
      });
      if (report) {
        throw report;
      }
    }
    if (
      error instanceof NativeRuntimeRequestError &&
      error.nativeCauseCode === "graph_starting"
    ) {
      throw nativeGraphStillStarting();
    }
    throw error;
  } finally {
    delivery.payload?.fill(0);
    if (combinedDirectory) {
      await rm(combinedDirectory, { recursive: true, force: true });
    }
  }
}

async function startNativeProjectAttempt(
  opts: NativeProjectStartOptions,
  observeStartup: () => ReturnType<typeof beginNativeProjectStartupObservation>,
  watchAdmittedBoot: ((bootId: string) => void) | undefined,
  graph: {
    /**
     * The startup selection is known, before `runtime up`: `recorded` says
     * whether a run record exists that `hack down --recover` finds (a resumed
     * retained run, or a restart's old run). A fresh `up` has none until its
     * mapping is saved (HACK-2096).
     */
    readonly onSelected?: (recorded: boolean, run?: NativeProjectRun) => void;
    /**
     * The first service of this run is being requested from the runtime. A
     * run lost from here until `onReady` is retired across the boot by
     * `hack down --recover` from the start its owner left (HACK-2714).
     */
    readonly onRequested?: () => void;
    /**
     * The runtime reported this run's graph ready (its receipt is
     * `ready-observed`) and its run mapping is saved, before the rest of the
     * frontend's readiness work (HTTPS, `up.after`, the caller's `onReady`). A
     * run lost from here on is retired across boots by `hack down --recover`
     * (HACK-2096). A fresh `up` that is ready but not yet mapped is still
     * `requested`: `down` would find no run. So is a started return before
     * its owner's ready line: it is mapped, but the runtime has not confirmed
     * the start, and a loss there is HACK-2714's lost start. `run` is the
     * saved mapping, for the lost-VM advice's selection (HACK-2731).
     */
    readonly onReady?: (run: NativeProjectRun) => void;
    /**
     * The graph is confirmed stopped (its receipt shows nothing running or
     * reserved). From then on the start no longer needs its VM, and the pool
     * may stop legitimately as idle (HACK-2096).
     */
    readonly onStopped?: () => void;
  } = {}
): Promise<number> {
  const progress = progressReporter(opts.onProgress);
  const requestedProfiles = normalizeNativeProfiles(opts.profiles);
  requireActiveStartup(opts.signal);
  const allowedHosts = validateNativeAllowedHosts(opts.allowedHosts);
  validateHttpsSelection(opts.https);
  if (!opts.sharedSource) {
    throw new HackCliError({
      code: "E_PERMISSION",
      message: NATIVE_SHARED_SOURCE_REFUSAL,
    });
  }
  const deps = { ...DEFAULTS, ...opts.dependencies };
  const overlayTiming = beginUpTiming("cli.env.overlay");
  await refusePendingFreshStart(opts.restore, opts.scope, deps.loadRestart);
  const select = () =>
    selectNativeStartup({
      failedStartDeadline: deps.failedStartDeadline,
      runtime: opts.runtime,
      scope: opts.scope,
      restore: opts.restore,
      envName: opts.envName,
      profiles: opts.profiles,
      requestedProfiles,
      targets: opts.targets,
      aws: opts.aws,
      gcloud: opts.gcloud,
      gcloudWithheld: opts.gcloudWithheld,
      load: deps.load,
      invoke: deps.invoke,
      signal: opts.signal,
      inPlaceRestart: opts.inPlaceRestart,
    });
  const {
    retained,
    restore,
    selection,
    retainedFlags,
    extension,
    wakeSleeping,
  } = await selectNativeStartupRecoveringStoppedPool({
    select,
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    invoke: deps.invoke,
    recover: opts.recoverStoppedPool,
    warn: deps.warn,
    signal: opts.signal,
    poolBootEnded: deps.poolBootEnded,
    endedBootOwnerWaitMs: deps.endedBootOwnerWaitMs,
  });
  requireActiveStartup(opts.signal);
  if (wakeSleeping) {
    const expectedContainers = wakeSleeping.containers;
    if (!expectedContainers) {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message:
          "Native project woke from sleep, but readiness could not be confirmed (containers_changed).",
      });
    }
    let woken: Awaited<ReturnType<typeof wakeNativeProjectRun>>;
    try {
      woken = await wakeNativeProjectRun({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        run: wakeSleeping.run.run,
        expectedContainers,
        invoke: deps.invoke,
        signal: opts.signal,
      });
    } catch (error) {
      if (isNativeWakeContainersChangedError(error)) {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message:
            "Native project containers changed before wake; nothing was unpaused (containers_changed).",
        });
      }
      throw error;
    }
    if (woken.run !== wakeSleeping.run.run) {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message:
          "Native project woke from sleep, but readiness could not be confirmed (run_changed).",
      });
    }
    const observeWoken = () =>
      nativeProjectPs({
        runtime: opts.runtime,
        scope: opts.scope,
        includeReadiness: true,
        invoke: deps.invoke,
        signal: opts.signal,
      });
    let initialItems = woken.services;
    let initialPhase: string | null = woken.phase;
    if (!initialItems || initialItems.length === 0) {
      const observed = await observeWoken();
      if (observed.status === "observed" && observed.run !== woken.run) {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message:
            "Native project woke from sleep, but live service states could not be confirmed (run_changed). Inspect with hack ps.",
        });
      }
      if (
        observed.status !== "observed" ||
        !(
          observed.phase === "ready-observed" ||
          observed.phase === "started-observed"
        ) ||
        observed.items.length === 0
      ) {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message: `Native project woke from sleep, but live service states could not be confirmed (${observed.status}). Inspect with hack ps.`,
        });
      }
      initialItems = observed.items;
      initialPhase = observed.phase;
    }
    if (!matchesWokenContainerIdentity(initialItems, expectedContainers)) {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message:
          "Native project woke from sleep, but live service states could not be confirmed (containers_changed). Inspect with hack ps.",
      });
    }
    let postState = classifyWokenServices(initialItems, {
      phase: initialPhase,
    });
    if (postState.kind === "partial") {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message: `Native project woke from sleep, but these services are not running: ${postState.down.join(", ")}. Inspect with hack ps and run hack restart.`,
      });
    }
    if (opts.waitForReady === true && postState.readiness === "warming") {
      const waited = await waitForWokenReadiness({
        expectedRun: woken.run,
        expectedContainers,
        initial: postState,
        observe: observeWoken,
        signal: opts.signal,
      });
      if (waited.kind === "partial") {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message: `Native project woke from sleep, but these services stopped before becoming ready: ${waited.down.join(", ")}. Inspect with hack ps and run hack restart.`,
        });
      }
      if (waited.kind === "timeout") {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message: `Native project woke from sleep, but these services did not become ready before the --wait deadline: ${waited.warming.join(", ")}.`,
        });
      }
      if (waited.kind === "unconfirmed") {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message: `Native project woke from sleep, but readiness could not be confirmed (${waited.reason}).`,
        });
      }
      postState = waited;
    }
    overlayTiming?.();
    graph.onSelected?.(true, wakeSleeping.run);
    graph.onReady?.(wakeSleeping.run);
    await opts.onReady?.(
      {
        started: postState.started,
        completed: postState.completed,
        readiness: postState.readiness,
        warming: postState.warming,
      },
      []
    );
    progress({
      phase: "ready",
      services: wakeSleeping.services,
      run: wakeSleeping.run.run,
      endpoints: [],
    });
    return 0;
  }
  graph.onSelected?.(restore !== undefined, restore);
  const runtimeMetadata = nativeRuntimeMetadataSelected({
    selection: opts.runtimeMetadata,
    restore,
  });
  if (retained && !extension && !retained.direct) {
    await requireAcknowledgedRetainedFinalization({
      scope: opts.scope,
      run: retained,
      capture: deps.captureFinalization,
      wait: deps.waitFinalization,
    });
    await verifyNativeRetainedMapping({
      scope: opts.scope,
      run: retained,
      load: deps.load,
    });
    requireActiveStartup(opts.signal);
  }
  const profileChoice = await chooseNativeStartupProfiles({
    requested: opts.profiles,
    selected: selection.profiles,
    restore: opts.restore,
    retained,
    envName: selection.envName,
    resolve: opts.resolveProfiles,
    notify: (notice) => emitNativeProfileNotice(notice, deps.warn),
  });
  const profiles = profileChoice.profiles;
  progress({ phase: "input" });
  // Keep ps aware of this frontend while input is read. This advisory marker
  // carries no values and is retired even if admission refuses the input.
  const startupObservation = extension ? undefined : await observeStartup();
  // Read and admit private project inputs before any pool-share or storage
  // mutation. An unsafe env file or public interpolation must have no effects.
  let input = await deps.prepare({
    ...opts.scope,
    composeFile: opts.composeFile,
    envName: selection.envName,
    profiles,
    targets: opts.targets,
    // An in-place restart admits the whole, unprojected input that a fresh
    // replacement start would deliver; the owner compares it with its own.
    existingImages: opts.inPlaceRestart ? undefined : extension?.images,
    env: process.env,
  });
  // A down hook of an earlier generation with unknown completion blocks this
  // one before any hook runs; any other leftover record is superseded.
  if (!extension && retained?.direct?.phase !== "running") {
    await deps.admitDownHooks(opts.scope);
  }
  // Digest the selection now: later steps adapt the delivered values.
  const selectedEnvironment = opts.onEnvironmentReady
    ? withComposeServiceEnvFingerprints({
        existing: undefined,
        services: input.serviceNames,
        envByService: input.managedEnvironment,
      })
    : undefined;
  // After the fingerprints: shell values are delivered, never digested to disk.
  input = mergeNativeShellEnvironment(input);
  const environmentMarkers = requireRetainedEnvironment({
    retainedSelection:
      retained && !opts.restore ? selection.envName : undefined,
    // An in-place restart checks its live run's recorded env files exactly as
    // the full restart's replacement checks the run it restores; a change
    // refuses here, before dispatch, so the full restart reports it.
    restore: restore ?? opts.inPlaceRestart,
    input,
    scope: opts.scope,
  });
  // The effective env (requested, retained or project default) picks the per-env
  // files, so a fresh start, a retained start and a restart select the same ones.
  const selectedAdaptationFile = selectNativeEnvFile({
    selection: {
      file: opts.adaptationFile,
      fileByEnv: opts.adaptationFileByEnv,
    },
    envName: input.effectiveEnvName,
  });
  const selectedDependencyFile = selectNativeEnvFile({
    selection: {
      file: opts.dependencyFile,
      fileByEnv: opts.dependencyFileByEnv,
    },
    envName: input.effectiveEnvName,
  });
  input = await prepareNativeProjectAdaptation({
    input,
    path: selectedAdaptationFile,
  });
  input = applyNativeInternalHostAliases({
    input,
    hosts: opts.internalExtraHosts,
    sources: opts.internalExtraHostSources,
    hasDependencySelection: opts.dependencyFile !== undefined,
  });
  input = (
    await prepareNativeReviewBranch({
      runtime: opts.runtime,
      scope: opts.scope,
      composeFile: opts.composeFile,
      input,
      retained: restore,
      phase: "before-runtime",
      onDropped: (notice, details) =>
        emitNativeBranchDroppedNotice(notice, details, deps.warn),
    })
  ).input;
  overlayTiming?.();
  const preflightTiming = beginUpTiming("cli.graph.preflight");
  // Pure build admission before hooks, VM or provider start; refuses when disabled.
  const builds = admitStartBuilds(input, opts);
  const buildServices = new Set(builds.keys());
  // Pre-hook checks (static review, source size, images, bridge capacity) use
  // the input the credential adapter will produce; delivery after the hooks
  // still adapts the original input.
  const reviewInput = await staticReviewInput({
    input,
    gcloud: selection.gcloud,
    adapt: deps.adaptGcloud,
  });
  let specs = prepareNativeProjectServices(
    reviewInput,
    selectedDependencyFile !== undefined,
    buildServices
  );
  // Reused by the final review when its request is the same (HACK-2445).
  const staticSelection = await deps.staticReview({
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    projectDir: opts.scope.projectDir,
    composeFile: opts.composeFile,
    input: reviewInput,
    profiles,
    branch: opts.scope.branch,
    deferredRestore: restore !== undefined,
    buildServices,
    hasDependencySelection:
      selectedDependencyFile !== undefined ||
      opts.dependencyFile !== undefined ||
      opts.dependencyFileByEnv !== undefined,
    runtimeMetadata,
    httpsPort: opts.https?.httpsPort ?? null,
    verified:
      selection.aws || selection.gcloud ? undefined : opts.verifiedStaticReview,
    invoke: deps.invoke,
    signal: opts.signal,
  });
  if (
    retained?.direct ||
    (!(
      retained ||
      restore ||
      extension ||
      opts.inPlaceRestart ||
      opts.restore
    ) &&
      (await deps.directAvailable(opts.runtime)))
  ) {
    const { tryDirectStart } = await import("./native-direct-start.ts");
    const services = composeServices(input);
    const activeBuilds = new Map(
      [...builds].filter(([name]) => {
        const spec = services[name];
        return spec && nativeServiceActive(spec, profiles);
      })
    );
    const direct = await tryDirectStart({
      opts,
      retained,
      profiles,
      input,
      environmentMarkers,
      runtimeMetadata,
      selection: staticSelection,
      builds: activeBuilds,
      review: deps.review,
      invoke: deps.invoke,
      supported: !(
        selection.aws ||
        selection.gcloud ||
        selectedDependencyFile ||
        selectedAdaptationFile ||
        opts.targets?.length ||
        allowedHosts.length ||
        [...activeBuilds.values()].some(
          (build) => Object.keys(build.args).length > 0
        ) ||
        Object.keys(input.managedFiles ?? {}).length
      ),
      finishInput: () => preflightTiming?.(),
      finishObservation: async () => {
        await startupObservation?.();
      },
      environment: selectedEnvironment,
      verifyHttps: verifyHttpsRoutes,
    });
    if (direct !== undefined) {
      return direct;
    }
  }
  const setupExit = await opts.requirePoolSetup?.();
  if (setupExit) {
    return setupExit;
  }
  // Size a new pool for all declared profiles. On an existing pool only the
  // active selection needs free slots, including when appending to a live owner.
  const bridgeCapacity = nativeBridgeSocketCount({
    routes: nativeBridgeCapacity(specs),
    ports: nativePortPublicationCount(specs),
  });
  const bridgeServices: Record<string, number> = Object.create(null);
  let activeBridges = 0;
  for (const [name, spec] of Object.entries(specs)) {
    if (nativeServiceActive(spec, profiles)) {
      const service = { [name]: spec };
      const count =
        nativeBridgeCapacity(service) + nativePortPublicationCount(service);
      if (count > 0) {
        bridgeServices[name] = count;
        activeBridges += count;
      }
    }
  }
  const artifact = join(dirname(opts.runtime.binary), "hack-relay-guest");
  const hashRelayArtifact = async (): Promise<string> => {
    const artifactFile = Bun.file(artifact);
    if (
      !(await artifactFile.exists()) ||
      artifactFile.size > 16 * 1024 * 1024 ||
      artifactFile.size === 0
    ) {
      throw new ClosedCliError(
        "Native foreground up requires the bundled hack-relay-guest artifact."
      );
    }
    return createHash("sha256")
      .update(new Uint8Array(await artifactFile.arrayBuffer()))
      .digest("hex");
  };
  // Start hashing the read-only local relay artifact once static review has
  // admitted the graph; keep source preflight strictly after static review
  // because `addNativeProjectShare` can stop an idle pool when extending shares.
  const artifactHashPromise = hashRelayArtifact().then(
    (value) => ({ status: "fulfilled" as const, value }),
    (reason: unknown) => ({ status: "rejected" as const, reason })
  );
  const initialized = await preflightNativeProjectSource({
    bridgeDemand:
      activeBridges > 0
        ? { services: bridgeServices, run: retained?.run }
        : undefined,
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    signal: opts.signal,
    invoke: deps.invoke,
    // A detached owner hands the line to the launcher, as image notices do.
    notice: imageNoticeOr(deps.warn),
  });
  // A graph that captures source (bind mounts or a dependency cache) measures it
  // before hooks, image work or runtime start, so an oversized project refuses with
  // its size and largest paths. An image-only graph never reads source content.
  await Promise.all([
    extension ? Promise.resolve() : deps.prepareStorage(opts.scope),
    requireCapturedNativeSourceWithinLimit({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      services: specs,
      profiles,
      signal: opts.signal,
      invoke: deps.invoke,
      check: deps.sourceSize,
    }),
  ]);
  // Refuse malformed or unacquirable references before hooks, VM or provider start.
  const [imagesResult, artifactHashResult] = await Promise.all([
    admitNativeProjectImages({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      specs,
      signal: opts.signal,
      invoke: deps.invoke,
    }).then(
      (value) => ({ status: "fulfilled" as const, value }),
      (reason: unknown) => ({ status: "rejected" as const, reason })
    ),
    artifactHashPromise,
  ]);
  if (imagesResult.status === "rejected") {
    throw imagesResult.reason;
  }
  const canonicalImages = imagesResult.value;
  requireActiveStartup(opts.signal);
  const minimumBridges = initialized ? activeBridges : bridgeCapacity;
  if (artifactHashResult.status === "rejected") {
    throw artifactHashResult.reason;
  }
  const artifactHash = artifactHashResult.value;
  preflightTiming?.();
  const stopSignals = nativeForegroundStopSignals(opts);
  opts.onStopSignals?.();
  const controller = stopSignals.controller;
  let appendRollback: NativeAppendRollback | undefined;
  controller.signal.addEventListener(
    "abort",
    () =>
      progress({
        phase: "stopping",
        ...(appendRollback ? { appendRollback } : {}),
      }),
    { once: true }
  );
  let hooks: Hooks | undefined;
  let foregroundStop: NativeForegroundStop | undefined;
  let failed = false;
  // Set before the first service of this run is requested from the runtime.
  let servicesRequested = false;
  let finalization:
    | Awaited<ReturnType<typeof beginNativeProjectFinalization>>
    | undefined;
  let graphCleanupConfirmed = false;
  let httpsCleanupConfirmed = false;
  let httpsAcquisitionFailure: unknown;
  let cancelAwsExpiry: (() => void) | undefined;
  try {
    stopSignals.admitPending();
    requireActiveStartup(controller.signal);
    const inputTiming = beginUpTiming("cli.start.inputs");
    hooks = extension ? undefined : await opts.before(input, controller.signal);
    requireActiveStartup(controller.signal);
    const credentials = await adaptNativeCredentials({
      input,
      selection,
      deps,
    });
    cancelAwsExpiry = credentials.cancelExpiry;
    if (credentials.input !== input) {
      input = credentials.input;
      specs = prepareNativeProjectServices(
        input,
        selectedDependencyFile !== undefined,
        buildServices
      );
    }
    // Every binding's wait (`host_wait_seconds`, default 60 s) is measured
    // from here, the end of the up.before hooks.
    const dependencyDiscoveryStart = performance.now();
    // A discovery stops on cancellation or once another binding's refusal
    // already ends this startup.
    const dependencyWait = (
      target: Parameters<typeof nativeDependencyStartupWait>[0]["target"],
      stopped: AbortSignal
    ) =>
      nativeDependencyStartupWait({
        target,
        startedAtMs: dependencyDiscoveryStart,
        signal: AbortSignal.any([controller.signal, stopped]),
        report: (waiting) => progress({ phase: "dependency-wait", ...waiting }),
      });
    const hostAliases = nativeServiceHostAliases({
      services: specs,
      profiles,
      managedEnvironment: input.managedEnvironment,
    });
    const scopedWithoutHostAliases =
      opts.targets &&
      Object.values(hostAliases).every((aliases) => aliases.length === 0);
    const hostDependencies = await readNativeHostDependencies({
      path: scopedWithoutHostAliases ? undefined : selectedDependencyFile,
      services: Object.keys(specs),
      hostAliases,
      checkPinned: async ({ hostPid, hostPort }) => {
        const result = await deps.invoke({
          runtime: opts.runtime,
          cwd: opts.scope.projectRoot,
          args: [
            "graph",
            "dependency-check",
            "--host-pid",
            String(hostPid),
            "--host-port",
            String(hostPort),
            "--json",
          ],
          timeoutMs: 10_000,
        });
        if (!isRecord(result) || result.listener_confirmed !== true) {
          throw new ClosedCliError(
            "Native listener check was not confirmed; values omitted."
          );
        }
      },
      discover: (selection) =>
        discoverNativeHostDependency({
          runtime: opts.runtime,
          projectRoot: opts.scope.projectRoot,
          hostPort: selection.hostPort,
          executable: selection.executable,
          invoke: deps.invoke,
          wait: dependencyWait(selection, selection.signal),
        }),
      owners: opts.dependencyOwners,
      discoverOwned: (selection) =>
        discoverNativeOwnedHostDependency({
          runtime: opts.runtime,
          projectRoot: opts.scope.projectRoot,
          hostPort: selection.hostPort,
          ancestorPid: selection.ancestorPid,
          invoke: deps.invoke,
          wait: dependencyWait(selection, selection.signal),
        }),
      listenerHooks: hooks?.listenerHooks,
    });
    requireActiveStartup(controller.signal);
    requireNativeHostAliasBindings({
      dependencies: hostDependencies,
      hostAliases,
      sources: opts.internalExtraHostSources,
    });
    prepareNativeDependencyServices({
      dependencies: hostDependencies,
      services: specs,
    });
    // Refuse Compose settings no process wrapper can run before the VM starts.
    requireWrappableNativeProcesses({
      services: specs,
      profiles,
      managedEnvironment: input.managedEnvironment,
      managedFiles: input.managedFiles,
      dependencyServices: hostDependencies.map((binding) => binding.service),
    });
    const admission = await admitRetainedStartup({
      retained: extension ? null : retained,
      scope: opts.scope,
      deps,
      signal: controller.signal,
    });
    inputTiming?.();
    progress({ phase: "runtime" });
    const pool = extension
      ? await deps.invoke({
          runtime: opts.runtime,
          cwd: opts.scope.projectRoot,
          args: ["runtime", "status", "--json"],
          signal: controller.signal,
        })
      : await runtimeUpJoiningChangedPool({
          flags: retainedFlags,
          // HACK-2732: another start booted the pool after this one's preflight.
          reselect: async () => {
            if (!retained) {
              // Only a retained start sends retained flags.
              throw new ClosedCliError(
                "Native retained startup eligibility changed; no runtime start was requested."
              );
            }
            const flags = await reselectNativeRetainedStartup({
              runtime: opts.runtime,
              scope: opts.scope,
              run: retained,
              invoke: deps.invoke,
              load: deps.load,
              signal: controller.signal,
            });
            requireActiveStartup(controller.signal);
            return flags;
          },
          up: (flags) =>
            runtimeUpRecoveringExitedProvider({
              invoke: deps.invoke,
              warn: deps.warn,
              signal: controller.signal,
            })({
              runtime: opts.runtime,
              cwd: opts.scope.projectRoot,
              args: [
                ...nativeProjectRuntimeUpArgs(opts.scope.projectRoot),
                ...flags,
                ...(hostDependencies.length > 0
                  ? [
                      "--minimum-dependency-sockets",
                      String(
                        new Set(hostDependencies.map((binding) => binding.slot))
                          .size
                      ),
                    ]
                  : []),
                ...(minimumBridges > 0
                  ? ["--minimum-bridge-sockets", String(minimumBridges)]
                  : []),
                ...(allowedHosts.length > 0
                  ? allowedHosts.flatMap((host) => ["--allow-host", host])
                  : ["--internet"]),
                ...preparedBaseArguments(opts.preparedBase),
                ...nativeAmd64EmulationUpArgs(input.amd64Emulation),
                "--json",
              ],
              signal: controller.signal,
              onLeaseWait: reportNativeStartLeaseWait,
            }),
        });
    nativeDetachedUnitFinished({ kind: "pool-ready" });
    emitNativeHotReloadNotice(pool, deps.warn);
    emitPoolHotReloadIgnoreWarnings(pool, opts.scope.projectRoot, deps.warn);
    requireActiveStartup(controller.signal);
    // An append delegates to the existing graph owner and its cancellation protocol.
    const expectedBoot =
      !extension && watchAdmittedBoot
        ? runningNativePoolBootId(pool)
        : undefined;
    if (expectedBoot !== undefined) {
      watchAdmittedBoot?.(expectedBoot);
    }
    const resolveTiming = beginUpTiming("cli.graph.resolve");
    const resumed = await verifyNativeResumedRetainedGraph({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      run: extension ? undefined : retained,
      invoke: deps.invoke,
      onLostRemoval: retained
        ? recordLostRemovalOf(opts.scope, retained)
        : undefined,
    });
    // The run this start takes over failed after `up` returned: say so once,
    // from the start itself. Its finalization admission is exclusive, so of two
    // racing `up` commands only the one that takes the run over says it.
    // A detached owner's stderr stays private: its launcher prints the notice.
    const superseded = nativeFailureAfterStarted(resumed?.snapshot);
    if (
      superseded &&
      !nativeDetachedUpSupersededFailure(
        isRecord(resumed?.snapshot)
          ? resumed.snapshot.failed_after_started
          : undefined
      )
    ) {
      deps.warn(nativeFailureRetryNotice(superseded));
    }
    const reviewedBranch = await prepareNativeReviewBranch({
      runtime: opts.runtime,
      scope: opts.scope,
      composeFile: opts.composeFile,
      profiles,
      input,
      retained: restore,
      invoke: deps.invoke,
      select: deps.selectReview,
      phase: "after-runtime",
      onDropped: (notice, details) =>
        emitNativeBranchDroppedNotice(notice, details, deps.warn),
    });
    input = reviewedBranch.input;
    const reviewIdentity = reviewedBranch.identity;
    const metadata = runtimeMetadata
      ? applyNativeRuntimeMetadata({
          input,
          selection: runtimeMetadata,
          branch: reviewIdentity ? reviewIdentity.branch : opts.scope.branch,
          httpsPort: opts.https?.httpsPort ?? null,
        })
      : undefined;
    input = metadata?.input ?? input;
    requireActiveStartup(controller.signal);
    specs = prepareNativeProjectServices(
      input,
      selectedDependencyFile !== undefined,
      buildServices
    );
    prepareNativeDependencyServices({
      dependencies: hostDependencies,
      services: specs,
    });
    // Like a restore, an in-place restart pins the images its live run uses.
    const retainedImages =
      opts.inPlaceRestart && extension
        ? extension.images
        : await deps.retainedImages({
            runtime: opts.runtime,
            projectRoot: opts.scope.projectRoot,
            originalSha256: input.originalSha256,
            amd64Emulation: input.amd64Emulation,
            restore,
            invoke: deps.invoke,
            observed: resumed,
          });
    resolveTiming?.();
    progress({ phase: "images" });
    // A restore asks the runtime too: its image is reused only under an unchanged
    // build key, so a Dockerfile edited after `down` is built (HACK-2533).
    let rebuilt = false;
    const built = await resolveNativeBuildImages({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      branch: opts.scope.branch,
      profiles,
      builds,
      specs,
      verified: opts.verifiedBuildImages,
      imageTagMode: opts.imageTagMode,
      guestCpus: nativePoolBuildCpus(pool),
      onBuildSettled: (settled) =>
        progress({ phase: "build-settled", ...settled }),
      signal: controller.signal,
      invoke: deps.build,
      onBuilt: () => {
        rebuilt = true;
      },
      onImageWait: reportNativeImageDownloadWait,
      onNotice: (line) => {
        if (!reportNativeImageNotice(line)) {
          process.stderr.write(`${line}\n`);
        }
      },
    }).catch(async (error: unknown) => {
      if (!(error instanceof NativeBuildRegistryError)) {
        throw error;
      }
      const references = Object.entries(specs).flatMap(([name, spec]) =>
        nativeServiceActive(spec, profiles) &&
        !builds.has(name) &&
        typeof spec.image === "string"
          ? [spec.image]
          : []
      );
      throw await nativeImageBlocker({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        missing: error.reference,
        buildBase: true,
        reason: error.nativeCauseCode,
        references: [...new Set([error.reference, ...references])],
        confirmed: new Set(),
        invoke: deps.invoke,
      });
    });
    await pinNativeProjectImages({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      specs,
      retainedImages: new Map(
        [...retainedImages].filter(([service]) => !built.has(service))
      ),
      canonicalImages,
      profiles,
      amd64Emulation: input.amd64Emulation,
      signal: controller.signal,
      imageTagMode: opts.imageTagMode,
      warn: deps.warn,
      invoke: deps.invoke,
    }).catch((error: unknown) => {
      requireActiveStartup(controller.signal);
      throw error;
    });
    requireActiveStartup(controller.signal);
    // Image work is done: what follows counts against a detached start's
    // budget again (HACK-2351).
    const reviewTiming = beginUpTiming("cli.graph.prepare");
    progress({ phase: "plan" });
    const compose = JSON.parse(input.normalizedComposeJson);
    compose.services = specs;
    const pinned = { ...input, normalizedComposeJson: JSON.stringify(compose) };
    const expectedMapping = retained ?? undefined;
    return await deps.review({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      composeFile: opts.composeFile,
      profiles,
      branch: opts.scope.branch,
      retained: restore,
      reviewIdentity,
      selectedIdentity: staticSelection,
      input: pinned,
      invoke: deps.invoke,
      run: async (review) => {
        requireEnrollmentCompatible(review.report.plan);
        reportNativeRestartPolicyNotices(review.report.plan, deps.warn);
        reportNativeManagedRestartNotices({
          input,
          plan: review.report.plan,
          warn: deps.warn,
        });
        reportNativeIgnoredSettingNotices(review.report.plan, deps.warn);
        reportNativeEnvironmentNotices(input, review.report.plan, deps.warn);
        emitNativeLeftOutNotice({
          plan: review.report.plan,
          compose: input.normalizedComposeJson,
          profiles,
          ignored: profileChoice.ignored,
          source: profileChoice.source,
          warn: deps.warn,
        });
        if (metadata) {
          verifyNativeRuntimeMetadataRoutes({
            plan: review.report.plan,
            routes: metadata.routes,
          });
        }
        const routes = reviewedNativeRoutes({
          plan: review.report.plan,
          specs,
          capacity: bridgeCapacity,
        });
        // Refuse an occupied published host port before graph admission. An
        // in-place restart keeps the live run's own publications on them.
        if (!opts.inPlaceRestart) {
          await checkNativeLoopbackPorts(
            reviewedNativeLoopbackPorts(review.report.plan)
          );
        }
        requireActiveStartup(controller.signal);
        const runSelection = await selectNativeProjectRestore({
          runtime: opts.runtime,
          projectRoot: opts.scope.projectRoot,
          restore,
          review,
          invoke: deps.invoke,
        });
        const cache = await nativeStartCacheSource({
          runtime: opts.runtime,
          projectRoot: opts.scope.projectRoot,
          review,
          restoreRevision: runSelection.sourceRevision,
          invoke: deps.invoke,
        });
        const readinessArgs = nativeReadinessArgs({
          specs,
          plan: review.report.plan,
          initializers: cache.initializers,
          routed: routes.services,
        });
        const budgetSeconds = nativeStartBudgetSeconds(
          opts.startTimeoutSeconds
        );
        if (extension) {
          // An in-place restart sends exactly the reviewed whole file; the
          // owner compares it with its admitted input and adds nothing.
          const combined = opts.inPlaceRestart
            ? null
            : await nativeCombinedExtensionInput({
                start: opts,
                deps,
                pinned,
                selection,
                metadata: runtimeMetadata,
                adaptationFile: selectedAdaptationFile,
                dependencyFile: selectedDependencyFile,
                profiles,
                hostDependencies,
                currentImages: extension.images,
                specs,
              });
          requireActiveStartup(controller.signal);
          return await extendNativeProjectGraph({
            opts,
            deps,
            extension,
            input,
            review,
            cacheFlags: cache.flags,
            routeFlags: routes.flags,
            readinessArgs,
            combined,
            budgetSeconds,
            progress,
            signal: controller.signal,
            forceSignal: stopSignals.force,
            admitted: (rollback) => {
              appendRollback = rollback;
              servicesRequested = true;
            },
            verifyInPlace: opts.inPlaceRestart
              ? async () => {
                  const verifiedFrom = performance.now();
                  if (opts.https) {
                    await verifyHttpsRoutes(
                      await nativeInPlaceHttpsFrontend({
                        runtime: opts.runtime,
                        httpsPort: opts.https.httpsPort,
                        invoke: deps.invoke,
                      }),
                      review.report.plan,
                      routes.services
                    );
                  }
                  const reached = await waitPublishedPortsForward({
                    ports: reviewedNativeLoopbackPorts(review.report.plan),
                    stopped: () => controller.signal.aborted,
                    signal: controller.signal,
                    deadlineMs: Math.max(
                      0,
                      verifiedFrom + budgetSeconds * 1000 - performance.now()
                    ),
                    probe: (port, probeSignal) =>
                      deps.publishedPortReached({
                        runtime: opts.runtime,
                        invoke: deps.invoke,
                        run: extension.run.run,
                        port,
                        signal: probeSignal,
                      }),
                  });
                  if (!reached) {
                    throw new Error("published ports not verified");
                  }
                }
              : undefined,
          });
        }
        const directory =
          await nativeRuntimeTempDirectory("hack-native-start-");
        const run = runSelection.run;
        const stop = hooks?.stop
          ? createNativeForegroundStop({
              scope: opts.scope,
              run,
              commands: hooks.stop,
              force: stopSignals.force,
              journal: deps.downHooks,
            })
          : undefined;
        foregroundStop = stop;
        let mapping: NativeProjectRun | undefined;
        // Set before any mapping write: a lost reply may still have published it.
        let mappingAttempted = false;
        let https:
          | Awaited<ReturnType<typeof acquireNativeHttpsLease>>
          | undefined;
        let httpsClosing = false;
        let httpsIntent: NativeHttpsLeaseIdentity | undefined;
        let httpsFailure: Error | undefined;
        let joinedIngress: Promise<void> | undefined;
        // The HTTPS acquisition a started return makes at the owner's ready line
        // runs beside the graph owner. Cleanup waits for it to settle before it
        // decides between release and recovery: a `hack down` (or Ctrl-C) during
        // warm-up must not retire this lifetime while the shared owner is still
        // starting or the acquire is still in flight (HACK-2707).
        let readyIngress: Promise<void> | undefined;
        // The graph owner has exited: no new acquisition starts after this.
        let serveSettled = false;
        try {
          const dependencyFile = join(directory, "dependencies.json");
          await writeFile(
            dependencyFile,
            JSON.stringify({
              version: 1,
              plan: review.planId,
              artifact,
              artifact_sha256: artifactHash,
              dependencies: hostDependencies,
            }),
            { mode: 0o600, flag: "wx" }
          );
          // With no bindings there is no host evidence to capture: the ID
          // covers only these selection bytes, and serve recomputes it.
          const plan =
            hostDependencies.length === 0
              ? {
                  dependency_plan_id: emptyNativeDependencyPlanId({
                    plan: review.planId,
                    artifact,
                    artifactSha256: artifactHash,
                  }),
                }
              : await deps.invoke({
                  runtime: opts.runtime,
                  cwd: opts.scope.projectRoot,
                  args: [
                    "graph",
                    "dependency-plan",
                    "--dependencies",
                    dependencyFile,
                    "--json",
                  ],
                });
          if (
            !isRecord(plan) ||
            typeof plan.dependency_plan_id !== "string" ||
            !SHA.test(plan.dependency_plan_id)
          ) {
            throw unconfirmed("the host dependency plan");
          }
          // The final inspection after serve settled, often after Ctrl-C: no start
          // is waiting any more, so it keeps the short bound it had (5 s) and prints
          // no start progress line (HACK-2724).
          const invokeInspect = () =>
            inspectNativeProjectGraph({
              busyWaitMs: NATIVE_FINAL_INSPECT_BUSY_WAIT_MS,
              runtime: opts.runtime,
              projectRoot: opts.scope.projectRoot,
              run,
              invoke: deps.invoke,
            });
          const delivery = nativeEnvironmentDelivery({
            input: activeNativeDeliveryInput({
              input,
              reviewedPlan: review.report.plan,
            }),
            planId: review.planId,
            reviewedPlan: review.report.plan,
            run,
          });
          let code = 1;
          let serveFailure: unknown;
          let retentionTimer: ReturnType<typeof setTimeout> | undefined;
          const retention = new AbortController();
          const scheduleRetention = (attempt: number) => {
            if (retention.signal.aborted || controller.signal.aborted) {
              return;
            }
            retentionTimer = setTimeout(
              () => {
                if (!controller.signal.aborted) {
                  void retainReadyBuildBases({
                    scope: opts.scope,
                    run,
                    runtime: opts.runtime,
                    invoke: deps.invoke,
                    signal: AbortSignal.any([
                      controller.signal,
                      retention.signal,
                    ]),
                  }).then((deferred) => {
                    if (deferred && attempt < 3) {
                      scheduleRetention(attempt + 1);
                    }
                  });
                }
              },
              attempt === 0 ? 2000 : 5000
            ).unref();
          };
          let nativeExitCode: string | undefined;
          let nativeProcessRefusals:
            | readonly NativeProcessRefusal[]
            | undefined;
          // Redacted at receipt; the raw tail is never retained or persisted.
          let startupLogReport = "";
          // Value-free: failed services' names and, when they exited, exit codes.
          let failedLogServices: readonly string[] = [];
          let exitedServices: readonly NativeExitedService[] = [];
          const services = [
            ...nativeReviewedActiveServices(review.report.plan),
          ].sort();
          progress({ phase: "services", services });
          const servicesRequestedAt = performance.now();
          let stopWatching: (() => Promise<void>) | undefined;
          // `hack up` returns at started unless `--wait`; see `waitForReady`.
          const returnAtStarted = opts.waitForReady !== true;
          // The run mapping is saved once every service has started, in both
          // modes and before the HTTPS lease or anything else acts on the
          // owner's line, so `down` and recovery find a run killed in the
          // window. It is an ownership mapping, not a readiness signal.
          let mapped:
            | {
                readonly readyMapping: NativeProjectRun;
                readonly persistedMapping: NativeProjectRun;
                readonly inspected: unknown;
              }
            | undefined;
          const ensureMapping = async () => {
            if (mapped) {
              return mapped;
            }
            // The owner holds the provider lease until its ready line, so the
            // mapping is read lease-free; `graph inspect` would be refused.
            const inspected = await observeStartingNativeProjectGraph({
              runtime: opts.runtime,
              projectRoot: opts.scope.projectRoot,
              run,
              invoke: deps.invoke,
              signal: controller.signal,
            });
            const readyMapping = authoritative(
              inspected,
              run,
              review.namespace,
              restore?.planId ?? review.planId
            );
            if (controller.signal.aborted) {
              throw new ClosedCliError(
                "Native startup canceled before mapping publication."
              );
            }
            const persistedMapping = selectedMapping({
              ready: readyMapping,
              effectiveEnvName: input.effectiveEnvName,
              profiles,
              aws: selection.aws,
              gcloud: selection.gcloud,
              runtimeMetadata: metadata !== undefined,
              environmentMarkers,
            });
            // This frontend's lifetime is registered before the mapping becomes
            // selectable, so `down` and recovery always find both. An HTTPS lease
            // is added to the same lifetime (same attempt) when its intent lands.
            finalization ??= await deps.finalization({
              scope: opts.scope,
              run: persistedMapping,
              httpsPort: null,
            });
            mappingAttempted = true;
            await deps.save({
              ...opts.scope,
              run: persistedMapping,
              expected: expectedMapping,
            });
            mapping = persistedMapping;
            await recordNativeResourceOwner(opts.scope, "runtime", run);
            mapped = { readyMapping, persistedMapping, inspected };
            return mapped;
          };
          // Takes the HTTPS lease on the lifetime registered before the mapping.
          const acquireHttps = async (
            readyMapping: NativeProjectRun,
            persistedMapping: NativeProjectRun,
            afterAppend = false
          ) => {
            // Enrollment must exist before taking a shared lease: release
            // requires independent proof of this exact graph's cleanup.
            if (opts.https && (afterAppend || routes.services.size > 0)) {
              https = await acquireReadyHttps({
                runtime: opts.runtime,
                selection: opts.https,
                run: readyMapping,
                signal: controller.signal,
                invoke: deps.invoke,
                acquire: deps.https,
                expectedBoot,
                attempt: finalization?.token.attempt,
                onIntent: async (identity) => {
                  finalization = await deps.finalization({
                    scope: opts.scope,
                    run: persistedMapping,
                    httpsPort: opts.https?.httpsPort ?? null,
                    httpsLease: identity,
                  });
                  httpsIntent = identity;
                },
              }).catch((error: unknown) => {
                httpsAcquisitionFailure = error;
                throw error;
              });
              void https.exited.then(() => {
                if (!httpsClosing) {
                  if (afterAppend) {
                    progress({
                      phase: "routes-not-answering",
                      detail: "The native HTTPS owner exited.",
                    });
                    return;
                  }
                  httpsFailure = new ClosedCliError(
                    "Native HTTPS owner exited unexpectedly; graph shutdown requested."
                  );
                  controller.abort();
                }
              });
            }
            // Injectable frontends may return a lease without publishing intent;
            // production publishes this marker before sending its acquire frame.
            // Either way the lifetime registered before the mapping carries the
            // lease from here on (same attempt).
            if (https && finalization?.token.version !== 3) {
              finalization = await deps.finalization({
                scope: opts.scope,
                run: persistedMapping,
                httpsPort: opts.https?.httpsPort,
                httpsLease: https.identity,
              });
            }
          };
          const reclaim = () => {
            // Ready build bases are retained, and superseded build images go,
            // once the new ones run; neither fails or delays the start
            // (HACK-2533). Both need the provider lease, so a started return
            // runs them at the owner's ready line.
            if (
              built.size > 0 &&
              opts.imageTagMode !== "offline" &&
              process.env.HACK_NATIVE_BUILD_RETENTION !== "0"
            ) {
              scheduleRetention(0);
            }
            void reclaimNativeBuildImagesAfterRebuild({
              rebuilt,
              runtime: opts.runtime,
              projectRoot: opts.scope.projectRoot,
              invoke: deps.invoke,
            });
          };
          // Ready requires each published port to reach its service, proven by
          // the guest relay's acknowledgement, within the start's own budget.
          const publishedPortsReached = (stopped: () => boolean) =>
            waitPublishedPortsForward({
              ports: reviewedNativeLoopbackPorts(review.report.plan),
              stopped,
              signal: controller.signal,
              deadlineMs: Math.max(
                0,
                servicesRequestedAt + budgetSeconds * 1000 - performance.now()
              ),
              probe: (port, signal) =>
                deps.publishedPortReached({
                  runtime: opts.runtime,
                  invoke: deps.invoke,
                  run,
                  port,
                  signal,
                }),
            });
          // After a started return: the owner reported every goal met and
          // released the provider lease, so HTTPS is taken now, the routes are
          // checked and the run is reported ready.
          const allReady = async () => {
            if (mapped) {
              // The owner's ready line of a started return: confirmed and
              // mapped, so a loss from here is retired by `down --recover`.
              // This holds even when the graph owner settled meanwhile.
              graph.onReady?.(mapped.persistedMapping);
              if (serveSettled || httpsClosing) {
                return;
              }
              const acquisition = acquireHttps(
                mapped.readyMapping,
                mapped.persistedMapping
              );
              readyIngress = acquisition.then(
                () => undefined,
                () => undefined
              );
              try {
                await acquisition;
              } catch (error) {
                // A stop that reached the owner first (a `hack down` during
                // warm-up) makes the acquire refuse: the graph is no longer
                // ready. That is the stop, not an infrastructure failure, and
                // the graph is already on its way down.
                if (serveSettled) {
                  return;
                }
                httpsFailure =
                  error instanceof Error
                    ? error
                    : new ClosedCliError(
                        "Native HTTPS lease acquisition failed."
                      );
                controller.abort();
                return;
              }
            }
            reclaim();
            try {
              await verifyHttpsRoutes(
                https,
                review.report.plan,
                routes.services
              );
              // A started container and a bound host publisher do not prove the
              // service listens: ready waits for one connection to reach it.
              const stopped = () =>
                serveSettled || httpsClosing || controller.signal.aborted;
              const reached = await publishedPortsReached(stopped);
              // A run that went down meanwhile is not reported ready.
              if (!reached || stopped()) {
                return;
              }
              progress({
                phase: "all-ready",
                elapsedMs: performance.now() - servicesRequestedAt,
              });
            } catch (error) {
              progress({
                phase: "routes-not-answering",
                detail: error instanceof Error ? error.message : String(error),
              });
            }
          };
          // The runtime removes a failed start's containers before it returns:
          // keep the graph's status as it stands while the start waits.
          const startupStatus = watchNativeStartupStatus({
            runtime: opts.runtime,
            projectRoot: opts.scope.projectRoot,
            run,
            intervalMs: deps.startupStatusIntervalMs,
            invoke: deps.invoke,
          });
          try {
            await startupObservation?.select({
              run,
              namespace: review.namespace,
              planId: restore?.planId ?? review.planId,
            });
            servicesRequested = true;
            graph.onRequested?.();
            reviewTiming?.();
            // Warm the TLA-checked executable digest cache while the runtime
            // starts containers so HTTPS lease acquisition hits warm entries.
            if (opts.https && routes.services.size > 0) {
              const warmRefused = () => new Error("native_https_digest_warm");
              void Promise.allSettled([
                nativeExecutableDigests.sha256(process.execPath, {
                  refused: warmRefused,
                }),
                nativeExecutableDigests.sha256(opts.runtime.binary, {
                  refused: warmRefused,
                }),
                nativeExecutableDigests.sha256(opts.https.caddyBinary, {
                  refused: warmRefused,
                  singleLink: true,
                }),
              ]);
            }
            code = await deps.serve({
              runtime: opts.runtime,
              projectRoot: opts.scope.projectRoot,
              run,
              restore: runSelection.restoring,
              args: [
                ...review.projectArgs,
                ...runSelection.flags,
                ...(expectedBoot === undefined
                  ? []
                  : ["--expect-boot", expectedBoot]),
                "--expect-plan",
                review.planId,
                ...nativeSharedSourceFlags(review.report.plan),
                ...cache.flags,
                ...readinessArgs,
                ...routes.flags,
                "--dependencies",
                dependencyFile,
                "--expect-dependencies",
                plan.dependency_plan_id,
                "--auto-dependency-slots",
                ...delivery.flags,
                "--timeout-seconds",
                String(budgetSeconds),
              ],
              privateInput: delivery.payload,
              startupTimeoutMs:
                budgetSeconds * 1000 + NATIVE_START_FRONTEND_SLACK_MS,
              returnAtStarted,
              // The owner's ready line after a started return: routes answer now.
              onAllReady: () => {
                void allReady();
              },
              onServiceReady: (service) => {
                nativeDetachedUnitFinished({
                  kind: "service-started",
                  service,
                });
                progress({
                  phase: "service-ready",
                  service,
                  elapsedMs: performance.now() - servicesRequestedAt,
                });
              },
              onRoutesAdded: () => {
                if (
                  !(opts.https && mapped) ||
                  https ||
                  joinedIngress ||
                  httpsClosing ||
                  routes.services.size > 0
                ) {
                  return;
                }
                joinedIngress = acquireHttps(
                  mapped.readyMapping,
                  mapped.persistedMapping,
                  true
                ).catch(() => {
                  progress({
                    phase: "routes-not-answering",
                    detail:
                      "The newly published routes could not acquire shared native HTTPS.",
                  });
                });
              },
              signal: controller.signal,
              // Down hooks run on the first stop request of a ready graph.
              ...stop?.serve,
              onExitDiagnostic: (diagnostic) => {
                nativeExitCode = diagnostic.nativeCode;
                nativeProcessRefusals = diagnostic.processRefusals;
              },
              onStartupLogs: (logs) => {
                // Names only: a detached owner cannot show output, so the
                // waiting command names the services and points at foreground up.
                nativeDetachedUpFailedServices(logs.map((log) => log.service));
                noteActivityFailedServices(logs.map((log) => log.service));
                failedLogServices = logs.map((log) => log.service);
                exitedServices = nativeExitedServices(logs);
                startupLogReport = formatNativeStartupLogReport({
                  logs,
                  managedEnvironment: input.managedEnvironment,
                  managedFiles: input.managedFiles,
                });
              },
              // Under --wait: every service started, so the mapping is saved now.
              onStarted: async () => {
                for (const service of services) {
                  nativeDetachedUnitFinished({
                    kind: "service-started",
                    service,
                  });
                }
                await ensureMapping();
              },
              onReady: async () => {
                const finalizeTiming = beginUpTiming("cli.readiness.finalize");
                // Ready: the startup view is no longer needed.
                void startupStatus.stop();
                const { readyMapping, persistedMapping } =
                  await ensureMapping();
                // Ready and mapped: `down --recover` now finds this run. A
                // started return is mapped here but not yet confirmed by the
                // runtime (real VM row 2: a run lost then is
                // `graph_foreground_owner_exited_unadmitted`, HACK-2714); it is
                // ready only at the owner's ready line (`allReady`).
                if (!returnAtStarted) {
                  graph.onReady?.(persistedMapping);
                }
                // The HTTPS owner admits a lease only under the provider lease, for a
                // ready graph: a started return takes it at the owner's ready line.
                if (!returnAtStarted) {
                  await acquireHttps(readyMapping, persistedMapping);
                }
                // The registered lifetime now describes this startup.
                await admission?.retire();
                requireActiveStartup(controller.signal);
                if (!returnAtStarted) {
                  await verifyHttpsRoutes(
                    https,
                    review.report.plan,
                    routes.services
                  );
                  // `--wait` is ready only once each published port reaches its
                  // service, not when its host publisher is bound (HACK-2860).
                  await publishedPortsReached(() => controller.signal.aborted);
                  requireActiveStartup(controller.signal);
                }
                if (httpsFailure) {
                  throw httpsFailure;
                }
                if (selectedEnvironment) {
                  await opts
                    .onEnvironmentReady?.({
                      run,
                      fingerprint: selectedEnvironment,
                      overlay: input.effectiveEnvName,
                    })
                    .catch(() => undefined);
                }
                await hooks?.ready?.(controller.signal);
                requireActiveStartup(controller.signal);
                await startupObservation?.();
                stopWatching = watchServiceExits({
                  runtime: opts.runtime,
                  projectRoot: opts.scope.projectRoot,
                  run,
                  intervalMs: deps.exitMonitorIntervalMs,
                  invoke: deps.invoke,
                  progress,
                  onAllStopped: () => {
                    stopSignals.servicesStopped();
                    controller.abort();
                  },
                });
                // Commit owed down hooks before any observer can release a
                // detached launcher. A journal failure is still startup failure.
                await stop?.owe(() => controller.signal.aborted);
                requireActiveStartup(controller.signal);
                // Started releases the launcher before the owner acquires HTTPS.
                // The reviewed host and selected port already identify the warming route.
                const httpsPort = returnAtStarted
                  ? (opts.https?.httpsPort ?? null)
                  : servedHttpsPort(https, opts.https);
                finalizeTiming?.();
                const routeHosts = nativeReadyRouteHosts({
                  plan: review.report.plan,
                  routed: routes.services,
                });
                const endpoints =
                  httpsPort === null
                    ? []
                    : routeHosts.flatMap(({ hosts }) =>
                        nativeReadyRouteUrls(hosts, httpsPort)
                      );
                const observed =
                  returnAtStarted && isRecord(mapped?.inspected)
                    ? mapped.inspected.startup_observed_ports
                    : undefined;
                endpoints.push(
                  ...nativeClosingPortAddresses(review.report.plan, observed)
                );
                const summary = returnAtStarted
                  ? startedEnvelope(
                      startedServiceSummary(readinessArgs, mapped?.inspected),
                      routes.services
                    )
                  : {
                      ...readyServiceSummary(readinessArgs),
                      readiness: "ready" as const,
                      warming: [],
                    };
                await opts.onReady?.(
                  {
                    ...summary,
                    ...(isNativeDetachedOwnerProcess() &&
                    !opts.https &&
                    routeHosts.length > 0
                      ? { warnings: [missingNativeHttpsNotice()] }
                      : {}),
                  },
                  endpoints
                );
                progress({
                  ...readyProgress({
                    services,
                    run,
                    plan: review.report.plan,
                    routed: routes.services,
                    httpsPort,
                  }),
                  ...(returnAtStarted ? { phase: "started" as const } : {}),
                });
                if (!returnAtStarted) {
                  reclaim();
                }
              },
            });
            // A failure after a started return ends the foreground as a start
            // failure does: its log tails and a nonzero exit, not a quiet stop.
            if (
              returnAtStarted &&
              !controller.signal.aborted &&
              (code !== 0 || nativeExitCode !== undefined)
            ) {
              serveFailure = new NativeRuntimeRequestError({
                message: `Native graph startup failed (${nativeExitCode ?? "graph_failed_after_started"}); inspect owned state before retrying.`,
                nativeCode: nativeExitCode,
              });
            }
          } catch (error) {
            serveFailure = error;
          } finally {
            serveSettled = true;
            retention.abort();
            clearTimeout(retentionTimer);
            await startupStatus.stop();
            delivery.payload?.fill(0);
            await stopWatching?.();
          }
          try {
            let final: unknown;
            try {
              final = await invokeInspect();
              // A failure after a started return names its service and reason,
              // before the error and its log tails.
              const failed = returnAtStarted
                ? nativeFailureAfterStarted(final)
                : undefined;
              if (failed && serveFailure !== undefined) {
                progress({
                  phase: "service-failed",
                  service: failed.service ?? null,
                  label: nativeFailedServicesLabel(failed),
                  reason: describeNativeFailureAfterStarted(failed),
                });
              }
              // The runtime's deadline names no service: say which were not
              // ready, from the last startup status read before it (HACK-2351).
              serveFailure = withGraphTimeoutDetail({
                failure: serveFailure,
                nativeCode: nativeExitCode,
                status: startupStatus.latest(),
                // Serve has settled: the runtime's deadline passed at most now.
                deadlineAt: performance.now(),
                goals: nativeReadinessGoals(readinessArgs),
                waitedMs: performance.now() - servicesRequestedAt,
                budgetSeconds,
              });
            } catch (inspectionFailure) {
              const settled = finalInspectionFailure({
                serveFailure,
                inspectionFailure,
                restored: restore !== undefined,
                mappingAttempted,
                nativeCode: nativeExitCode,
                processRefusals: nativeProcessRefusals,
              });
              graphCleanupConfirmed = settled.nothingReserved;
              if (graphCleanupConfirmed) {
                graph.onStopped?.();
              }
              if (
                graphCleanupConfirmed &&
                controller.signal.aborted &&
                !httpsFailure
              ) {
                return stopSignals.interruptedExit();
              }
              throw settled.error;
            }
            const confirmed = await confirmCleanupOrRecordOwner({
              confirm: {
                final,
                runtime: opts.runtime,
                projectRoot: opts.scope.projectRoot,
                run,
                namespace: review.namespace,
                planId: restore?.planId ?? review.planId,
                invoke: deps.invoke,
                startupFailure: serveFailure,
                nativeCode: nativeExitCode,
              },
              existing: mapping ?? expectedMapping,
              scope: opts.scope,
              selection: {
                effectiveEnvName: input.effectiveEnvName,
                profiles,
                aws: selection.aws,
                gcloud: selection.gcloud,
                runtimeMetadata: metadata !== undefined,
                environmentMarkers,
              },
              finalization,
              deps,
              onRecorded: (recorded) => {
                mapping = recorded.mapping;
                finalization = recorded.finalization;
              },
            });
            final = confirmed.final;
            graphCleanupConfirmed = true;
            graph.onStopped?.();
            await retireRemovedMapping({
              final,
              mapping,
              owned: confirmed.owned,
              scope: opts.scope,
              remove: deps.remove,
            });
            await deps.discardFailedStart({
              runtime: opts.runtime,
              projectRoot: opts.scope.projectRoot,
              run,
              owner: confirmed.owned.owner,
              final,
              restored: restore !== undefined,
              mappingAttempted,
              invoke: deps.invoke,
            });
            reportStopped({
              progress,
              signal: controller.signal,
              infrastructureFailure: httpsFailure,
              published: mapping !== undefined,
              final,
            });
            return foregroundExitCode({
              aborted: controller.signal.aborted,
              interruptedExit: stopSignals.interruptedExit(),
              failure: serveFailure,
              infrastructureFailure: httpsFailure,
              code,
            });
          } catch (error) {
            throw withStartupLogReport(
              serviceExitedFailure({
                error,
                startupFailure: serveFailure,
                cleanupConfirmed: graphCleanupConfirmed,
                aborted: controller.signal.aborted,
                exited: exitedServices,
                failed: failedLogServices,
                nativeCode: nativeExitCode,
              }),
              startupLogReport
            );
          }
        } finally {
          httpsClosing = true;
          try {
            await joinedIngress;
            await readyIngress;
            if (https) {
              await https.releaseAfterCleanup();
            } else if (httpsIntent) {
              await deps.recoverHttps({
                runtime: opts.runtime,
                identity: httpsIntent,
              });
            }
            httpsCleanupConfirmed = true;
          } finally {
            await deps.cleanupTemporary(directory);
          }
        }
      },
    });
  } catch (error) {
    failed = true;
    if (
      extension &&
      servicesRequested &&
      (controller.signal.aborted ||
        (error instanceof NativeRuntimeRequestError && error.stopSignal))
    ) {
      if (
        error instanceof NativeRuntimeRequestError &&
        (error.nativeCode === "graph_cancelled" ||
          (error.nativeCode === "graph_owner_recovery" &&
            error.nativeCauseCode === "graph_cancelled"))
      ) {
        await nativeDetachedUpAppendCancelled();
        throw new NativeStartupCanceledError(stopSignals.interruptedExit());
      }
      throw nativeStartOutcomeUnknown();
    }
    const stop = foregroundStartStop({
      error,
      aborted: controller.signal.aborted,
      interruptedExit: stopSignals.interruptedExit(),
    });
    throw foregroundStartFailure({
      error,
      stopRequested: stop.requested,
      servicesRequested,
      httpsAcquisitionFailure,
      interruptedExit: stop.interruptedExit,
    });
  } finally {
    cancelAwsExpiry?.();
    // The stop listeners stay installed until down.after and the finalization
    // acknowledgement settle: a further interrupt then cancels the running
    // hook through the force signal instead of terminating this frontend
    // with the hook's journal record or the acknowledgement unsettled.
    try {
      await hooks?.cleanup().catch((error: unknown) => {
        throw httpsCleanupFailure(httpsAcquisitionFailure, error);
      });
      // down.after follows confirmed cleanup and lifecycle-process retirement,
      // and precedes the finalization acknowledgement `down` waits for.
      const stopFailure = await foregroundStop?.finish(graphCleanupConfirmed);
      await acknowledgeFinalization(
        finalization,
        graphCleanupConfirmed,
        httpsCleanupConfirmed
      ).catch((error: unknown) => {
        throw httpsCleanupFailure(httpsAcquisitionFailure, error);
      });
      reportForegroundStopFailure(stopFailure, failed);
    } finally {
      stopSignals.dispose();
    }
  }
}
async function retainReadyBuildBases(opts: {
  readonly scope: NativeProjectRunScope;
  readonly run: string;
  readonly signal: AbortSignal;
  readonly runtime: NativeRuntimeSelection;
  readonly invoke: typeof invokeNativeRuntime;
}): Promise<boolean> {
  try {
    const result = await opts.invoke({
      runtime: opts.runtime,
      cwd: opts.scope.projectRoot,
      args: [
        "runtime",
        "retain-build-bases",
        "--json",
        ...nativeImagePolicyArgs(),
      ],
      timeoutMs: NATIVE_BUILD_RETENTION_TIMEOUT_MS,
      signal: opts.signal,
    });
    if (
      isRecord(result) &&
      Array.isArray(result.failures) &&
      result.failures.length === 0
    ) {
      return result.deferred === true;
    }
  } catch {
    // Maintenance failures are private lifecycle notes.
  }
  if (opts.signal.aborted) {
    return false;
  }
  await appendLifecycleLogRecord({
    projectDir: opts.scope.projectDir,
    composeProject: opts.run,
    record: {
      timestamp: new Date().toISOString(),
      service: "build-base-retention",
      stream: "meta",
      message:
        "Background build base retention failed. The startup result is unaffected.",
    },
  }).catch(() => undefined);
  return false;
}

/** A failed stop hook replaces the interrupted status, never a startup error. */
function reportForegroundStopFailure(failure: unknown, failed: boolean): void {
  if (failure !== undefined && !failed) {
    throw failure;
  }
}

/**
 * How long the final inspection after `serve` settles retries a busy lease: the
 * 5 s the runtime-side startup wait gave it before HACK-2724 raised that wait.
 */
const NATIVE_FINAL_INSPECT_BUSY_WAIT_MS = 5000;

/** A start whose lease wait expired names the holder and a plain retry (HACK-2724). */
function withStartupLockBlocker(error: unknown, detached: boolean): unknown {
  if (
    !(error instanceof NativeRuntimeRequestError) ||
    error.nativeCode !== "provider_busy"
  ) {
    return error;
  }
  error.message = nativeStartLeaseRefusal({
    nativeMessage: error.nativeMessage,
    command: detached ? "hack up -d" : "hack up",
  });
  // Only this raw refusal is the detached owner's start-lease report; a wrapped
  // provider_busy keeps its own recovery step.
  markNativeStartLeaseRefusal(error);
  return error;
}

/** Publish advisory startup evidence until this foreground invocation settles. */
export async function startNativeProject(
  opts: NativeProjectStartOptions
): Promise<number> {
  let finish: (() => Promise<void>) | undefined;
  let settled = false;
  let stopPoolWatch: (() => void) | undefined;
  // Ready and not stopping: the start has nothing left to finish on its own.
  let serving = false;
  // How far the start got, for the lost-VM message (HACK-2096): preparing
  // (with or without a run record for `down --recover`), services requested,
  // or ready and mapped.
  // The recorded run this start resumes, or once ready its saved mapping, for
  // the lost-start check below.
  let selectedRun: NativeProjectRun | undefined = opts.restore;
  // A recorded run lost after its services were requested, or a ready one:
  // whether the runtime would retire it, asked once the VM was lost (#1273
  // review, HACK-2731).
  const lostStage = () =>
    nativeLostStartRetirable({
      loss,
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      run: selectedRun,
      invoke: opts.dependencies?.invoke ?? DEFAULTS.invoke,
    });
  let loss: NativeForegroundLossStage = {
    stage: "preparing",
    recorded: opts.restore !== undefined,
  };
  // The graph is confirmed stopped: the start is finishing (down.after, the
  // finalization acknowledgement) and no longer needs its VM. The pool now
  // counts as idle, so another project's up or a runtime down may stop it
  // legitimately; that must not end this start as a lost VM (HACK-2096).
  let graphStopped = false;
  // A start whose pool boot has ended releases its marker and exits non-zero,
  // as a crash would, so the next up or down --recover need not wait for it
  // (HACK-2550). A ready one exits at once, a start still in progress after the
  // grace. A foreground start does the same (HACK-2096): its graph owner cannot
  // stop services in a lost VM, so waiting with the terminal never ended. It
  // first names the lost VM and the one recovery command; a detached owner has
  // no terminal, and its launcher has already returned.
  const detached = isNativeDetachedOwnerProcess();
  const warn = opts.dependencies?.warn ?? DEFAULTS.warn;
  // The boot this attempt's runtime up confirmed: a start error after it may be
  // the lost VM (see `lostVmFailure`).
  let watchedBoot: string | undefined;
  const watchAdmittedBoot =
    (opts.watchPool ?? true)
      ? (bootId: string) => {
          watchedBoot = bootId;
          stopPoolWatch = (opts.dependencies?.watchPool ?? DEFAULTS.watchPool)({
            home: opts.runtime.home,
            bootId,
            graceMs: () => (serving ? 0 : NATIVE_START_POOL_GRACE_MS),
            onEnded: async (end) => {
              if (settled || graphStopped) {
                return;
              }
              if (!detached) {
                warn(nativeForegroundPoolEndMessage(end, await lostStage()));
              }
              await finish?.();
              if (!settled) {
                await opts.beforeLostExit?.().catch(() => undefined);
                (opts.exitOnPoolEnd ?? (() => process.exit(1)))();
              }
            },
          });
        }
      : undefined;
  try {
    return await startNativeProjectAttempt(
      {
        ...opts,
        onProgress: (event) => {
          // A started return has released its launcher and saved its mapping:
          // like a ready one, it has nothing left to finish on its own.
          // Its loss stage stays `requested` until the owner's ready line
          // (`graph.onReady` from `allReady`): see the serve `onReady` handler.
          if (event.phase === "ready" || event.phase === "started") {
            serving = true;
            if (event.phase === "ready") {
              loss = { stage: "ready" };
            }
          } else if (event.phase === "stopping" || event.phase === "stopped") {
            serving = false;
          }
          opts.onProgress?.(event);
        },
      },
      async () => {
        const observation = await beginNativeProjectStartupObservation(
          opts.scope
        );
        finish = observation;
        return observation;
      },
      watchAdmittedBoot,
      {
        onSelected: (recorded, run) => {
          selectedRun = run;
          loss = { stage: "preparing", recorded };
        },
        onRequested: () => {
          loss = {
            stage: "requested",
            recorded: loss.stage === "preparing" && loss.recorded,
          };
        },
        onReady: (run) => {
          selectedRun = run;
          loss = { stage: "ready" };
        },
        onStopped: () => {
          graphStopped = true;
          stopPoolWatch?.();
        },
      }
    );
  } catch (error) {
    // The start's own error path often reports a lost VM before the pool
    // watch does (real VM: 0.13 to 1.6 s after the provider's death). It gets
    // the same stage message, from the stage the graph reached.
    const lost =
      detached || graphStopped || watchedBoot === undefined
        ? undefined
        : await lostVmFailure({
            error,
            home: opts.runtime.home,
            bootId: watchedBoot,
            loss,
            resolveLoss: lostStage,
            classify: opts.dependencies?.classifyLostProvider,
          });
    throw lost ?? withStartupLockBlocker(error, detached);
  } finally {
    settled = true;
    stopPoolWatch?.();
    await finish?.();
  }
}

/**
 * A foreground start that failed because its VM was lost (HACK-2096): the stage
 * message the pool watch would have printed, as the start's error, then the
 * original error's message on one `(cause: …)` line so a misclassification can
 * be diagnosed. The original error also stays as `cause`.
 */
export class NativeForegroundVmLostError extends ClosedCliError {
  readonly end: NativeStartPoolEnd;
  readonly loss: NativeForegroundLossStage;
  constructor(opts: {
    readonly end: NativeStartPoolEnd;
    readonly loss: NativeForegroundLossStage;
    readonly cause: unknown;
  }) {
    // The cause's own `hack down --recover` sentence goes wherever the stage
    // message decides the command: a requested loss, and a ready one the
    // runtime cannot retire (`retirable` false, #1279 review), whose message
    // names no command.
    const cause = nativeLostVmCauseLine(opts.cause, {
      dropRecoverAdvice:
        opts.loss.stage === "requested" ||
        (opts.loss.stage === "ready" && opts.loss.retirable === false),
    });
    super(
      [
        nativeForegroundPoolEndMessage(opts.end, opts.loss),
        ...(cause ? [cause] : []),
      ].join("\n"),
      { cause: opts.cause }
    );
    this.end = opts.end;
    this.loss = opts.loss;
  }
}

/**
 * Route a failed foreground start through {@link classifyNativeLostProvider}:
 * a lost VM becomes {@link NativeForegroundVmLostError} with the stage the
 * graph reached; anything else (a cancellation included) is left as it is.
 */
async function lostVmFailure(opts: {
  readonly error: unknown;
  readonly home: string;
  readonly bootId: string;
  readonly loss: NativeForegroundLossStage;
  /** The loss stage as the runtime then sees it; `loss` when absent. */
  readonly resolveLoss?: () => Promise<NativeForegroundLossStage>;
  readonly classify?: typeof classifyNativeLostProvider;
}): Promise<NativeForegroundVmLostError | undefined> {
  if (
    opts.error instanceof NativeStartupCanceledError ||
    opts.error instanceof NativeForegroundVmLostError
  ) {
    return undefined;
  }
  const end = await (opts.classify ?? classifyNativeLostProvider)({
    error: opts.error,
    home: opts.home,
    bootId: opts.bootId,
  }).catch(() => undefined);
  return end
    ? new NativeForegroundVmLostError({
        end,
        loss: (await opts.resolveLoss?.()) ?? opts.loss,
        cause: opts.error,
      })
    : undefined;
}

/**
 * Whether `hack down --recover` retires a run lost at `loss`, asked once the
 * VM was lost, by the same predicate the down uses to start the pool
 * (`nativeCrossBootRecoverable`) on the same parse of `graph foreground-owner`
 * (`parseNativeForegroundOwner`). The selection reads host files only, so it
 * works with the VM gone.
 *
 * - A recorded run lost after its services were requested: a live phase
 *   (`started-observed` included: a restore that started every service, real
 *   VM at d19aa31a) whose relay owner the runtime can prove, or a lost start
 *   with `cross_boot_start` (settled relay and host dependency startup, no
 *   cleanup marker). No run, or a failed or foreign selection, leaves it not
 *   retirable, so no refused command is named (#1273 review).
 * - A ready run: as `nativeReadyLossRetirable` reads the selection. A live
 *   receipt is retirable unless its relay owner is unprovable (HACK-2731). A
 *   stop the owner left at `cleanup-intent` (Ctrl-C, then the VM lost) is
 *   only when the runtime finishes it across the boot (`cross_boot_stop`,
 *   HACK-2746). Any other phase, an unknown run or a failed read keeps the
 *   down advice it always had (#1279 review).
 *
 * Any other stage is returned as it is.
 */
export async function nativeLostStartRetirable(opts: {
  readonly loss: NativeForegroundLossStage;
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly run: Pick<NativeProjectRun, "run" | "owner"> | undefined;
  readonly invoke: typeof invokeNativeRuntime;
}): Promise<NativeForegroundLossStage> {
  const recorded =
    opts.loss.stage === "ready" ||
    (opts.loss.stage === "requested" && opts.loss.recorded);
  if (!recorded) {
    return opts.loss;
  }
  const run = opts.run;
  const selection =
    run === undefined
      ? undefined
      : parseNativeForegroundOwner(
          await opts
            .invoke({
              runtime: opts.runtime,
              cwd: opts.projectRoot,
              args: [
                "graph",
                "foreground-owner",
                "--run-id",
                run.run,
                "--json",
              ],
              timeoutMs: 5000,
            })
            .catch(() => undefined),
          run
        );
  if (opts.loss.stage === "ready") {
    return selection === undefined
      ? opts.loss
      : readyLoss(nativeReadyLossWithheld(selection));
  }
  return {
    ...opts.loss,
    retirable: selection !== undefined && nativeCrossBootRecoverable(selection),
  };
}

/** A ready-stage loss as its selection showed it, with the reason it is not
 * retired (HACK-2757). */
function readyLoss(
  withheld: NativeReadyLossWithheld | undefined
): NativeForegroundLossStage {
  return withheld === undefined
    ? { stage: "ready", retirable: true }
    : { stage: "ready", retirable: false, withheld };
}

/**
 * The loss stage of a `hack restart` lost in its preflight (HACK-2096 real-VM
 * row 6). An ordinary restart has saved no intent and stopped nothing yet: its
 * old run is the live run, retired by `hack down --recover` like a ready one,
 * and `hack up` then starts it. A retry of a `cleaned` restart has its old run
 * stopped with its intent pending, which `down --recover` retires, as for a
 * replacement lost while preparing. A retry of a `prepared` restart (the old
 * run's stop unconfirmed) has no retirement that the down performs, so no
 * command is named.
 */
export function restartPreflightLossStage(opts: {
  readonly cleanedRetry: boolean;
  readonly preparedRetry: boolean;
}): NativeForegroundLossStage {
  if (opts.cleanedRetry) {
    return { stage: "preparing", recorded: true };
  }
  return opts.preparedRetry
    ? { stage: "requested", recorded: false }
    : { stage: "ready" };
}

/**
 * Run a foreground step outside `startNativeProject` that a lost VM can fail,
 * and route its error through the same classification (HACK-2096 real-VM row
 * 6: `hack restart`'s preflight pulls images before it saves its intent or
 * stops anything, and a provider killed there printed the raw
 * `process_identity_unavailable`). The boot is the pool record's running boot
 * when the step begins; without one, or in a detached owner, or after a stop
 * request, the error is left as it is. `loss` is what the step's caller knows.
 */
export async function routeNativeLostVm<T>(opts: {
  readonly home: string;
  readonly loss: NativeForegroundLossStage;
  /** The loss stage as the runtime sees it once the VM was lost (HACK-2731). */
  readonly resolveLoss?: () => Promise<NativeForegroundLossStage>;
  readonly signal?: AbortSignal;
  readonly run: () => Promise<T>;
  /** Test seams: the pool record read and the classification. */
  readonly read?: (home: string) => Promise<unknown>;
  readonly classify?: typeof classifyNativeLostProvider;
}): Promise<T> {
  const record = isNativeDetachedOwnerProcess()
    ? undefined
    : await (opts.read ?? readNativePoolRecord)(opts.home).catch(
        () => undefined
      );
  const bootId =
    isRecord(record) &&
    record.phase === "running" &&
    typeof record.guest_boot_id === "string" &&
    record.guest_boot_id !== ""
      ? record.guest_boot_id
      : undefined;
  try {
    return await opts.run();
  } catch (error) {
    const lost =
      bootId === undefined || opts.signal?.aborted
        ? undefined
        : await lostVmFailure({
            error,
            home: opts.home,
            bootId,
            loss: opts.loss,
            resolveLoss: opts.resolveLoss,
            classify: opts.classify,
          });
    throw lost ?? error;
  }
}
