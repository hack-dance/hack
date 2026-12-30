import { resolveNativeStartTimeoutSeconds } from "../backends/native-graph-start-budget.ts";
import { assertAutostartHostCommandsAllowed } from "../lib/autostart-refusal.ts";
import { resolveAutostartTrustedTlsBinds } from "../lib/autostart-trust-mounts.ts";
import {
  currentCandidateLauncher,
  currentLauncherCommand,
} from "../lib/candidate-launcher.ts";
import { beginUpTiming, withCommandTimings } from "../lib/command-timings.ts";
import {
  collectComposeKillTimeouts,
  type StopKillTimeoutEntry,
} from "../lib/down-kill-timeouts.ts";
import { reportLooseEnvLayerModes } from "../lib/env-layer-modes.ts";
import {
  assertEnvMigrationFinished,
  migrateLegacyEnvForCommand as migrateLegacyProjectEnv,
  recordEnvMigrationProjectRun,
} from "../lib/env-migration.ts";
import { resolveLifecycleRunner } from "../lib/lifecycle-runner.ts";
import { preflightLifecycleSupervisor } from "../lib/lifecycle-supervisor.ts";
import { childStdoutTarget } from "../lib/machine-stdout.ts";
import {
  canPrintStartSelection,
  printedShellCommand,
  scopedHackCommand,
} from "../lib/printed-shell-command.ts";
import { withProcessDeadline } from "../lib/process-deadline.ts";
import {
  createLifecycleProcessController,
  installLifecycleSignalCleanup,
  LIFECYCLE_SESSION_RETAINED,
  type LifecycleOperationCleanup,
  LifecycleSessionRetainedError,
  resolveLifecycleCommandServiceName,
  resolveLifecycleCwd,
  resolvePersistentLifecycleNames,
  resolveProjectLifecycleDefinitionHash,
  SHARED_HELPER_MUX_UNSUPPORTED_MESSAGE,
  stopLifecycleProcessController,
  wrapLifecyclePersistentCommand as wrapSharedLifecyclePersistentCommand,
} from "../lib/project-lifecycle-controller.ts";
import { enforceProjectPrerequisites } from "../lib/project-prerequisites.ts";
import {
  extendRemoteEnv,
  observedRemoteChoices,
  prepareRemoteDown,
  prepareRemoteStartup,
  recordStartedRemotes,
  remotePrerequisites,
} from "../lib/project-remote-compose.ts";
import {
  prepareRemoteChoices,
  refuseRemoteStart,
} from "../lib/project-remote-selection.ts";
import { projectRemoteStatuses } from "../lib/project-remote-status.ts";
import { ensurePublicTrustFileReadable } from "../lib/public-trust-file-mode.ts";
import { createComposeResourceRecorder } from "../lib/resource-receipts.ts";
import {
  activeRuntimeEngine,
  selectRuntimeEngine,
} from "../lib/runtime-engine.ts";
import { printUpTimings } from "../lib/up-timings-output.ts";
import {
  selectLifecycleAddress,
  writeLifecycleKillTimeouts,
  writeLifecycleStopped,
} from "../ui/lifecycle-closing.ts";
import {
  writeStartBlocker,
  writeUpHookBlocker,
} from "../ui/start-refusal-output.ts";
import { createTextOutput, formatDuration } from "../ui/text-output.ts";
import { writeComposeStarted } from "./compose-lifecycle-closing.ts";
import {
  createComposeUpProgress,
  type HookCompletion,
  type HookStart,
} from "./compose-up-progress.ts";
import { runProjectCopies } from "./project-copies.ts";

export function wrapLifecyclePersistentCommand(
  opts: Parameters<typeof wrapSharedLifecyclePersistentCommand>[0]
): string {
  return wrapSharedLifecyclePersistentCommand(opts);
}

import { realpath, rm } from "node:fs/promises";
import { basename, dirname, resolve } from "node:path";
import {
  autocompleteMultiselect,
  confirm,
  isCancel,
  note,
  password,
  select,
  text,
} from "@clack/prompts";
import { YAML } from "bun";
import {
  type InitAgentIntegrationPrompts,
  runInitAgentIntegrations,
} from "../agents/init-agent-integrations.ts";
import {
  type OnboardingWith,
  parseOnboardingWith,
  runOnboardingHandoff,
} from "../agents/onboarding-handoff.ts";
import { buildOnboardingPrompt } from "../agents/onboarding-prompt.ts";
import { composeLogBackend, lokiLogBackend } from "../backends/log-backend.ts";
import { nativeAdmissionReuseEnvironment } from "../backends/native-admission-reuse.ts";
import { nativeAuthoredProjectPs } from "../backends/native-authored-project-observe.ts";
import { createNativeDependencyOwnerResolver } from "../backends/native-dependency-owners.ts";
import type { DirectPsObservation } from "../backends/native-direct-observe.ts";
import { nativeHotReloadEnvironment } from "../backends/native-hot-reload-notice.ts";
import {
  nativeImageTagStatuses,
  pullNativeProjectImages,
} from "../backends/native-image-tags.ts";
import { nativeLogPrefix } from "../backends/native-log-all.ts";
import { assertNativeLogFlags } from "../backends/native-log-follow.ts";
import {
  declaredComposeProfiles,
  NATIVE_SECRET_PROFILE_SELECTOR_NOTICE,
  nativeNoticeProfileNames,
  nativeRetainedProfilesNotice,
  resolveNativeProfileSelectionForProject,
  selectNativeProfiles,
} from "../backends/native-profile-selection.ts";
import {
  nativeBuildsEnabled,
  nativeRebuildRequested,
} from "../backends/native-project-builds.ts";
import {
  nativeDownEnvironment,
  nativeProjectDown,
} from "../backends/native-project-down.ts";
import {
  captureNativeProjectFinalization,
  waitNativeProjectFinalization,
} from "../backends/native-project-finalization.ts";
import {
  requireNativeProjectInternalExtraHostsUnchanged,
  resolveNativeInternalExtraHostSelection,
} from "../backends/native-project-internal-hosts.ts";
import { adoptNativeLifecycleCleanup } from "../backends/native-project-lifecycle.ts";
import {
  followNativeProjectLogs,
  nativeProjectAllLogs,
  nativeProjectLogs,
  type nativeProjectPs,
  nativeServiceRoutes,
  nativeStartupProjectPs,
  observeNativeProjectPs,
  requireComposeOperationAvailable,
} from "../backends/native-project-observe.ts";
import {
  NATIVE_EXEC_SELECTION_REFUSAL,
  type NativeRunSelection,
  nativeProjectOneOff,
  requireNonEmptyNativeRunOptions,
} from "../backends/native-project-one-off.ts";
import {
  retireNativeRecoveredPublisher,
  verifyNativeFrontendRecovery,
} from "../backends/native-project-recovery.ts";
import {
  nativeRestartWasDetached,
  restartNativeProject,
} from "../backends/native-project-restart.ts";
import {
  nativeInPlaceRestartLifecycleEligible,
  nativeInPlaceRestartOwnerLifecycleEligible,
  nativeInPlaceRestartRequested,
  tryNativeInPlaceRestart,
} from "../backends/native-project-restart-in-place.ts";
import {
  nativeRestartSelection,
  preflightNativeRestart,
  requireNativeRestartAdmission,
  requireNativeRestartNetwork,
} from "../backends/native-project-restart-preflight.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
  type NativeProjectRunScope,
  nativeForeignHomeRefusal,
  nativeProjectStartupPending,
} from "../backends/native-project-run.ts";
import { nativeRecoveryRuntimeStartedNote } from "../backends/native-project-runtime-up.ts";
import {
  nativeAdaptationCandidates,
  nativeShareGrantGuidance,
  resolveNativeAdaptationSelection,
  resolveNativeHostSettings,
} from "../backends/native-project-settings.ts";
import { preflightNativeProjectSource } from "../backends/native-project-source-preflight.ts";
import {
  NativeStartupCanceledError,
  type NativeStartupProgress,
  nativeLostStartRetirable,
  restartPreflightLossStage,
  routeNativeLostVm,
  startNativeProject,
} from "../backends/native-project-start.ts";
import type { NativeVerifiedStaticStartReview } from "../backends/native-project-start-preflight.ts";
import {
  invokeNativeRuntime,
  resolveNativeRuntimeSelection,
} from "../backends/native-runtime-client.ts";
import { requireNativeSetup } from "../backends/native-runtime-setup.ts";
import type { NativeServiceExit } from "../backends/native-service-exit-monitor.ts";
import { NativeUnknownServiceError } from "../backends/native-service-selection.ts";
import { nativeVmmBackendEnvironment } from "../backends/native-vmm-backend.ts";
import {
  buildComposeArgs,
  composeRuntimeBackend,
} from "../backends/runtime-backend.ts";
import type { CliContext, CommandArgs } from "../cli/command.ts";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { resolveRequestedEnvName } from "../cli/env-selection.ts";
import {
  optBranch,
  optDetach,
  optEnv,
  optFollow,
  optJson,
  optNoFollow,
  optOpenPreference,
  optPath,
  optPretty,
  optProfile,
  optProject,
  optSince,
  optTail,
  optUntil,
  optUse,
} from "../cli/options.ts";
import {
  commandRegistrations,
  parseProjectSelectorOption,
  resolveRegisteredProjectOption,
} from "../cli/project-selector.ts";
import { selectedRegistration } from "../cli/selected-checkout.ts";
import { globalUp } from "../commands/global.ts";
import {
  DEFAULT_GRAFANA_HOST,
  DEFAULT_INGRESS_NETWORK,
  DEFAULT_NEW_PROJECT_TLD,
  DEFAULT_OAUTH_ALIAS_TLD,
  DEFAULT_PROJECT_TLD,
  HACK_PROJECT_DIR_PRIMARY,
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
  PROJECT_CONFIG_LEGACY_FILENAME,
  PROJECT_ENV_CONFIG_DEFAULT_FILENAME,
  PROJECT_ENV_CONTRACT_FILENAME,
  PROJECT_ENV_FILENAME,
} from "../constants.ts";
import { readControlPlaneConfig } from "../control-plane/sdk/config.ts";
import {
  INIT_DEFAULT_SERVICE_IMAGE,
  type InitComposeBackend,
  renderCompose,
  TODO_IMAGE_SENTINEL,
} from "../init/compose.ts";
import type { ServiceCandidate } from "../init/discovery.ts";
import { discoverRepo } from "../init/discovery.ts";
import {
  buildSuggestedCommand,
  guessDefaultPort,
  guessRole,
  guessServiceName,
  inferPortFromScript,
} from "../init/heuristics.ts";
import { renderNativeProjectConfigJson } from "../init/native-config.ts";
import {
  assertNativeInitConfigAccepted,
  assertNativeInitNotAlreadyNative,
  assertNativeInitPreconditions,
  assertNativeInitTargetEmpty,
  buildBackingServiceFindings,
  type InitScaffoldFormat,
  initNativeNextSteps,
  nativeInitConfigIsRouted,
  nativeInitPlaceholderNotice,
  nativeInitUncheckedComposeNotice,
  renderNativeHackFolderReadme,
} from "../init/native-init.ts";
import type {
  InitDiscoveryFinding,
  PortCollisionDraft,
} from "../init/validation.ts";
import {
  buildDiscoveryHeaderComments,
  buildExistingComposeFindings,
  dedupeCandidates,
  describeUnknownRuntimeComment,
  detectBackingServices,
  detectPackageRuntime,
  findExistingComposeFiles,
  reassignCollidingPorts,
  reportInitDiscoveryFindings,
} from "../init/validation.ts";
import {
  formatLifecycleHookPhase,
  noteActivityBranch,
  noteActivityErrorCode,
  noteActivityFailedServices,
  noteActivityPhase,
} from "../lib/activity-log.ts";
import {
  answerExistingRequest,
  parseBackgroundRequest,
} from "../lib/background-command/launch.ts";
import {
  applyBranchToHost,
  applyBranchToHosts,
  BranchCaddyHostsError,
  branchServiceCaddyLabels,
} from "../lib/branch-hosts.ts";
import { recordBranchUsage } from "../lib/branch-usage.ts";
import { resolveEffectiveBranch } from "../lib/branches.ts";
import { warnSharedCaddyHosts } from "../lib/caddy-host-claims.ts";
import { resolveGlobalCaddyIp } from "../lib/caddy-hosts.ts";
import {
  type CliResult,
  emitCliResult,
  errorResult,
  errorResultFromUnknown,
  HackCliError,
  okResult,
} from "../lib/cli-result.ts";
import {
  type ComposeClientCapture,
  openComposeClientCapture,
  writeComposeClientFailure,
  writeComposeClientQuestions,
  writeComposeClientWarnings,
} from "../lib/compose-client-output.ts";
import { runningComposeDirectAccess } from "../lib/compose-direct-access.ts";
import {
  buildComposeDownFailure,
  countDistinctRunningServices,
  parseComposeDownTimeoutFlag,
  resolveComposeDownCapMs,
  resolveComposeDownTimeoutSeconds,
} from "../lib/compose-down-budget.ts";
import {
  confirmComposeDownStopped,
  describeUnconfirmedComposeDown,
  listComposeProjectContainers,
} from "../lib/compose-down-confirmation.ts";
import {
  type ComposeEnginePreflightDeps,
  preflightComposeEngine,
  preflightSharedNetworks,
  sharedExternalNetworks,
  stoppedGlobalProxyError,
} from "../lib/compose-engine-preflight.ts";
import {
  composeEnvOverrideAdoptionBound,
  composeEnvOverridePath,
  inspectComposeEnvOverrideAtRest,
  prepareForegroundComposeEnvOverride,
  removePlaintextComposeEnvOverride,
  withComposeEnvOverride,
  writeComposeEnvOverride,
} from "../lib/compose-env-at-rest.ts";
import { withComposeServiceEnvFingerprints } from "../lib/compose-env-fingerprint.ts";
import {
  acceptOwnComposeFileRewrite,
  assertComposeReferenceInputsUnchanged,
  type ComposeReferenceMode,
  composeReferenceResolveOptions,
  composeReferenceView,
  emptyDeliveryNames,
  hostOmissionWarning,
  prepareComposeReferenceDelivery,
} from "../lib/compose-env-references.ts";
import {
  buildComposeDownRetryFailure,
  type ComposeDownRetryFailure,
  classifyDownObservation,
  type DownObservation,
  downIncompleteMessage,
  type InstanceContainer,
  type InstanceContainerListing,
  type InstanceNetworkListing,
  listDockerProjectContainers,
  parseComposePsInstanceContainers,
  readServiceStopExecutions,
  resolveInstanceStopProfiles,
  selectOwnedInstanceContainers,
  unionProfiles,
} from "../lib/compose-instance-stop.ts";
import {
  existingInternalOverride,
  internalOverrideStorePath,
  legacyInternalOverridePath,
} from "../lib/compose-internal-override-store.ts";
import {
  EMPTY_COMPOSE_ENV_REFERENCE_OVERRIDE,
  renderComposeEnvReferenceOverride,
} from "../lib/compose-managed-env.ts";
import { composeModelUsesOmittedValues } from "../lib/compose-omission-probe.ts";
import {
  effectiveComposeProfiles,
  readComposeInterpolationEnv,
  readComposeOneShotGraph,
  runningOneShots,
  waitingDependents,
} from "../lib/compose-oneshot-progress.ts";
import {
  isComposeProjectName,
  resolveComposeProjectName,
  resolveDesktopComposeProjectName,
  shouldResolveComposeProjectName,
} from "../lib/compose-project-name.ts";
import {
  composeEnvPlainValues,
  composeEnvValuesToRedact,
  composePsTextFallbackAllowed,
  composeQuoteRedactValues,
  parseComposePsJson,
  readComposePs,
  readComposePsResult,
} from "../lib/compose-ps-result.ts";
import {
  type ComposeStartupBudgets,
  type ComposeStartupFailure,
  type ComposeStartupPhase,
  composeStartupFailure,
  DEFAULT_COMPOSE_IMAGE_TIMEOUT_MS,
  DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS,
  describeComposeStartupBudgets,
  resolveComposeImageTimeoutMs,
  resolveComposeStartupCeilingMs,
  resolveComposeStartupTimeoutMs,
} from "../lib/compose-startup-budget.ts";
import {
  buildStartupIncompleteMessage,
  type ComposeServiceState,
  classifyComposeStartupState,
  waitForComposeStartupState,
} from "../lib/compose-startup-state.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import { annotateEmulatedPsItems } from "../lib/container-architecture.ts";
import { resolveDefaultDomain } from "../lib/default-domain.ts";
import {
  resolveDependencyCacheBootstrapServices,
  resolveDependencyCacheOverride,
  resolveDependencyCacheProgress,
} from "../lib/dependency-cache.ts";
import {
  bootstrapDependencyCaches,
  dependencyCacheBootstrapFailure,
} from "../lib/dependency-cache-bootstrap.ts";
import {
  type CacheVolumeKept,
  removeDisposableCacheVolumes,
} from "../lib/disposable-cache-volumes.ts";
import {
  createProjectDockerExec,
  dockerDaemonIdentityFingerprint,
  dockerEngineSelectionFingerprint,
  dockerHelperEnvironment,
  dockerHelperRunEnvironment,
  projectDockerTransportEnvironment,
} from "../lib/docker-helper-environment.ts";
import {
  type AdmittedDockerDaemon,
  checkDockerLaunchIdentity,
} from "../lib/docker-launch-identity.ts";
import { parseDurationMs } from "../lib/duration.ts";
import {
  assertOmittedEncryptedNamesAreSafe,
  type EncryptedEnvOmissionCommand,
  encryptedEnvOmissionCommand,
  withEncryptedEnvOmitted,
} from "../lib/env-encrypted-omission.ts";
import {
  formatStaleEnvSummary,
  inspectComposeInstanceEnvFreshness,
  inspectNativeInstanceEnvFreshness,
  serializePsEnvFreshness,
} from "../lib/env-freshness.ts";
import {
  isSlimExecutionMode,
  renderSlimModeUnavailableMessage,
} from "../lib/execution-mode.ts";
import { installForegroundTerminationGuard } from "../lib/foreground-termination-guard.ts";
import {
  ensureDir,
  pathExists,
  readTextFile,
  writeTextFileAtomicIfChanged,
  writeTextFileIfChanged,
} from "../lib/fs.ts";
import { ensureHackGitInfoExclude } from "../lib/git-info-exclude.ts";
import {
  LOGGING_OFF_CODE,
  lokiBaseUrl,
  renderLoggingOffMessage,
  resolveGlobalLoggingForHome,
} from "../lib/global-logging.ts";
import { resolveInstalledGrafanaHost } from "../lib/global-service-host.ts";
import { getString, isRecord } from "../lib/guards.ts";
import { resolveHackInvocation } from "../lib/hack-cli.ts";
import {
  resolveHackEnv,
  selectHackEnvValues,
  upsertDotEnvValue,
} from "../lib/hack-env.ts";
import {
  composeServiceEnvironmentKeys,
  HOST_CA_BUNDLE_CONTAINER_PATH,
  HOST_CA_BUNDLE_FLAG,
  HOST_CA_BUNDLE_NATIVE_REASON,
  HOST_CA_VARIABLES,
  type HostCaBundleMount,
  hostCaBundleEnvironment,
  hostCaBundleNativeNotice,
  parseHostCaBundleSetting,
  prepareHostCaBundleMount,
  resolveHostCaBundleSource,
  withHostCaBundleRequest,
} from "../lib/host-ca-bundle.ts";
import { initProjectExistsError } from "../lib/init-existing-project.ts";
import { canPrompt, requireInteractive } from "../lib/interactivity.ts";
import { resolveInternalExtraHosts } from "../lib/internal-extra-hosts.ts";
import { parseJsonLines } from "../lib/json-lines.ts";
import { runLifecycleCommandChild } from "../lib/lifecycle-command-child.ts";
import {
  buildLifecycleHookErrorDetail,
  buildLifecycleHookFailureInfo,
  buildNativeLifecycleHookErrorPayload,
  createLifecycleStderrTailBuffer,
  formatLifecycleHookErrorMessage,
  isHumanActionLifecycleExitCode,
  type LifecycleHookFailureInfo,
  lifecycleHookErrorCode,
} from "../lib/lifecycle-hook-failure.ts";
import {
  beginLifecycleProgress,
  closeLifecycleProgress,
  isLifecycleProgressRequested,
  prepareLifecycleProgress,
  reportLifecycleProgress,
} from "../lib/lifecycle-progress.ts";
import {
  createLifecycleLogSink,
  drainLifecycleOutput,
  type LifecycleLogSink,
  readLifecycleState,
  resolveLifecycleComposeProjectName,
  resolveLifecycleLogPath,
} from "../lib/lifecycle-runtime.ts";
import {
  appendHackHostTrustEnvironment,
  findHackHostTrustBundlePath,
  findHackLocalCaCertPath,
  HACK_INTERNAL_CA_CONTAINER_PATH,
  HACK_INTERNAL_TRUST_BUNDLE_CONTAINER_PATH,
} from "../lib/local-ca.ts";
import {
  reportNativeLocalDirectories,
  trackNativeLocalDirectories,
  withProjectLocalDirectories,
} from "../lib/local-directories-project.ts";
import { noteBrowserTargetsForLocalNetworkHint } from "../lib/local-network-hint.ts";
import {
  buildLogSelector,
  LOKI_FOLLOW_EMPTY_NOTICE_DELAY_MS,
  type LogsCommandSelectors,
  type LogsCommandTarget,
  quoteShellWord,
  renderEmptyLokiFollowNotice,
  resolveShouldTryLoki,
  resolveUseLoki,
  runLokiSnapshotWithFallback,
} from "../lib/logs.ts";
import { resolveLogsFollow } from "../lib/logs-follow.ts";
import { MissingProjectContextError } from "../lib/missing-project-error.ts";
import { nativeAppendRollbackMessage } from "../lib/native-append-cancellation.ts";
import { observeNativeAuthoredRoutes } from "../lib/native-authored-open.ts";
import { assertNativeAuthoredStartTimeoutWithinCap } from "../lib/native-authored-start-timeout.ts";
import { nativeCommandTruncatedMessage } from "../lib/native-command-output.ts";
import { withNativeCommandTimings } from "../lib/native-command-timings.ts";
import {
  readNativeComposeDocument,
  refuseNativeComposeBackendFeatures,
} from "../lib/native-compose-backend-features.ts";
import { tryNativeComposeCommand } from "../lib/native-compose-command.ts";
import {
  type NativeComposeOpenResult,
  tryNativeComposeOpenResult,
} from "../lib/native-compose-open.ts";
import {
  composeUpUsageRefusal,
  composeUpWaitRefusal,
  givenOptionNames,
} from "../lib/native-compose-option-refusal.ts";
import {
  type NativeOwnerDiagnosticScope,
  retireNativeOwnerStderr,
} from "../lib/native-detached-stderr.ts";
import {
  isNativeDetachedOwnerProcess,
  nativeBuildProgressLine,
  nativeDetachedOwnerArgs,
  nativeDetachedUpBuildProgress,
  nativeDetachedUpHookFailed,
  nativeDetachedUpKeepsHookOutput,
  nativeDetachedUpPrestart,
  nativeDetachedUpProgress,
  nativeDetachedUpReady,
  startNativeDetachedUp,
} from "../lib/native-detached-up.ts";
import {
  createNativeEnvFingerprintEntry,
  createNativeEnvFingerprintSession,
} from "../lib/native-env-fingerprint-state.ts";
import { warnNativeSettingsNotApplied } from "../lib/native-settings-not-applied.ts";
import { refuseUnsupportedNativeUpOptions } from "../lib/native-up-refusals.ts";
import { nativeUpWaitsForReady } from "../lib/native-up-wait.ts";
import { readNodesRegistry } from "../lib/nodes-registry.ts";
import {
  parseOpenHostPreference,
  resolvePreferredOpenHost,
} from "../lib/open-host.ts";
import { openUrl, urlOpenerAvailable } from "../lib/os.ts";
import {
  buildProjectContext,
  defaultProjectDevHost,
  defaultProjectSlugFromPath,
  findProjectContext,
  findRepoRootForInit,
  type ProjectContext,
  type ProjectLifecycleCommand,
  parseOauthTld,
  readProjectConfig,
  readProjectDevHost,
  resolveProjectOauthAliasHost,
  resolveProjectRouteBaseHosts,
  resolveWorktreeAutoBranch,
  sanitizeBranchSlug,
  sanitizeProjectSlug,
} from "../lib/project.ts";
import {
  describeUnmigratedLegacyDotenv,
  discoverComposeServiceNames,
  ensureHackDirGitignore,
  findUnmigratedLegacyDotenv,
  finishImplicitLegacyEnvMigration,
  HACK_DIR_GITIGNORE_READ_ONLY_WARNING,
  hasUnmigratedLegacyDotenv,
  listLegacyStartupOverlays,
  listProjectEnvOverlays,
  ProjectEnvKeyMissingError,
  projectEnvConfigExists,
  resolveProjectEnvConfig,
  selectProjectEnvValuesForExecutionTarget,
} from "../lib/project-env-config.ts";
import { assertProjectEnvLayerPath } from "../lib/project-env-layer-path.ts";
import {
  parseRequestedTarget,
  resolveProjectExecutionTarget,
} from "../lib/project-execution.ts";
import {
  assertLegacyProjectDiscovery,
  assertLegacyProjectInputFamily,
} from "../lib/project-input-selection.ts";
import {
  createServiceMutationPublication,
  type ProjectRuntimeStateEntry,
  readProjectRuntimeCopyLaunch,
  readProjectRuntimeState,
  readProjectRuntimeStateEntry,
  removeProjectRuntimeStateEntry,
  resolveComposeExecStaleEnvWarning,
  restoreUndispatchedRuntimeLaunch,
  stageProjectRuntimeLaunch,
  updateProjectRuntimeServiceEnvFingerprints,
} from "../lib/project-runtime-state.ts";
import {
  captureSharedHelperShutdownGeneration,
  createSharedHelperSessionOwnership,
  describeSharedHelperRelease,
  describeSharedHelperStart,
  isSharedHelperReleaseProblem,
  listSharedHelpersHeld,
  markSharedHelperInstanceStopping,
  type ProcessCleanupOutcome,
  releaseProjectSharedHelpers,
  type SharedHelperRelease,
  type SharedHelperSessionOwnership,
  type SharedHelperShutdownGeneration,
  SharedHelperSupersededError,
  sharedHelperEnvNames,
  startProjectSharedHelpers,
  withTerminationAbort,
} from "../lib/project-shared-helpers.ts";
import {
  readProjectsRegistry,
  setProjectAutostartPaused,
  upsertProjectRegistration,
} from "../lib/projects-registry.ts";
import {
  defaultIngressAddressDeps,
  type IngressAddressResult,
  resolveIngressAddresses,
} from "../lib/proxy-ingress-addresses.ts";
import {
  openProxyLoopbackWarning,
  openUnresolvedHostWarning,
} from "../lib/proxy-loopback.ts";
import {
  discoverDependencyBootstrapServices,
  discoverSuccessfulCompletionServices,
  preflightRegistryCredentials,
  RegistryCredentialPreflightError,
} from "../lib/registry-credential-preflight.ts";
import {
  buildRouteHint,
  type DirectLoopbackEndpoint,
  type DirectLoopbackPublication,
  extractComposeServiceRouteUpstreams,
  extractLoopbackPublicationsFromComposePsEntry,
  extractLoopbackPublicationsFromDockerPorts,
  formatRouteStatusLines,
  inspectRouteStatus,
  inspectRoutesStatus,
  type RouteCandidate,
  type RouteServingState,
  type RouteStatus,
  resolveRouteUpstream,
  selectDirectLoopbackEndpoint,
} from "../lib/route-status.ts";
import { canReuseRunningDependencyCache } from "../lib/run-dependency-cache.ts";
import {
  buildRunningEnvMismatchMessage,
  selectEnvForRunningInstance,
} from "../lib/running-env-selection.ts";
import {
  buildRuntimeHostMetadataOverride,
  composeServiceAddresses,
  runtimeHostUrl,
} from "../lib/runtime-host-metadata.ts";
import {
  type RuntimeProject,
  readRuntimeProjects,
} from "../lib/runtime-projects.ts";
import {
  formatSecretStoreDescriptor,
  resolveSecretStore,
  SecretStoreKeyUnavailableError,
} from "../lib/secret-store.ts";
import { exec, findExecutableInPath, run as runShell } from "../lib/shell.ts";
import { assertComposeSpawnEnvFits } from "../lib/spawn-env-limit.ts";
import { parseTimeInput } from "../lib/time.ts";
import {
  buildWorktreeRetargetWarning,
  findSameCheckoutRetargetConflicts,
} from "../lib/worktree-runtime-target.ts";
import {
  type ResolvedMux,
  resolveDefaultBackendName,
  resolveMux,
} from "../mux/mux-resolver.ts";
import {
  renderProjectConfigJson,
  renderProjectEnvConfigYaml,
} from "../templates.ts";
import { display } from "../ui/display.ts";
import {
  buildLogStreamErrorEvent,
  type LogStreamContext,
  writeLogStreamEvent,
} from "../ui/log-stream.ts";
import { logger, setLoggerBackendOverride } from "../ui/logger.ts";
import { canReachLoki, requestLokiDelete } from "../ui/loki-logs.ts";
import {
  backgroundCommandOptions,
  callerIdentity,
  instanceIdFor,
  refuseDetachedCacheBootstrap,
  refuseDetachForAuthoredProject,
  runOrStartComposeCommand,
  startNativeBackgroundCommand,
  withBackgroundSweep,
} from "./background-command-start.ts";
import {
  displayComposePs,
  parseComposeExitCode,
} from "./compose-ps-display.ts";
import {
  runDetachedWorktreeComposePs,
  runDetachedWorktreeNativeStatus,
} from "./detached-worktree-status.ts";
import { withActivity } from "./lifecycle-activity.ts";
import { noteNativeBackendBeta } from "./native-beta-notice.ts";
import { displayNativePs } from "./native-ps-display.ts";
import {
  answerAuthoredAlreadyRunning,
  answerNativeAlreadyRunning,
  explainUnconfirmedNativeDetachedStart,
  refuseAuthoredTargetedUp,
  selectNativeAuthoredUp,
} from "./native-up-already-running.ts";
import {
  type AutostartDownTarget,
  assertAutostartEnvironment,
  assertLoginAutostartCurrent,
  type ComposeCheckoutCopy,
  findAutostartRegistration,
  type LocalComposeTarget,
  resolveFinalAutostartDownTarget,
  updateNativeAutostartIntent,
  withAutostartCommandLock,
  withComposeCheckoutLock,
  withComposeCopyLock,
  withComposeNameLock,
} from "./project-autostart-intent.ts";
import { enableAutostartForUp } from "./project-autostart-opt-in.ts";
import {
  prepareDisposableCachePrune,
  reconcileImplicitDownTarget,
} from "./project-down-safety.ts";
import { runNativeProjectExec } from "./project-exec-native.ts";
import { runNativeDownRemoveData } from "./project-native-remove-data.ts";

/** Regex for valid TLD/service/subdomain labels (lowercase alphanumeric with hyphens). */
const SLUG_LABEL_PATTERN = /^[a-z0-9][a-z0-9-]*$/;

/** Regex to match YAML labels block header. */
const LABELS_LINE_PATTERN = /^(\s*)labels:\s*$/;

/** Regex to extract leading whitespace (indentation). */
const INDENT_PATTERN = /^(\s*)/;

/** Regex to match caddy label line in YAML. */
const CADDY_LABEL_PATTERN = /^(\s*)caddy:\s*(.*)$/;

/** Regex to check if a string starts with a URL scheme (e.g., "http://", "https://"). */
const URL_SCHEME_PATTERN = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//;
const FINALIZATION_ATTEMPT = /^[a-f0-9]{32}$/;

const optManual = defineOption({
  name: "manual",
  type: "boolean",
  long: "--manual",
  description:
    "Skip discovery and define services manually (or generate a minimal scaffold in --auto)",
} as const);

const optAuto = defineOption({
  name: "auto",
  type: "boolean",
  long: "--auto",
  description: "Run non-interactive init with sensible defaults",
} as const);

const optName = defineOption({
  name: "name",
  type: "string",
  long: "--name",
  valueHint: "<slug>",
  description: "Project slug (default: repo name)",
} as const);

const optDevHost = defineOption({
  name: "devHost",
  type: "string",
  long: "--dev-host",
  valueHint: "<host>",
  description:
    "DEV_HOST override (new projects use global default_domain, or hack.local)",
} as const);

const optOauth = defineOption({
  name: "oauth",
  type: "boolean",
  long: "--oauth",
  description: "Enable OAuth-safe alias host",
} as const);

const optOauthTld = defineOption({
  name: "oauthTld",
  type: "string",
  long: "--oauth-tld",
  valueHint: "<tld>",
  description: "OAuth alias TLD override (default: gy)",
} as const);

const optNoDiscovery = defineOption({
  name: "noDiscovery",
  type: "boolean",
  long: "--no-discovery",
  description: "Skip discovery and generate a minimal scaffold",
} as const);

const optInitCompose = defineOption({
  name: "compose",
  type: "boolean",
  long: "--compose",
  description:
    "Legacy: write the Compose-format layout (.hack/docker-compose.yml plus settings-only .hack/hack.config.json)",
} as const);

const optNative = defineOption({
  name: "native",
  type: "boolean",
  long: "--native",
  description:
    "Compatibility alias (default): write the native-format project file (.hack/hack.config.json with schema_version)",
} as const);

const optWith = defineOption({
  name: "with",
  type: "string",
  long: "--with",
  valueHint: "<claude|codex>",
  description:
    "With --compose: after init, hand the onboarding prompt to an agent CLI (prints the prompt when the CLI is missing or the run is non-interactive)",
} as const);

const optTarget = defineOption({
  name: "target",
  type: "string",
  long: "--target",
  valueHint: "<auto|local|remote>",
  description:
    "Execution target routing (auto routes to remote when project execution mode requires it)",
} as const);

const optPruneCaches = defineOption({
  name: "pruneCaches",
  type: "boolean",
  long: "--prune-caches",
  description:
    "After down, remove confirmed Compose-owned disposable cache volumes",
} as const);

const optYes = defineOption({
  name: "yes",
  type: "boolean",
  long: "--yes",
  description: "Confirm --prune-caches or --remove-data without prompting",
} as const);
const optRecoverFrontend = defineOption({
  name: "recoverFrontend",
  type: "boolean",
  long: "--recover-frontend",
  description:
    "Recover an interrupted native frontend after proving its owner and effects are gone",
} as const);
const optExpectFinalizationAttempt = defineOption({
  name: "expectFinalizationAttempt",
  type: "string",
  long: "--expect-finalization-attempt",
  valueHint: "<32-hex>",
  description: "Require this exact interrupted native frontend attempt",
} as const);
const optExpectFrontendPid = defineOption({
  name: "expectFrontendPid",
  type: "number",
  long: "--expect-frontend-pid",
  valueHint: "<pid>",
  description:
    "Previously observed frontend PID (required only for legacy v1 state)",
} as const);

const initOptions = [
  optPath,
  optManual,
  optAuto,
  optName,
  optDevHost,
  optOauth,
  optOauthTld,
  optNoDiscovery,
  optInitCompose,
  optNative,
  optWith,
] as const;
const optProgress = defineOption({
  name: "progress",
  type: "boolean",
  long: "--progress",
  description:
    "With --json: stream ndjson progress lines before the result envelope (Compose backend)",
} as const);
const optRefreshImages = defineOption({
  name: "refreshImages",
  type: "boolean",
  long: "--refresh-images",
  description:
    "Native backend: refresh the project's mutable image tags from the registry.",
} as const);
const optImageOffline = defineOption({
  name: "offline",
  type: "boolean",
  long: "--offline",
  description:
    "Native backend: use recorded image resolutions and local archives without contacting a registry.",
} as const);
const optWait = defineOption({
  name: "wait",
  type: "boolean",
  long: "--wait",
  description:
    "Native: return once every service is ready and every route answers (default: once every container has started). Compose: passed to docker compose up --wait (needs -d)",
} as const);
const optHostCaBundle = defineOption({
  name: "hostCaBundle",
  type: "string",
  long: "--host-ca-bundle",
  valueHint: "<auto|off|path>",
  description:
    "Compose backend: mount the host's CA bundle into every service and point the CA variables at it for this start (auto: SSL_CERT_FILE, else NODE_EXTRA_CA_CERTS); overrides containers.host_ca_bundle",
} as const);
const optRestartWait = defineOption({
  name: "wait",
  type: "boolean",
  long: "--wait",
  description:
    "Native only: return once every service is ready and every route answers (default: once every container has started)",
} as const);
const pullOptions = [optPath, optProject, optEnv, optProfile, optJson] as const;
export const optExpectComposeProject = defineOption({
  name: "expectComposeProject",
  type: "string",
  long: "--expect-compose-project",
  valueHint: "<name>",
  description: "Require this exact local Compose project",
} as const);

const upOptions = [
  optPath,
  optProject,
  optEnv,
  optUse,
  optBranch,
  optDetach,
  optProfile,
  optTarget,
  optExpectComposeProject,
  optJson,
  optProgress,
  optRefreshImages,
  optImageOffline,
  optWait,
  optHostCaBundle,
  defineOption({
    name: "timings",
    type: "boolean",
    long: "--timings",
    description: "Native backend: print the startup timeline to stderr",
  } as const),
  defineOption({
    name: "timingsFile",
    type: "string",
    long: "--timings-file",
    valueHint: "<file>",
    description:
      "Native backend: write startup timing records to a new JSONL file",
  } as const),
  defineOption({
    name: "always",
    type: "boolean",
    long: "--always",
    description: "Mark this project for machine-local autostart and start it",
  } as const),
] as const;
const optCommandTimings = defineOption({
  name: "timings",
  type: "boolean",
  long: "--timings",
  description: "Native backend: print the command timeline to stderr",
} as const);
const optCommandTimingsFile = defineOption({
  name: "timingsFile",
  type: "string",
  long: "--timings-file",
  valueHint: "<file>",
  description:
    "Native backend: write command timing records to a new JSONL file",
} as const);
const downOptions = [
  optPath,
  optProject,
  optEnv,
  optBranch,
  optProfile,
  optTarget,
  optExpectComposeProject,
  defineOption({
    name: "service",
    type: "string",
    long: "--service",
    valueHint: "<name>",
    description:
      "Stop only this local Compose service, keeping its containers and project resources",
  } as const),
  defineOption({
    name: "timeout",
    type: "string",
    long: "--timeout",
    valueHint: "<seconds>",
    description:
      "Compose backend: container stop timeout in seconds (0-600) passed to docker compose down --timeout",
  } as const),
  optPruneCaches,
  defineOption({
    name: "removeData",
    type: "boolean",
    long: "--remove-data",
    description:
      "Native backend, or a native-format project on Compose: delete owned data volumes after confirmed stop (can cancel a service append, asks first)",
  } as const),
  optYes,
  optJson,
  optProgress,
  defineOption({
    name: "recoverNativeCompose",
    type: "boolean",
    long: "--recover",
    description:
      "Explicitly reconcile an interrupted native stop, or stop the services of a native run whose foreground owner exited, while retaining data",
  } as const),
  optCommandTimings,
  optCommandTimingsFile,
] as const;
const restartOptions = [
  optPath,
  optProject,
  optEnv,
  optBranch,
  optProfile,
  optTarget,
  optExpectComposeProject,
  optJson,
  optProgress,
  optRestartWait,
  optRecoverFrontend,
  optExpectFinalizationAttempt,
  optExpectFrontendPid,
  optCommandTimings,
  optCommandTimingsFile,
] as const;
const psOptions = [
  defineOption({
    name: "copies",
    type: "boolean",
    long: "--copies",
    description: "Show all checkouts and branch instances of the project",
  }),
  defineOption({
    name: "wide",
    type: "boolean",
    long: "--wide",
    description:
      "Include container, exit code, port and native image pin details",
  }),
  optPath,
  optProject,
  optBranch,
  optProfile,
  optJson,
  optCommandTimings,
  optCommandTimingsFile,
] as const;
const optWorkdir = defineOption({
  name: "workdir",
  type: "string",
  long: "--workdir",
  valueHint: "<path>",
  description: "Working directory inside the container (docker compose run -w)",
} as const);
const runOptions = [
  optPath,
  optProject,
  optEnv,
  optBranch,
  optWorkdir,
  optProfile,
  ...backgroundCommandOptions,
] as const;
const execCommandOptions = [...runOptions, optExpectComposeProject] as const;
const runPositionals = [
  { name: "service", required: true },
  { name: "cmd", required: false, multiple: true, passthrough: true },
] as const;
const optLoki = defineOption({
  name: "loki",
  type: "boolean",
  long: "--loki",
  description: "Force Loki backend (do not fall back to docker compose logs)",
} as const);

const optCompose = defineOption({
  name: "compose",
  type: "boolean",
  long: "--compose",
  description: "Read logs directly from docker compose (bypass Loki)",
} as const);

const optServices = defineOption({
  name: "services",
  type: "string",
  long: "--services",
  valueHint: "<csv>",
  description:
    "Only these services, comma-separated (e.g. api,www); merged with the service argument",
} as const);

/** Upper bound for `--max-line-bytes`; the reader's own record cap is larger. */
const MAX_LINE_BYTES_LIMIT = 1024 * 1024;

const optMaxLineBytes = defineOption({
  name: "maxLineBytes",
  type: "number",
  long: "--max-line-bytes",
  valueHint: "<n>",
  description:
    "With --json, keep at most n UTF-8 bytes of each line and mark it truncated",
} as const);

const optQuery = defineOption({
  name: "query",
  type: "string",
  long: "--query",
  valueHint: "<logql>",
  description:
    "Raw LogQL selector/query (overrides auto selector built from project + services)",
} as const);

const optLogTimestamps = defineOption({
  name: "timestamps",
  type: "boolean",
  long: "--timestamps",
  description: "Include Engine timestamps in native followed logs",
} as const);

const optLogsFollow = defineOption({
  ...optFollow,
  description:
    "Follow logs. Default in a terminal; without a TTY or with --no-interactive, logs print and exit unless --follow is given",
} as const);

const logsOptions = [
  optLogTimestamps,
  optPath,
  optProject,
  optBranch,
  optExpectComposeProject,
  optLogsFollow,
  optNoFollow,
  optTail,
  optPretty,
  optJson,
  optProfile,
  optCompose,
  optLoki,
  optServices,
  optMaxLineBytes,
  optQuery,
  optSince,
  optUntil,
] as const;
const logsPositionals = [{ name: "service", required: false }] as const;
const openOptions = [
  optPath,
  optProject,
  optBranch,
  optOpenPreference,
  optJson,
] as const;
const openPositionals = [{ name: "target", required: false }] as const;
const serviceLifecyclePositionals = [
  { name: "services", required: false, multiple: true },
] as const;

type InitArgs = CommandArgs<typeof initOptions, readonly []>;
type UpArgs = CommandArgs<typeof upOptions, typeof serviceLifecyclePositionals>;
type DownArgs = CommandArgs<typeof downOptions, readonly []> & {
  /** Pin the reconciled instance through pause, admission and teardown. */
  readonly resolvedAutostartBranch?: AutostartDownTarget;
};
type RestartArgs = CommandArgs<
  typeof restartOptions,
  typeof serviceLifecyclePositionals
>;
type PsArgs = CommandArgs<typeof psOptions, readonly []>;
type RunArgs = CommandArgs<typeof runOptions, typeof runPositionals>;
type ExecArgs = CommandArgs<typeof execCommandOptions, typeof runPositionals>;
type LogsArgs = CommandArgs<typeof logsOptions, typeof logsPositionals>;
type OpenArgs = CommandArgs<typeof openOptions, typeof openPositionals>;

const initSpec = defineCommand({
  name: "init",
  summary: "Initialize a repo (generate native-format .hack/hack.config.json)",
  group: "Project",
  options: initOptions,
  positionals: [],
  subcommands: [],
} as const);

export const initCommand = withHandler(initSpec, handleInit);

const upSpec = defineCommand({
  name: "up",
  summary: "Start the project or selected services",
  group: "Project",
  options: upOptions,
  positionals: serviceLifecyclePositionals,
  subcommands: [],
} as const);

export const upCommand = withHandler(
  upSpec,
  withBackgroundSweep(withActivity("up", handleUp))
);

const pullSpec = defineCommand({
  name: "pull",
  summary: "Refresh and download project images without starting services",
  group: "Project",
  options: pullOptions,
  positionals: [],
  subcommands: [],
} as const);

export const pullCommand = withHandler(pullSpec, async (input) => {
  try {
    return await handlePull(input);
  } catch (error) {
    if (!input.args.options.json) {
      throw error;
    }
    emitCliResult({ result: buildLifecycleJsonErrorResult({ error }) });
    return 1;
  }
});

const downSpec = defineCommand({
  name: "down",
  summary: "Stop project services (docker compose down)",
  group: "Project",
  options: downOptions,
  positionals: [],
  subcommands: [],
} as const);

export const downCommand = withHandler(
  downSpec,
  withBackgroundSweep(
    withActivity("down", (input: Parameters<typeof handleDown>[0]) =>
      // Stopping needs no secret values (HACK-2939).
      withEncryptedEnvOmitted("down", () => handleDown(input))
    )
  )
);

const restartSpec = defineCommand({
  name: "restart",
  summary: "Restart the project or selected services",
  group: "Project",
  options: restartOptions,
  positionals: serviceLifecyclePositionals,
  subcommands: [],
} as const);

export const restartCommand = withHandler(
  restartSpec,
  withActivity("restart", (input: Parameters<typeof handleRestart>[0]) =>
    withNativeCommandTimings({
      command: "restart",
      timings: input.args.options.timings,
      timingsFile: input.args.options.timingsFile,
      run: () => handleRestart(input),
    })
  )
);

const psSpec = defineCommand({
  name: "ps",
  summary: "Show project services",
  group: "Project",
  options: psOptions,
  positionals: [],
  subcommands: [],
} as const);

export const psCommand = withHandler(psSpec, handlePs);

const runSpec = defineCommand({
  name: "run",
  summary:
    "Run a one-off command in a service container (docker compose run --rm)",
  group: "Project",
  options: runOptions,
  positionals: runPositionals,
  subcommands: [],
} as const);

export const runCommand = withHandler(runSpec, handleRun);

const execSpec = defineCommand({
  name: "exec",
  summary:
    "Run a command in an already-running service container (docker compose exec)",
  group: "Project",
  options: execCommandOptions,
  positionals: runPositionals,
  subcommands: [],
} as const);

export const execCommand = withHandler(execSpec, handleExec);

const logsSpec = defineCommand({
  name: "logs",
  summary:
    "Tail logs (compose by default; Loki for queries/history via --loki/--query)",
  group: "Project",
  options: logsOptions,
  positionals: logsPositionals,
  subcommands: [],
} as const);

export const logsCommand = withHandler(
  logsSpec,
  (input: Parameters<typeof handleLogs>[0]) =>
    // Reading logs needs no secret values (HACK-2939).
    withEncryptedEnvOmitted("logs", () => handleLogs(input))
);

const openSpec = defineCommand({
  name: "open",
  summary:
    "Open a project URL (OAuth alias by default when enabled; otherwise dev host)",
  group: "Project",
  options: openOptions,
  positionals: openPositionals,
  subcommands: [],
} as const);

export const openCommand = withHandler(openSpec, handleOpen);

function resolveStartDir(ctx: CliContext, pathOpt: string | undefined): string {
  return pathOpt ? resolve(ctx.cwd, pathOpt) : ctx.cwd;
}

export function resolveRequestedComposeServices(opts: {
  readonly requested: readonly string[] | undefined;
  readonly available: readonly string[];
}): readonly string[] {
  const requested = [
    ...new Set(
      (opts.requested ?? []).map((service) => service.trim()).filter(Boolean)
    ),
  ];
  if (requested.length === 0) {
    return [];
  }

  const available = new Set(opts.available);
  const unknown = requested.filter((service) => !available.has(service));
  if (unknown.length > 0) {
    throw new CliUsageError(
      `Unknown compose service${unknown.length === 1 ? "" : "s"}: ${unknown.join(", ")}`
    );
  }
  return requested;
}

export async function resolveProjectForArgs(opts: {
  readonly ctx: CliContext;
  readonly pathOpt: string | undefined;
  readonly projectOpt: string | undefined;
  readonly touchRegistration?: boolean;
}) {
  if (opts.pathOpt && opts.projectOpt !== undefined) {
    throw new CliUsageError("Use either --path or --project (not both).");
  }

  if (opts.projectOpt !== undefined) {
    const fromRegistry = await resolveRegisteredProjectOption({
      projectOpt: opts.projectOpt,
    });
    // A name borrowed for this command must not register the checkout in
    // the other home, even when startup refuses after project resolution.
    if (opts.touchRegistration !== false && !selectedRegistration.getStore()) {
      await touchProjectRegistration(fromRegistry);
    }
    return fromRegistry;
  }

  const startDir = resolveStartDir(opts.ctx, opts.pathOpt);
  const project = await requireProjectContext(startDir);
  if (opts.touchRegistration !== false) {
    await touchProjectRegistration(project);
  }
  return project;
}

function resolveBranchSlug(raw: string | undefined): string | null {
  const trimmed = (raw ?? "").trim();
  if (trimmed.length === 0) {
    return null;
  }
  const slug = sanitizeBranchSlug(trimmed);
  return slug.length > 0 ? slug : "branch";
}

/**
 * Resolves the branch instance for up/down/restart/ps/run/exec/logs/open so
 * every command in the same checkout targets the same instance: explicit
 * `--branch` wins; otherwise linked git worktrees default to the sanitized
 * current git branch unless `worktree.auto_branch` is false. Primary
 * checkouts are unchanged. Emits a one-line notice when the worktree default
 * kicks in (to stderr when stdout must stay machine-readable: `--json`
 * output or run/exec command passthrough).
 */
export async function resolveEffectiveBranchForCommand(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branchOption: string | undefined;
  readonly noticeToStderr?: boolean;
  readonly warnOnRetarget?: boolean;
}): Promise<string | null> {
  return (await resolveEffectiveBranchIdentityForCommand(opts)).branch;
}

/**
 * {@link resolveEffectiveBranchForCommand} plus the name the slug came from:
 * the trimmed `--branch` argument, or the linked worktree's git branch.
 * `hack up` and `hack restart` record it so `/v1/projects` can report it
 * (HACK-2281, R20).
 */
export async function resolveEffectiveBranchIdentityForCommand(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branchOption: string | undefined;
  readonly lockedCopy?: ComposeCheckoutCopy;
  /** A diagnostic lookup must not repeat the command’s worktree notice. */
  readonly quiet?: boolean;
  readonly noticeToStderr?: boolean;
  readonly warnOnRetarget?: boolean;
}): Promise<{ readonly branch: string | null; readonly name: string | null }> {
  const explicit = resolveBranchSlug(opts.branchOption);
  if (explicit) {
    // Login autostart replays the saved slug as --branch; it is not a name
    // the user gave, so the recorded name is kept.
    const name =
      process.env.HACK_AUTOSTART_LOGIN === "1"
        ? null
        : (opts.branchOption ?? "").trim();
    return { branch: explicit, name };
  }
  // A saved null instance means base, even when its checkout is a worktree.
  if (process.env.HACK_AUTOSTART_LOGIN === "1") {
    return { branch: null, name: null };
  }

  const cfg = await readProjectConfig(opts.project);
  const resolved =
    opts.lockedCopy?.effective ??
    (await resolveEffectiveBranch({
      explicitBranch: null,
      projectRoot: opts.project.projectRoot,
      autoBranchEnabled: resolveWorktreeAutoBranch(cfg),
    }));
  if (resolved.source === "detached-worktree") {
    throw new CliUsageError(
      "Detached linked worktree cannot auto-select an isolated instance. Pass --branch <name>, or set worktree.auto_branch=false to target the base instance explicitly."
    );
  }
  if (resolved.source === "worktree" && resolved.branch && !opts.quiet) {
    const message = `Linked worktree detected → using branch instance "${resolved.branch}" (override with --branch <name>, disable with worktree.auto_branch=false)`;
    if (opts.noticeToStderr === true) {
      process.stderr.write(`${message}\n`);
    } else {
      logger.info({ message });
    }
    if (opts.warnOnRetarget === true) {
      const baseProjectName = await resolveComposeProjectName({
        project: opts.project,
        cfg,
      });
      const targetComposeProject = `${baseProjectName}--${resolved.branch}`;
      const runtime = await readRuntimeProjects({ includeGlobal: false });
      const warning = runtime.ok
        ? buildWorktreeRetargetWarning({
            targetComposeProject,
            conflicts: findSameCheckoutRetargetConflicts({
              currentProjectDir: opts.project.projectDir,
              targetComposeProject,
              runtime: runtime.runtime,
            }),
          })
        : null;
      if (warning) {
        if (opts.noticeToStderr === true) {
          process.stderr.write(`WARNING: ${warning}\n`);
        } else {
          logger.warn({ message: warning });
        }
      }
    }
  }
  // Recorded only when the command runs inside an activity record.
  noteActivityBranch(resolved.branch);
  return {
    branch: resolved.branch,
    name: resolved.source === "worktree" ? resolved.gitBranch : null,
  };
}

export type LifecycleJsonAction = "up" | "down" | "restart";

export type LifecycleJsonData = {
  readonly action: LifecycleJsonAction;
  readonly project: string;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly services: {
    readonly started: readonly string[];
    readonly completed: readonly string[];
    readonly stopped: readonly string[];
    readonly failed: readonly string[];
  };
  readonly cacheVolumesRemoved?: readonly string[];
  readonly cacheVolumesKept?: readonly CacheVolumeKept[];
  /** One-shot dependencies this command stopped mid-run (HACK-2310). */
  readonly interrupted?: readonly string[];
  readonly warnings?: readonly string[];
  /** Services that did not exit on SIGTERM and reached the kill timeout (HACK-3251). */
  readonly killTimeouts?: readonly StopKillTimeoutEntry[];
  readonly stoppedContainerIds?: readonly string[];
  readonly stoppedContainers?: readonly {
    readonly id: string;
    readonly startedAt: string;
  }[];
  readonly stoppedAt?: string;
  readonly routes?: readonly RouteStatus[];
  readonly durationMs: number;
};

/** One-shot dependencies a down or restart is about to stop mid-run. */
export type OneShotInterruption = {
  readonly services: readonly string[];
  readonly warning: string;
};

/**
 * Before `down` or `restart` stops containers (HACK-2310): one-shot
 * dependencies (migrations, seed jobs) still running would be stopped
 * mid-run, which can leave their work half done. Interactive runs ask first
 * (`proceed: false` when declined); `--json` and non-interactive runs go on
 * and report the warning, which also goes to stderr. A failed refresh keeps
 * the previous observation when one was made.
 */
async function checkOneShotInterruption(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeProjectName: string | null;
  readonly profiles: readonly string[];
  readonly action: "down" | "restart";
  readonly json: boolean;
  /** A targeted restart interrupts only these services. */
  readonly services?: readonly string[];
  readonly previousObservation?: OneShotInterruption;
  readonly deferWarning?: boolean;
  /**
   * The Compose environment the command's other `ps` reads use (delivered
   * values, `COMPOSE_PROFILES`), so a profile-gated one-shot is seen too.
   */
  readonly env?: Readonly<Record<string, string>>;
}): Promise<{
  readonly proceed: boolean;
  readonly interruption?: OneShotInterruption;
}> {
  // Without a completion dependency in any profile there is nothing to
  // interrupt, and no engine read.
  const anyProfile = await readComposeOneShotGraph([opts.project.composeFile]);
  if (anyProfile.oneShots.size === 0) {
    return { proceed: true };
  }
  const ps = await composeRuntimeBackend.psJson({
    composeFiles: [opts.project.composeFile],
    composeProject: opts.composeProjectName,
    profiles: opts.profiles,
    cwd: dirname(opts.project.composeFile),
    ...(opts.env ? { env: { ...opts.env } } : {}),
    all: true,
  });
  const entries = ps.exitCode === 0 ? parseComposePsJson(ps.stdout) : null;
  if (entries === null) {
    const interruption = opts.previousObservation;
    if (interruption && !opts.deferWarning) {
      logger.warn({ message: interruption.warning });
    }
    return { proceed: true, interruption };
  }
  const interpolationEnv = await readComposeInterpolationEnv({
    composeFiles: [opts.project.composeFile],
    env: { ...process.env, ...opts.env },
  });
  const graph = await readComposeOneShotGraph([opts.project.composeFile], {
    activeProfiles: effectiveComposeProfiles({
      cliProfiles: opts.profiles,
      env: interpolationEnv,
    }),
    interpolationEnv,
    // Services with containers run whatever this command's profiles are.
    presentServices: new Set(
      entries.flatMap((entry) =>
        typeof entry.Service === "string" ? [entry.Service] : []
      )
    ),
  });
  if (graph.oneShots.size === 0) {
    return { proceed: true };
  }
  const services = runningOneShots({ graph, entries }).filter(
    (service) => !opts.services || opts.services.includes(service)
  );
  if (services.length === 0) {
    return { proceed: true };
  }
  const names = services.join(", ");
  const needsApproval = services.filter(
    (service) => !opts.previousObservation?.services.includes(service)
  );
  const warning = `hack ${opts.action} interrupted the one-shot service ${names} while it was still running; its work (for example migrations) may be incomplete. Check its logs before relying on it.`;
  if (needsApproval.length > 0 && !opts.json && canPrompt()) {
    const newNames = needsApproval.join(", ");
    const ok = await confirm({
      message: `The one-shot service ${newNames} is still running (for example migrations). hack ${opts.action} stops it mid-run. Continue?`,
      initialValue: false,
    });
    if (isCancel(ok) || !ok) {
      logger.info({
        message: `Not stopped: ${names} keeps running. Run hack ${opts.action} again once hack ps shows it exited.`,
      });
      return { proceed: false };
    }
  }
  if (!opts.deferWarning) {
    logger.warn({ message: warning });
  }
  return { proceed: true, interruption: { services, warning } };
}

/**
 * Shape the `--json` payload for up/down/restart.
 */
export function buildLifecycleJsonData(opts: {
  readonly action: LifecycleJsonAction;
  readonly project: string;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly started?: readonly string[];
  readonly completed?: readonly string[];
  readonly stopped?: readonly string[];
  readonly failed?: readonly string[];
  readonly cacheVolumesRemoved?: readonly string[];
  readonly cacheVolumesKept?: readonly CacheVolumeKept[];
  readonly interruption?: OneShotInterruption;
  readonly killTimeouts?: readonly StopKillTimeoutEntry[];
  readonly routes?: readonly RouteStatus[];
  readonly durationMs: number;
}): LifecycleJsonData {
  return {
    action: opts.action,
    project: opts.project,
    branch: opts.branch,
    composeProject: opts.composeProject,
    services: {
      started: [...(opts.started ?? [])].sort(),
      completed: [...(opts.completed ?? [])].sort(),
      stopped: [...(opts.stopped ?? [])].sort(),
      failed: [...(opts.failed ?? [])].sort(),
    },
    ...(opts.cacheVolumesRemoved
      ? { cacheVolumesRemoved: [...opts.cacheVolumesRemoved].sort() }
      : {}),
    ...(opts.cacheVolumesKept
      ? { cacheVolumesKept: opts.cacheVolumesKept }
      : {}),
    ...(opts.interruption && opts.interruption.services.length > 0
      ? {
          interrupted: [...opts.interruption.services],
          warnings: [opts.interruption.warning],
        }
      : {}),
    ...(opts.killTimeouts && opts.killTimeouts.length > 0
      ? { killTimeouts: [...opts.killTimeouts] }
      : {}),
    ...(opts.routes ? { routes: opts.routes } : {}),
    durationMs: opts.durationMs,
  };
}

/**
 * Snapshot compose service states (best-effort) for `--json` payloads.
 */
async function readComposeServiceStates(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeProjectName: string | null;
  readonly profiles: readonly string[];
  readonly services?: readonly string[];
  readonly env?: Readonly<Record<string, string>>;
  readonly strict?: boolean;
}): Promise<readonly ComposeServiceState[]> {
  const res = await composeRuntimeBackend.psJson({
    composeFiles: [opts.project.composeFile],
    composeProject: opts.composeProjectName,
    profiles: opts.profiles,
    cwd: dirname(opts.project.composeFile),
    all: true,
    env: opts.env,
  });
  let entries: Record<string, unknown>[];
  if (opts.strict) {
    const read = readComposePsResult({
      result: res,
      redactValues: Object.values(opts.env ?? {}),
    });
    if (!read.ok) {
      throw read.error;
    }
    entries = read.entries;
  } else {
    if (res.exitCode !== 0) {
      return [];
    }
    entries = parseBestEffortComposePsJson(res.stdout);
  }
  const serviceFilter = opts.services ? new Set(opts.services) : null;
  return entries
    .map((entry) => ({
      containerId: getString(entry, "ID") ?? "",
      service: getString(entry, "Service") ?? "",
      state: (getString(entry, "State") ?? "").toLowerCase(),
      exitCode: parseComposeExitCode(entry.ExitCode),
      loopbackPublications:
        extractLoopbackPublicationsFromComposePsEntry(entry),
    }))
    .filter(
      (entry) =>
        entry.service.length > 0 &&
        (serviceFilter === null || serviceFilter.has(entry.service))
    );
}

function parseBestEffortComposePsJson(
  stdout: string
): Record<string, unknown>[] {
  const parsed = parseComposePsJson(stdout);
  if (parsed !== null) {
    return parsed;
  }
  const trimmed = stdout.trim();
  if (trimmed.startsWith("[")) {
    try {
      const value: unknown = JSON.parse(trimmed);
      if (Array.isArray(value)) {
        return value.filter(isRecord);
      }
    } catch {
      // Fall through to best-effort JSON lines parsing.
    }
  }
  return parseJsonLines(stdout);
}

function startupSnapshotIsIncomplete(opts: {
  readonly states: readonly ComposeServiceState[];
  readonly failed: readonly string[];
}): boolean {
  return opts.states.length === 0 || opts.failed.length > 0;
}

function reportComposeStartupBudget(opts: {
  readonly budgets: ComposeStartupBudgets;
  readonly detach: boolean;
  readonly repair?: boolean;
}): void {
  if (opts.detach) {
    logger.step({
      message: `Compose ${opts.repair ? "repair" : "startup"}: ${describeComposeStartupBudgets(opts.budgets)}`,
    });
  }
}

/** Resolve both detached Compose budgets before any project side effect. */
function resolveDetachedComposeBudgets(detach: boolean): ComposeStartupBudgets {
  if (!detach) {
    return {
      imageTimeoutMs: DEFAULT_COMPOSE_IMAGE_TIMEOUT_MS,
      startupTimeoutMs: DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS,
    };
  }
  const startupTimeoutMs = resolveComposeStartupTimeoutMs();
  return {
    imageTimeoutMs: resolveComposeImageTimeoutMs(),
    startupTimeoutMs,
    startupCeilingMs: resolveComposeStartupCeilingMs({ startupTimeoutMs }),
  };
}

/**
 * Apply the project's `compose.startupTimeoutMs` and `compose.startupCeilingMs`
 * (HACK-2310) once the project is known. The host variables still win; an
 * invalid project value is refused like an invalid variable.
 */
async function withProjectComposeBudgets(opts: {
  readonly budgets: ComposeStartupBudgets;
  readonly detach: boolean;
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
}): Promise<ComposeStartupBudgets> {
  if (!opts.detach) {
    return opts.budgets;
  }
  const compose = (await readProjectConfig(opts.project)).compose;
  if (!compose) {
    return opts.budgets;
  }
  const startupTimeoutMs = resolveComposeStartupTimeoutMs({
    projectValue: compose.startupTimeoutMs,
  });
  return {
    ...opts.budgets,
    startupTimeoutMs,
    startupCeilingMs: resolveComposeStartupCeilingMs({
      startupTimeoutMs,
      projectValue: compose.startupCeilingMs,
    }),
  };
}

/**
 * Record the last detached Compose phase the backend entered, so a failure is
 * attributed to it. A backend that never reports a phase is treated as `start`.
 */
function trackComposeStartupPhase(): {
  readonly onStartupPhase: (phase: ComposeStartupPhase) => void;
  /** The backend saw a one-shot dependency running (HACK-2310). */
  readonly onStartupProgress: () => void;
  /** The start was cut short with these one-shots still running. */
  readonly onStartupStalled: (inProgress: readonly string[]) => void;
  readonly phase: () => ComposeStartupPhase;
  readonly startedAt: () => number;
  /**
   * When the start phase last made progress: its start, or the last time a
   * one-shot dependency was seen running. Budgets that follow the Compose
   * start measure from here, so a long migration does not consume them.
   */
  readonly progressAt: () => number;
  readonly inProgress: () => readonly string[];
} {
  let current: ComposeStartupPhase = "start";
  let startedAt = performance.now();
  let progressAt = startedAt;
  let inProgress: readonly string[] = [];
  return {
    onStartupPhase: (phase) => {
      current = phase;
      reportLifecycleProgress({
        service: null,
        phase: phase === "images" ? "images" : "starting",
      });
      if (phase === "start") {
        startedAt = performance.now();
        progressAt = startedAt;
      }
    },
    onStartupProgress: () => {
      progressAt = performance.now();
    },
    onStartupStalled: (services) => {
      inProgress = services;
    },
    phase: () => current,
    startedAt: () => startedAt,
    progressAt: () => progressAt,
    inProgress: () => inProgress,
  };
}

function composeStartupFailureDetail(opts: {
  readonly failure: ComposeStartupFailure;
  readonly exitCode: number;
}): Record<string, unknown> {
  return {
    exitCode: opts.exitCode,
    composePhase: opts.failure.phase,
    budgetMs: opts.failure.budgetMs,
    ...(opts.failure.inProgress.length > 0
      ? { inProgress: [...opts.failure.inProgress] }
      : {}),
    budgetEnv: opts.failure.budgetEnv,
  };
}

/**
 * The Compose "startup incomplete" message; also notes the services that
 * did not start in the running action's activity record (names only).
 */
function composeStartupIncompleteMessage(
  opts: Parameters<typeof buildStartupIncompleteMessage>[0]
): string {
  noteActivityFailedServices(opts.failed);
  noteActivityErrorCode("E_STARTUP_INCOMPLETE");
  noteActivityPhase("compose.up");
  return buildStartupIncompleteMessage(opts);
}

/**
 * Emit the `--json` envelope for a lifecycle command and map it to the
 * standard 0/1 exit semantics. A started `--progress` stream closes with it
 * as one compact line; otherwise it is the ordinary pretty envelope.
 */
function emitLifecycleResult(opts: {
  readonly result: CliResult<LifecycleJsonData>;
  readonly exitCode: number;
}): number {
  if (!opts.result.ok) {
    noteActivityErrorCode(opts.result.error.code);
  }
  if (closeLifecycleProgress({ result: opts.result })) {
    return opts.exitCode;
  }
  emitCliResult({ result: opts.result });
  return opts.exitCode;
}

export function buildLifecycleJsonErrorResult(opts: {
  readonly error: unknown;
}) {
  if (
    process.env.HACK_AUTOSTART_LOGIN === "1" &&
    (opts.error instanceof SecretStoreKeyUnavailableError ||
      opts.error instanceof ProjectEnvKeyMissingError)
  ) {
    return errorResult({
      code: "E_ENV_KEY_MISSING",
      message:
        "Autostart skipped: a required secret key is unavailable. Run hack up manually.",
    });
  }
  if (opts.error instanceof CliUsageError) {
    return errorResult({ code: "E_USAGE", message: opts.error.message });
  }
  if (opts.error instanceof RegistryCredentialPreflightError) {
    return errorResult({
      code: "E_ENV_KEY_MISSING",
      message: opts.error.message,
      detail: {
        keys: [...new Set(opts.error.missing.map((entry) => entry.key))],
      },
    });
  }
  return errorResultFromUnknown({ error: opts.error });
}

/**
 * Envelope for lifecycle actions that were routed to a remote node — the
 * remote runner owns per-service detail, so the payload reports the routing
 * outcome only.
 */
function emitRemoteLifecycleJson(opts: {
  readonly action: LifecycleJsonAction;
  readonly exitCode: number;
  readonly project: string;
  readonly branch: string | null;
  readonly startedAtMs?: number;
}): number {
  const composeProject = opts.branch
    ? `${opts.project}--${opts.branch}`
    : opts.project;
  beginLifecycleProgress({ project: composeProject });
  if (opts.exitCode !== 0) {
    return emitLifecycleResult({
      result: errorResult({
        code: "E_LIFECYCLE_FAILED",
        message: `Remote ${opts.action} failed (exit ${opts.exitCode})`,
        detail: { remote: true, exitCode: opts.exitCode },
      }),
      exitCode: opts.exitCode,
    });
  }
  return emitLifecycleResult({
    result: okResult({
      data: buildLifecycleJsonData({
        action: opts.action,
        project: opts.project,
        branch: opts.branch,
        composeProject,
        durationMs: Date.now() - (opts.startedAtMs ?? Date.now()),
      }),
    }),
    exitCode: 0,
  });
}

export async function buildBranchComposeOverride(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string;
  readonly devHost: string;
  readonly aliasHost: string | null;
  /** Told about sites a branch instance drops (outside the project's namespaces). */
  readonly onDropped?: (notice: string) => void;
}): Promise<string | null> {
  const yamlText = await readTextFile(opts.project.composeFile);
  if (!yamlText) {
    return null;
  }

  let parsed: unknown;
  try {
    parsed = YAML.parse(yamlText);
  } catch {
    return null;
  }
  if (!isRecord(parsed)) {
    return null;
  }

  const servicesRaw = parsed.services;
  if (!isRecord(servicesRaw)) {
    return null;
  }

  const baseHosts = resolveProjectRouteBaseHosts(opts);

  const overrideServices: Record<string, { labels: Record<string, string> }> =
    {};
  let changed = false;

  for (const [serviceName, serviceRaw] of Object.entries(servicesRaw)) {
    if (!isRecord(serviceRaw)) {
      continue;
    }

    const labels = normalizeLabels(serviceRaw.labels);
    if (!labels) {
      continue;
    }

    let branched: Record<string, string> | undefined;
    try {
      branched = branchServiceCaddyLabels({
        service: serviceName,
        labels,
        branch: opts.branch,
        baseHosts,
        onDropped: opts.onDropped,
      });
    } catch (error) {
      if (error instanceof BranchCaddyHostsError) {
        throw new CliUsageError(error.message);
      }
      throw error;
    }
    if (!branched) {
      continue;
    }

    overrideServices[serviceName] = { labels: branched };
    changed = true;
  }

  if (!changed) {
    return null;
  }

  const override = { services: overrideServices };
  const yaml = YAML.stringify(override, null, 2);
  return ensureTrailingNewline(cleanupYaml(yaml));
}

function normalizeLabels(raw: unknown): Record<string, string> | null {
  if (isRecord(raw)) {
    return normalizeLabelRecord(raw);
  }

  if (Array.isArray(raw)) {
    return normalizeLabelList(raw);
  }

  return null;
}

function normalizeLabelRecord(
  raw: Record<string, unknown>
): Record<string, string> | null {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(raw)) {
    if (
      typeof v === "string" ||
      typeof v === "number" ||
      typeof v === "boolean"
    ) {
      out[k] = String(v);
    }
  }
  return Object.keys(out).length > 0 ? out : null;
}

function normalizeLabelList(
  raw: readonly unknown[]
): Record<string, string> | null {
  const out: Record<string, string> = {};
  for (const item of raw) {
    const parsed = parseLabelEntry({ item });
    if (!parsed) {
      continue;
    }
    out[parsed.key] = parsed.value;
  }
  return Object.keys(out).length > 0 ? out : null;
}

function parseLabelEntry(opts: {
  readonly item: unknown;
}): { readonly key: string; readonly value: string } | null {
  if (typeof opts.item !== "string") {
    return null;
  }
  const idx = opts.item.indexOf("=");
  if (idx <= 0) {
    return null;
  }
  const key = opts.item.slice(0, idx).trim();
  if (key.length === 0) {
    return null;
  }
  const value = opts.item.slice(idx + 1).trim();
  return { key, value };
}

function cleanupYaml(yaml: string): string {
  return yaml.replaceAll(/: \n/g, ":\n");
}

function ensureTrailingNewline(text: string): string {
  return text.endsWith("\n") ? text : `${text}\n`;
}

function buildComposeEnvInterpolation(key: string): string {
  return `\${${key}}`;
}

function isEnvVarRelevantToServices(opts: {
  readonly services: readonly string[];
  readonly varServices: readonly string[] | null;
}): boolean {
  if (!opts.varServices) {
    return true;
  }
  if (opts.services.length === 0) {
    return true;
  }
  const serviceSet = new Set(opts.services);
  return opts.varServices.some((svc) => serviceSet.has(svc));
}

/**
 * Removes an env override that still holds literal values (written by an
 * earlier Hack version). Best effort: a failure is reported without values and
 * never fails the command; `hack doctor` reports what remains. A file that a
 * saved adoption pins is kept (removing it would break the adoption).
 */
async function scrubPlaintextComposeEnvOverride(opts: {
  readonly projectDir: string;
}): Promise<void> {
  try {
    const result = await removePlaintextComposeEnvOverride({
      projectDir: opts.projectDir,
    });
    if (result.adoptionBound) {
      logger.warn({
        message:
          "Kept .hack/.internal/compose.env.override.yml, which holds env values from an earlier Hack version, because a saved 'hack config adopt' generation pins it (values omitted). Run 'hack doctor' for the supported way to drop them.",
      });
    }
  } catch {
    logger.warn({
      message:
        "Could not remove .hack/.internal/compose.env.override.yml, which holds env values from an earlier Hack version (values omitted). Run 'hack doctor --fix'.",
    });
  }
}

/**
 * For a render with no managed env for any service: removes an override that
 * still holds literal values (see {@link scrubPlaintextComposeEnvOverride}),
 * then replaces a value-free one that remains with an empty override
 * (HACK-2325). Its entries belong to an earlier graph or selection, and a
 * Compose command that loads it from a container's `config_files` label would
 * otherwise merge an environment-only entry for a service that no longer
 * exists. The file is emptied rather than removed because those labels name
 * its path. A literal file that a saved adoption pins is left as the scrub
 * left it.
 */
/**
 * Writes the env override and returns its path, or with `persist: false`
 * returns the path `up` left (nothing when absent) without writing.
 */
async function settleComposeEnvOverride(opts: {
  readonly projectDir: string;
  readonly text: string;
  readonly persist: boolean | undefined;
  /** The Compose file's services; a stored file naming others is left out. */
  readonly serviceNames: readonly string[];
}): Promise<readonly string[]> {
  if (opts.persist === false) {
    // The stored file `up` left. One that still declares a service the
    // Compose file dropped would make Compose reject the model; exec does not
    // need it then, since a running container already has its environment.
    const path = composeEnvOverridePath({ projectDir: opts.projectDir });
    const usable =
      (await pathExists(path)) &&
      (await generatedFilesMatchServices({
        files: [path],
        serviceNames: opts.serviceNames,
      }));
    return usable ? [path] : [];
  }
  await ensureHackGitInfoExclude({ projectDir: opts.projectDir });
  return [
    await writeComposeEnvOverride({
      projectDir: opts.projectDir,
      text: opts.text,
    }),
  ];
}

async function clearComposeEnvOverride(opts: {
  readonly projectDir: string;
}): Promise<void> {
  await scrubPlaintextComposeEnvOverride(opts);
  const atRest = await inspectComposeEnvOverrideAtRest(opts).catch(() => null);
  if (atRest?.kind !== "references") {
    return;
  }
  try {
    await writeComposeEnvOverride({
      projectDir: opts.projectDir,
      text: EMPTY_COMPOSE_ENV_REFERENCE_OVERRIDE,
    });
  } catch {
    logger.warn({
      message:
        "Could not empty .hack/.internal/compose.env.override.yml after the last managed env entry was removed; it holds no values. Run 'hack doctor'.",
    });
  }
}

async function maybePromptLegacyProjectEnvMigration(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
  readonly serviceNames: readonly string[];
}): Promise<boolean> {
  await assertEnvMigrationFinished(opts.project);
  if (
    await projectEnvConfigExists({
      projectDir: opts.project.projectDir,
    })
  ) {
    return false;
  }

  const contractPath = resolve(
    opts.project.projectDir,
    PROJECT_ENV_CONTRACT_FILENAME
  );
  if (!(await pathExists(contractPath))) {
    return false;
  }

  if (!canPrompt()) {
    logger.warn({
      message:
        "Legacy env format detected. Run `hack doctor --migrate-env-config` to upgrade to the new env config files.",
    });
    return false;
  }

  const shouldMigrate = await confirm({
    message:
      "Legacy env format detected. Migrate to the new Hack env config files now?",
    initialValue: true,
  });
  if (isCancel(shouldMigrate)) {
    throw new Error("Canceled");
  }
  if (!shouldMigrate) {
    return false;
  }

  const migrated = await migrateLegacyProjectEnv({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    projectName: opts.projectName,
    serviceNames: opts.serviceNames,
    materialize: false,
  });
  const report = await finishImplicitLegacyEnvMigration({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    migrated,
  });
  for (const line of report.lines) {
    logger.info({ message: line });
  }
  return migrated.legacyDetected;
}

/**
 * Services the generated env override declares: every service in the Compose
 * graph, plus any target outside it, in graph order (HACK-2325).
 *
 * The override sits at a stable path that Compose records in each container's
 * `config_files` label, and every Compose command for the instance loads it.
 * Rendering only a command's targets used to drop the other services' entries,
 * so a later Compose command that recreated them (a dependency of a targeted
 * `up`, or a Compose invocation from those labels) did so without their
 * managed env. Rendering the whole graph each time keeps the file a pure
 * function of the graph and the env selection: no merge with earlier state,
 * and a service removed from the graph loses its entry. The file holds only
 * `${NAME}` references; values travel in the Compose process env alone, which
 * then carries the same set a full `up` passes.
 */
function composeEnvOverrideServices(opts: {
  readonly targetServices: readonly string[];
  readonly allServiceNames: readonly string[];
}): readonly string[] {
  return [...new Set([...opts.allServiceNames, ...opts.targetServices])];
}

/**
 * First env step of `up`, `restart` and `run` on the Compose engine: resolve
 * the external secret references the services receive, before anything is
 * recorded, rewritten or started. See prepareComposeReferenceDelivery.
 */
async function prepareProjectReferenceDelivery(opts: {
  readonly command: "up" | "restart" | "run";
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly envName?: string | null;
}): Promise<void> {
  await prepareComposeReferenceDelivery({
    command: opts.command,
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    composeFile: opts.project.composeFile,
    configFile: opts.cfg.configPath ?? opts.project.configFile,
    envName: opts.envName,
    serviceNames: await readComposeServiceNames(opts.project.composeFile),
    runsHostCommands: Object.keys(opts.cfg.lifecycle ?? {}).length > 0,
    hostControlNames: sharedHelperEnvNames(opts.cfg.lifecycle?.sharedHelpers),
    unattended: process.env.HACK_AUTOSTART_LOGIN === "1",
    warn: (message) => logger.warn({ message }),
  });
}

export async function resolveModernComposeEnvOverrides(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly targetServices: readonly string[];
  readonly allServiceNames: readonly string[];
  readonly envName?: string | null;
  /** See resolveComposeEnvOverrides. */
  readonly persist?: boolean;
  /** See resolveComposeEnvOverrides. */
  readonly references?: ComposeReferenceMode;
}): Promise<{
  readonly composeFiles: readonly string[];
  readonly referenceText?: string;
  readonly env: Readonly<Record<string, string>>;
  readonly lifecycleEnv: Readonly<Record<string, string>>;
  readonly preflightEnvByService: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
  readonly effectiveEnvName: string | null;
  /** See composeEnvPlainValues; absent means every added value is redacted. */
  readonly plainValues?: readonly string[];
} | null> {
  const omission = await encryptedEnvOmissionFor(opts.project);
  const modern = await resolveProjectEnvConfig({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    envName: opts.envName,
    serviceNames: opts.allServiceNames,
    encrypted: omission === undefined ? "decrypt" : "omit-without-key",
    ...composeReferenceResolveOptions(),
  });
  if (modern && omission !== undefined) {
    await assertOmittedEncryptedNamesAreSafe({
      command: omission,
      omitted: modern.omittedEncrypted,
      modelCheck: () =>
        composeModelUsesOmittedValues({
          composeFile: opts.project.composeFile,
          env: modern.globalEnv,
          omitted: modern.omittedEncrypted,
        }),
      composeInputsRedirected: ["COMPOSE_ENV_FILES", "COMPOSE_FILE"].some(
        (name) =>
          Boolean(modern.globalEnv[name]?.trim()) ||
          Boolean(process.env[name]?.trim())
      ),
    });
  }
  // After a successful read, so a refusal stays one line.
  await reportLooseEnvLayerModes({ projectDir: opts.project.projectDir });
  if (!modern) {
    return null;
  }
  const unmigrated = await findUnmigratedLegacyDotenv({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    serviceNames: opts.allServiceNames,
  });
  if (hasUnmigratedLegacyDotenv(unmigrated)) {
    logger.warn({
      message: `This checkout ${describeUnmigratedLegacyDotenv(unmigrated)} in its legacy .hack/.env files, and the env layers don't deliver those values, so services that rely on them may not get them. Run \`hack doctor --migrate-env-config\`, which moves them to this checkout's local layers or says what to change first.`,
    });
  }
  // External secret references: see src/lib/compose-env-references.ts.
  const view = composeReferenceView({
    resolved: modern,
    serviceNames: opts.allServiceNames,
    mode: opts.references ?? "deliver",
    hostEnv: selectProjectEnvValuesForExecutionTarget({
      resolved: modern,
      scopeName: "global",
      target: "host",
    }),
  });
  const lifecycleEnv = view.hostEnv;
  const preflightEnvByService = Object.fromEntries(
    opts.targetServices.map((service) => [
      service,
      view.fingerprintEnv(service),
    ])
  );

  for (const scope of modern.unknownScopes) {
    logger.warn({
      message: `Env config scope "${scope}" does not match a known service in ${opts.project.composeFile}.`,
    });
  }

  // Values travel only through the Compose process env; the file on disk holds
  // `${NAME}` references (see src/lib/compose-env-at-rest.ts).
  // Global values share one reference across services (HACK-1317), so the
  // Compose environment grows with distinct values, not services times keys.
  // The file always covers the whole graph (HACK-2325), whatever the command
  // targets: see composeEnvOverrideServices.
  const override = renderComposeEnvReferenceOverride({
    targetServices: composeEnvOverrideServices(opts),
    globalEnv: view.globalEnv,
    serviceEnv: view.serviceEnv,
    effectiveScopes: modern.effectiveMetadata,
  });
  // Own names carry no reference-backed value; delivery names do.
  const deliveredEnv = override
    ? { ...view.interpolationEnv, ...override.env }
    : view.interpolationEnv;
  // A command that reuses the file `up` left sets every delivery name that
  // file reads, so none is taken from the caller's environment.
  const composeEnv =
    opts.references === "omit"
      ? {
          ...deliveredEnv,
          ...emptyDeliveryNames({
            rendered: undefined,
            storedOverrideText: await readTextFile(
              composeEnvOverridePath({ projectDir: opts.project.projectDir })
            ),
            env: deliveredEnv,
          }),
        }
      : deliveredEnv;
  // Fail closed before any write or spawn when Compose could not start.
  assertComposeSpawnEnvFits({ env: composeEnv });
  const plainValues = composeEnvPlainValues({
    scopes: [
      { env: modern.globalEnv, metadata: modern.effectiveMetadata.global },
      ...Object.entries(modern.serviceEnv).map(([service, env]) => ({
        env,
        metadata: Object.hasOwn(modern.effectiveMetadata, service)
          ? modern.effectiveMetadata[service]
          : undefined,
      })),
    ],
  });
  if (override === null) {
    if (opts.persist !== false) {
      await clearComposeEnvOverride({
        projectDir: opts.project.projectDir,
      });
    }
    return {
      composeFiles: [],
      env: composeEnv,
      lifecycleEnv,
      preflightEnvByService,
      effectiveEnvName: modern.selection.effectiveEnv,
      plainValues,
    };
  }

  return {
    composeFiles: await settleComposeEnvOverride({
      projectDir: opts.project.projectDir,
      text: override.text,
      persist: opts.persist,
      serviceNames: opts.allServiceNames,
    }),
    referenceText: override.text,
    env: composeEnv,
    lifecycleEnv,
    preflightEnvByService,
    effectiveEnvName: modern.selection.effectiveEnv,
    plainValues,
  };
}

/**
 * The managed Compose process env `hack up` gives this project (engine
 * selection such as DOCKER_HOST/DOCKER_CONTEXT, interpolation values), read
 * without writing or clearing the generated env override. For commands that
 * talk to the project's engine outside a lifecycle action (`pull`, `data`).
 */
export async function resolveComposeProcessEnv(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly envName?: string | null;
}): Promise<Readonly<Record<string, string>>> {
  const composeProject = await resolveComposeProjectName({
    project: opts.project,
    cfg: await readProjectConfig(opts.project),
  });
  const allServiceNames = await readComposeServiceNames(
    opts.project.composeFile
  );
  const overrides = await resolveComposeEnvOverrides({
    project: opts.project,
    projectName: sanitizeProjectSlug(composeProject),
    targetServices: allServiceNames,
    allServiceNames,
    envName: opts.envName,
    persist: false,
    references: "omit",
  });
  return overrides.env;
}

export async function resolveLifecycleEnvForProject(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
  readonly envName?: string | null;
}): Promise<Readonly<Record<string, string>>> {
  return (await resolveProjectExecutionEnv(opts)).lifecycleEnv;
}

/**
 * Whether this read may leave encrypted values undecrypted (HACK-2939):
 * inside `down` or `logs`, which pass no value to a new process. `down` still
 * decrypts when the project has `down` lifecycle hooks, since those commands
 * run with the project's env.
 */
async function encryptedEnvOmissionFor(
  project: Awaited<ReturnType<typeof requireProjectContext>>
): Promise<EncryptedEnvOmissionCommand | undefined> {
  const command = encryptedEnvOmissionCommand();
  if (command !== "down") {
    return command;
  }
  const cfg = await readProjectConfig(project);
  const down = cfg.lifecycle?.down;
  return down?.before?.length || down?.after?.length ? undefined : command;
}

/** One warning per command about `down` hooks that run without references. */
let warnedDownHookReferences = false;

export async function resolveProjectExecutionEnv(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
  readonly envName?: string | null;
  readonly readOnly?: boolean;
  readonly serviceNames?: readonly string[];
}): Promise<{
  readonly env: Readonly<Record<string, string>>;
  readonly lifecycleEnv: Readonly<Record<string, string>>;
}> {
  const serviceNames =
    opts.serviceNames ??
    (await discoverComposeServiceNames({
      composeFile: opts.project.composeFile,
    }));
  if (!opts.readOnly) {
    await maybePromptLegacyProjectEnvMigration({
      project: opts.project,
      projectName: opts.projectName,
      serviceNames,
    });
  }
  const omission = await encryptedEnvOmissionFor(opts.project);
  const modern = await resolveProjectEnvConfig({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    envName: opts.envName,
    serviceNames,
    encrypted: omission === undefined ? "decrypt" : "omit-without-key",
    ...composeReferenceResolveOptions(),
  });
  if (modern && omission !== undefined) {
    await assertOmittedEncryptedNamesAreSafe({
      command: omission,
      omitted: modern.omittedEncrypted,
      modelCheck: () =>
        composeModelUsesOmittedValues({
          composeFile: opts.project.composeFile,
          env: modern.globalEnv,
          omitted: modern.omittedEncrypted,
        }),
      composeInputsRedirected: ["COMPOSE_ENV_FILES", "COMPOSE_FILE"].some(
        (name) =>
          Boolean(modern.globalEnv[name]?.trim()) ||
          Boolean(process.env[name]?.trim())
      ),
    });
  }
  // After a successful read, so a refusal stays one line.
  if (!opts.readOnly) {
    await reportLooseEnvLayerModes({ projectDir: opts.project.projectDir });
  }
  if (modern) {
    // This env addresses the project and runs host commands; neither
    // receives an external secret reference, so no provider is needed.
    const view = composeReferenceView({
      resolved: modern,
      serviceNames,
      mode: "omit",
      hostEnv: selectProjectEnvValuesForExecutionTarget({
        resolved: modern,
        scopeName: "global",
        target: "host",
      }),
    });
    if (
      view.hostOmitted.length > 0 &&
      omission === undefined &&
      encryptedEnvOmissionCommand() === "down" &&
      !warnedDownHookReferences
    ) {
      // `down` with lifecycle hooks: they run without these values.
      warnedDownHookReferences = true;
      logger.warn({ message: hostOmissionWarning(view.hostOmitted) });
    }
    if (!view.hasReferences) {
      return { env: view.interpolationEnv, lifecycleEnv: view.hostEnv };
    }
    // Compose loads the generated file `up` left; set every delivery name
    // it reads for a reference, so none comes from the caller's environment.
    const rendered = renderComposeEnvReferenceOverride({
      targetServices: serviceNames,
      globalEnv: view.globalEnv,
      serviceEnv: view.serviceEnv,
      effectiveScopes: modern.effectiveMetadata,
    });
    return {
      env: {
        ...view.interpolationEnv,
        ...emptyDeliveryNames({
          rendered: rendered?.env,
          storedOverrideText: await readTextFile(
            composeEnvOverridePath({ projectDir: opts.project.projectDir })
          ),
          env: view.interpolationEnv,
        }),
      },
      lifecycleEnv: view.hostEnv,
    };
  }

  const envResolved = await resolveHackEnv({
    projectDir: opts.project.projectDir,
    projectName: opts.projectName,
    envName: opts.envName,
    allowKeyProvisioning: opts.readOnly ? false : undefined,
  });
  if (envResolved.contractParseError && !opts.readOnly) {
    logger.warn({
      message: `Failed to parse ${envResolved.contractPath}: ${envResolved.contractParseError}`,
    });
  }
  return {
    env: envResolved.envForCompose,
    lifecycleEnv: selectHackEnvValues({ resolved: envResolved }),
  };
}

async function resolveComposeEnvOverrides(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
  readonly targetServices: readonly string[];
  readonly allServiceNames: readonly string[];
  readonly envName?: string | null;
  /**
   * False for `exec`: resolve the values but neither write nor clear the
   * generated env override; pass the file `up` left, if any. The container
   * already exists, so its environment came from that file.
   */
  readonly persist?: boolean;
  /**
   * External secret references. A command that starts services leaves this
   * out: each service's references must have the values the command
   * resolved first (prepareComposeReferenceDelivery), or it refuses. `omit`
   * is for a command that starts no service with these values (`exec` into
   * a running container, `pull`, `data`, `login`): references are left out
   * and no provider runs.
   */
  readonly references?: ComposeReferenceMode;
}): Promise<{
  readonly composeFiles: readonly string[];
  readonly referenceText?: string;
  readonly env: Readonly<Record<string, string>>;
  readonly lifecycleEnv: Readonly<Record<string, string>>;
  readonly preflightEnvByService: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
  readonly effectiveEnvName: string | null;
  /** See composeEnvPlainValues; absent means every added value is redacted. */
  readonly plainValues?: readonly string[];
}> {
  await maybePromptLegacyProjectEnvMigration({
    project: opts.project,
    projectName: opts.projectName,
    serviceNames: opts.allServiceNames,
  });
  const modern = await resolveModernComposeEnvOverrides(opts);
  if (modern) {
    return modern;
  }

  const resolved = await resolveHackEnv({
    projectDir: opts.project.projectDir,
    projectName: opts.projectName,
    envName: opts.envName,
  });
  logRelevantLegacyEnvWarnings({
    resolved,
    targetServices: opts.targetServices,
  });
  const preflightEnvByService = Object.fromEntries(
    opts.targetServices.map((service) => {
      const env: Record<string, string> = {};
      for (const value of resolved.values) {
        if (
          value.value !== null &&
          isEnvVarRelevantToServices({
            services: [service],
            varServices: value.services,
          })
        ) {
          env[value.key] = value.value;
        }
      }
      return [service, env];
    })
  );

  if (resolved.contract.vars.length === 0) {
    if (opts.persist !== false) {
      await clearComposeEnvOverride({
        projectDir: opts.project.projectDir,
      });
    }
    return {
      composeFiles: [],
      env: {},
      lifecycleEnv: {},
      preflightEnvByService,
      effectiveEnvName: resolved.envSelection.effectiveEnv,
    };
  }

  const shouldRetry = await maybeResolveMissingLegacyEnv({
    resolved,
    targetServices: opts.targetServices,
    projectName: opts.projectName,
    projectDir: opts.project.projectDir,
  });
  if (shouldRetry) {
    return await resolveComposeEnvOverrides(opts);
  }

  const overrideServices: Record<string, Record<string, unknown>> = {};
  for (const service of composeEnvOverrideServices(opts)) {
    const env: Record<string, string> = {};
    for (const v of resolved.values) {
      if (v.value === null) {
        continue;
      }
      if (
        !isEnvVarRelevantToServices({
          services: [service],
          varServices: v.services,
        })
      ) {
        continue;
      }
      env[v.key] = buildComposeEnvInterpolation(v.key);
    }
    if (Object.keys(env).length > 0) {
      overrideServices[service] = { environment: env };
    }
  }

  assertComposeSpawnEnvFits({ env: resolved.envForCompose });
  if (Object.keys(overrideServices).length === 0) {
    if (opts.persist !== false) {
      await clearComposeEnvOverride({
        projectDir: opts.project.projectDir,
      });
    }
    return {
      composeFiles: [],
      env: resolved.envForCompose,
      lifecycleEnv: selectHackEnvValues({ resolved }),
      preflightEnvByService,
      effectiveEnvName: resolved.envSelection.effectiveEnv,
    };
  }

  const override = { services: overrideServices };
  const yaml = YAML.stringify(override, null, 2);
  const text = ensureTrailingNewline(cleanupYaml(yaml));
  return {
    composeFiles: await settleComposeEnvOverride({
      projectDir: opts.project.projectDir,
      text,
      persist: opts.persist,
      serviceNames: opts.allServiceNames,
    }),
    referenceText: text,
    env: resolved.envForCompose,
    lifecycleEnv: selectHackEnvValues({ resolved }),
    preflightEnvByService,
    effectiveEnvName: resolved.envSelection.effectiveEnv,
  };
}

async function assertRegistryCredentialsAvailable(opts: {
  readonly projectRoot: string;
  readonly composeFile: string;
  readonly targetServices: readonly string[];
  readonly envByService: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
}): Promise<void> {
  const bootstrapServices = await discoverDependencyBootstrapServices({
    composeFile: opts.composeFile,
  });
  for (const service of bootstrapServices) {
    if (!opts.targetServices.includes(service)) {
      continue;
    }
    const result = await preflightRegistryCredentials({
      projectRoot: opts.projectRoot,
      env: opts.envByService[service] ?? {},
    });
    if (result.missing.length > 0) {
      throw new RegistryCredentialPreflightError({
        missing: result.missing,
        service,
      });
    }
  }
}

function logRelevantLegacyEnvWarnings(opts: {
  readonly resolved: Awaited<ReturnType<typeof resolveHackEnv>>;
  readonly targetServices: readonly string[];
}): void {
  if (opts.resolved.contractParseError) {
    logger.warn({
      message: `Failed to parse ${opts.resolved.contractPath}: ${opts.resolved.contractParseError}`,
    });
  }

  for (const warning of opts.resolved.warnings) {
    if (
      !isEnvVarRelevantToServices({
        services: opts.targetServices,
        varServices: warning.services,
      })
    ) {
      continue;
    }
    logger.warn({ message: warning.message });
  }
}

async function maybeResolveMissingLegacyEnv(opts: {
  readonly resolved: Awaited<ReturnType<typeof resolveHackEnv>>;
  readonly targetServices: readonly string[];
  readonly projectName: string;
  readonly projectDir: string;
}): Promise<boolean> {
  const missingRelevant = opts.resolved.missingRequired.filter((value) =>
    isEnvVarRelevantToServices({
      services: opts.targetServices,
      varServices: value.services,
    })
  );
  if (missingRelevant.length === 0) {
    return false;
  }

  const fixed = await maybePromptToFixMissingEnv({
    missing: missingRelevant,
    envFile: resolve(opts.projectDir, PROJECT_ENV_FILENAME),
    projectName: opts.projectName,
    projectDir: opts.projectDir,
  });
  if (fixed) {
    return true;
  }

  const keys = missingRelevant.map((value) => value.key).join(", ");
  logger.error({
    message: `Missing required env: ${keys}`,
  });
  logger.info({
    message:
      "Run: hack env set KEY=VALUE (or: hack env set --secret KEY=VALUE)",
  });
  throw new Error("Missing required env");
}

async function maybePromptToFixMissingEnv(opts: {
  readonly missing: readonly {
    readonly key: string;
    readonly source: "plain_env" | "keychain";
  }[];
  readonly envFile: string;
  readonly projectName: string;
  readonly projectDir: string;
}): Promise<boolean> {
  if (!canPrompt()) {
    return false;
  }

  await display.panel({
    title: "Missing required env",
    tone: "warn",
    lines: [
      ...opts.missing.map((v) => `- ${v.key} (${v.source})`),
      "",
      "Fill them in now?",
    ],
  });

  const ok = await confirm({
    message: "Set missing env now?",
    initialValue: true,
  });
  if (isCancel(ok)) {
    throw new Error("Canceled");
  }
  if (!ok) {
    return false;
  }

  const secretStore = await resolveSecretStore({
    projectName: opts.projectName,
    projectDir: opts.projectDir,
  });
  const secretLabel = formatSecretStoreDescriptor({
    descriptor: secretStore.descriptor,
  });

  for (const v of opts.missing) {
    const value =
      v.source === "keychain"
        ? await password({
            message: `Value for secret "${v.key}" (${secretLabel}):`,
            validate: (input) =>
              !input || input.length === 0 ? "Required" : undefined,
          })
        : await text({
            message: `Value for "${v.key}" (${opts.envFile}):`,
            validate: (input) =>
              !input || input.length === 0 ? "Required" : undefined,
          });

    if (isCancel(value)) {
      throw new Error("Canceled");
    }

    if (v.source === "keychain") {
      await secretStore.set({ key: v.key, value });
    } else {
      await upsertDotEnvValue({ envFile: opts.envFile, key: v.key, value });
    }
  }

  return true;
}

/**
 * One finite lifecycle command with its output logged. The signal cancels the
 * command's whole owned process group (see {@link runLifecycleCommandChild}).
 */
function runLifecycleChild(opts: {
  readonly command: string;
  readonly cwd: string;
  readonly env: Record<string, string>;
  readonly output: "stdout" | "stderr";
  readonly projectDir: string;
  readonly composeProject: string;
  readonly service: string;
  readonly signal?: AbortSignal;
  readonly inheritStdin?: boolean;
  /** The hook's log sink, shared with its end record. */
  readonly sink: LifecycleLogSink;
  readonly beforeOutput?: () => void;
  /** Each output line, for a bounded tail of a failed hook's output. */
  readonly onLine?: (line: string) => void;
  /** Each stderr line, for a bounded stderr tail on hook failure. */
  readonly onStderrLine?: (line: string) => void;
}): Promise<number> {
  const { sink } = opts;
  return runLifecycleCommandChild({
    command: opts.command,
    cwd: opts.cwd,
    env: opts.env,
    signal: opts.signal,
    inheritStdin: opts.inheritStdin,
    drain: (stream, source) =>
      drainLifecycleOutput({
        stream,
        output: source === "stdout" ? opts.output : "stderr",
        service: opts.service,
        sink,
        onLine:
          opts.onLine || (source === "stderr" && opts.onStderrLine)
            ? (line) => {
                opts.onLine?.(line);
                if (source === "stderr") {
                  opts.onStderrLine?.(line);
                }
              }
            : undefined,
        beforeWrite: opts.beforeOutput,
      }),
  });
}

/**
 * Run a lifecycle phase's commands in order. Exported for tests. A log that
 * cannot be written (a refused path, an I/O error) changes only
 * persistence: nothing is written through it, the problem is reported once
 * per hook, and the hook's output and result, and the commands after it,
 * are unaffected.
 */
export async function runLifecycleCommands(opts: {
  readonly title: string;
  readonly commands: readonly ProjectLifecycleCommand[] | undefined;
  readonly projectRoot: string;
  readonly env: Readonly<Record<string, string>>;
  readonly projectDir: string;
  readonly composeProject: string;
  readonly routeStdoutToStderr?: boolean;
  readonly onHookStart?: HookStart;
  readonly onHookComplete?: HookCompletion;
  readonly summarizeFailure?: (name: string, reason?: string) => void;
  readonly onFailureDetail?: (failure: LifecycleHookFailureInfo) => void;
  readonly onPersistentCommand?: (opts: {
    readonly command: ProjectLifecycleCommand;
    readonly index: number;
    readonly serviceName: string;
  }) => Promise<void>;
  /**
   * Cancels the running command's owned process group and the rest; the
   * result is then 130.
   */
  readonly signal?: AbortSignal;
  readonly inheritStdin?: boolean;
  /** Report a stop during native startup after the attached hook settles. */
  readonly startupSignal?: AbortSignal;
  readonly runAttachedHook?: (run: () => Promise<number>) => Promise<number>;
}): Promise<number> {
  const commands = opts.commands ?? [];
  assertAutostartHostCommandsAllowed({ hasCommands: commands.length > 0 });
  for (const [index, cmd] of commands.entries()) {
    if (opts.signal?.aborted || opts.startupSignal?.aborted) {
      return 130;
    }
    const label = cmd.name ? `${cmd.name}: ${cmd.command}` : cmd.command;
    const startedAt = opts.onHookComplete ? performance.now() : 0;
    if (!opts.onHookComplete) {
      logger.step({ message: `${opts.title}: ${label}` });
    }
    const serviceName = resolveLifecycleCommandServiceName({
      command: cmd,
      index,
    });
    noteActivityPhase(
      formatLifecycleHookPhase({
        title: opts.title,
        serviceName,
        index,
      })
    );
    if (cmd.persistent === true && opts.onPersistentCommand) {
      const clear = opts.onHookStart?.(serviceName);
      try {
        await opts
          .onPersistentCommand({
            command: cmd,
            index,
            serviceName,
          })
          .finally(clear);
      } catch (error: unknown) {
        if (opts.startupSignal?.aborted) {
          return 130;
        }
        if (error instanceof HackCliError && error.code === "E_CANCELLED") {
          throw error;
        }
        noteActivityErrorCode("E_LIFECYCLE_FAILED");
        const message =
          error instanceof Error
            ? error.message
            : `Failed to start persistent lifecycle command: ${serviceName}`;
        if (opts.summarizeFailure) {
          opts.summarizeFailure(serviceName, message);
        } else {
          logger.error({ message });
        }
        // The lines the foreground just printed, for a detached owner (HACK-2339).
        nativeDetachedUpHookFailed({
          step: `${opts.title}: ${label}`,
          output: [],
          failure: message,
        });
        return 1;
      }
      noteActivityPhase(null);
      opts.onHookComplete?.(
        serviceName,
        "running",
        performance.now() - startedAt
      );
      continue;
    }
    if (cmd.persistent === true) {
      logger.warn({
        message:
          `Ignoring persistent mode for "${serviceName}" in ${opts.title};` +
          " persistent lifecycle commands are only non-blocking in up.before.",
      });
    }

    const cwd = resolveLifecycleCwd({
      projectRoot: opts.projectRoot,
      cwd: cmd.cwd,
    });

    const sink = createLifecycleLogSink({
      projectDir: opts.projectDir,
      composeProject: opts.composeProject,
      warn: (message) => logger.warn({ message }),
    });
    await sink.append({
      timestamp: new Date().toISOString(),
      service: serviceName,
      stream: "meta",
      message: `[start] ${opts.title}: ${label}`,
    });
    const tail = failedHookTail();
    const stderrTail = createLifecycleStderrTailBuffer();
    const env = await mergeLifecycleCommandEnv(opts.env);
    const clear = opts.onHookStart?.(serviceName);
    const run = () =>
      runLifecycleChild({
        sink,
        onLine: tail.onLine,
        onStderrLine: stderrTail.push,
        beforeOutput: clear,
        command: cmd.command,
        cwd,
        env,
        // Under Hack's own `--json`, stdout holds only the envelope
        // (HACK-2311), whatever this call site passed.
        output:
          childStdoutTarget(opts.routeStdoutToStderr) === "stderr"
            ? "stderr"
            : "stdout",
        projectDir: opts.projectDir,
        composeProject: opts.composeProject,
        service: serviceName,
        signal: opts.signal,
        inheritStdin: opts.inheritStdin,
      });
    const exitCode = await (opts.runAttachedHook?.(run) ?? run()).finally(
      clear
    );

    await sink.append({
      timestamp: new Date().toISOString(),
      service: serviceName,
      stream: "meta",
      message: `[end] ${opts.title}: exit ${exitCode}`,
    });

    if (opts.startupSignal?.aborted) {
      return 130;
    }
    if (exitCode !== 0) {
      if (exitCode !== 130 && exitCode !== 143) {
        noteActivityErrorCode(lifecycleHookErrorCode(exitCode));
      }
      const failureInfo = buildLifecycleHookFailureInfo({
        phaseTitle: opts.title,
        hookName: serviceName,
        exitCode,
        stderrTail: stderrTail.lines(),
      });
      opts.onFailureDetail?.(failureInfo);
      const shortFailure = `${opts.title} failed (exit ${exitCode}): ${label}`;
      const failure = formatLifecycleHookErrorMessage({
        fallbackMessage: shortFailure,
        failure: failureInfo,
      });
      if (opts.summarizeFailure) {
        opts.summarizeFailure(serviceName);
      } else {
        logger.error({ message: failure });
      }
      nativeDetachedUpHookFailed({
        step: `${opts.title}: ${label}`,
        output: tail.lines.length > 0 ? tail.lines : failureInfo.stderrTail,
        failure: shortFailure,
      });
      return exitCode;
    }
    noteActivityPhase(null);
    opts.onHookComplete?.(serviceName, "done", performance.now() - startedAt);
  }
  return 0;
}

/** Output lines of a failed hook a detached native owner keeps for its launcher. */
const LIFECYCLE_FAILURE_TAIL_LINES = 40;
/** Characters kept of each such line; the launcher shows no more. */
const LIFECYCLE_FAILURE_LINE_CHARS = 500;

/**
 * A detached native owner has no terminal: it keeps the last lines of each
 * hook's output so a failure before VM work can show them (HACK-2339). Any
 * other process keeps nothing.
 */
function failedHookTail(): {
  readonly lines: readonly string[];
  readonly onLine: ((line: string) => void) | undefined;
} {
  const lines: string[] = [];
  return {
    lines,
    // Only while a detached owner is before VM work, and each line bounded
    // as it is kept: a later hook, or a long record, retains nothing more.
    onLine: nativeDetachedUpKeepsHookOutput()
      ? (line) => {
          lines.push(line.slice(0, LIFECYCLE_FAILURE_LINE_CHARS));
          if (lines.length > LIFECYCLE_FAILURE_TAIL_LINES) {
            lines.shift();
          }
        }
      : undefined,
  };
}

type LifecycleUpResult = {
  readonly code: number;
  readonly hookFailure?: LifecycleHookFailureInfo;
  readonly sessionName: string | null;
  readonly cleanup: LifecycleOperationCleanup | null;
  readonly signalCleanup: { readonly dispose: () => void } | null;
  /**
   * Throws {@link SharedHelperSupersededError} once a concurrent `hack down`
   * released this instance's shared helpers. Call it right before launching
   * services and again after they start. Absent without shared helpers.
   */
  readonly assertSharedHelpersCurrent?: (opts?: {
    readonly servicesStarted?: boolean;
  }) => Promise<void>;
  /**
   * Call once the instance's containers run (a detached Compose up
   * succeeded): later cleanup then stops only the lifecycle processes and
   * keeps the shared helper holders for hack down, so a failure after start
   * (an up.after hook, a startup check) never stops a helper underneath the
   * running containers. Absent without shared helpers.
   */
  readonly keepSharedHelpers?: () => void;
};

/** The optional shared helper controls of a lifecycle start, when present. */
function sharedHelperControls(
  start: LifecycleProcessStart
): Pick<LifecycleUpResult, "assertSharedHelpersCurrent" | "keepSharedHelpers"> {
  return {
    ...(start.assertSharedHelpersCurrent
      ? { assertSharedHelpersCurrent: start.assertSharedHelpersCurrent }
      : {}),
    ...(start.keepSharedHelpers
      ? { keepSharedHelpers: start.keepSharedHelpers }
      : {}),
  };
}

/**
 * Lifecycle sessions of projects with shared helpers need tmux. zellij
 * creates the session first and records its ownership token with a separate
 * `rename-tab`, so a start interrupted between the two leaves a live session
 * without a token: neither a later up nor hack down can prove ownership, and
 * the helper holders kept for it could never be released. tmux sets the
 * token as part of `new-session`. Refuses before any hook, helper or process
 * runs. Exported for tests.
 */
export async function assertSharedHelperSessionMuxSupported(opts: {
  readonly runner?: "mux" | "supervisor";
  readonly sharedHelpersConfigured: boolean;
  readonly needsSession: boolean;
  readonly mux: () => Promise<ResolvedMux>;
}): Promise<void> {
  if (
    opts.runner === "supervisor" ||
    !(opts.sharedHelpersConfigured && opts.needsSession)
  ) {
    return;
  }
  const mux = await opts.mux();
  const selected = resolveDefaultBackendName(mux);
  const backend = selected ? mux.backends.get(selected) : undefined;
  // No backend: the controller reports that itself. The controller also
  // enforces this at the backend it actually selects, which may differ if
  // the mux configuration changes while hooks run.
  if (backend && backend.createsWithOwnerToken !== true) {
    throw new Error(SHARED_HELPER_MUX_UNSUPPORTED_MESSAGE);
  }
}

function hasPersistentLifecycleCommands(
  commands: readonly ProjectLifecycleCommand[] | undefined
): boolean {
  return (commands ?? []).some((command) => command.persistent === true);
}

async function runLifecycleUpBeforeAndProcesses(opts: {
  readonly beforeManagedProcesses?: () => Promise<unknown>;
  readonly runAttachedHook?: (run: () => Promise<number>) => Promise<number>;
  readonly title: string;
  readonly startupSignal?: AbortSignal;
  readonly onHookStart?: HookStart;
  readonly onHookComplete?: HookCompletion;
  readonly summarizeFailure?: (name: string, reason?: string) => void;
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly projectName: string;
  readonly branch: string | null;
  readonly env: Readonly<Record<string, string>>;
  readonly effectiveEnvName: string | null;
  readonly composeProject: string;
}): Promise<LifecycleUpResult> {
  if (opts.cfg.lifecycleRunnerError) {
    throw new Error(opts.cfg.lifecycleRunnerError);
  }
  if (opts.cfg.sharedHelpersError) {
    // Fail closed before any hook runs: starting without the configured
    // helpers would launch services that depend on them.
    throw new Error(
      `Invalid lifecycle.sharedHelpers; nothing was started: ${opts.cfg.sharedHelpersError}`
    );
  }
  // Captured before any preparation hook runs: a down that completes while
  // the hooks run supersedes this operation (see startProjectSharedHelpers).
  const sharedHelperConfigs = opts.cfg.lifecycle?.sharedHelpers ?? [];
  assertAutostartHostCommandsAllowed({
    hasCommands:
      sharedHelperConfigs.length > 0 ||
      (opts.cfg.lifecycle?.up?.before?.length ?? 0) > 0 ||
      (opts.cfg.lifecycle?.up?.after?.length ?? 0) > 0 ||
      (opts.cfg.lifecycle?.processes?.length ?? 0) > 0,
  });
  await assertSharedHelperSessionMuxSupported({
    runner: resolveLifecycleRunner({ runner: opts.cfg.lifecycle?.runner }),
    sharedHelpersConfigured: sharedHelperConfigs.length > 0,
    needsSession:
      (opts.cfg.lifecycle?.processes ?? []).length > 0 ||
      hasPersistentLifecycleCommands(opts.cfg.lifecycle?.up?.before),
    mux: () => resolveMux({ project: opts.project }),
  });
  const shutdownGeneration =
    sharedHelperConfigs.length > 0
      ? await captureSharedHelperShutdownGeneration({
          composeProject: opts.composeProject,
        })
      : undefined;
  // Records lifecycle-session adoption and creation, so a creator's cleanup
  // never kills a session another start adopted (see the ownership type).
  const sessionOwnership =
    sharedHelperConfigs.length > 0
      ? createSharedHelperSessionOwnership({
          composeProject: opts.composeProject,
          // Another start may hold the instance lock while it ensures helpers.
          decisionTimeoutMs:
            sharedHelperConfigs.reduce(
              (sum, helper) => sum + helper.readyTimeoutMs,
              0
            ) + 10_000,
        })
      : undefined;
  const beforeCommands = opts.cfg.lifecycle?.up?.before;
  const definitionHash = resolveProjectLifecycleDefinitionHash({
    beforeCommands,
    processes: opts.cfg.lifecycle?.processes,
    env: opts.env,
    effectiveEnvName: opts.effectiveEnvName,
  });
  let hookFailure: LifecycleHookFailureInfo | undefined;
  const onFailureDetail = (failure: LifecycleHookFailureInfo) => {
    hookFailure = failure;
  };
  if (!hasPersistentLifecycleCommands(beforeCommands)) {
    const beforeCode = await runLifecycleCommands({
      title: opts.title,
      summarizeFailure: opts.summarizeFailure,
      onFailureDetail,
      onHookStart: opts.onHookStart,
      onHookComplete: opts.onHookComplete,
      commands: beforeCommands,
      runAttachedHook: opts.runAttachedHook,
      startupSignal: opts.startupSignal,
      projectRoot: opts.project.projectRoot,
      env: opts.env,
      projectDir: opts.project.projectDir,
      composeProject: opts.composeProject,
    });
    if (beforeCode !== 0) {
      return {
        code: beforeCode,
        hookFailure,
        sessionName: null,
        cleanup: null,
        signalCleanup: null,
      };
    }
    // The before hooks have run, and a hook can rewrite Compose inputs:
    // check once more that resolved external references still go only
    // where they were checked to go. No-op without resolved references.
    await assertComposeReferenceInputsUnchanged();
    if (
      opts.beforeManagedProcesses &&
      (sharedHelperConfigs.length > 0 ||
        (opts.cfg.lifecycle?.processes?.length ?? 0) > 0 ||
        (await readLifecycleState(opts.project)).some(
          (entry) => entry.composeProject === opts.composeProject
        ))
    ) {
      await opts.beforeManagedProcesses();
    }
    const lifecycleStart = await startWithSharedHelpers({
      ...opts,
      shutdownGeneration,
      sessionOwnership,
      startProcesses: () =>
        startLifecycleProcesses({
          project: opts.project,
          cfg: opts.cfg,
          projectName: opts.projectName,
          branch: opts.branch,
          env: opts.env,
          composeProject: opts.composeProject,
          definitionHash,
          revalidateSession: opts.runAttachedHook !== undefined,
          ...(sessionOwnership ? { sessionOwnership } : {}),
        }),
      abortProcesses: () => Promise.resolve(),
    });
    return {
      code: 0,
      sessionName: lifecycleStart.sessionName ?? null,
      cleanup: lifecycleStart.cleanup,
      signalCleanup: lifecycleStart.signalCleanup,
      ...sharedHelperControls(lifecycleStart),
    };
  }

  const starter = createLifecycleProcessController({
    runner: resolveLifecycleRunner({ runner: opts.cfg.lifecycle?.runner }),
    mux: () => resolveMux({ project: opts.project }),
    project: opts.project,
    projectName: opts.projectName,
    branch: opts.branch,
    env: opts.env,
    composeProject: opts.composeProject,
    definitionHash,
    revalidateSession: opts.runAttachedHook !== undefined,
    ...(sessionOwnership ? { sessionOwnership } : {}),
  });
  const abortOnFailure = async (error: unknown): Promise<never> => {
    if ((await starter.abort()) === LIFECYCLE_SESSION_RETAINED) {
      throw new LifecycleSessionRetainedError(error);
    }
    throw error;
  };
  const beforeCode = await runLifecycleCommands({
    title: opts.title,
    summarizeFailure: opts.summarizeFailure,
    onFailureDetail,
    onHookStart: opts.onHookStart,
    onHookComplete: opts.onHookComplete,
    commands: beforeCommands,
    runAttachedHook: opts.runAttachedHook,
    startupSignal: opts.startupSignal,
    projectRoot: opts.project.projectRoot,
    env: opts.env,
    projectDir: opts.project.projectDir,
    composeProject: opts.composeProject,
    onPersistentCommand: async ({ command, serviceName }) => {
      await opts.beforeManagedProcesses?.();
      await starter.startFromCommand({
        command,
        serviceName,
      });
    },
  }).catch(abortOnFailure);
  if (beforeCode !== 0) {
    await starter.abort();
    return {
      code: beforeCode,
      hookFailure,
      sessionName: null,
      cleanup: null,
      signalCleanup: null,
    };
  }

  // As above: after the before hooks, before anything else starts.
  await assertComposeReferenceInputsUnchanged().catch(abortOnFailure);
  await opts.beforeManagedProcesses?.().catch(abortOnFailure);

  const started = await startWithSharedHelpers({
    ...opts,
    shutdownGeneration,
    sessionOwnership,
    startProcesses: async () => {
      await starter.startMany({
        processes: opts.cfg.lifecycle?.processes ?? [],
      });
      await starter.finalize();
      return {
        cleanup: starter.getOperationCleanup(),
        signalCleanup: starter.getSignalCleanup(),
      };
    },
    abortProcesses: () => starter.abort(),
  });

  return {
    code: 0,
    sessionName: starter.hasStarted() ? starter.sessionName : null,
    cleanup: started.cleanup,
    signalCleanup: started.signalCleanup,
    ...sharedHelperControls(started),
  };
}

/**
 * After lifecycle processes failed to start: abort them, then release the
 * shared helper holders this start added, unless the abort kept the session
 * (its stop could not be confirmed). Releasing then could stop a helper
 * underneath the retained processes, so the holders stay for hack down.
 */
export async function releaseAfterFailedProcessStart(opts: {
  readonly error: unknown;
  readonly abortProcesses: () => Promise<unknown>;
  readonly rollbackHelpers: (() => Promise<void>) | null;
}): Promise<void> {
  const aborted = await opts.abortProcesses();
  const retained =
    aborted === LIFECYCLE_SESSION_RETAINED ||
    opts.error instanceof LifecycleSessionRetainedError;
  if (retained) {
    logger.warn({
      message:
        "Kept this instance's shared helpers with its lifecycle session, which could not be confirmed stopped. Run hack down to stop both.",
    });
    return;
  }
  await opts.rollbackHelpers?.();
}

/**
 * What happened to the instance's containers before its helpers would be
 * released: "stopped" (Compose or graph shutdown succeeded), "unconfirmed"
 * (shutdown failed, timed out or was interrupted) or "kept" (deliberately
 * left running, as by hack restart, which preserves the Compose runtime).
 */
export type ContainerShutdown = "stopped" | "unconfirmed" | "kept";

/**
 * The SIGINT/SIGTERM cleanup of an up or restart: once a container start has
 * begun, keep the shared helpers before cleaning up (only the lifecycle
 * processes stop), because the start may already have started services and
 * may still start more. Exported for tests.
 */
export function signalCleanupKeepingStartedHelpers(opts: {
  readonly cleanup: LifecycleOperationCleanup | null;
  readonly containerStartBegun: () => boolean;
  readonly keepSharedHelpers: () => (() => void) | undefined;
}): LifecycleOperationCleanup | null {
  const cleanup = opts.cleanup;
  if (!cleanup) {
    return null;
  }
  return async (cleanupOpts) => {
    if (opts.containerStartBegun()) {
      opts.keepSharedHelpers()?.();
    }
    return await cleanup(cleanupOpts);
  };
}

/**
 * After a container start that did not succeed (Compose failed, timed out or
 * was interrupted, possibly after starting some services): keep the shared
 * helper holders unless Compose confirms that no container of the project
 * exists in a state that may run. Unknown counts as running. Exported for
 * tests.
 */
export async function retainHelpersUnlessContainersAbsent(opts: {
  readonly probe: () => Promise<"absent" | "present" | "unknown">;
  readonly assertEngine?: () => Promise<void>;
  readonly keepSharedHelpers: (() => void) | undefined;
}): Promise<void> {
  if (!opts.keepSharedHelpers) {
    return;
  }
  const containers = await (async () => {
    await opts.assertEngine?.();
    const observed = await opts.probe();
    if (observed === "absent") {
      await opts.assertEngine?.();
    }
    return observed;
  })().catch(() => "unknown" as const);
  if (containers !== "absent") {
    opts.keepSharedHelpers();
  }
}

/** Whether any container of the Compose project exists in a state that may run. */
async function probeComposeContainers(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeProjectName: string | null;
  readonly profiles: readonly string[];
  readonly env?: Readonly<Record<string, string>>;
}): Promise<"absent" | "present" | "unknown"> {
  const res = await composeRuntimeBackend.psJson({
    composeFiles: [opts.project.composeFile],
    composeProject: opts.composeProjectName,
    profiles: opts.profiles,
    cwd: dirname(opts.project.composeFile),
    all: true,
    env: opts.env,
  });
  if (res.exitCode !== 0) {
    return "unknown";
  }
  const stopped = new Set(["exited", "dead"]);
  return parseJsonLines(res.stdout).some(
    (entry) => !stopped.has((getString(entry, "State") ?? "").toLowerCase())
  )
    ? "present"
    : "absent";
}

/**
 * The container outcome of a `docker compose down` for the shared helper
 * holders: "stopped" only when the down succeeded and no container labelled
 * with the Compose project (orphans of services the current file no longer
 * declares included) may still run. Warns with the remaining containers or
 * the failed check. See compose-down-confirmation.ts. Never throws.
 */
async function confirmComposeDownForHelpers(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  /** The holder instance (`<project>` or `<project>--<branch>`). */
  readonly lifecycleComposeProject: string;
  /** The Compose project label value of the instance's containers. */
  readonly composeProject: string;
  readonly downCode: number;
}): Promise<ContainerShutdown> {
  const confirmation = await confirmComposeDownStopped({
    downCode: opts.downCode,
    heldHelperNames: () =>
      heldSharedHelperNames({
        cfg: opts.cfg,
        composeProject: opts.lifecycleComposeProject,
      }),
    listContainers: () =>
      listComposeProjectContainers({ composeProject: opts.composeProject }),
  });
  const message = describeUnconfirmedComposeDown({
    composeProject: opts.composeProject,
    confirmation,
  });
  if (message !== null) {
    logger.warn({ message });
  }
  return confirmation.containers;
}

/**
 * Stop the lifecycle session, then release this instance's shared helper
 * holders only once both the session and the containers are confirmed
 * stopped. When the session stop failed or its outcome is unknown, or the
 * containers were not confirmed stopped, something may still use the
 * helpers: every holder is kept (a later hack down releases them) and
 * reported as not released, so down, restart and native retirement fail
 * visibly. Containers kept on purpose keep their holders too, but that is
 * not a failure: nothing is reported. Never throws.
 */
export async function stopSessionBeforeReleasingHelpers(opts: {
  readonly stopSession: () => Promise<void>;
  /** Only "stopped" lets the holders be released. */
  readonly containers: ContainerShutdown;
  /** Returns the helpers whose release failed; must not throw. */
  readonly releaseHelpers: () => Promise<readonly string[]>;
  /** Helpers the instance may still hold, configured or recorded; must not throw. */
  readonly heldHelperNames: () => Promise<readonly string[]>;
}): Promise<{
  readonly sessionStopFailed: { readonly error: unknown } | null;
  readonly notReleased: readonly string[];
}> {
  try {
    await opts.stopSession();
  } catch (error: unknown) {
    return {
      sessionStopFailed: { error },
      notReleased: await opts.heldHelperNames(),
    };
  }
  if (opts.containers === "kept") {
    return { sessionStopFailed: null, notReleased: [] };
  }
  if (opts.containers === "unconfirmed") {
    return {
      sessionStopFailed: null,
      notReleased: await opts.heldHelperNames(),
    };
  }
  return { sessionStopFailed: null, notReleased: await opts.releaseHelpers() };
}

/**
 * Run Compose up guarded by this instance's shared helper check: right
 * before containers start (via the backend's `beforeStart`) and again after a
 * successful start. A concurrent `hack down` that released the helpers is
 * reported as `superseded` instead of a successful start.
 */
async function composeUpGuardedBySharedHelpers(opts: {
  readonly assertCurrent: LifecycleUpResult["assertSharedHelpersCurrent"];
  readonly up: (beforeStart?: () => Promise<void>) => Promise<number>;
}): Promise<
  | { readonly code: number }
  | { readonly superseded: SharedHelperSupersededError }
> {
  const assertCurrent = opts.assertCurrent;
  if (!assertCurrent) {
    return { code: await opts.up() };
  }
  try {
    const code = await opts.up(() => assertCurrent());
    if (code === 0) {
      await assertCurrent({ servicesStarted: true });
    }
    return { code };
  } catch (error: unknown) {
    if (error instanceof SharedHelperSupersededError) {
      return { superseded: error };
    }
    throw error;
  }
}

export type LifecycleProcessStart = {
  readonly sessionName?: string | null;
  readonly cleanup: LifecycleOperationCleanup | null;
  readonly signalCleanup: { readonly dispose: () => void } | null;
  readonly assertSharedHelpersCurrent?: (opts?: {
    readonly servicesStarted?: boolean;
  }) => Promise<void>;
  /** See {@link LifecycleUpResult.keepSharedHelpers}. */
  readonly keepSharedHelpers?: () => void;
};

/**
 * Start shared helpers, then lifecycle processes, as one guarded step.
 *
 * Without shared helpers this is `startProcesses` with `abortProcesses` on
 * failure, unchanged. With them, SIGINT/SIGTERM handlers stay installed from
 * the first helper start until the combined cleanup is handed back: a signal
 * cancels an in-flight helper start, and once this step settles it runs the
 * cleanup for whatever was started (process session and helper holders) and
 * is re-raised. No window exists in which a started helper is unguarded.
 */
async function startWithSharedHelpers(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly env: Readonly<Record<string, string>>;
  readonly composeProject: string;
  readonly startProcesses: () => Promise<LifecycleProcessStart>;
  readonly abortProcesses: () => Promise<unknown>;
  readonly shutdownGeneration: SharedHelperShutdownGeneration | undefined;
  readonly sessionOwnership: SharedHelperSessionOwnership | undefined;
}): Promise<LifecycleProcessStart> {
  const failed = (error: unknown): Error =>
    error instanceof Error
      ? error
      : new Error("Failed to start lifecycle processes");
  if ((opts.cfg.lifecycle?.sharedHelpers ?? []).length === 0) {
    try {
      return await opts.startProcesses();
    } catch (error: unknown) {
      await opts.abortProcesses();
      throw failed(error);
    }
  }
  let onSignalled: () => Promise<void> = () => Promise.resolve();
  return await withTerminationAbort(
    (signal) =>
      runGuardedSharedHelperStart({
        startHelpers: () => startLifecycleSharedHelpers({ ...opts, signal }),
        startProcesses: opts.startProcesses,
        abortProcesses: opts.abortProcesses,
        sessionOwnership: opts.sessionOwnership,
        setSignalCleanup: (cleanup) => {
          onSignalled = cleanup;
        },
      }),
    { onSignalled: () => onSignalled() }
  );
}

/**
 * The body of {@link startWithSharedHelpers}, run inside its termination
 * guard. `setSignalCleanup` names what a caught signal must undo once this
 * settles: the helper rollback while processes start, then the combined
 * cleanup. A failed process start does its own cleanup here (keeping the
 * helpers when the session was retained), so it leaves no signal cleanup
 * behind that could release them a second time. Exported for tests.
 */
export async function runGuardedSharedHelperStart(opts: {
  readonly startHelpers: () => Promise<LifecycleSharedHelpers>;
  readonly startProcesses: () => Promise<LifecycleProcessStart>;
  readonly abortProcesses: () => Promise<unknown>;
  readonly sessionOwnership: SharedHelperSessionOwnership | undefined;
  readonly setSignalCleanup: (cleanup: () => Promise<void>) => void;
}): Promise<LifecycleProcessStart> {
  let sharedHelpers: LifecycleSharedHelpers | null = null;
  let started: LifecycleProcessStart;
  try {
    sharedHelpers = await opts.startHelpers();
    opts.setSignalCleanup(sharedHelpers.rollback);
    started = await opts.startProcesses();
  } catch (error: unknown) {
    // This catch owns the cleanup from here on, whatever it decides.
    opts.setSignalCleanup(() => Promise.resolve());
    await releaseAfterFailedProcessStart({
      error,
      abortProcesses: opts.abortProcesses,
      rollbackHelpers: sharedHelpers ? sharedHelpers.rollback : null,
    });
    throw error instanceof Error
      ? error
      : new Error("Failed to start lifecycle processes");
  }
  const combined = withSharedHelperCleanup({
    ...started,
    sharedHelpers,
    sessionOwnership: opts.sessionOwnership,
  });
  opts.setSignalCleanup(async () => {
    await combined.cleanup?.();
  });
  return {
    ...combined,
    sessionName: started.sessionName,
    assertSharedHelpersCurrent: sharedHelpers.assertCurrent,
  };
}

export type LifecycleSharedHelpers = {
  readonly configured: boolean;
  readonly rollback: () => Promise<void>;
  readonly assertCurrent: (opts?: {
    readonly servicesStarted?: boolean;
  }) => Promise<void>;
};

/**
 * Ensure `lifecycle.sharedHelpers` for this instance. A failure, including a
 * start cancelled through `signal`, throws after releasing what this run added.
 */
async function startLifecycleSharedHelpers(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly env: Readonly<Record<string, string>>;
  readonly composeProject: string;
  readonly signal: AbortSignal;
  readonly shutdownGeneration: SharedHelperShutdownGeneration | undefined;
}): Promise<LifecycleSharedHelpers> {
  const started = await startProjectSharedHelpers({
    helpers: opts.cfg.lifecycle?.sharedHelpers,
    projectRoot: opts.project.projectRoot,
    composeProject: opts.composeProject,
    env: opts.env,
    signal: opts.signal,
    ...(opts.shutdownGeneration
      ? { shutdownGeneration: opts.shutdownGeneration }
      : {}),
    report: (record) => {
      if (record.result.state !== "failed") {
        logger.info({ message: describeSharedHelperStart(record) });
      }
    },
  });
  return {
    configured: true,
    rollback: async () => {
      reportSharedHelperReleases(await started.rollback());
    },
    assertCurrent: started.assertCurrent,
  };
}

/**
 * Fold the shared helper rollback into the operation cleanup. The process
 * controller's own signal handler only knows its cleanup, so it is replaced:
 * returning no signal cleanup makes the caller install one for the combined
 * cleanup.
 *
 * When process cleanup is undecidable (the instance lock was busy), the
 * helper rollback is skipped too: keeping the session while releasing its
 * helpers would leave a running session whose helpers were stopped. Both are
 * kept for `hack down`. Likewise, once `keepSharedHelpers` was called (the
 * containers run), the cleanup stops the processes but keeps the helpers.
 */
export function withSharedHelperCleanup(opts: {
  readonly cleanup: LifecycleOperationCleanup | null;
  readonly signalCleanup: { readonly dispose: () => void } | null;
  readonly sharedHelpers: LifecycleSharedHelpers | null;
  readonly sessionOwnership:
    | Pick<SharedHelperSessionOwnership, "runIfOwned">
    | undefined;
}): {
  readonly cleanup: LifecycleOperationCleanup | null;
  readonly signalCleanup: { readonly dispose: () => void } | null;
  readonly keepSharedHelpers?: () => void;
} {
  const sharedHelpers = opts.sharedHelpers;
  let containersRunning = false;
  const runProcessCleanup =
    opts.sessionOwnership?.runIfOwned ??
    (async (cleanup: () => Promise<void>): Promise<ProcessCleanupOutcome> => {
      await cleanup();
      return "ran";
    });
  if (!sharedHelpers?.configured) {
    return { cleanup: opts.cleanup, signalCleanup: opts.signalCleanup };
  }
  opts.signalCleanup?.dispose();
  return {
    keepSharedHelpers: () => {
      containersRunning = true;
    },
    cleanup: async (cleanupOpts) => {
      const processCleanup = opts.cleanup;
      let outcome: ProcessCleanupOutcome | null = null;
      // The session could not be confirmed stopped and was kept: its shared
      // helpers must stay too, or they would stop underneath it.
      let sessionRetained = false;
      try {
        // Another start of this instance may have adopted the lifecycle
        // session this start created; adoption keeps the creator's token, so
        // only clean up while the session is still this start's own.
        if (processCleanup) {
          outcome = await runProcessCleanup(async () => {
            if (
              (await processCleanup(cleanupOpts)) === LIFECYCLE_SESSION_RETAINED
            ) {
              sessionRetained = true;
            }
          });
          if (outcome === "undecidable") {
            logger.warn({
              message:
                "Kept this instance's lifecycle session and its shared helpers: the shared helper instance lock was busy, so whether another hack up adopted them could not be checked. Run hack down to stop them if nothing uses them.",
            });
          }
        }
      } finally {
        if (sessionRetained) {
          logger.warn({
            message:
              "Kept this instance's shared helpers with its lifecycle session, which could not be confirmed stopped. Run hack down to stop both.",
          });
        } else if (containersRunning) {
          logger.warn({
            message:
              "Kept this instance's shared helpers: its containers are running. Run hack down to stop both.",
          });
        } else if (outcome !== "undecidable") {
          await sharedHelpers.rollback();
        }
      }
    },
    signalCleanup: null,
  };
}

function reportSharedHelperReleases(
  releases: readonly SharedHelperRelease[]
): readonly SharedHelperRelease[] {
  for (const release of releases) {
    const message = describeSharedHelperRelease(release);
    if (isSharedHelperReleaseProblem(release)) {
      logger.warn({ message });
    } else {
      logger.info({ message });
    }
  }
  return releases.filter(isSharedHelperReleaseProblem);
}

/**
 * Start the configured lifecycle processes. On failure the started session
 * is aborted; when that abort cannot confirm the session stopped, the
 * failure is raised as LifecycleSessionRetainedError so the caller keeps the
 * shared helpers the session uses. Exported for regression tests.
 */
export async function startLifecycleProcesses(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly projectName: string;
  readonly branch: string | null;
  readonly env: Readonly<Record<string, string>>;
  readonly composeProject: string;
  readonly definitionHash: string;
  readonly revalidateSession?: boolean;
  readonly sessionOwnership?: SharedHelperSessionOwnership;
  /** Mux backends; defaults to the project's configured backends. */
  readonly mux?: () => Promise<ResolvedMux>;
}): Promise<LifecycleProcessStart> {
  const processes = opts.cfg.lifecycle?.processes ?? [];
  if (processes.length === 0) {
    const existingEntries = await readLifecycleState({
      projectDir: opts.project.projectDir,
    });
    if (
      !existingEntries.some(
        (entry) => entry.composeProject === opts.composeProject
      )
    ) {
      return { cleanup: null, signalCleanup: null };
    }
  }

  const starter = createLifecycleProcessController({
    runner: resolveLifecycleRunner({ runner: opts.cfg.lifecycle?.runner }),
    mux: opts.mux ?? (() => resolveMux({ project: opts.project })),
    project: opts.project,
    projectName: opts.projectName,
    branch: opts.branch,
    env: opts.env,
    composeProject: opts.composeProject,
    definitionHash: opts.definitionHash,
    revalidateSession: opts.revalidateSession,
    ...(opts.sessionOwnership
      ? { sessionOwnership: opts.sessionOwnership }
      : {}),
  });
  try {
    await starter.startMany({ processes });
    await starter.finalize();
    return {
      sessionName: starter.hasStarted() ? starter.sessionName : null,
      cleanup: starter.getOperationCleanup(),
      signalCleanup: starter.getSignalCleanup(),
    };
  } catch (error: unknown) {
    if ((await starter.abort()) === LIFECYCLE_SESSION_RETAINED) {
      throw new LifecycleSessionRetainedError(error);
    }
    if (error instanceof Error) {
      throw error;
    }
    throw new Error("Failed to start lifecycle processes");
  }
}

async function stopLifecycleProcesses(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly projectName: string;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly assertFresh?: () => Promise<void>;
}): Promise<void> {
  const outcome = await stopSessionBeforeReleasingHelpers({
    stopSession: () => stopLifecycleSession(opts),
    // Native retirement runs after the graph's own shutdown succeeded.
    containers: "stopped",
    releaseHelpers: () => releaseLifecycleSharedHelpersReporting(opts),
    heldHelperNames: () => heldSharedHelperNames(opts),
  });
  if (outcome.sessionStopFailed) {
    warnSharedHelpersKeptForSession(outcome.notReleased);
    throw outcome.sessionStopFailed.error;
  }
  if (outcome.notReleased.length > 0) {
    throw new Error(sharedHelperReleaseFailureMessage(outcome.notReleased));
  }
}

function stopLifecycleSession(
  opts: Parameters<typeof stopLifecycleProcesses>[0]
): Promise<void> {
  return stopLifecycleProcessController({
    ...opts,
    definitionHash: resolveProjectLifecycleDefinitionHash({
      beforeCommands: opts.cfg.lifecycle?.up?.before,
      processes: opts.cfg.lifecycle?.processes,
    }),
  });
}

function heldSharedHelperNames(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly composeProject: string;
}): Promise<readonly string[]> {
  return listSharedHelpersHeld({
    helpers: opts.cfg.lifecycle?.sharedHelpers,
    composeProject: opts.composeProject,
  });
}

function warnSharedHelpersKeptForSession(kept: readonly string[]): void {
  if (kept.length > 0) {
    logger.warn({
      message: `Kept shared helpers ${kept.join(", ")}: this instance's lifecycle session could not be confirmed stopped. Run hack down again once it can be stopped.`,
    });
  }
}

/**
 * Release this instance's shared helper holders and report each outcome.
 * Returns the names of helpers whose release failed or whose stop was not
 * confirmed; their claims are kept for the next down. Never throws.
 */
async function releaseLifecycleSharedHelpersReporting(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly composeProject: string;
}): Promise<readonly string[]> {
  try {
    return reportSharedHelperReleases(
      await releaseProjectSharedHelpers({
        helpers: opts.cfg.lifecycle?.sharedHelpers,
        composeProject: opts.composeProject,
      })
    ).map((release) => release.name);
  } catch (error: unknown) {
    logger.warn({
      message:
        error instanceof Error ? error.message : "Shared helper release failed",
    });
    return (opts.cfg.lifecycle?.sharedHelpers ?? []).map(
      (helper) => helper.name
    );
  }
}

function sharedHelperReleaseFailureMessage(names: readonly string[]): string {
  return `Shared helper release incomplete: ${names.join(", ")}. The claim was kept; inspect it and run hack down again.`;
}

/**
 * Mark the instance as stopping before `hack down` stops anything, so a
 * concurrent `hack up` of the same instance refuses to launch services.
 */
async function markLifecycleSharedHelpersStopping(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly composeProject: string;
}): Promise<void> {
  const marked = await markSharedHelperInstanceStopping({
    helpers: opts.cfg.lifecycle?.sharedHelpers,
    composeProject: opts.composeProject,
  });
  if (!marked) {
    logger.warn({
      message:
        "Could not mark shared helpers as stopping; a concurrent hack up of this instance is not refused.",
    });
  }
}

/**
 * Stop lifecycle processes best-effort (failures are warnings) and release
 * shared helpers. Returns the helpers that were not released: unlike process
 * cleanup, an unreleased helper keeps running, so callers on the main down
 * path must fail the command. When the session stop failed or is unknown,
 * every helper is kept with the session and returned. Never throws (safe for
 * signal cleanup).
 */
async function stopLifecycleProcessesBestEffort(
  opts: Parameters<typeof stopLifecycleProcesses>[0] & {
    /** Only "stopped" lets the helper holders be released. */
    readonly containers: ContainerShutdown;
  }
): Promise<readonly string[]> {
  const outcome = await stopSessionBeforeReleasingHelpers({
    stopSession: () => stopLifecycleSession(opts),
    containers: opts.containers,
    releaseHelpers: () => releaseLifecycleSharedHelpersReporting(opts),
    heldHelperNames: () => heldSharedHelperNames(opts),
  });
  if (
    !outcome.sessionStopFailed &&
    opts.containers === "unconfirmed" &&
    outcome.notReleased.length > 0
  ) {
    logger.warn({
      message: `Kept shared helpers ${outcome.notReleased.join(", ")}: this instance's containers were not confirmed stopped. Run hack down again once they are.`,
    });
  }
  if (outcome.sessionStopFailed) {
    const { error } = outcome.sessionStopFailed;
    logger.warn({
      message:
        error instanceof Error
          ? error.message
          : "Failed to stop lifecycle processes",
    });
    warnSharedHelpersKeptForSession(outcome.notReleased);
  }
  return outcome.notReleased;
}

export async function mergeLifecycleCommandEnv(
  override: Readonly<Record<string, string>>
): Promise<Record<string, string>> {
  const base: Record<string, string> = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (typeof value === "string" && key !== "HACK_AUTOSTART_LOGIN") {
      base[key] = value;
    }
  }
  return await appendHackHostTrustEnvironment({ ...base, ...override });
}

/**
 * The Compose file stack `hack up` passes: the base file or the branch
 * override pair, Hack's internal override, the dependency-cache override,
 * the local-directories override, the runtime host metadata override, then
 * the env override files. `hack data` resolves its model with the same
 * function, so a backup sees exactly the volumes a start would use.
 */
async function stackComposeRuntimeFiles(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string | null;
  readonly devHost: string;
  readonly aliasHost: string | null;
  readonly composeProject: string;
  readonly internalOverride: string | null;
  readonly dependencyCacheOverride: string | null | undefined;
  readonly envComposeFiles: readonly string[];
  readonly notify?: (message: string) => void;
}): Promise<readonly string[]> {
  const composeFiles = opts.branch
    ? await resolveBranchComposeFiles({
        project: opts.project,
        branch: opts.branch,
        devHost: opts.devHost,
        aliasHost: opts.aliasHost,
        onDropped: opts.notify,
      })
    : [opts.project.composeFile];
  const withRuntimeOverrides = await withProjectLocalDirectories({
    project: opts.project,
    composeFiles: [
      ...composeFiles,
      ...(opts.internalOverride ? [opts.internalOverride] : []),
      ...(opts.dependencyCacheOverride ? [opts.dependencyCacheOverride] : []),
    ],
    notify: opts.notify,
  });
  const runtimeMetadataOverride = await resolveRuntimeHostMetadataOverride({
    project: opts.project,
    composeFiles: withRuntimeOverrides,
    branch: opts.branch,
    devHost: opts.devHost,
    aliasHost: opts.aliasHost,
    composeProject: opts.composeProject,
  });
  return [
    ...withRuntimeOverrides,
    ...(runtimeMetadataOverride ? [runtimeMetadataOverride] : []),
    ...opts.envComposeFiles,
  ];
}

/** The resolved Compose invocation of an instance, as `hack up` builds it. */
export type ComposeRuntimeModel = {
  readonly composeFiles: readonly string[];
  readonly composeProject: string | null;
  readonly cwd: string;
  readonly env: Readonly<Record<string, string>>;
  /**
   * The env selection the model was resolved with: an overlay name, `null`
   * for base layers only, or `undefined` for the configured default (no
   * `--env` and no recorded selection). Passing it back resolves the same
   * env.
   */
  readonly envSelection: string | null | undefined;
};

/**
 * Resolve an instance's Compose invocation the way `hack up` does (same
 * files, project name, project directory and managed env; an omitted env
 * selection is the one the instance was started with; without that record a
 * project with env overlays refuses), without starting
 * anything: the env override is resolved but not rewritten (`persist:
 * false`) and Hack's internal override is the one the last start stored.
 * For commands that read the instance's model, such as `hack data`.
 */
export async function resolveComposeRuntimeModel(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string | null;
  readonly envName?: string | null;
}): Promise<ComposeRuntimeModel> {
  const cfg = await readProjectConfig(opts.project);
  // Without --env and without any runtime-state record for the project, no
  // lifecycle key can hold a selection: refuse an ambiguous env first,
  // before the target resolution below reads the execution env (which can
  // ask the secret store) or Docker.
  if (
    opts.envName === undefined &&
    (await readProjectRuntimeState({ projectDir: opts.project.projectDir }))
      .length === 0
  ) {
    await refuseUnrecordedEnvWithOverlays({
      project: opts.project,
      projectName: sanitizeProjectSlug(
        await resolveComposeProjectName({ project: opts.project, cfg })
      ),
    });
  }
  // The Compose project, its base and the lifecycle key exactly as `hack
  // down` (and `hack files`) resolve them: the base `up` launched with (a
  // saved launch or pin, else the name Compose resolves, which for an
  // unnamed file is the directory's), the instance's lifecycle key with the
  // legacy-key fallback, the env project name the launch recorded, and the
  // env selection recorded under that key.
  const target = await resolveComposeCommandTarget({
    project: opts.project,
    cfg,
    branch: opts.branch,
    options: {
      env: opts.envName === undefined ? undefined : (opts.envName ?? "base"),
    },
    readOnly: true,
  });
  const baseProjectName = target.base;
  const projectName = target.lifecycle.projectName;
  const composeProjectName = target.composeProjectName;
  const devHost = await resolveRuntimeDevHost({
    project: opts.project,
    branch: opts.branch,
  });
  const aliasHost = resolveBranchAliasHost({ devHost, cfg });
  const allServiceNames = await readComposeServiceNames(
    opts.project.composeFile
  );
  // Omitted --env: the selection the instance was started with, as `hack
  // down` resolves it. A successful `hack down` removes that record, so
  // without it the configured default is only unambiguous when the project
  // has no overlays; otherwise refuse before any Docker effect.
  const envName = opts.envName === undefined ? target.envName : opts.envName;
  if (envName === undefined) {
    await refuseUnrecordedEnvWithOverlays({
      project: opts.project,
      projectName,
    });
  }
  const envOverrides = await resolveComposeEnvOverrides({
    project: opts.project,
    projectName,
    targetServices: allServiceNames,
    allServiceNames,
    envName,
    persist: false,
    references: "omit",
  });
  // The internal override holds routing and trust settings, not volumes; a
  // read-only command passes the one the last start stored, as is.
  const storedInternal = internalOverrideStorePath({
    hackHome: resolveGlobalHackDir(),
    projectDir: opts.project.projectDir,
    branch: opts.branch,
  });
  const internalOverride = (await pathExists(storedInternal))
    ? storedInternal
    : null;
  const dependencyCache = await resolveDependencyCacheOverride({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    projectName,
    composeFile: opts.project.composeFile,
  });
  return {
    composeFiles: await stackComposeRuntimeFiles({
      project: opts.project,
      branch: opts.branch,
      devHost,
      aliasHost,
      composeProject: composeProjectName ?? baseProjectName,
      internalOverride,
      dependencyCacheOverride: dependencyCache.overridePath,
      envComposeFiles: envOverrides.composeFiles,
      notify: (message) => logger.warn({ message }),
    }),
    composeProject: composeProjectName,
    cwd: dirname(opts.project.composeFile),
    env: envOverrides.env,
    envSelection: envName,
  };
}

/**
 * A data command without `--env` and without a recorded selection: the
 * configured default is only the env `hack up` used when no other overlay
 * could have been selected. Startup selects from the env layers
 * (`hack.env.<name>.yaml`, machine-local and inherited layers, the
 * configured default) and, for a legacy dotenv project, from
 * `.hack/.env.<name>` files and overlays only the secret store holds; all of
 * them are listed here. With any overlay, refuse with E_USAGE, naming them
 * (names only), before any Docker effect. A legacy project whose overlays
 * cannot all be listed (a keychain store, say) refuses too.
 */
async function refuseUnrecordedEnvWithOverlays(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
}): Promise<void> {
  const layered = await listProjectEnvOverlays({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
  });
  const legacy = await listLegacyStartupOverlays({
    projectDir: opts.project.projectDir,
    projectName: opts.projectName,
  });
  const names = [
    ...new Set([...layered.map((overlay) => overlay.name), ...legacy.names]),
  ].sort((left, right) => left.localeCompare(right));
  if (names.length > 0) {
    throw new HackCliError({
      code: "E_USAGE",
      message: unrecordedEnvRefusalMessage(names),
    });
  }
  // The legacy inputs matter only when startup takes the legacy path.
  const layeredConfig = await projectEnvConfigExists({
    projectDir: opts.project.projectDir,
  });
  if (!(legacy.complete || layeredConfig)) {
    throw new HackCliError({
      code: "E_USAGE",
      message: UNLISTABLE_LEGACY_ENV_REFUSAL,
    });
  }
}

/** The refusal when a legacy project's possible overlays cannot be listed. */
export const UNLISTABLE_LEGACY_ENV_REFUSAL =
  "This project's legacy env (.hack/.env files and its secret store) could select an overlay Hack cannot list, and the environment `hack up` used is no longer recorded. Pass --env <name> (or --env base for base layers only).";

/** The refusal line for {@link refuseUnrecordedEnvWithOverlays}. */
export function unrecordedEnvRefusalMessage(
  overlayNames: readonly string[]
): string {
  return `This project has environment overlays (${overlayNames.join(", ")}); the environment \`hack up\` used is no longer recorded. Pass --env <name> (or --env base for base layers only).`;
}

async function resolveBranchComposeFiles(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string;
  readonly devHost: string;
  readonly aliasHost: string | null;
  readonly onDropped?: (notice: string) => void;
}): Promise<readonly string[]> {
  const override = await buildBranchComposeOverride(opts);
  if (!override) {
    return [opts.project.composeFile];
  }

  await ensureHackGitInfoExclude({ projectDir: opts.project.projectDir });
  const overrideDir = resolve(opts.project.projectDir, ".branch");
  await ensureDir(overrideDir, 0o700);
  const overridePath = resolve(
    overrideDir,
    `compose.${opts.branch}.override.yml`
  );
  const adoptionBound = await composeEnvOverrideAdoptionBound({
    projectDir: opts.project.projectDir,
  });
  await writeTextFileAtomicIfChanged(overridePath, override, {
    createMode: 0o600,
    tightenExisting: !adoptionBound,
    noFollowTarget: true,
    staging: "sibling",
  });
  return [opts.project.composeFile, overridePath];
}

export async function resolveRuntimeHostMetadataOverride(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeFiles: readonly string[];
  readonly branch: string | null;
  readonly devHost: string;
  readonly aliasHost: string | null;
  readonly composeProject: string;
}): Promise<string | null> {
  const composeYamls = (
    await Promise.all(
      opts.composeFiles.map(async (path) => await readTextFile(path))
    )
  ).filter((text): text is string => typeof text === "string");
  if (composeYamls.length === 0) {
    return null;
  }
  const override = buildRuntimeHostMetadataOverride({
    composeYamls,
    branch: opts.branch,
    devHost: opts.devHost,
    aliasHost: opts.aliasHost,
    composeProject: opts.composeProject,
  });
  if (!override) {
    return null;
  }

  await ensureHackGitInfoExclude({ projectDir: opts.project.projectDir });
  const overrideDir = resolve(
    opts.project.projectDir,
    opts.branch ? ".branch" : ".internal"
  );
  await ensureDir(overrideDir, 0o700);
  const overridePath = resolve(
    overrideDir,
    opts.branch
      ? `compose.${opts.branch}.runtime.override.yml`
      : "compose.runtime.override.yml"
  );
  const adoptionBound = await composeEnvOverrideAdoptionBound({
    projectDir: opts.project.projectDir,
  });
  await writeTextFileAtomicIfChanged(overridePath, override, {
    createMode: 0o600,
    tightenExisting: !adoptionBound,
    noFollowTarget: true,
    staging: "sibling",
  });
  return overridePath;
}

// Compose writes its working directory verbatim into resource labels.
// Resolve it once, before reading configuration or running user hooks.
async function pinComposeCheckout(
  project: ProjectContext
): Promise<ProjectContext> {
  const root = await realpath(project.projectRoot);
  if (root === project.projectRoot) {
    return project;
  }
  return {
    ...buildProjectContext(root, project.projectDirName),
    selectedRoot: project.projectRoot,
  };
}

export async function resolveRuntimeDevHost(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string | null;
}): Promise<string> {
  if (opts.branch) {
    return await resolveBranchDevHost({ project: opts.project });
  }
  return (
    (await readProjectDevHost(opts.project)) ??
    defaultProjectDevHost(opts.project.selectedRoot ?? opts.project.projectRoot)
  );
}

// Adoption accepts exactly these two mounts on a container `hack up` started
// (`resolveHackInternalTrustMounts`), so the paths have one definition.
const INTERNAL_CA_CONTAINER_PATH = HACK_INTERNAL_CA_CONTAINER_PATH;
const INTERNAL_TRUST_BUNDLE_CONTAINER_PATH =
  HACK_INTERNAL_TRUST_BUNDLE_CONTAINER_PATH;

type InternalOverrideOptions = Parameters<
  typeof renderInternalComposeOverrideText
>[0];

/**
 * Renders the instance's internal override and stores it in Hack's home,
 * returning its path; when the instance needs none, removes a stored one, so
 * neither `exec` nor a later `run` passes stale addresses.
 */
async function resolveInternalComposeOverride(
  opts: InternalOverrideOptions
): Promise<string | null> {
  const path = internalOverrideStorePath({
    hackHome: resolveGlobalHackDir(),
    projectDir: opts.project.projectDir,
    branch: opts.branch ?? null,
  });
  const text = await renderInternalComposeOverrideText(opts);
  // The store now decides for this project: an in-project file an older Hack
  // wrote would otherwise come back for `exec` once the stored one is gone.
  await rm(legacyInternalOverridePath(opts.project.projectDir), {
    force: true,
  });
  if (text === null) {
    await rm(path, { force: true });
    return null;
  }
  return await writeInternalComposeOverride({ path, text });
}

async function renderInternalComposeOverrideText(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch?: string | null;
  readonly devHost?: string | null;
  readonly aliasHost?: string | null;
  /**
   * `fresh` (up, restart) reads Docker once; `recorded` (run) uses Hack's
   * record of the global stack with no Docker call when there is one.
   */
  readonly addresses: "recorded" | "fresh";
}): Promise<string | null> {
  const internal = resolveInternalSettings(opts.cfg);

  const { hosts: managedExtraHosts } = await resolveInternalExtraHosts({
    ...opts.project,
    staticHosts: internal.extraHosts ?? undefined,
  });
  // Off by default: reads one global config value and no bundle file.
  const hostCaRequested = (await resolveHostCaBundleSource()).source !== null;
  if (
    !(
      hostCaRequested ||
      shouldBuildInternalOverride({ internal, managedExtraHosts })
    )
  ) {
    return null;
  }

  const services = await readComposeServicesForInternalOverride(
    opts.project.composeFile
  );
  if (services.length === 0) {
    return null;
  }
  const dns = await resolveInternalDnsSettings({
    project: opts.project,
    composeFile: opts.project.composeFile,
    enabled: internal.dns,
    cfg: opts.cfg,
    branch: opts.branch ?? null,
    devHost: opts.devHost ?? null,
    aliasHost: opts.aliasHost ?? null,
    addresses: opts.addresses,
  });
  const tls = await resolveInternalTlsPaths({ enabled: internal.tls });
  const extraHosts = buildInternalExtraHosts({
    caddyIp: dns.caddyIp,
    caddyHosts: dns.caddyHosts,
    managedExtraHosts,
  });
  // `containers.host_ca_bundle` (off by default). The copy holds Hack's
  // local CA too, so pointing the CA variables at it keeps `*.hack` trust.
  // An unusable bundle refuses here, before anything starts.
  const hostCa = hostCaRequested
    ? await prepareHostCaBundleMount({ localCaPath: tls.caPath })
    : null;
  if (
    !(
      dns.dnsServer ||
      tls.caPath ||
      hostCa ||
      Object.keys(extraHosts).length > 0
    )
  ) {
    return null;
  }
  const text = renderInternalOverride({
    services,
    dnsServer: dns.dnsServer,
    extraHosts,
    caPath: tls.caPath,
    trustBundlePath: tls.bundlePath,
    hostCa,
  });

  return text;
}

function shouldBuildInternalOverride(opts: {
  readonly internal: ReturnType<typeof resolveInternalSettings>;
  readonly managedExtraHosts: Record<string, string>;
}): boolean {
  const internalExtraHosts = opts.internal.extraHosts;
  const hasInternalExtraHosts =
    internalExtraHosts && Object.keys(internalExtraHosts).length > 0;
  const hasManagedExtraHosts = Object.keys(opts.managedExtraHosts).length > 0;
  const hasExtraHosts = hasInternalExtraHosts || hasManagedExtraHosts;
  return opts.internal.dns || opts.internal.tls || hasExtraHosts;
}

type InternalDnsSettings = {
  readonly dnsServer: string | null;
  readonly caddyIp: string | null;
  readonly caddyHosts: readonly string[];
};

async function resolveInternalDnsSettings(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly composeFile: string;
  readonly enabled: boolean;
  readonly branch: string | null;
  readonly devHost: string | null;
  readonly aliasHost: string | null;
  readonly addresses: "recorded" | "fresh";
}): Promise<InternalDnsSettings> {
  if (!opts.enabled) {
    return { dnsServer: null, caddyIp: null, caddyHosts: [] };
  }

  const addresses = await resolveGlobalIngressAddresses(opts.addresses);
  if (!(addresses.coreDns && addresses.caddy)) {
    const fallback = await describeDirectIngressAccess(opts);
    warnUnreachableIngress(addresses, fallback);
  }
  const dnsServer = addresses.coreDns;
  const caddyIp = addresses.caddy;
  const caddyHosts = await resolveCaddyHostsForBranch({
    project: opts.project,
    composeFile: opts.composeFile,
    branch: opts.branch,
    devHost: opts.devHost,
    aliasHost: opts.aliasHost,
  });

  return { dnsServer, caddyIp, caddyHosts };
}

async function describeDirectIngressAccess(
  opts: Parameters<typeof resolveInternalDnsSettings>[0]
): Promise<string> {
  const fallback =
    "Publish a service port with Compose `ports:`, for example `127.0.0.1:8080:80`, then run `hack up`.";
  // `recorded` (one-off `run`) makes no Docker call for the override; reading the
  // running containers here would inspect every one of them on each run.
  if (opts.addresses === "recorded") {
    return fallback;
  }
  const base = await resolveComposeProjectName(opts);
  const name = opts.branch ? `${base}--${opts.branch}` : base;
  const runtime = await readRuntimeProjects({ includeGlobal: false });
  const project = runtime.runtime.find((item) => item.project === name);
  return (
    runningComposeDirectAccess(
      project
        ? [...project.services.values()].flatMap(
            (service) => service.containers
          )
        : [],
      {
        project: name,
        checkout: opts.project.projectDir,
        linux: process.platform === "linux",
      }
    ) ?? fallback
  );
}

function warnUnreachableIngress(
  addresses: IngressAddressResult,
  fallback: string
): void {
  if (!addresses.coreDns) {
    logger.warn({
      message: `CoreDNS is not reachable; internal DNS for *.hack is disabled. ${fallback} For managed routing, run \`hack global install\` (or \`hack global up\`).`,
    });
  }
  if (!addresses.caddy) {
    logger.warn({
      message: `Caddy is not reachable; internal *.hack host mappings are disabled. ${addresses.coreDns ? `${fallback} ` : ""}Run \`hack global install\` (or \`hack global up\`).`,
    });
  }
}

export async function resolveCaddyHostsForBranch(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeFile: string;
  readonly branch: string | null;
  readonly devHost: string | null;
  readonly aliasHost: string | null;
}): Promise<readonly string[]> {
  const caddyHosts = await readComposeCaddyHosts(opts.composeFile);
  if (!(caddyHosts.length > 0 && opts.branch)) {
    return caddyHosts;
  }

  const devHost =
    opts.devHost ?? (await resolveBranchDevHost({ project: opts.project }));
  const baseHosts = resolveProjectRouteBaseHosts({
    devHost,
    aliasHost: opts.aliasHost,
  });
  if (baseHosts.length === 0) {
    return caddyHosts;
  }

  return applyBranchToHosts({
    hosts: caddyHosts,
    branch: opts.branch,
    baseHosts,
  });
}

async function resolveInternalTlsPaths(opts: {
  readonly enabled: boolean;
}): Promise<{
  readonly caPath: string | null;
  readonly bundlePath: string | null;
}> {
  if (!opts.enabled) {
    return { caPath: null, bundlePath: null };
  }

  const caPath = await resolveCaddyLocalCaPath();
  if (!caPath) {
    logger.warn({
      message:
        "Caddy Local CA cert not found; internal TLS trust is disabled. Run `hack global trust` (or `hack global ca`).",
    });
    return { caPath: null, bundlePath: null };
  }

  const bundlePath = await findHackHostTrustBundlePath();
  if (!bundlePath) {
    logger.warn({
      message:
        "Combined trust bundle not found; containers get Node-only trust for *.hack hosts (OpenSSL-based tools keep public roots but won't trust internal TLS). Run `hack global trust` to generate it.",
    });
  }
  // A service that runs as a non-root user reads these mounts as "others".
  // An export an earlier Hack left 0600 (`docker cp` keeps Caddy's mode) is
  // repaired here, so the fix does not wait for the next `hack global ca`.
  await ensurePublicTrustFileReadable(caPath);
  if (bundlePath) {
    await ensurePublicTrustFileReadable(bundlePath);
  }
  return { caPath, bundlePath };
}

export function buildInternalExtraHosts(opts: {
  readonly caddyIp: string | null;
  readonly caddyHosts: readonly string[];
  readonly managedExtraHosts: Record<string, string>;
}): Record<string, string> {
  return {
    ...(opts.caddyIp && opts.caddyHosts.length > 0
      ? buildExtraHostsMap({ hosts: opts.caddyHosts, ip: opts.caddyIp })
      : {}),
    ...opts.managedExtraHosts,
  };
}

export function renderInternalOverride(opts: {
  readonly services: readonly InternalOverrideService[];
  readonly dnsServer: string | null;
  readonly extraHosts: Record<string, string>;
  readonly caPath: string | null;
  readonly trustBundlePath: string | null;
  /** `containers.host_ca_bundle`: Hack's copy of the host CA bundle, if on. */
  readonly hostCa?: Pick<HostCaBundleMount, "hostPath" | "complete"> | null;
}): string {
  const overrideServices = buildInternalOverrideServices({
    services: opts.services,
    dnsServer: opts.dnsServer,
    extraHosts: opts.extraHosts,
    caPath: opts.caPath,
    trustBundlePath: opts.trustBundlePath,
    hostCa: opts.hostCa ?? null,
  });
  const override = { services: overrideServices };
  const yaml = YAML.stringify(override, null, 2);
  return ensureTrailingNewline(cleanupYaml(yaml));
}

export interface InternalOverrideService {
  readonly name: string;
  readonly enableInternalDns: boolean;
  /** Variable names the service sets under `environment` in the project file. */
  readonly environmentKeys?: readonly string[];
}

function buildInternalOverrideServices(opts: {
  readonly services: readonly InternalOverrideService[];
  readonly dnsServer: string | null;
  readonly extraHosts: Record<string, string>;
  readonly caPath: string | null;
  readonly trustBundlePath: string | null;
  readonly hostCa: Pick<HostCaBundleMount, "hostPath" | "complete"> | null;
}): Record<string, Record<string, unknown>> {
  const overrideServices: Record<string, Record<string, unknown>> = {};

  for (const service of opts.services) {
    const entry: Record<string, unknown> = {};
    if (opts.dnsServer && service.enableInternalDns) {
      entry.dns = [opts.dnsServer];
    }
    if (Object.keys(opts.extraHosts).length > 0) {
      entry.extra_hosts = opts.extraHosts;
    }
    if (opts.caPath) {
      entry.volumes = [
        `${opts.caPath}:${INTERNAL_CA_CONTAINER_PATH}:ro`,
        ...(opts.trustBundlePath
          ? [
              `${opts.trustBundlePath}:${INTERNAL_TRUST_BUNDLE_CONTAINER_PATH}:ro`,
            ]
          : []),
      ];
      entry.environment = buildInternalTlsEnvironment({
        bundleMounted: opts.trustBundlePath !== null,
      });
    }
    if (opts.hostCa) {
      applyHostCaBundle({ entry, service, hostCa: opts.hostCa });
    }
    overrideServices[service.name] = entry;
  }

  return overrideServices;
}

/**
 * Adds the host CA bundle to one service's override entry: the read-only
 * mount, and the CA variables pointing at it in place of the internal trust
 * values (the mounted copy already holds Hack's local CA). With the setting
 * on, a CA variable the service sets itself under `environment` is left out
 * of the override altogether, so the project file's value reaches the
 * container. With an incomplete bundle the replace-semantics variables keep
 * their internal trust values.
 */
function applyHostCaBundle(opts: {
  readonly entry: Record<string, unknown>;
  readonly service: InternalOverrideService;
  readonly hostCa: Pick<HostCaBundleMount, "hostPath" | "complete">;
}): void {
  const serviceKeys = opts.service.environmentKeys ?? [];
  const environment: Record<string, string> = {
    ...(isRecord(opts.entry.environment)
      ? (opts.entry.environment as Record<string, string>)
      : {}),
    ...hostCaBundleEnvironment({ complete: opts.hostCa.complete, serviceKeys }),
  };
  for (const variable of HOST_CA_VARIABLES) {
    if (serviceKeys.includes(variable)) {
      delete environment[variable];
    }
  }
  opts.entry.volumes = [
    ...(Array.isArray(opts.entry.volumes) ? opts.entry.volumes : []),
    `${opts.hostCa.hostPath}:${HOST_CA_BUNDLE_CONTAINER_PATH}:ro`,
  ];
  if (Object.keys(environment).length > 0) {
    opts.entry.environment = environment;
  } else {
    opts.entry.environment = undefined;
  }
}

/**
 * Env vars granting containers trust for hack's internal TLS hosts.
 *
 * Replace-semantics vars (SSL_CERT_FILE, CURL_CA_BUNDLE, REQUESTS_CA_BUNDLE,
 * GIT_SSL_CAINFO) may ONLY point at the combined public+local bundle — never
 * at the bare local CA, which would strip public roots from every
 * OpenSSL-based tool in the container (.NET/NuGet, git, python-requests).
 * Without the bundle, only append-semantics trust is set. SSL_CERT_DIR is
 * never set: overriding it discards the image's default hashed cert dir.
 */
export function buildInternalTlsEnvironment(opts: {
  readonly bundleMounted: boolean;
}): Record<string, string> {
  const base: Record<string, string> = {
    NODE_EXTRA_CA_CERTS: INTERNAL_CA_CONTAINER_PATH,
    HACK_LOCAL_CA_CERT: INTERNAL_CA_CONTAINER_PATH,
  };
  if (!opts.bundleMounted) {
    return base;
  }
  return {
    ...base,
    SSL_CERT_FILE: INTERNAL_TRUST_BUNDLE_CONTAINER_PATH,
    CURL_CA_BUNDLE: INTERNAL_TRUST_BUNDLE_CONTAINER_PATH,
    REQUESTS_CA_BUNDLE: INTERNAL_TRUST_BUNDLE_CONTAINER_PATH,
    GIT_SSL_CAINFO: INTERNAL_TRUST_BUNDLE_CONTAINER_PATH,
    HACK_HOST_TRUST_BUNDLE: INTERNAL_TRUST_BUNDLE_CONTAINER_PATH,
  };
}

/** Writes the override into Hack's home (atomically: a concurrent run reads a whole file). */
async function writeInternalComposeOverride(opts: {
  readonly path: string;
  readonly text: string;
}): Promise<string> {
  await ensureDir(dirname(opts.path), 0o700);
  await writeTextFileAtomicIfChanged(opts.path, opts.text, {
    createMode: 0o600,
    tightenExisting: true,
    noFollowTarget: true,
    staging: "sibling",
  });
  return opts.path;
}

export function resolveInternalSettings(
  cfg: Awaited<ReturnType<typeof readProjectConfig>>
): {
  readonly dns: boolean;
  readonly tls: boolean;
  readonly extraHosts: Record<string, string> | null;
} {
  return {
    dns: cfg.internal?.dns ?? true,
    tls: cfg.internal?.tls ?? true,
    extraHosts: cfg.internal?.extraHosts ?? null,
  };
}

async function readComposeServiceNames(
  composeFile: string
): Promise<readonly string[]> {
  const text = await readTextFile(composeFile);
  if (!text) {
    return [];
  }

  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return [];
  }

  if (!isRecord(parsed)) {
    return [];
  }
  const servicesRaw = parsed.services;
  if (!isRecord(servicesRaw)) {
    return [];
  }
  return Object.keys(servicesRaw).sort((a, b) => a.localeCompare(b));
}

type ComposeFileServicesState =
  | "may_have_services"
  | "explicitly_empty"
  | "unverified";

async function classifyComposeFileServicesForOpen(
  composeFile: string
): Promise<ComposeFileServicesState> {
  const text = await readTextFile(composeFile);
  if (!text?.trim()) {
    return "unverified";
  }
  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return "unverified";
  }
  if (!isRecord(parsed)) {
    return "unverified";
  }
  const hasInclude =
    parsed.include !== undefined &&
    !(Array.isArray(parsed.include) && parsed.include.length === 0);
  if (hasInclude) {
    return "may_have_services";
  }
  if (!isRecord(parsed.services)) {
    return "unverified";
  }
  return Object.keys(parsed.services).length === 0
    ? "explicitly_empty"
    : "may_have_services";
}

/**
 * Resolve service metadata used to build `.hack/.internal/compose.override.yml`.
 *
 * DNS override should only be applied to ingress-network services; applying a
 * CoreDNS override to non-ingress services can break external DNS resolution
 * on remote nodes when cross-bridge CoreDNS routing is unavailable.
 */
export async function readComposeServicesForInternalOverride(
  composeFile: string
): Promise<readonly InternalOverrideService[]> {
  const text = await readTextFile(composeFile);
  if (!text) {
    return [];
  }

  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return [];
  }

  if (!isRecord(parsed)) {
    return [];
  }
  const servicesRaw = parsed.services;
  if (!isRecord(servicesRaw)) {
    return [];
  }

  const out: InternalOverrideService[] = [];
  const names = Object.keys(servicesRaw).sort((a, b) => a.localeCompare(b));
  for (const name of names) {
    const definition = servicesRaw[name];
    const networks = parseComposeServiceNetworkNames(definition);
    out.push({
      name,
      enableInternalDns: networks.includes(DEFAULT_INGRESS_NETWORK),
      environmentKeys: composeServiceEnvironmentKeys(definition),
    });
  }
  return out;
}

function parseComposeServiceNetworkNames(value: unknown): readonly string[] {
  if (!isRecord(value)) {
    return [];
  }

  const networks = value.networks;
  if (Array.isArray(networks)) {
    const out: string[] = [];
    for (const entry of networks) {
      const names = parseComposeNetworkEntry(entry);
      for (const name of names) {
        out.push(name);
      }
    }
    return out;
  }

  if (!isRecord(networks)) {
    return [];
  }

  return Object.keys(networks)
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

function parseComposeNetworkEntry(value: unknown): readonly string[] {
  if (typeof value === "string") {
    const trimmed = value.trim();
    return trimmed.length > 0 ? [trimmed] : [];
  }
  if (!isRecord(value)) {
    return [];
  }
  return Object.keys(value)
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

async function readComposeCaddyHosts(
  composeFile: string
): Promise<readonly string[]> {
  const text = await readTextFile(composeFile);
  if (!text) {
    return [];
  }

  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return [];
  }

  if (!isRecord(parsed)) {
    return [];
  }
  const servicesRaw = parsed.services;
  if (!isRecord(servicesRaw)) {
    return [];
  }

  const hosts = new Set<string>();
  for (const serviceRaw of Object.values(servicesRaw)) {
    if (!isRecord(serviceRaw)) {
      continue;
    }
    const labels = normalizeLabels(serviceRaw.labels);
    if (!labels) {
      continue;
    }
    const caddyRaw = labels.caddy;
    if (typeof caddyRaw !== "string") {
      continue;
    }
    for (const host of extractCaddyHosts(caddyRaw)) {
      hosts.add(host);
    }
  }

  return Array.from(hosts).sort((a, b) => a.localeCompare(b));
}

function extractCaddyHosts(value: string): readonly string[] {
  const out: string[] = [];
  for (const part of value.split(",")) {
    let host = part.trim();
    if (!host) {
      continue;
    }

    if (host.startsWith("http://")) {
      host = host.slice("http://".length);
    }
    if (host.startsWith("https://")) {
      host = host.slice("https://".length);
    }
    const slashIdx = host.indexOf("/");
    if (slashIdx !== -1) {
      host = host.slice(0, slashIdx);
    }
    if (host.length === 0) {
      continue;
    }
    if (
      host.includes("*") ||
      host.includes("{") ||
      host.includes("}") ||
      host.includes("$")
    ) {
      continue;
    }
    if (host.includes(":")) {
      continue;
    }

    out.push(host);
  }
  return out;
}

function buildExtraHostsMap(opts: {
  readonly hosts: readonly string[];
  readonly ip: string;
}): Record<string, string> {
  const out: Record<string, string> = {};
  for (const host of opts.hosts) {
    out[host] = opts.ip;
  }
  return out;
}

const globalIngressReads = new Map<
  "recorded" | "fresh",
  Promise<IngressAddressResult>
>();

/**
 * The global CoreDNS and Caddy addresses, once per process and mode (see
 * resolveIngressAddresses): `recorded` costs no Docker call when Hack has a
 * record, `fresh` one `docker inspect`. A fresh read this process also
 * answers `recorded`. No docker CLI means no answer, not a spawn failure:
 * `up` reports the missing engine itself (HACK-2356).
 */
async function resolveGlobalIngressAddresses(
  mode: "recorded" | "fresh"
): Promise<IngressAddressResult> {
  const cached =
    globalIngressReads.get("fresh") ?? globalIngressReads.get(mode);
  if (cached) {
    return await cached;
  }
  const read = resolveIngressAddresses(
    defaultIngressAddressDeps(resolveGlobalHackDir()),
    mode
  );
  globalIngressReads.set(mode, read);
  return await read;
}

async function resolveCoreDnsServer(): Promise<string | null> {
  return (await resolveGlobalIngressAddresses("fresh")).coreDns;
}

/** The one source path adoption accepts for the CA mount (HACK-2982). */
function resolveCaddyLocalCaPath(): Promise<string | null> {
  return findHackLocalCaCertPath();
}

async function resolveBranchDevHost(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
}): Promise<string> {
  const devHost = await readProjectDevHost(opts.project);
  if (devHost) {
    return devHost;
  }
  throw new Error(
    `Missing dev_host in ${opts.project.configFile} (or ${PROJECT_CONFIG_LEGACY_FILENAME}). Run: hack init`
  );
}

export function resolveBranchAliasHost(opts: {
  readonly devHost: string;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
}): string | null {
  return resolveProjectOauthAliasHost({
    devHost: opts.devHost,
    oauth: opts.cfg.oauth,
  });
}

async function recordBranchUsageIfNeeded(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string | null;
  /** The name the slug came from; only up/restart pass it (HACK-2281). */
  readonly name?: string | null;
}): Promise<void> {
  if (!opts.branch) {
    return;
  }
  // Usage is machine-local state; never write the tracked hack.branches.json.
  const res = await recordBranchUsage({
    projectDir: opts.project.projectDir,
    branch: opts.branch,
    name: opts.name,
  });
  if (res.error) {
    logger.warn({
      message: `Failed to update ${res.path}: ${res.error}`,
    });
  }
}

async function touchProjectRegistration(
  project: Awaited<ReturnType<typeof requireProjectContext>>
): Promise<void> {
  const outcome = await upsertProjectRegistration({ project });
  if (outcome.status === "conflict") {
    logger.warn({
      message: [
        `Project name conflict: "${outcome.conflictName}" is already registered at ${outcome.existing.repoRoot}`,
        `Incoming project dir: ${outcome.incoming.projectDir}`,
        "Tip: rename one project (hack.config.json name) to keep names unique.",
      ].join("\n"),
    });
  }
}

function validateInitProjectSlug(
  value: string | undefined
): string | undefined {
  const v = value?.trim();
  if (!v) {
    return "Required";
  }
  const s = sanitizeProjectSlug(v);
  if (s.length === 0) {
    return "Invalid";
  }
  return undefined;
}

/**
 * Terminal seams for interactive `hack init`: the TTY check and every prompt
 * the interactive path asks. Production uses {@link CLACK_INIT_IO}; tests
 * inject scripted answers so the path, including the `--with` handoff, runs
 * without a terminal.
 */
export type InitInteractiveIo = {
  readonly canPrompt: () => boolean;
  readonly text: (opts: {
    readonly message: string;
    readonly initialValue: string;
    readonly validate: (value: string | undefined) => string | undefined;
  }) => Promise<string | symbol>;
  readonly confirm: (opts: {
    readonly message: string;
    readonly initialValue: boolean;
  }) => Promise<boolean | symbol>;
  /**
   * Service wizard that renders `.hack/docker-compose.yml`, or the
   * native-format `.hack/hack.config.json` when `input.format` is `native`:
   * the discovered wizard when `useDiscovery`, otherwise the manual one.
   */
  readonly composeWizard: (opts: {
    readonly useDiscovery: boolean;
    readonly input: ComposeWizardInput;
  }) => Promise<string>;
  /** Coding-agent step prompts; omitted means the clack prompts. */
  readonly agentPrompts?: InitAgentIntegrationPrompts;
};

const CLACK_INIT_IO: InitInteractiveIo = {
  canPrompt,
  text: (opts) => text({ ...opts }),
  confirm: (opts) => confirm({ ...opts }),
  composeWizard: ({ useDiscovery, input }) =>
    useDiscovery ? buildDiscoveredCompose(input) : buildManualCompose(input),
};

async function promptInitProjectSlug(opts: {
  readonly io: InitInteractiveIo;
  readonly repoRoot: string;
  readonly nameOption: string | undefined;
}): Promise<string | null> {
  const defaultSlug = defaultProjectSlugFromPath(opts.repoRoot);
  const initialSlug = sanitizeProjectSlug(opts.nameOption ?? defaultSlug);
  const name = await opts.io.text({
    message: "Project name (slug):",
    initialValue: initialSlug,
    validate: validateInitProjectSlug,
  });
  if (isCancel(name)) {
    return null;
  }
  return sanitizeProjectSlug(name);
}

async function ensureInitProjectSlugUnique(opts: {
  readonly repoRoot: string;
  readonly slug: string;
}): Promise<void> {
  const registry = await readProjectsRegistry();
  const existing = registry.projects.find((p) => p.name === opts.slug) ?? null;
  if (!existing) {
    return;
  }

  const expectedProjectDir = resolve(opts.repoRoot, HACK_PROJECT_DIR_PRIMARY);
  const isSame = existing.projectDir === expectedProjectDir;
  if (isSame) {
    return;
  }

  const stillExists = await pathExists(existing.projectDir);
  if (!stillExists) {
    return;
  }

  throw new Error(
    [
      `Project name "${opts.slug}" is already registered.`,
      `Existing: ${existing.repoRoot}`,
      `This repo: ${opts.repoRoot}`,
      "Tip: choose a different name (or rename the other project).",
    ].join("\n")
  );
}

function validateInitDevHost(value: string | undefined): string | undefined {
  const v = value?.trim();
  if (!v) {
    return "Required";
  }
  if (v.includes(" ")) {
    return "No spaces";
  }
  if (v.includes("://")) {
    return "Host only (no scheme)";
  }
  if (v.includes("/")) {
    return "Host only (no path)";
  }
  if (v.includes(":")) {
    return "Host only (no port)";
  }
  return undefined;
}

async function promptInitDevHost(opts: {
  readonly io: InitInteractiveIo;
  readonly slug: string;
  readonly devHostOption: string | undefined;
  readonly defaultDomain: string;
}): Promise<string | null> {
  const defaultHost = `${opts.slug}.${opts.defaultDomain}`;
  const initialHost = (opts.devHostOption ?? defaultHost).trim();
  const devHost = await opts.io.text({
    message: "DEV_HOST:",
    initialValue: initialHost,
    validate: validateInitDevHost,
  });
  if (isCancel(devHost)) {
    return null;
  }
  return devHost.trim();
}

function validateInitOauthTld(value: string | undefined): string | undefined {
  const v = value?.trim().toLowerCase();
  if (!v) {
    return "Required";
  }
  if (!parseOauthTld(v)) {
    return "Invalid TLD label";
  }
  return undefined;
}

async function promptInitOauthSettings(opts: {
  readonly io: InitInteractiveIo;
  readonly oauthEnabledDefault: boolean;
  readonly oauthTldOption: string | undefined;
}): Promise<{ readonly enabled: boolean; readonly tld: string } | null> {
  const enableOauthHost = await opts.io.confirm({
    message: `Enable OAuth-safe alias host (https://<project>.${DEFAULT_PROJECT_TLD}.${DEFAULT_OAUTH_ALIAS_TLD})?`,
    initialValue: opts.oauthEnabledDefault,
  });
  if (isCancel(enableOauthHost)) {
    return null;
  }

  if (!enableOauthHost) {
    return { enabled: false, tld: DEFAULT_OAUTH_ALIAS_TLD };
  }

  const oauthTld = await opts.io.text({
    message: "OAuth alias TLD (optional):",
    initialValue: opts.oauthTldOption ?? DEFAULT_OAUTH_ALIAS_TLD,
    validate: validateInitOauthTld,
  });
  if (isCancel(oauthTld)) {
    return null;
  }

  return { enabled: true, tld: String(oauthTld) };
}

function renderInitDiscoveryNote(opts: {
  readonly discovery: Awaited<ReturnType<typeof discoverRepo>>;
}): string {
  const monorepoLine = opts.discovery.isMonorepo
    ? "Monorepo detected."
    : "Single-package repo detected.";
  const signalsLine =
    opts.discovery.signals.length > 0
      ? `Signals: ${opts.discovery.signals.join(", ")}`
      : "Signals: none";

  return [
    `Detected ${opts.discovery.packages.length} package(s) and ${opts.discovery.candidates.length} dev-like script(s).`,
    monorepoLine,
    signalsLine,
  ].join("\n");
}

async function promptInitUseDiscovery(opts: {
  readonly io: InitInteractiveIo;
  readonly canDiscover: boolean;
  readonly forceManual: boolean;
}): Promise<boolean | null> {
  if (opts.forceManual || !opts.canDiscover) {
    return false;
  }

  const useDiscovery = await opts.io.confirm({
    message: "Auto-discover dev scripts and generate services?",
    initialValue: true,
  });
  if (isCancel(useDiscovery)) {
    return null;
  }
  return useDiscovery;
}

/**
 * `hack init` step for the committed `.hack/.gitignore`. Interactive init
 * reaches an existing file when the user confirms overwriting the scaffold;
 * a read-only one that lacks the managed block is left unchanged (see
 * `ensureHackDirGitignore`) and reported with the same fixed warning that
 * `hack doctor` and the machine-local env writes print, instead of silently.
 * Init still succeeds: the scaffold does not depend on the file.
 */
async function ensureInitHackDirGitignore(opts: {
  readonly hackDir: string;
}): Promise<void> {
  const result = await ensureHackDirGitignore({ projectDir: opts.hackDir });
  if (result.readOnly) {
    logger.warn({ message: HACK_DIR_GITIGNORE_READ_ONLY_WARNING });
  }
}

async function ensureInitHackDir(opts: {
  readonly io: InitInteractiveIo;
  readonly hackDir: string;
}): Promise<"proceed" | "skip" | null> {
  await assertLegacyProjectInputFamily({ projectRoot: dirname(opts.hackDir) });
  if (await pathExists(opts.hackDir)) {
    const ok = await opts.io.confirm({
      message: `${HACK_PROJECT_DIR_PRIMARY}/ already exists. Overwrite scaffold files?`,
      initialValue: false,
    });
    if (isCancel(ok)) {
      return null;
    }
    await assertLegacyProjectInputFamily({
      projectRoot: dirname(opts.hackDir),
    });
    if (!ok) {
      return "skip";
    }
    return "proceed";
  }

  return "proceed";
}

/**
 * `hack init`. `io` is the interactive path's terminal seam; the command
 * handler omits it and gets the real TTY check and clack prompts.
 */
export async function handleInit({
  ctx,
  args,
  io = CLACK_INIT_IO,
}: {
  readonly ctx: CliContext;
  readonly args: InitArgs;
  readonly io?: InitInteractiveIo;
}): Promise<number> {
  const withValue = resolveInitWithOption({ withRaw: args.options.with });
  const format = resolveInitScaffoldFormat({
    compose: args.options.compose === true,
    native: args.options.native === true,
    withValue,
  });
  const startDir = resolveStartDir(ctx, args.options.path);
  await assertInitProjectDiscovery({ startDir, format });

  if (args.options.auto) {
    return await handleInitAuto({ ctx, args, withValue, format });
  }

  const repoRoot = await findRepoRootForInit(startDir);
  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  const backend = resolveInitComposeBackend();
  if (format === "native") {
    await checkNativeInitPreconditions({ repoRoot });
  }

  if (!io.canPrompt()) {
    requireInteractive({
      what: "hack init asks for project name, dev host, and discovery choices",
      hint: "Use `hack init --auto` (optionally with --name, --dev-host, --oauth, --oauth-tld, --manual) for scripted setup.",
    });
  }

  const slug = await promptInitProjectSlug({
    io,
    repoRoot,
    nameOption: args.options.name,
  });
  if (!slug) {
    return 1;
  }

  await ensureInitProjectSlugUnique({ repoRoot, slug });

  const devHost = await promptInitDevHost({
    io,
    slug,
    devHostOption: args.options.devHost,
    defaultDomain: args.options.devHost
      ? DEFAULT_NEW_PROJECT_TLD
      : await resolveDefaultDomain(),
  });
  if (!devHost) {
    return 1;
  }

  const oauth = await promptInitOauthSettings({
    io,
    oauthEnabledDefault:
      args.options.oauth === true || Boolean(args.options.oauthTld),
    oauthTldOption: args.options.oauthTld,
  });
  if (!oauth) {
    return 1;
  }

  const discovery = await discoverRepo(repoRoot);
  const canDiscover = discovery.candidates.length > 0;

  const forceManual = args.options.manual || args.options.noDiscovery;

  if (canDiscover && !forceManual) {
    note(renderInitDiscoveryNote({ discovery }), "Discovery");
  }

  const useDiscovery = await promptInitUseDiscovery({
    io,
    canDiscover,
    forceManual,
  });
  if (useDiscovery === null) {
    return 1;
  }

  const hackDir = resolve(repoRoot, HACK_PROJECT_DIR_PRIMARY);
  const composeFile = resolve(hackDir, PROJECT_COMPOSE_FILENAME);
  const configFile = resolve(hackDir, PROJECT_CONFIG_FILENAME);

  const hackDirAction = await ensureInitHackDir({ io, hackDir });
  if (!hackDirAction) {
    return 1;
  }
  if (hackDirAction === "skip") {
    if (withValue) {
      logger.info({
        message:
          ".hack/ already exists — handing off the onboarding prompt for the existing setup.",
      });
      await runInitOnboardingHandoff({
        repoRoot,
        withValue,
        scaffold: "existing",
        interactive: io.canPrompt(),
      });
    }
    return 0;
  }

  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  const compose = await io.composeWizard({
    useDiscovery,
    input: {
      repoRoot,
      devHost,
      projectSlug: slug,
      candidates: discovery.candidates,
      oauth: { enabled: oauth.enabled, tld: oauth.tld },
      backend,
      format,
    },
  });
  if (format === "native") {
    return await finishNativeInit({
      repoRoot,
      hackDir,
      configFile,
      config: compose,
      slug,
      devHost,
      oauth: { enabled: oauth.enabled, tld: oauth.tld },
      backend,
      report: "note",
      placeholder: false,
    });
  }
  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  await ensureDir(hackDir, 0o755);

  // Committed, hack-owned ignore file for machine-local generated files
  // (.internal/, .branch/, .env, env state, env-local overrides).
  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  await ensureInitHackDirGitignore({ hackDir });

  await writeInitScaffoldFile({
    repoRoot,
    file: configFile,
    content: renderProjectConfigJson({
      name: slug,
      devHost,
      oauth: { enabled: oauth.enabled, tld: oauth.tld },
    }),
  });
  await writeInitScaffoldFile({
    repoRoot,
    file: composeFile,
    content: compose,
  });

  await writeInitScaffoldFile({
    repoRoot,
    file: resolve(hackDir, "README.md"),
    content: renderHackFolderReadme({
      devHost,
      oauth: { enabled: oauth.enabled, tld: oauth.tld },
    }),
  });

  await writeInitScaffoldFile({
    repoRoot,
    file: resolve(hackDir, PROJECT_ENV_CONFIG_DEFAULT_FILENAME),
    content: renderProjectEnvConfigYaml(),
  });

  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  const registration = await upsertProjectRegistration({
    project: {
      projectRoot: repoRoot,
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      projectDir: hackDir,
      composeFile,
      envFile: resolve(hackDir, PROJECT_ENV_FILENAME),
      configFile,
    },
  });
  if (registration.status === "conflict") {
    throw new Error(
      [
        `Project name conflict: "${registration.conflictName}" is already registered at ${registration.existing.repoRoot}`,
        `Incoming project dir: ${registration.incoming.projectDir}`,
        "Tip: choose a different name in 'hack init'.",
      ].join("\n")
    );
  }

  await runInitAgentIntegrations({
    repoRoot,
    interactive: io.canPrompt(),
    guard: assertLegacyProjectInputFamily,
    ...(io.agentPrompts ? { prompts: io.agentPrompts } : {}),
  });

  const next = initNextSteps({ backend, devHost });
  note(
    [
      `Wrote: ${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_COMPOSE_FILENAME}`,
      `Wrote: ${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_CONFIG_FILENAME}`,
      `Wrote: ${HACK_PROJECT_DIR_PRIMARY}/README.md`,
      `Wrote: ${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_ENV_CONFIG_DEFAULT_FILENAME}`,
      "",
      "Next:",
      ...next.commands.map((command) => `  ${command}`),
      "",
      next.routing,
    ].join("\n"),
    "Initialized"
  );

  if (withValue) {
    await runInitOnboardingHandoff({
      repoRoot,
      withValue,
      scaffold: "created",
      interactive: io.canPrompt(),
    });
  }

  return 0;
}

async function handleInitAuto({
  ctx,
  args,
  withValue,
  format,
}: {
  readonly ctx: CliContext;
  readonly args: InitArgs;
  readonly withValue: OnboardingWith | null;
  readonly format: InitScaffoldFormat;
}): Promise<number> {
  const startDir = resolveStartDir(ctx, args.options.path);
  const repoRoot = await findRepoRootForInit(startDir);
  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  const backend = resolveInitComposeBackend();
  if (format === "native") {
    await checkNativeInitPreconditions({ repoRoot });
  }

  const slug = resolveInitSlug({
    repoRoot,
    nameOpt: args.options.name,
  });

  await ensureUniqueProjectSlug({
    repoRoot,
    slug,
  });

  const devHost = resolveInitDevHost({
    slug,
    devHostOpt: args.options.devHost,
    defaultDomain: args.options.devHost
      ? DEFAULT_NEW_PROJECT_TLD
      : await resolveDefaultDomain(),
  });

  const oauthEnabled =
    args.options.oauth === true || Boolean(args.options.oauthTld);
  const oauth = resolveInitOauth({
    enabled: oauthEnabled,
    tldOpt: args.options.oauthTld,
  });

  const discovery = await discoverRepo(repoRoot);
  const canDiscover = discovery.candidates.length > 0;
  const skipDiscovery = args.options.manual || args.options.noDiscovery;
  const useDiscovery = canDiscover && !skipDiscovery;

  const hackDir = resolve(repoRoot, HACK_PROJECT_DIR_PRIMARY);
  const composeFile = resolve(hackDir, PROJECT_COMPOSE_FILENAME);
  const configFile = resolve(hackDir, PROJECT_CONFIG_FILENAME);

  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  if (await pathExists(hackDir)) {
    if (withValue) {
      logger.info({
        message: `${HACK_PROJECT_DIR_PRIMARY}/ already exists — skipping init and handing off the onboarding prompt for the existing setup.`,
      });
      await runInitOnboardingHandoff({
        repoRoot,
        withValue,
        scaffold: "existing",
      });
      return 0;
    }
    throw initProjectExistsError({
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      nextCommand: initNextSteps({ backend, devHost }).autoCommand,
    });
  }

  const compose = useDiscovery
    ? await buildDiscoveredComposeAuto({
        repoRoot,
        devHost,
        projectSlug: slug,
        candidates: discovery.candidates,
        oauth,
        backend,
        format,
      })
    : await buildManualComposeAuto({
        repoRoot,
        devHost,
        projectSlug: slug,
        oauth,
        backend,
        format,
      });
  if (format === "native") {
    return await finishNativeInit({
      repoRoot,
      hackDir,
      configFile,
      config: compose,
      slug,
      devHost,
      oauth: { enabled: oauth.enabled, tld: oauth.tld },
      backend,
      report: "log",
      // Same rule as the Compose path below: discovery ran and found nothing.
      placeholder: !(useDiscovery || skipDiscovery),
    });
  }
  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  await ensureDir(hackDir, 0o755);

  // Committed, hack-owned ignore file for machine-local generated files
  // (.internal/, .branch/, .env, env state, env-local overrides).
  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  await ensureInitHackDirGitignore({ hackDir });

  await writeInitScaffoldFile({
    repoRoot,
    file: configFile,
    content: renderProjectConfigJson({
      name: slug,
      devHost,
      oauth: { enabled: oauth.enabled, tld: oauth.tld },
    }),
  });
  await writeInitScaffoldFile({
    repoRoot,
    file: composeFile,
    content: compose,
  });

  await writeInitScaffoldFile({
    repoRoot,
    file: resolve(hackDir, "README.md"),
    content: renderHackFolderReadme({
      devHost,
      oauth: { enabled: oauth.enabled, tld: oauth.tld },
    }),
  });

  await writeInitScaffoldFile({
    repoRoot,
    file: resolve(hackDir, PROJECT_ENV_CONFIG_DEFAULT_FILENAME),
    content: renderProjectEnvConfigYaml(),
  });

  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  const registration = await upsertProjectRegistration({
    project: {
      projectRoot: repoRoot,
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      projectDir: hackDir,
      composeFile,
      envFile: resolve(hackDir, PROJECT_ENV_FILENAME),
      configFile,
    },
  });
  if (registration.status === "conflict") {
    throw new Error(
      [
        `Project name conflict: "${registration.conflictName}" is already registered at ${registration.existing.repoRoot}`,
        `Incoming project dir: ${registration.incoming.projectDir}`,
        "Tip: choose a different name in 'hack init'.",
      ].join("\n")
    );
  }

  logger.success({
    message: `Initialized ${HACK_PROJECT_DIR_PRIMARY}/ for ${slug}`,
  });
  const next = initNextSteps({ backend, devHost });
  // Discovery ran and found nothing: the scaffold is a placeholder that only
  // starts if the project happens to have a Bun "dev" script. Say so instead
  // of sending the user straight to `up`. An explicit --manual or
  // --no-discovery asked for the minimal scaffold and keeps its output.
  const placeholder = !(useDiscovery || skipDiscovery);
  if (placeholder) {
    logger.warn({ message: initPlaceholderNotice() });
  }
  logger.info({
    message: placeholder
      ? `Next: edit ${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_COMPOSE_FILENAME}, then ${next.autoCommand}`
      : `Next: ${next.autoCommand}`,
  });
  logger.info({
    message: next.routing,
  });

  if (withValue) {
    await runInitOnboardingHandoff({
      repoRoot,
      withValue,
      scaffold: "created",
    });
  }

  return 0;
}

/**
 * Which project file `hack init` writes. Native format is the default (and
 * `--native` stays a no-op alias); `--compose` selects the legacy Compose
 * layout. `--with` hands off to an onboarding prompt that covers the Compose
 * format only, so it requires `--compose`.
 */
function resolveInitScaffoldFormat(opts: {
  readonly compose: boolean;
  readonly native: boolean;
  readonly withValue: OnboardingWith | null;
}): InitScaffoldFormat {
  if (opts.compose && opts.native) {
    throw new CliUsageError("--compose and --native cannot be combined.");
  }
  if (opts.compose) {
    return "compose";
  }
  if (opts.withValue) {
    throw new CliUsageError(
      "--with requires --compose: hack init writes the native format by default, and the onboarding prompt covers the Compose format only."
    );
  }
  return "native";
}

/**
 * The first check of `hack init`. Re-running native `hack init` in a
 * native-format project gets its own refusal; `--compose` (and every other
 * shape) gets the legacy-format guard.
 */
async function assertInitProjectDiscovery(opts: {
  readonly startDir: string;
  readonly format: InitScaffoldFormat;
}): Promise<void> {
  if (opts.format === "native") {
    await assertNativeInitNotAlreadyNative({ startDir: opts.startDir });
  }
  await assertLegacyProjectDiscovery({ startDir: opts.startDir });
}

/**
 * Native `hack init` checks before any prompt or write: the target holds no
 * project yet, and no existing Compose file uses a field the native format
 * cannot express. A Compose file that could not be read is named, not passed
 * silently.
 */
async function checkNativeInitPreconditions(opts: {
  readonly repoRoot: string;
}): Promise<void> {
  const { unreadable } = await assertNativeInitPreconditions({
    repoRoot: opts.repoRoot,
    hackDir: resolve(opts.repoRoot, HACK_PROJECT_DIR_PRIMARY),
  });
  for (const file of unreadable) {
    logger.warn({ message: nativeInitUncheckedComposeNotice(file) });
  }
}

/**
 * Writes and registers the native-format `hack init` scaffold, then prints the
 * result: a note for interactive init, log lines for `--auto`.
 *
 * `config` is checked with the config compiler before anything is written.
 * The project file is written last: once it exists the root is a
 * native-format project, and the legacy guard the scaffold writers run
 * refuses it. Registration then uses the native guard instead.
 */
async function finishNativeInit(opts: {
  readonly repoRoot: string;
  readonly hackDir: string;
  readonly configFile: string;
  readonly config: string;
  readonly slug: string;
  readonly devHost: string;
  readonly oauth: { readonly enabled: boolean; readonly tld: string };
  readonly backend: InitComposeBackend;
  readonly report: "note" | "log";
  readonly placeholder: boolean;
}): Promise<number> {
  const { repoRoot, hackDir, configFile } = opts;
  const routed = nativeInitConfigIsRouted(opts.config);
  await assertNativeInitConfigAccepted({ config: opts.config });
  await assertNativeInitTargetEmpty({ repoRoot, hackDir });
  await ensureDir(hackDir, 0o755);
  await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
  await ensureInitHackDirGitignore({ hackDir });
  await writeInitScaffoldFile({
    repoRoot,
    file: resolve(hackDir, "README.md"),
    content: renderNativeHackFolderReadme({
      devHost: opts.devHost,
      routed,
      backend: opts.backend,
      oauthAliasHost: resolveProjectOauthAliasHost({
        devHost: opts.devHost,
        oauth: {
          enabled: opts.oauth.enabled,
          tld: opts.oauth.enabled
            ? normalizeOauthTld(opts.oauth.tld)
            : undefined,
        },
      }),
    }),
  });
  await writeInitScaffoldFile({
    repoRoot,
    file: resolve(hackDir, PROJECT_ENV_CONFIG_DEFAULT_FILENAME),
    content: renderProjectEnvConfigYaml(),
  });
  await writeInitScaffoldFile({
    repoRoot,
    file: configFile,
    content: opts.config,
  });

  const registration = await upsertProjectRegistration({
    project: {
      projectRoot: repoRoot,
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      projectDir: hackDir,
      // A native-format project has no Compose file; the registry stores
      // neither this path nor the env file path.
      composeFile: resolve(hackDir, PROJECT_COMPOSE_FILENAME),
      envFile: resolve(hackDir, PROJECT_ENV_FILENAME),
      configFile,
    },
    inputFamily: "native",
  });
  if (registration.status === "conflict") {
    throw new Error(
      [
        `Project name conflict: "${registration.conflictName}" is already registered at ${registration.existing.repoRoot}`,
        `Incoming project dir: ${registration.incoming.projectDir}`,
        "Tip: choose a different name in 'hack init'.",
      ].join("\n")
    );
  }

  const next = initNativeNextSteps({
    devHost: opts.devHost,
    routed,
    backend: opts.backend,
  });
  const configPath = `${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_CONFIG_FILENAME}`;
  if (opts.report === "note") {
    note(
      [
        `Wrote: ${configPath} (native format)`,
        `Wrote: ${HACK_PROJECT_DIR_PRIMARY}/README.md`,
        `Wrote: ${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_ENV_CONFIG_DEFAULT_FILENAME}`,
        "",
        "Next:",
        ...next.commands.map((command) => `  ${command}`),
        "",
        next.routing,
      ].join("\n"),
      "Initialized"
    );
  } else {
    logger.success({
      message: `Initialized ${HACK_PROJECT_DIR_PRIMARY}/ for ${opts.slug} (native format: ${configPath})`,
    });
    if (opts.placeholder) {
      logger.warn({ message: nativeInitPlaceholderNotice() });
    }
    logger.info({
      message: opts.placeholder
        ? `Next: edit ${configPath}, then ${next.autoCommand}`
        : `Next: ${next.autoCommand}`,
    });
    logger.info({ message: next.routing });
  }
  return 0;
}

/** What a placeholder scaffold is and what to change, in one sentence. */
export function initPlaceholderNotice(): string {
  return `No runnable service was found in this repository, so ${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_COMPOSE_FILENAME} has a placeholder service "app" (a Bun image running "bun run dev"). Set its image and command to how this project starts before hack up; hack init --compose --with claude or --with codex hands that to an agent.`;
}

async function writeInitScaffoldFile(opts: {
  readonly repoRoot: string;
  readonly file: string;
  readonly content: string;
}): Promise<void> {
  await assertLegacyProjectInputFamily({ projectRoot: opts.repoRoot });
  if (basename(opts.file) === PROJECT_ENV_CONFIG_DEFAULT_FILENAME) {
    await writeTextFileAtomicIfChanged(opts.file, opts.content, {
      createMode: 0o644,
      validatePath: async (path) =>
        await assertProjectEnvLayerPath({ projectRoot: opts.repoRoot, path }),
    });
    return;
  }
  await writeTextFileIfChanged(opts.file, opts.content, 0o644);
}

/**
 * Validate the raw `--with` init option.
 *
 * @throws CliUsageError when the value is not `claude`, `codex`, or `both`.
 */
function resolveInitWithOption(opts: {
  readonly withRaw: string | undefined;
}): OnboardingWith | null {
  if (opts.withRaw === undefined) {
    return null;
  }
  const parsed = parseOnboardingWith({ value: opts.withRaw });
  if (!parsed) {
    throw new CliUsageError(
      `Invalid --with "${opts.withRaw}". Choose one agent: claude or codex.`
    );
  }
  return parsed;
}

/**
 * Hand the onboarding prompt to the requested agent CLI(s) after init.
 *
 * The prompt comes from the shared onboarding builder, which inventories the
 * repo and reads mode, project name and dev host from the `.hack/` config, so
 * the core matches `hack agent onboard`, `hack agent init` and the `hack-init`
 * MCP prompt for the same repo. `scaffold` only selects the handoff framing.
 *
 * Never spawns on non-interactive runs (`--no-interactive`,
 * `HACK_NO_INTERACTIVE`, or no TTY) — the prompt is printed for copy-paste
 * instead. Init success is never rolled back by handoff problems.
 *
 * @param opts.interactive - Defaults to the real TTY check; interactive init
 *   passes its injected {@link InitInteractiveIo.canPrompt} result.
 */
async function runInitOnboardingHandoff(opts: {
  readonly repoRoot: string;
  readonly withValue: OnboardingWith;
  readonly scaffold: "created" | "existing";
  readonly interactive?: boolean;
}): Promise<void> {
  await assertLegacyProjectInputFamily({ projectRoot: opts.repoRoot });
  const prompt = await buildOnboardingPrompt({
    startDir: opts.repoRoot,
    entryPoint: { kind: "init-with", scaffold: opts.scaffold },
  });

  await runOnboardingHandoff({
    prompt,
    withValue: opts.withValue,
    interactive: opts.interactive ?? canPrompt(),
  });
}

function resolveInitSlug(opts: {
  readonly repoRoot: string;
  readonly nameOpt?: string;
}): string {
  const fallback = defaultProjectSlugFromPath(opts.repoRoot);
  const raw = (opts.nameOpt ?? fallback).trim();
  if (!raw) {
    return fallback;
  }
  return sanitizeProjectSlug(raw);
}

async function ensureUniqueProjectSlug(opts: {
  readonly repoRoot: string;
  readonly slug: string;
}): Promise<void> {
  const registry = await readProjectsRegistry();
  const existing = registry.projects.find((p) => p.name === opts.slug) ?? null;
  if (!existing) {
    return;
  }

  const expectedProjectDir = resolve(opts.repoRoot, HACK_PROJECT_DIR_PRIMARY);
  const isSame = existing.projectDir === expectedProjectDir;
  const stillExists = await pathExists(existing.projectDir);
  if (!isSame && stillExists) {
    throw new Error(
      [
        `Project name "${opts.slug}" is already registered.`,
        `Existing: ${existing.repoRoot}`,
        `This repo: ${opts.repoRoot}`,
        "Tip: choose a different name (or rename the other project).",
      ].join("\n")
    );
  }
}

function resolveInitDevHost(opts: {
  readonly slug: string;
  readonly devHostOpt?: string;
  readonly defaultDomain: string;
}): string {
  const fallback = `${opts.slug}.${opts.defaultDomain}`;
  const raw = (opts.devHostOpt ?? fallback).trim();
  const error = validateDevHost({ value: raw });
  if (error) {
    throw new Error(`Invalid --dev-host: ${error}`);
  }
  return raw;
}

function resolveInitOauth(opts: {
  readonly enabled: boolean;
  readonly tldOpt?: string;
}): { readonly enabled: boolean; readonly tld: string } {
  const raw = (opts.tldOpt ?? DEFAULT_OAUTH_ALIAS_TLD).trim().toLowerCase();
  const error = validateOauthTld({ value: raw });
  if (error) {
    throw new Error(`Invalid --oauth-tld: ${error}`);
  }
  return { enabled: opts.enabled, tld: raw };
}

function validateDevHost(opts: { readonly value: string }): string | null {
  if (!opts.value) {
    return "Required";
  }
  if (opts.value.includes(" ")) {
    return "No spaces";
  }
  if (opts.value.includes("://")) {
    return "Host only (no scheme)";
  }
  if (opts.value.includes("/")) {
    return "Host only (no path)";
  }
  if (opts.value.includes(":")) {
    return "Host only (no port)";
  }
  return null;
}

function validateOauthTld(opts: { readonly value: string }): string | null {
  if (!opts.value) {
    return "Required";
  }
  if (!parseOauthTld(opts.value)) {
    return "Invalid TLD label";
  }
  return null;
}

// Exported for direct unit-testing of the auto (non-interactive) discovery
// + validation pipeline without going through the CLI prompt flow.
export interface ComposeWizardInput {
  readonly repoRoot: string;
  readonly devHost: string;
  readonly projectSlug: string;
  readonly candidates: readonly ServiceCandidate[];
  readonly oauth: {
    readonly enabled: boolean;
    readonly tld: string;
  };
  /** Backend the scaffold targets; omitted means `compose`. */
  readonly backend?: InitComposeBackend;
  /** File the wizard renders; omitted means `compose`. */
  readonly format?: InitScaffoldFormat;
}

/** The engine used to scaffold a new project. */
export function resolveInitComposeBackend(
  env?: Readonly<Record<string, string | undefined>>
): InitComposeBackend {
  return env
    ? selectRuntimeEngine({ environment: env.HACK_RUNTIME_BACKEND }).engine
    : activeRuntimeEngine().engine;
}

/**
 * Follow-up commands `hack init` prints, limited to ones the selected backend
 * accepts. Native `up` needs the explicit project-share grant; this follow-up
 * keeps its foreground form. `hack global install` refuses
 * on native, where routes use the optional native HTTPS frontend instead.
 */
export function initNextSteps(opts: {
  readonly backend: InitComposeBackend;
  readonly devHost: string;
  /**
   * Renders a command for the launcher the user ran (default
   * {@link currentLauncherCommand}): `hack` for stable, the `hack-next`
   * launcher for a candidate, so the printed steps run as pasted.
   */
  readonly command?: (args: readonly string[]) => string;
}): {
  readonly commands: readonly string[];
  readonly autoCommand: string;
  readonly routing: string;
} {
  const command = opts.command ?? currentLauncherCommand;
  if (opts.backend === "native") {
    const up = `HACK_NATIVE_SHARED_SOURCE=1 ${command(["up"])}`;
    const open = command(["open"]);
    return {
      commands: [
        `${up}   (foreground; keep it running)`,
        `${open}   (from another terminal)`,
      ],
      autoCommand: `${up} (foreground; keep it running), then ${open} from another terminal`,
      routing: `Routes for ${opts.devHost} need the optional native HTTPS frontend (HACK_NATIVE_CADDY_BINARY, HACK_NATIVE_CADDY_SHA256, HACK_NATIVE_HTTPS_PORT); check one with ${command(["doctor"])} --browser-url https://${opts.devHost}.`,
    };
  }
  return {
    commands: [command(["up"]), command(["open"])],
    autoCommand: `${command(["up", "--detach"])} && ${command(["open"])}`,
    routing: `Check DNS/TLS for ${opts.devHost}; ${command(["global", "install"])} configures managed global domains (needs sudo).`,
  };
}

function normalizeOauthTld(raw: string): string {
  return parseOauthTld(raw) ?? DEFAULT_OAUTH_ALIAS_TLD;
}

function buildCaddyHostLabelValue(opts: {
  readonly primaryHost: string;
  readonly oauth: { readonly enabled: boolean; readonly tld: string };
}): string {
  if (!opts.oauth.enabled) {
    return opts.primaryHost;
  }
  const tld = normalizeOauthTld(opts.oauth.tld);
  const aliasHost = resolveProjectOauthAliasHost({
    devHost: opts.primaryHost,
    oauth: { enabled: true, tld },
  });
  if (!aliasHost) {
    return opts.primaryHost;
  }

  const uniq = new Set<string>();
  const out: string[] = [];
  for (const host of [opts.primaryHost, aliasHost]) {
    if (uniq.has(host)) {
      continue;
    }
    uniq.add(host);
    out.push(host);
  }
  return out.join(", ");
}

function splitYamlInlineComment(rawAfter: string): {
  readonly valueRaw: string;
  readonly commentSuffix: string;
} {
  const commentIdx = rawAfter.indexOf(" #");
  if (commentIdx < 0) {
    return { valueRaw: rawAfter.trimEnd(), commentSuffix: "" };
  }

  return {
    valueRaw: rawAfter.slice(0, commentIdx).trimEnd(),
    commentSuffix: rawAfter.slice(commentIdx),
  };
}

function splitCaddyHosts(value: string): string[] {
  return value
    .split(",")
    .map((h) => h.trim())
    .filter((h) => h.length > 0);
}

function expandCaddyHostsWithOauthAliases(opts: {
  readonly hosts: readonly string[];
  readonly tld: string;
}): string[] {
  const out: string[] = [];
  const seen = new Set<string>();

  for (const host of opts.hosts) {
    if (seen.has(host)) {
      continue;
    }
    seen.add(host);
    out.push(host);
  }

  for (const host of opts.hosts) {
    const alias = resolveProjectOauthAliasHost({
      devHost: host,
      oauth: { enabled: true, tld: opts.tld },
    });
    if (!alias) {
      continue;
    }
    if (seen.has(alias)) {
      continue;
    }
    seen.add(alias);
    out.push(alias);
  }

  return out;
}

function maybePatchCaddyLabelLine(opts: {
  readonly line: string;
  readonly tld: string;
}): { readonly line: string; readonly changed: boolean } | null {
  const caddyMatch = CADDY_LABEL_PATTERN.exec(opts.line);
  if (!caddyMatch) {
    return null;
  }

  const indentStr = caddyMatch[1] ?? "";
  const rawAfter = caddyMatch[2] ?? "";

  const { valueRaw, commentSuffix } = splitYamlInlineComment(rawAfter);
  const valueTrimmed = valueRaw.trim();
  const quoted = parseQuotedValue(valueTrimmed);
  const parts = splitCaddyHosts(quoted.value);
  if (parts.length === 0) {
    return null;
  }

  const nextValue = expandCaddyHostsWithOauthAliases({
    hosts: parts,
    tld: opts.tld,
  }).join(", ");
  if (nextValue === quoted.value) {
    return null;
  }

  const formatted = quoted.quote
    ? `${quoted.quote}${nextValue}${quoted.quote}`
    : nextValue;
  return {
    line: `${indentStr}caddy: ${formatted}${commentSuffix}`,
    changed: true,
  };
}

function patchComposeOauthAliasesInCaddyLabels(opts: {
  readonly yamlText: string;
  readonly tld: string;
}): { readonly text: string; readonly changed: boolean } {
  const lines = opts.yamlText.split("\n");
  let inLabels = false;
  let labelsIndent = 0;
  let changed = false;

  const tld = normalizeOauthTld(opts.tld);

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i] ?? "";
    const trimmed = line.trim();

    // Don't let blank/comment lines end a block.
    if (trimmed.length === 0 || trimmed.startsWith("#")) {
      continue;
    }

    const labelsMatch = LABELS_LINE_PATTERN.exec(line);
    if (labelsMatch) {
      inLabels = true;
      labelsIndent = labelsMatch[1]?.length ?? 0;
      continue;
    }

    if (!inLabels) {
      continue;
    }

    const indent = INDENT_PATTERN.exec(line)?.[1]?.length ?? 0;
    if (indent <= labelsIndent) {
      inLabels = false;
      continue;
    }

    const patched = maybePatchCaddyLabelLine({ line, tld });
    if (patched) {
      changed = true;
      lines[i] = patched.line;
    }
  }

  return { text: lines.join("\n"), changed };
}

async function maybeSyncOauthAliasesInCompose(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
}): Promise<void> {
  const cfg = await readProjectConfig(opts.project);
  if (cfg.parseError) {
    return;
  }
  if (!cfg.oauth?.enabled) {
    return;
  }

  const tld = normalizeOauthTld(cfg.oauth.tld ?? DEFAULT_OAUTH_ALIAS_TLD);

  const yamlText = await readTextFile(opts.project.composeFile);
  if (!yamlText) {
    return;
  }

  const patched = patchComposeOauthAliasesInCaddyLabels({ yamlText, tld });
  if (!patched.changed) {
    return;
  }

  await writeTextFileIfChanged(opts.project.composeFile, patched.text);
  // Not an outside change to the inputs external references were resolved
  // for: see acceptOwnComposeFileRewrite.
  acceptOwnComposeFileRewrite({ before: yamlText, after: patched.text });
}

function unwrapPromptValue<T>(value: T | symbol): T {
  if (isCancel(value)) {
    throw new Error("Canceled");
  }
  return value;
}

const RESERVED_COMPOSE_SERVICE_NAMES = new Set(["db", "redis"]);

function validateComposeServiceName(opts: {
  readonly value: string | undefined;
  readonly defaultName: string;
  readonly usedServiceNames: ReadonlySet<string>;
  readonly reserved?: ReadonlySet<string>;
}): string | undefined {
  const v = opts.value?.trim();
  if (!v) {
    return "Required";
  }
  if (!SLUG_LABEL_PATTERN.test(v)) {
    return "Use lowercase letters, numbers, and '-' only";
  }
  if (opts.reserved?.has(v) === true) {
    return "Reserved name";
  }
  if (opts.usedServiceNames.has(v) && v !== opts.defaultName) {
    return "Duplicate";
  }
  return undefined;
}

function validatePort(value: string | undefined): string | undefined {
  const v = value?.trim();
  if (!v) {
    return "Required";
  }
  const n = Number.parseInt(v, 10);
  if (!Number.isFinite(n) || n <= 0 || n >= 65_536) {
    return "Invalid port";
  }
  return undefined;
}

function validateRequiredText(value: string | undefined): string | undefined {
  const v = value?.trim();
  if (!v) {
    return "Required";
  }
  return undefined;
}

function validateSubdomain(value: string | undefined): string | undefined {
  const v = value?.trim();
  if (!v) {
    return "Required";
  }
  if (v.includes(".")) {
    return "Subdomain only (no dots)";
  }
  if (!SLUG_LABEL_PATTERN.test(v)) {
    return "Invalid subdomain";
  }
  return undefined;
}

async function selectCandidatesForDiscoveredCompose(opts: {
  readonly candidates: readonly ServiceCandidate[];
}): Promise<{
  readonly selectedCandidates: ServiceCandidate[];
  readonly dedupeFindings: readonly InitDiscoveryFinding[];
}> {
  const byId = new Map(opts.candidates.map((c) => [c.id, c] as const));

  // Default-select the deduped set (best script per package, aggregator
  // scripts dropped in favor of the package's own script) so the common
  // case is a single confirm — the user can still add dropped candidates
  // back via the multiselect.
  const dedupe = dedupeCandidates({ candidates: opts.candidates });
  const defaultIds = dedupe.selected.map((c) => c.id);
  const droppedIds = new Set(
    opts.candidates.filter((c) => !defaultIds.includes(c.id)).map((c) => c.id)
  );

  const selectedIds = unwrapPromptValue(
    await autocompleteMultiselect<string>({
      message: "Select dev scripts to include as services:",
      required: true,
      initialValues: defaultIds,
      options: opts.candidates.map((c) => ({
        value: c.id,
        label: formatCandidateLabel(c),
        hint: formatCandidateHint(c),
      })),
    })
  );

  const selectedCandidates: ServiceCandidate[] = [];
  for (const id of selectedIds) {
    const c = byId.get(id);
    if (c) {
      selectedCandidates.push(c);
    }
  }

  if (selectedCandidates.length === 0) {
    throw new Error("No services selected");
  }

  // Only report dedupe findings when the user kept the pruned selection —
  // if they manually re-added every dropped candidate, there's nothing left
  // to warn about.
  const stillDropped = [...droppedIds].some((id) => !selectedIds.includes(id));
  const dedupeFindings = stillDropped ? dedupe.findings : [];

  return { selectedCandidates, dedupeFindings };
}

async function promptDraftForDiscoveredCandidate(opts: {
  readonly candidate: ServiceCandidate;
  readonly usedServiceNames: Set<string>;
}): Promise<AutoComposeDraft> {
  note(
    opts.candidate.scriptCommand,
    `${opts.candidate.packageRelativeDir} (${opts.candidate.scriptName})`
  );

  const defaultName = uniqueName(
    guessServiceName(opts.candidate),
    opts.usedServiceNames
  );
  const defaultRole = guessRole(opts.candidate);

  const role = unwrapPromptValue(
    await select<"http" | "internal">({
      message: `Service role for "${defaultName}":`,
      initialValue: defaultRole,
      options: [
        { value: "http", label: "HTTP (routed via Caddy)" },
        { value: "internal", label: "Internal (not routed via Caddy)" },
      ],
    })
  );

  const name = unwrapPromptValue(
    await text({
      message: "docker compose service name:",
      initialValue: defaultName,
      validate: (value) =>
        validateComposeServiceName({
          value,
          defaultName,
          usedServiceNames: opts.usedServiceNames,
          reserved: RESERVED_COMPOSE_SERVICE_NAMES,
        }),
    })
  );
  opts.usedServiceNames.add(name);

  const inferredPort = inferPortFromScript(opts.candidate.scriptCommand);
  const defaultPort = inferredPort ?? guessDefaultPort(name);

  const portNum =
    role === "http"
      ? Number.parseInt(
          unwrapPromptValue(
            await text({
              message: "Internal HTTP port:",
              initialValue: String(defaultPort),
              validate: validatePort,
            })
          ),
          10
        )
      : undefined;

  const workingDir =
    opts.candidate.packageRelativeDir === "."
      ? "/app"
      : `/app/${opts.candidate.packageRelativeDir}`;

  const suggestedCommand = buildSuggestedCommand({
    candidate: opts.candidate,
    role,
    port: portNum,
  });

  const command = unwrapPromptValue(
    await text({
      message: "Container command:",
      initialValue: suggestedCommand,
      validate: validateRequiredText,
    })
  );

  return {
    name,
    role,
    port: portNum,
    workingDir,
    command,
    candidate: opts.candidate,
  };
}

async function promptHttpSubdomainsForDrafts(opts: {
  readonly drafts: AutoComposeDraft[];
  readonly devHost: string;
  readonly primaryDefaultStrategy?: "prefer-www" | "first";
}): Promise<void> {
  const httpDrafts = opts.drafts.filter((d) => d.role === "http");
  if (httpDrafts.length === 0) {
    return;
  }

  const primaryDefault =
    opts.primaryDefaultStrategy === "first"
      ? httpDrafts[0]?.name
      : (httpDrafts.find((d) => d.name === "www")?.name ?? httpDrafts[0]?.name);
  const primary = unwrapPromptValue(
    await select<string>({
      message: `Which service should be routed at https://${opts.devHost}?`,
      initialValue: primaryDefault,
      options: httpDrafts.map((d) => ({
        value: d.name,
        label: d.name,
      })),
    })
  );

  for (const d of httpDrafts) {
    if (d.name === primary) {
      continue;
    }

    const defaultSub = guessSubdomain(d.name);
    const sub = unwrapPromptValue(
      await text({
        message: `Subdomain for "${d.name}" (https://<sub>.${opts.devHost}):`,
        initialValue: defaultSub,
        validate: validateSubdomain,
      })
    );
    d.subdomain = sub;
  }

  const primaryDraft = httpDrafts.find((d) => d.name === primary);
  if (primaryDraft) {
    primaryDraft.subdomain = "";
  }
}

async function buildDiscoveredCompose(
  input: ComposeWizardInput
): Promise<string> {
  const { selectedCandidates, dedupeFindings } =
    await selectCandidatesForDiscoveredCompose({
      candidates: input.candidates,
    });
  const usedServiceNames = new Set<string>();
  const drafts: AutoComposeDraft[] = [];

  for (const candidate of selectedCandidates) {
    drafts.push(
      await promptDraftForDiscoveredCandidate({
        candidate,
        usedServiceNames,
      })
    );
  }

  await promptHttpSubdomainsForDrafts({
    drafts,
    devHost: input.devHost,
  });

  const findings = [...dedupeFindings];
  await applyRuntimeDetectionToDrafts({
    drafts,
    repoRoot: input.repoRoot,
    findings,
  });
  applyPortCollisionReassignment({ drafts, findings });

  const discoveryForServices = await discoverRepo(input.repoRoot);
  const backingServices = await detectBackingServices({
    repoRoot: input.repoRoot,
    packages: discoveryForServices.packages,
  });
  const existingComposeFiles = await findExistingComposeFiles({
    repoRoot: input.repoRoot,
  });
  findings.push(...buildExistingComposeFindings({ existingComposeFiles }));
  if (input.format === "native") {
    // The Compose scaffold carries these as header comments; JSON has none.
    findings.push(
      ...buildBackingServiceFindings({ detections: backingServices })
    );
  }

  reportInitDiscoveryFindings({ findings });

  return renderInitServicesFile({
    input,
    drafts,
    headerComments: buildDiscoveryHeaderComments({
      detections: backingServices,
      existingComposeFiles,
    }),
  });
}

type AutoComposeDraft = {
  name: string;
  role: "http" | "internal";
  port?: number;
  subdomain?: string;
  workingDir: string;
  command: string;
  image?: string;
  candidate?: ServiceCandidate;
  comments?: string[];
};

/**
 * Runs `detectPackageRuntime` for each draft that carries its source
 * candidate and, for non-JS runtimes, sets the compose TODO-image sentinel
 * plus an explanatory comment instead of silently defaulting to the
 * bun-node image. Mutates `drafts` in place and appends one
 * `unknown-runtime` finding per detected draft.
 */
async function applyRuntimeDetectionToDrafts(opts: {
  readonly drafts: AutoComposeDraft[];
  readonly repoRoot: string;
  readonly findings: InitDiscoveryFinding[];
}): Promise<void> {
  for (const draft of opts.drafts) {
    const candidate = draft.candidate;
    if (!candidate) {
      continue;
    }

    const runtime = await detectPackageRuntime({
      dir:
        candidate.packageRelativeDir === "."
          ? opts.repoRoot
          : resolve(opts.repoRoot, candidate.packageRelativeDir),
      scriptCommand: candidate.scriptCommand,
      repoRoot: opts.repoRoot,
    });
    if (!runtime) {
      continue;
    }

    draft.image = TODO_IMAGE_SENTINEL;
    draft.comments = [
      ...(draft.comments ?? []),
      describeUnknownRuntimeComment({ serviceName: draft.name, runtime }),
    ];
    opts.findings.push({
      kind: "unknown-runtime",
      serviceName: draft.name,
      runtime,
    });
  }
}

/**
 * Detects HTTP drafts sharing a port, reassigns duplicates to the next
 * free port (ascending), and rewrites their command via
 * `buildSuggestedCommand`. Mutates `drafts` in place and appends one
 * `port-reassigned` finding per reassignment.
 */
function applyPortCollisionReassignment(opts: {
  readonly drafts: AutoComposeDraft[];
  readonly findings: InitDiscoveryFinding[];
}): void {
  const collisionDrafts: PortCollisionDraft[] = [];
  for (const draft of opts.drafts) {
    if (!draft.candidate) {
      continue;
    }
    collisionDrafts.push({
      name: draft.name,
      role: draft.role,
      port: draft.port,
      candidate: draft.candidate,
    });
  }

  const { reassignments, findings } = reassignCollidingPorts({
    drafts: collisionDrafts,
  });
  opts.findings.push(...findings);

  for (const draft of opts.drafts) {
    const reassignment = reassignments.get(draft.name);
    if (!reassignment) {
      continue;
    }
    draft.port = reassignment.port;
    draft.command = reassignment.command;
  }
}

// Exported for direct unit-testing (see tests/init-discovery-validation.test.ts).
export async function buildDiscoveredComposeAuto(
  input: ComposeWizardInput
): Promise<string> {
  const dedupe = dedupeCandidates({ candidates: input.candidates });
  const selectedCandidates = selectAutoCandidates({
    candidates: dedupe.selected,
  });
  if (selectedCandidates.length === 0) {
    throw new Error("No dev scripts discovered for auto init.");
  }

  const findings: InitDiscoveryFinding[] = [...dedupe.findings];

  const usedServiceNames = new Set<string>();
  const drafts: AutoComposeDraft[] = [];

  for (const candidate of selectedCandidates) {
    const name = resolveAutoServiceName({ candidate, usedServiceNames });
    usedServiceNames.add(name);

    const role = guessRole(candidate);
    const port =
      role === "http"
        ? (inferPortFromScript(candidate.scriptCommand) ??
          guessDefaultPort(name))
        : undefined;
    const workingDir =
      candidate.packageRelativeDir === "."
        ? "/app"
        : `/app/${candidate.packageRelativeDir}`;
    const command = buildSuggestedCommand({ candidate, role, port });

    drafts.push({
      name,
      role,
      port,
      workingDir,
      command,
      candidate,
    });
  }

  assignAutoSubdomains({ drafts });

  await applyRuntimeDetectionToDrafts({
    drafts,
    repoRoot: input.repoRoot,
    findings,
  });
  applyPortCollisionReassignment({ drafts, findings });

  const discovery = await discoverRepo(input.repoRoot);
  const backingServices = await detectBackingServices({
    repoRoot: input.repoRoot,
    packages: discovery.packages,
  });
  const existingComposeFiles = await findExistingComposeFiles({
    repoRoot: input.repoRoot,
  });
  findings.push(...buildExistingComposeFindings({ existingComposeFiles }));
  if (input.format === "native") {
    // The Compose scaffold carries these as header comments; JSON has none.
    findings.push(
      ...buildBackingServiceFindings({ detections: backingServices })
    );
  }

  reportInitDiscoveryFindings({ findings });

  return renderInitServicesFile({
    input,
    drafts,
    headerComments: buildDiscoveryHeaderComments({
      detections: backingServices,
      existingComposeFiles,
    }),
  });
}

interface ManualComposeWizardInput {
  readonly repoRoot: string;
  readonly devHost: string;
  readonly projectSlug: string;
  readonly oauth: {
    readonly enabled: boolean;
    readonly tld: string;
  };
  readonly backend?: InitComposeBackend;
  /** File the wizard renders; omitted means `compose`. */
  readonly format?: InitScaffoldFormat;
}

function validateRepoRelativeWorkingDir(
  value: string | undefined
): string | undefined {
  const v = value?.trim();
  if (!v) {
    return "Required";
  }
  if (v.startsWith("/")) {
    return "Use a repo-relative path (e.g. ., apps/api)";
  }
  return undefined;
}

function buildManualSuggestedCommand(opts: {
  readonly role: "http" | "internal";
  readonly port: number | undefined;
}): string {
  if (opts.role !== "http") {
    return "bun run dev";
  }
  const port = opts.port ?? 3000;
  return `bun run dev -- --port ${port} --host 0.0.0.0`;
}

async function promptManualServiceDraft(opts: {
  readonly defaultName: string;
  readonly usedServiceNames: Set<string>;
}): Promise<AutoComposeDraft> {
  const role = unwrapPromptValue(
    await select<"http" | "internal">({
      message: `Service role for "${opts.defaultName}":`,
      initialValue: "http",
      options: [
        { value: "http", label: "HTTP (routed via Caddy)" },
        { value: "internal", label: "Internal (not routed via Caddy)" },
      ],
    })
  );

  const name = unwrapPromptValue(
    await text({
      message: "docker compose service name:",
      initialValue: opts.defaultName,
      validate: (value) =>
        validateComposeServiceName({
          value,
          defaultName: opts.defaultName,
          usedServiceNames: opts.usedServiceNames,
        }),
    })
  );
  opts.usedServiceNames.add(name);

  const image = unwrapPromptValue(
    await text({
      message: `Image for "${name}":`,
      initialValue: "imbios/bun-node:latest",
      validate: validateRequiredText,
    })
  );

  const workingDirRel = unwrapPromptValue(
    await text({
      message: `Working dir (relative to repo root) for "${name}":`,
      initialValue: ".",
      validate: validateRepoRelativeWorkingDir,
    })
  );

  const portNum =
    role === "http"
      ? Number.parseInt(
          unwrapPromptValue(
            await text({
              message: `Internal HTTP port for "${name}":`,
              initialValue: String(guessDefaultPort(name)),
              validate: validatePort,
            })
          ),
          10
        )
      : undefined;

  const command = unwrapPromptValue(
    await text({
      message: `Container command for "${name}":`,
      initialValue: buildManualSuggestedCommand({ role, port: portNum }),
      validate: validateRequiredText,
    })
  );

  const relRaw = workingDirRel.trim();
  const rel = normalizeRelativePath(relRaw);
  const workingDir = rel === "." ? "/app" : `/app/${rel}`;

  return {
    name,
    role,
    image: image.trim(),
    port: portNum,
    workingDir,
    command,
  };
}

async function buildManualCompose(
  input: ManualComposeWizardInput
): Promise<string> {
  note(
    [
      "No dev scripts were auto-discovered (or you opted out).",
      "Let’s define your services manually. You can always edit the generated compose after.",
    ].join("\n"),
    "Manual services"
  );

  const usedServiceNames = new Set<string>();
  const drafts: AutoComposeDraft[] = [];

  while (true) {
    const defaultName = uniqueName("app", usedServiceNames);

    drafts.push(
      await promptManualServiceDraft({
        defaultName,
        usedServiceNames,
      })
    );

    const more = unwrapPromptValue(
      await confirm({
        message: "Add another service?",
        initialValue: false,
      })
    );
    if (!more) {
      break;
    }
  }

  await promptHttpSubdomainsForDrafts({
    drafts,
    devHost: input.devHost,
    primaryDefaultStrategy: "first",
  });

  return renderInitServicesFile({ input, drafts });
}

function buildManualComposeAuto(input: ManualComposeWizardInput): string {
  const port = guessDefaultPort("app");
  const drafts: AutoComposeDraft[] = [
    {
      name: "app",
      role: "http",
      port,
      subdomain: "",
      workingDir: "/app",
      command: `bun run dev -- --port ${port} --host 0.0.0.0`,
    },
  ];

  return renderInitServicesFile({ input, drafts });
}

function formatCandidateLabel(c: ServiceCandidate): string {
  const base = c.packageName ?? c.packageRelativeDir;
  return `${base} → ${c.scriptName}`;
}

function formatCandidateHint(c: ServiceCandidate): string {
  const dir = c.packageRelativeDir;
  const cmd =
    c.scriptCommand.length > 60
      ? `${c.scriptCommand.slice(0, 57)}…`
      : c.scriptCommand;
  return `${dir} · ${cmd}`;
}

function uniqueName(base: string, used: ReadonlySet<string>): string {
  if (!used.has(base)) {
    return base;
  }
  for (let i = 2; i < 1000; i += 1) {
    const next = `${base}-${i}`;
    if (!used.has(next)) {
      return next;
    }
  }
  return `${base}-${Date.now()}`;
}

function guessSubdomain(serviceName: string): string {
  const n = serviceName.toLowerCase();
  if (n.includes("api")) {
    return "api";
  }
  if (n === "www" || n === "web") {
    return "www";
  }
  return serviceName;
}

function selectAutoCandidates(opts: {
  readonly candidates: readonly ServiceCandidate[];
}): readonly ServiceCandidate[] {
  const devCandidates = opts.candidates.filter(
    (c) => c.scriptName === "dev" || c.scriptName.startsWith("dev:")
  );
  return devCandidates.length > 0 ? devCandidates : opts.candidates;
}

function resolveAutoServiceName(opts: {
  readonly candidate: ServiceCandidate;
  readonly usedServiceNames: ReadonlySet<string>;
}): string {
  const base = guessServiceName(opts.candidate);
  const normalized = base.length > 0 ? base : "app";
  const safe =
    normalized === "db" || normalized === "redis" ? "app" : normalized;
  return uniqueName(safe, opts.usedServiceNames);
}

function assignAutoSubdomains(opts: {
  readonly drafts: AutoComposeDraft[];
}): void {
  const httpDrafts = opts.drafts.filter((d) => d.role === "http");
  if (httpDrafts.length === 0) {
    return;
  }

  const primary = httpDrafts.find((d) => d.name === "www") ?? httpDrafts[0];
  if (primary) {
    primary.subdomain = "";
  }

  const used = new Set<string>();
  for (const draft of httpDrafts) {
    if (draft === primary) {
      continue;
    }
    const base = guessSubdomain(draft.name);
    const subdomain = uniqueSubdomain({ base, used });
    used.add(subdomain);
    draft.subdomain = subdomain;
  }
}

function uniqueSubdomain(opts: {
  readonly base: string;
  readonly used: ReadonlySet<string>;
}): string {
  const seed = sanitizeProjectSlug(opts.base);
  const normalized = seed.length > 0 ? seed : "app";
  if (!opts.used.has(normalized)) {
    return normalized;
  }
  for (let i = 2; i < 1000; i += 1) {
    const next = `${normalized}-${i}`;
    if (!opts.used.has(next)) {
      return next;
    }
  }
  return `${normalized}-${Date.now()}`;
}

/**
 * The file `hack init` writes for its service drafts: the Compose file, or
 * the whole native-format project file when `input.format` is `native`. The
 * native file is JSON, so `headerComments` and draft comments are not in it.
 */
function renderInitServicesFile(opts: {
  readonly input: ManualComposeWizardInput;
  readonly drafts: readonly AutoComposeDraft[];
  readonly headerComments?: readonly string[];
}): string {
  const { input, drafts } = opts;
  if (input.format === "native") {
    return renderNativeProjectConfigJson({
      name: input.projectSlug,
      devHost: input.devHost,
      oauth: input.oauth,
      services: drafts,
      backend: input.backend,
    });
  }
  return renderCompose({
    name: input.projectSlug,
    services: buildServicesFromDrafts({
      drafts,
      devHost: input.devHost,
      oauth: input.oauth,
    }),
    ...(opts.headerComments ? { headerComments: opts.headerComments } : {}),
    backend: input.backend ?? "compose",
  });
}

function buildServicesFromDrafts(opts: {
  readonly drafts: readonly AutoComposeDraft[];
  readonly devHost: string;
  readonly oauth: { readonly enabled: boolean; readonly tld: string };
}) {
  return opts.drafts.map((d) => {
    const env = new Map<string, string>();

    const labels = new Map<string, string>();
    const networks = d.role === "http" ? ["hack-dev", "default"] : [];
    const httpPort = d.role === "http" ? (d.port ?? 3000) : undefined;

    if (httpPort !== undefined) {
      const port = httpPort;
      const host =
        d.subdomain && d.subdomain.length > 0
          ? `${d.subdomain}.${opts.devHost}`
          : `${opts.devHost}`;
      labels.set(
        "caddy",
        buildCaddyHostLabelValue({ primaryHost: host, oauth: opts.oauth })
      );
      labels.set("caddy.reverse_proxy", `{{upstreams ${port}}}`);
      labels.set("caddy.tls", "internal");
    }

    return {
      name: d.name,
      role: d.role,
      image: d.image ?? INIT_DEFAULT_SERVICE_IMAGE,
      workingDir: d.workingDir,
      command: d.command,
      env,
      labels,
      networks,
      ...(httpPort === undefined ? {} : { httpPort }),
      ...(d.comments && d.comments.length > 0 ? { comments: d.comments } : {}),
    };
  });
}

function renderHackFolderReadme(opts: {
  readonly devHost: string;
  readonly oauth?: { readonly enabled: boolean; readonly tld: string };
}): string {
  const oauthEnabled = opts.oauth?.enabled === true;
  const oauthTld = oauthEnabled
    ? normalizeOauthTld(opts.oauth?.tld ?? DEFAULT_OAUTH_ALIAS_TLD)
    : null;
  const oauthHost = resolveProjectOauthAliasHost({
    devHost: opts.devHost,
    oauth: { enabled: oauthEnabled, tld: oauthTld ?? undefined },
  });

  return [
    "# hack local dev",
    "",
    "This repo is configured for the `hack` local-dev platform.",
    "",
    "## Networks",
    "",
    "- `hack-dev`: shared ingress network (Caddy routes only services attached to this network).",
    "- `default`: per-project network created by Docker Compose.",
    "",
    "Rules:",
    "- Only attach **HTTP services** you want routable to `hack-dev`.",
    "- Do **not** attach Postgres/Redis to `hack-dev`.",
    "- Avoid `container_name` (breaks multi-repo).",
    "",
    "## Service-to-service connections (important)",
    "",
    "When services run inside Docker containers, `127.0.0.1` / `localhost` refers to **that container**, not the",
    "other services in the compose file.",
    "",
    "So inside containers, use Docker Compose DNS names:",
    "",
    "- Postgres: host `db`, port `5432`",
    "- Redis: host `redis`, port `6379`",
    "",
    "Example env for an app container:",
    "",
    "```yaml",
    "environment:",
    "  DATABASE_URL: postgres://postgres:postgres@db:5432/mydb",
    "  REDIS_URL: redis://redis:6379",
    "```",
    "",
    "If you need to run tools inside an already-running container, prefer `hack exec`:",
    "",
    "```bash",
    "hack exec db -- psql -U postgres -d mydb",
    "hack exec redis -- redis-cli",
    "```",
    "",
    "## Hostnames",
    "",
    `- Primary app: https://${opts.devHost}`,
    `- Subdomains: https://<sub>.${opts.devHost} (e.g. api.${opts.devHost})`,
    ...(oauthHost
      ? [
          "",
          "OAuth note:",
          `- OAuth-safe alias (public suffix): https://${oauthHost}`,
          `- OAuth-safe subdomains: https://<sub>.${oauthHost} (e.g. api.${oauthHost})`,
        ]
      : []),
    "",
    "## Logs (Grafana + Loki)",
    "",
    `- Open Grafana: https://${DEFAULT_GRAFANA_HOST}`,
    "- Default credentials: `admin` / `admin`",
    "",
    "In **Explore**, try queries like:",
    "",
    '- `{project="<compose-project>"}`',
    '- `{project="<compose-project>", service="api"}`',
    "",
    "Tip: `project`/`service` labels come from Docker Compose labels (via Alloy).",
    "",
    "## Adding a routable HTTP service",
    "",
    "Add a service under `services:` in `.hack/docker-compose.yml` and include:",
    "",
    "```yaml",
    "labels:",
    `  caddy: api.${opts.devHost}`,
    '  caddy.reverse_proxy: "{{upstreams 4000}}"',
    "  caddy.tls: internal",
    "networks:",
    "  - hack-dev",
    "  - default",
    "```",
    "",
    "## Adding Postgres / Redis (optional)",
    "",
    "Postgres (default network only):",
    "",
    "```yaml",
    "db:",
    "  image: postgres:17",
    "  environment:",
    "    POSTGRES_USER: postgres",
    "    POSTGRES_PASSWORD: postgres",
    "    POSTGRES_DB: mydb",
    "  volumes:",
    "    - postgres-data:/var/lib/postgresql/data",
    "  networks:",
    "    - default",
    "```",
    "",
    "Redis (default network only):",
    "",
    "```yaml",
    "redis:",
    "  image: bitnami/redis:latest",
    "  environment:",
    '    ALLOW_EMPTY_PASSWORD: "yes"',
    "  volumes:",
    "    - redis-data:/bitnami/redis/data",
    "  networks:",
    "    - default",
    "```",
    "",
    "Add volumes at the bottom:",
    "",
    "```yaml",
    "volumes:",
    "  postgres-data:",
    "  redis-data:",
    "```",
    "",
    "## DB schema tooling (Prisma / Drizzle)",
    "",
    "For DB tooling in a monorepo, the cleanest approach is to run commands inside the project network so you",
    "don’t need to publish DB ports to your host.",
    "",
    "Option A (recommended): create an ops-only service in `.hack/docker-compose.yml`:",
    "",
    "```yaml",
    "db-ops:",
    "  image: imbios/bun-node:latest",
    "  working_dir: /app/packages/db # adjust to your db package",
    "  volumes:",
    "    - ..:/app",
    "  environment:",
    "    DATABASE_URL: postgres://postgres:postgres@db:5432/mydb",
    "  depends_on:",
    "    - db",
    "  networks:",
    "    - default",
    '  profiles: ["ops"]',
    "  # Prisma:",
    "  # command: bunx prisma migrate deploy",
    "  # Drizzle:",
    "  # command: bunx drizzle-kit push",
    "  command: bun run db:push",
    "```",
    "",
    "Then run it on demand:",
    "",
    "```bash",
    "docker compose -f .hack/docker-compose.yml --profile ops run --rm db-ops",
    "```",
    "",
    "Option B: run one-off commands without adding a new service using `hack run`:",
    "",
    "```bash",
    "hack run --workdir /app/packages/db email-sync -- bunx prisma generate",
    "hack run --workdir /app/packages/db email-sync -- bunx prisma migrate dev",
    "hack run --workdir /app/packages/db email-sync -- bunx drizzle-kit push",
    "```",
    "",
    "If your ops service is behind a compose profile, enable it:",
    "",
    "```bash",
    "hack run --profile ops --workdir /app/packages/db db-ops -- bun run db:push",
    "```",
    "",
    "### If you see: “Host version … does not match binary version …”",
    "",
    "That error is from **esbuild** (often triggered by Drizzle tooling compiling `*.ts` config).",
    "It usually means you’re running container commands against a partially mismatched install (common if you try",
    "to share host `node_modules` into a Linux container).",
    "",
    "Best fix: keep host deps on host, and give containers their own deps via a volume:",
    "",
    "```yaml",
    "services:",
    "  www:",
    "    volumes:",
    "      - ..:/app",
    "      - node_modules:/app/node_modules",
    "",
    "volumes:",
    "  node_modules:",
    "```",
    "",
    "Then install once inside the container volume:",
    "",
    "```bash",
    "hack run --workdir /app www -- bun install",
    "```",
    "",
    "",
  ].join("\n");
}

async function requireProjectContext(startDir: string) {
  const ctx = await findProjectContext(startDir);
  if (!ctx) {
    throw new MissingProjectContextError();
  }
  return ctx;
}

function validateComposeExpectation(opts: {
  readonly target?: string;
  readonly expectComposeProject?: string;
}): void {
  if (opts.expectComposeProject === undefined) {
    return;
  }
  if (
    opts.target !== "local" ||
    !isComposeProjectName(opts.expectComposeProject) ||
    resolveNativeRuntimeSelection()
  ) {
    throw new CliUsageError(
      "--expect-compose-project requires a nonempty name valid for Compose and --target local on Compose."
    );
  }
}

type RemoteLifecycleAction = "up" | "down" | "restart";

/**
 * Resolve whether project lifecycle commands should run locally or dispatch remotely.
 */
async function resolveProjectLifecycleTarget(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly requestedTarget: string | undefined;
}): Promise<ReturnType<typeof resolveProjectExecutionTarget>> {
  const controlPlane = await readControlPlaneConfig({
    projectDir: opts.project.projectDir,
  });
  if (controlPlane.parseError) {
    logger.warn({ message: controlPlane.parseError });
  }
  const registry = await readNodesRegistry();
  return resolveProjectExecutionTarget({
    requestedTarget: opts.requestedTarget,
    controlPlane: controlPlane.config,
    defaultNodeId: registry.defaultNodeId ?? undefined,
  });
}

/**
 * Ensure dispatch can select this project by resolving/refreshing registration id.
 */
async function resolveDispatchProjectSelector(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
}): Promise<string> {
  const registration = await upsertProjectRegistration({
    project: opts.project,
  });
  if (registration.status === "conflict") {
    return registration.existing.id;
  }
  return registration.project.id;
}

/**
 * Build remote lifecycle command args that always force local execution on target node.
 */
function buildRemoteLifecycleCommand(opts: {
  readonly action: RemoteLifecycleAction;
  readonly branch: string | null;
  readonly profiles: readonly string[];
  readonly envName?: string | null;
  readonly detach?: boolean;
  readonly services?: readonly string[];
}): readonly string[] {
  const args = [opts.action, "--target", "local"] as string[];
  if (opts.envName) {
    args.push("--env", opts.envName);
  }
  if (opts.branch) {
    args.push("--branch", opts.branch);
  }
  if (opts.profiles.length > 0) {
    args.push("--profile", opts.profiles.join(","));
  }
  if (opts.action === "up" && opts.detach === true) {
    args.push("--detach");
  }
  args.push(...(opts.services ?? []));
  return args;
}

/**
 * Dispatch lifecycle command to remote node when project execution target resolves to remote.
 */
async function runRemoteLifecycleCommand(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly action: RemoteLifecycleAction;
  readonly branch: string | null;
  readonly profiles: readonly string[];
  readonly envName?: string | null;
  readonly requestedTarget: string | undefined;
  readonly detach?: boolean;
  readonly services?: readonly string[];
}): Promise<number | null> {
  if (process.env.HACK_AUTOSTART_LOGIN === "1") {
    // Machine-local unattended intent never dispatches a host command remotely.
    return null;
  }
  const target = await resolveProjectLifecycleTarget({
    project: opts.project,
    requestedTarget: opts.requestedTarget,
  });
  if (target.resolvedTarget === "local") {
    return null;
  }
  if (isLifecycleProgressRequested()) {
    // Dispatch output would precede `start`; remote targets are unsupported.
    throw new CliUsageError("--progress is not supported for remote targets.");
  }

  const projectSelector = await resolveDispatchProjectSelector({
    project: opts.project,
  });
  const dispatchNode = target.nodeSelector ?? "default";
  const remoteCommand = buildRemoteLifecycleCommand({
    action: opts.action,
    branch: opts.branch,
    profiles: opts.profiles,
    envName: opts.envName,
    detach: opts.detach,
    services: opts.services,
  });
  const invocation = await resolveHackInvocation();
  const dispatchArgs = [...invocation.args, "dispatch", "run"] as string[];
  dispatchArgs.push("--project", projectSelector);
  dispatchArgs.push("--node", dispatchNode);
  dispatchArgs.push("--runner", "generic");
  if (opts.branch) {
    dispatchArgs.push("--branch", opts.branch);
  }
  dispatchArgs.push("--", "hack", ...remoteCommand);

  logger.step({
    message: `Dispatching remote ${opts.action} on node ${dispatchNode} (${target.reason})`,
  });
  return await runShell([invocation.bin, ...dispatchArgs], {
    cwd: opts.project.projectRoot,
    hackReexec: true,
    // Under Hack's own --json the dispatch output precedes the envelope
    // (emitRemoteLifecycleJson), so it goes to stderr (HACK-2311).
    stdout: childStdoutTarget(undefined),
  });
}

/** Compose-style line for a service that stopped while `up` runs. */
function nativeServiceExitMessage(exit: NativeServiceExit): string {
  if (exit.state === "exited") {
    return `${exit.service} exited with code ${exit.code}`;
  }
  return exit.state === "dead"
    ? `${exit.service} died (dead or out of memory)`
    : `${exit.service} container was removed`;
}

/**
 * Foreground native progress, matching Compose's attached `up`: steps while the
 * graph starts, one ready line, then the stop sequence after Ctrl-C.
 */
function reportNativeStartupProgress(event: NativeStartupProgress): void {
  switch (event.phase) {
    case "input":
      logger.step({ message: "Preparing native project input…" });
      return;
    case "runtime":
      logger.step({ message: "Starting the native runtime…" });
      return;
    case "build-settled":
      logger.info({
        message: nativeBuildProgressLine(event),
      });
      return;
    case "images":
      logger.step({ message: "Acquiring service images…" });
      return;
    case "plan":
      // Only a detached launcher's clocks use it; the terminal shows nothing.
      return;
    case "services":
      logger.step({
        message: `Starting services: ${event.services.join(", ")}…`,
      });
      return;
    case "dependency-wait":
      logger.step({
        message: `Waiting for host listener ${event.binding} (service ${event.service}, host port ${event.hostPort}): ${event.waitedSeconds} s of ${event.limitSeconds} s…`,
      });
      return;
    case "ready":
      logger.success({
        message: [
          `Project is ready (${event.services.join(", ")}; run ${event.run}). Use ${currentLauncherCommand(["ps"])} and ${currentLauncherCommand(["logs"])} from another terminal; press Ctrl-C to stop.`,
          ...event.endpoints,
        ].join("\n"),
      });
      return;
    case "started":
      logger.success({
        message: [
          `Project started (${event.services.join(", ")}; run ${event.run}); services and routes warm up now. Use ${currentLauncherCommand(["ps"])} and ${currentLauncherCommand(["logs"])} from another terminal; press Ctrl-C to stop.`,
          ...event.endpoints,
        ].join("\n"),
      });
      return;
    case "all-ready":
      logger.success({
        message: `All services ready · ${formatDuration(event.elapsedMs)}`,
      });
      return;
    case "service-ready":
      logger.success({
        message: `${event.service} ready · ${formatDuration(event.elapsedMs)}`,
      });
      return;
    case "service-failed":
      logger.error({
        message: event.service
          ? `${event.label} ${event.reason} · hack logs ${event.service}`
          : `the project ${event.reason} · hack ps --json`,
      });
      return;
    case "routes-not-answering":
      logger.warn({ message: event.detail });
      return;
    case "service-exited":
      logger.warn({ message: nativeServiceExitMessage(event) });
      return;
    case "all-stopped":
      logger.info({
        message: "All services have stopped; ending native up as Compose does.",
      });
      return;
    case "stopping":
      logger.step({
        message: event.appendRollback
          ? nativeAppendRollbackMessage(event.appendRollback.services)
          : "Stopping the native project; waiting for owned cleanup…",
      });
      return;
    case "stopped":
      logger.info({ message: event.summary ?? "Native project stopped." });
      return;
    default:
      return;
  }
}

/**
 * Native's Compose profile selection for this project, from the same sources
 * and in the same order as Compose under Hack: `--profile`, else
 * `COMPOSE_PROFILES` in the managed env of the selected env, else in the shell
 * (see {@link selectNativeProfiles}). A managed env that cannot be resolved
 * here contributes nothing; native input preparation refuses it next.
 */
/**
 * The notice for a running or retained native run whose recorded profiles
 * differ from what the environment now selects, read for the run's own env;
 * null when they agree or nothing selects profiles (HACK-2338 item 8).
 */
async function nativeRetainedProfilesDrift(opts: {
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly saved: NativeProjectRun;
}): Promise<string | null> {
  const fromEnv = await resolveNativeProfileSelectionForProject({
    project: opts.project,
    envName: opts.saved.effectiveEnvName,
    cliProfile: undefined,
  });
  if (fromEnv.secretIgnored) {
    return NATIVE_SECRET_PROFILE_SELECTOR_NOTICE;
  }
  const retained = [...(opts.saved.profiles ?? [])].sort();
  const selected = [...fromEnv.profiles].sort();
  if (
    (fromEnv.source !== "managed-env" && fromEnv.source !== "shell") ||
    JSON.stringify(retained) === JSON.stringify(selected)
  ) {
    return null;
  }
  // Environment-selected and retained names are counted, never shown.
  const shownRetained = nativeNoticeProfileNames({
    profiles: retained,
    source: "retained",
  });
  const shownSelected = nativeNoticeProfileNames({
    profiles: selected,
    source: fromEnv.source,
  });
  return nativeRetainedProfilesNotice({
    ...(opts.saved.direct ? { direct: true } : {}),
    retained: shownRetained.shown,
    hiddenRetained: shownRetained.hidden,
    selected: shownSelected.shown,
    hiddenSelected: shownSelected.hidden,
    source: fromEnv.source,
  });
}

/** An explicit `--profile` list, with Compose's `*` expanded to every declared profile. */
/**
 * The native `--profile` value, or undefined when it names no profile: as in
 * Hack's Compose path, an empty list (`--profile ""`) falls back to
 * COMPOSE_PROFILES instead of selecting none (HACK-2338 item 8).
 */
export function nativeProfileOption(
  value: string | undefined
): string | undefined {
  return value === undefined || parseCsvList(value).length === 0
    ? undefined
    : value;
}

async function resolveNativeCliProfiles(opts: {
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly cliProfile: string;
}): Promise<readonly string[]> {
  const compose = await readNativeComposeDocument(
    opts.project.composeFile
  ).catch(() => null);
  return selectNativeProfiles({
    cliProfiles: parseCsvList(opts.cliProfile),
    managedEnv: {},
    shellEnv: {},
    declaredProfiles: declaredComposeProfiles(compose),
  }).profiles;
}

async function handleNativeUp({
  ctx,
  args,
  native,
  restart = false,
  recovery,
}: {
  readonly restart?: boolean;
  readonly recovery?: {
    readonly expectAttempt: string;
    readonly legacyPid?: number;
  };
  readonly ctx: CliContext;
  readonly args: UpArgs;
  readonly native: NonNullable<
    ReturnType<typeof resolveNativeRuntimeSelection>
  >;
}): Promise<number> {
  const targets = args.positionals.services?.length
    ? [...new Set(args.positionals.services)]
    : undefined;
  refuseUnsupportedNativeUpOptions({
    restart,
    detach: args.options.detach,
    json: args.options.json,
    target: args.options.target,
    services: args.positionals.services,
  });
  // A detached `up` owner reports a closed refusal from here until VM work
  // starts exactly as this command prints it in the foreground (HACK-2339).
  nativeDetachedUpPrestart(!restart);
  const composeTiming = beginUpTiming("cli.compose.resolve");
  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  if (!isNativeDetachedOwnerProcess()) {
    await retireNativeOwnerStderr({
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      nativeHome: native.home,
      branch: null,
    });
  }
  if (targets) {
    const available = await readComposeServiceNames(project.composeFile);
    const unknown = targets.find((target) => !available.includes(target));
    if (available.length > 0 && unknown !== undefined) {
      throw new NativeUnknownServiceError(unknown);
    }
  }
  // HACK-2358: refuse an invalid setting before anything starts or stops,
  // and say what is kept local. A detached owner's output is not shown; its
  // launcher printed these already.
  if (!isNativeDetachedOwnerProcess()) {
    await reportNativeLocalDirectories({
      project,
      warn: (message) => logger.warn({ message }),
    });
  }
  // Native writes machine-local state under `.hack/.internal` too (env
  // fingerprints, run records): keep it out of `git status` as Compose does.
  await ensureHackGitInfoExclude({ projectDir: project.projectDir });
  // Before branch, config, env, lifecycle, storage or runtime work. `down`
  // stays available for any graph a project already has.
  // The selected adaptation applies first: a network it isolates is not
  // external here, exactly as native start normalizes it. Without --env every
  // committed per-env adaptation is a candidate (see nativeAdaptationCandidates).
  // With native builds enabled, build fields native builds implement pass
  // here and native build admission reviews them, secret-valued args included.
  const requestedEnvName = resolveRequestedEnvName({
    envOption: args.options.env,
  });
  const adaptation = await resolveNativeAdaptationSelection({
    env: process.env,
    projectDir: project.projectDir,
  });
  await refuseNativeComposeBackendFeatures({
    composeFile: project.composeFile,
    adaptationCandidates: nativeAdaptationCandidates({
      selection: adaptation,
      requestedEnvName,
    }),
    restart,
    targets,
    profiles: parseCsvList(args.options.profile),
    buildsEnabled: nativeBuildsEnabled(),
    // The printed Compose fallback selects the same project and branch.
    projectRoot: project.projectRoot,
    branch:
      typeof args.options.branch === "string" ? args.options.branch : undefined,
    env: typeof args.options.env === "string" ? args.options.env : undefined,
  });
  const branchIdentity = await resolveEffectiveBranchIdentityForCommand({
    project,
    branchOption: args.options.branch,
  });
  const branch = branchIdentity.branch;
  if (!isNativeDetachedOwnerProcess()) {
    await trackNativeLocalDirectories({
      project,
      branch,
      mode: restart ? "restart" : "start",
      warn: (message) => logger.warn({ message }),
    });
  }
  // Foreground native up and restart record the name like Compose up does;
  // the detached owner child keeps the name its launcher recorded.
  await recordBranchUsageIfNeeded({
    project,
    branch,
    name: isNativeDetachedOwnerProcess() ? null : branchIdentity.name,
  });
  const cfg = await readProjectConfig(project);
  if (cfg.parseError) {
    throw new CliUsageError(
      "Native up requires valid project configuration; values omitted."
    );
  }
  const projectName = await resolveComposeProjectName({ project, cfg });
  const host = await resolveNativeHostSettings({
    env: process.env,
    projectName,
    projectRoot: project.projectRoot,
  });
  if (!host.sharedSource) {
    const command = restart ? "restart" : "up";
    throw new HackCliError({
      code: "E_PERMISSION",
      message: `Native ${command} requires HACK_NATIVE_SHARED_SOURCE=1 or a project share grant. ${nativeShareGrantGuidance({ env: process.env, projectName })}`,
    });
  }
  const composeProject = resolveLifecycleComposeProjectName({
    projectName,
    branch,
  });
  const devHost = await resolveRuntimeDevHost({ project, branch });
  const envFingerprintScope = {
    projectDir: project.projectDir,
    owner: "image" as const,
    branch,
  };
  const envFingerprints =
    createNativeEnvFingerprintSession(envFingerprintScope);
  const { hosts: internalExtraHosts, sources: internalExtraHostSources } =
    await resolveNativeInternalExtraHostSelection({ project, cfg });
  let ready = false;
  composeTiming?.();
  const startup: Parameters<typeof startNativeProject>[0] = {
    runtime: native,
    requirePoolSetup: async () => {
      const { directProjectAvailable } = await import(
        "../backends/native-direct-project.ts"
      );
      if (!(await directProjectAvailable(native))) {
        return 0;
      }
      return await requireNativeSetup({
        runtime: native,
        cwd: ctx.cwd,
        json: args.options.json === true || isNativeDetachedOwnerProcess(),
        detachedOwner: false,
        action: restart ? "restart" : "up",
      });
    },
    scope: {
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      nativeHome: native.home,
      branch,
    },
    composeFile: project.composeFile,
    targets,
    imageTagMode: nativeImageTagMode(args.options),
    envName: requestedEnvName,
    // An explicit --profile only; otherwise native start resolves Compose's
    // own sources for the effective env (HACK-2338 item 8).
    profiles:
      nativeProfileOption(args.options.profile) === undefined
        ? undefined
        : await resolveNativeCliProfiles({
            project,
            cliProfile: args.options.profile ?? "",
          }),
    resolveProfiles: async (envName) =>
      await resolveNativeProfileSelectionForProject({
        project,
        envName,
        cliProfile: undefined,
      }),
    sharedSource: host.sharedSource,
    dependencyFile: host.dependencyFile,
    dependencyFileByEnv: host.dependencyFileByEnv,
    dependencyOwners: createNativeDependencyOwnerResolver({
      projectDir: project.projectDir,
      composeProject,
      sharedHelpers: cfg.lifecycle?.sharedHelpers ?? [],
    }),
    adaptationFile: adaptation.file,
    adaptationFileByEnv: adaptation.fileByEnv,
    internalExtraHosts,
    internalExtraHostSources,
    allowedHosts: host.allowedHosts,
    preparedBase: host.preparedBase,
    https: host.https,
    aws: host.aws,
    gcloud: host.gcloud,
    gcloudWithheld: host.gcloud === undefined && host.origins.gcloud === "env",
    runtimeMetadata: {
      devHost,
      aliasHost: resolveBranchAliasHost({ devHost, cfg }),
      projectName,
    },
    onEnvironmentReady: async ({ run, fingerprint, overlay }) =>
      await envFingerprints.record(
        createNativeEnvFingerprintEntry({
          owner: "image",
          run,
          fingerprint,
          selection: overlay === undefined ? {} : { overlay },
        })
      ),
    onReady: (services, addresses) => {
      const resultTiming = beginUpTiming("cli.result.prepare");
      const primaryHost = branch
        ? applyBranchToHost({
            branch,
            host: devHost,
            baseHosts: resolveProjectRouteBaseHosts({
              devHost,
              aliasHost: resolveBranchAliasHost({ devHost, cfg }),
            }),
          })
        : devHost;
      const data = {
        project: projectName,
        branch,
        composeProject,
        address: selectLifecycleAddress(addresses, primaryHost),
        ...services,
      };
      resultTiming?.();
      if (!isNativeDetachedOwnerProcess()) {
        for (const warning of services.warnings ?? []) {
          logger.warn({ message: warning });
        }
      }
      nativeDetachedUpReady(data);
    },
    startTimeoutSeconds: resolveNativeStartTimeoutSeconds({
      env: process.env,
      project: cfg.native?.startTimeoutSeconds,
    }),
    waitForReady:
      targets !== undefined ||
      nativeUpWaitsForReady({
        wait: args.options.wait,
        json: args.options.json,
        interactive: canPrompt(),
      }),
    // HACK-2456: the pool stopped under this run; `hack down --recover`
    // starts it and stops the run with data retained before this start.
    // Restart keeps its own refusals.
    ...(restart
      ? {}
      : {
          recoverStoppedPool: async () => {
            const scope = {
              projectRoot: project.projectRoot,
              projectDir: project.projectDir,
              nativeHome: native.home,
              branch,
            };
            await nativeProjectDown({
              ...(await nativeDownRequest({
                project,
                native,
                scope,
                branch,
                routeStdoutToStderr: args.options.json === true,
              })),
              recover: true,
            });
          },
        }),
    onProgress: (event) => {
      if (event.phase === "runtime") {
        // VM work starts: later failures keep the runtime's own reports.
        nativeDetachedUpPrestart(false);
      }
      // A detached launcher's clocks follow these phases (HACK-2351).
      if (event.phase === "build-settled") {
        nativeDetachedUpBuildProgress(event);
      } else {
        nativeDetachedUpProgress(
          event.phase,
          event.phase === "services" ? event.appendRollback : undefined
        );
      }
      if (event.phase === "ready" || event.phase === "started") {
        ready = true;
      }
      if (
        (restart || ready || event.phase !== "stopped") &&
        (event.phase !== "build-settled" || args.options.json !== true)
      ) {
        reportNativeStartupProgress(event);
      }
    },
    before: async (input, signal) => {
      const lifecycle = await runLifecycleUpBeforeAndProcesses({
        title: "Lifecycle (native up before)",
        startupSignal: signal,
        project,
        cfg,
        projectName,
        branch,
        env: input.lifecycleHostEnvironment,
        effectiveEnvName: input.effectiveEnvName,
        composeProject,
      });
      const cleanup = adoptNativeLifecycleCleanup(lifecycle);
      if (lifecycle.code !== 0) {
        await cleanup();
        throw new HackCliError(
          buildNativeLifecycleHookErrorPayload({
            phase: "before",
            phaseLabel: "Lifecycle (native up before)",
            exitCode: lifecycle.code,
            stderrTail: lifecycle.hookFailure?.stderrTail,
            defaultFailedMessage: `Lifecycle (native up before) failed (exit ${lifecycle.code}); values omitted.`,
          })
        );
      }
      // Native declares these before review; a hook cannot change them now.
      // This re-reads hack.config.json, not the pre-hook `cfg` snapshot.
      await requireNativeProjectInternalExtraHostsUnchanged({
        project,
        reviewed: internalExtraHosts,
        cleanup,
      });
      // The native backend launches services after this returns: refuse when a
      // concurrent down already released this instance's shared helpers.
      await assertNativeSharedHelpersCurrent({ lifecycle, cleanup });
      // Ctrl-C runs these as `hack down` would (journaled, never replayed).
      const down = cfg.lifecycle?.down;
      const stopPhase = (phase: "before" | "after") => (signal: AbortSignal) =>
        runLifecycleCommands({
          title: `Lifecycle (native down ${phase})`,
          commands: down?.[phase],
          projectRoot: project.projectRoot,
          env: input.lifecycleHostEnvironment,
          projectDir: project.projectDir,
          composeProject,
          signal,
        });
      noteActivityPhase("native.up");
      return {
        cleanup,
        listenerHooks: resolvePersistentLifecycleNames(cfg.lifecycle),
        ...(down?.before?.length || down?.after?.length
          ? { stop: { before: stopPhase("before"), after: stopPhase("after") } }
          : {}),
        ready: async (readySignal: AbortSignal) => {
          await assertNativeSharedHelpersCurrent({
            lifecycle,
            cleanup,
            servicesStarted: true,
          });
          let afterFailure: LifecycleHookFailureInfo | undefined;
          const code = await runLifecycleCommands({
            title: "Lifecycle (native up after)",
            startupSignal: readySignal,
            commands: cfg.lifecycle?.up?.after,
            projectRoot: project.projectRoot,
            env: input.lifecycleHostEnvironment,
            projectDir: project.projectDir,
            composeProject,
            onFailureDetail: (failure) => {
              afterFailure = failure;
            },
          });
          if (readySignal.aborted) {
            return;
          }
          if (code !== 0) {
            throw new HackCliError(
              buildNativeLifecycleHookErrorPayload({
                phase: "after",
                phaseLabel: "Lifecycle (native up after)",
                exitCode: code,
                stderrTail: afterFailure?.stderrTail,
                defaultFailedMessage:
                  "Native up lifecycle readiness hook failed; values omitted.",
              })
            );
          }

          await recordEnvMigrationProjectRun({
            projectRoot: project.projectRoot,
            projectDir: project.projectDir,
            projectName,
            serviceNames: await discoverComposeServiceNames({
              composeFile: project.composeFile,
            }),
          }).catch(() =>
            logger.warn({
              message:
                "Could not record successful env migration startup; legacy cleanup remains blocked (values omitted).",
            })
          );
        },
      };
    },
  };
  const directRestart =
    restart &&
    (await loadNativeProjectRun(startup.scope))?.direct !== undefined;
  if (!restart || directRestart) {
    try {
      const code = await startNativeProject({
        ...startup,
        directRestart,
      }).catch((error: unknown) => {
        if (error instanceof NativeStartupCanceledError) {
          return error.interruptedExit;
        }
        throw error;
      });
      if (code === 130 && !ready) {
        process.stderr.write("Native project startup interrupted.\n");
      }
      return code;
    } finally {
      await envFingerprints.release();
    }
  }
  try {
    return await restartNativeImageProject({
      ctx,
      args,
      native,
      project,
      cfg,
      projectName,
      branch,
      composeProject,
      startup,
      recovery,
      // Stopping the previous run makes its record stale; a failed restart
      // then leaves no record, so exec stays silent rather than guessing.
      dropEnvFingerprint: () => envFingerprints.drop(),
    });
  } finally {
    await envFingerprints.release();
  }
}

async function restartNativeImageProject({
  ctx,
  args,
  native,
  project,
  cfg,
  projectName,
  branch,
  composeProject,
  startup,
  recovery,
  dropEnvFingerprint,
}: {
  readonly ctx: CliContext;
  readonly args: UpArgs;
  readonly native: NonNullable<
    ReturnType<typeof resolveNativeRuntimeSelection>
  >;
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly projectName: string;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly startup: Parameters<typeof startNativeProject>[0];
  readonly recovery?: {
    readonly expectAttempt: string;
    readonly legacyPid?: number;
  };
  readonly dropEnvFingerprint: () => void;
}): Promise<number> {
  // One "Stopping…" line, whether the restart or its new start sees the request.
  let stoppingReported = false;
  const progress = (event: NativeStartupProgress): void => {
    if (event.phase === "stopping") {
      if (stoppingReported) {
        return;
      }
      stoppingReported = true;
    }
    reportNativeStartupProgress(event);
  };
  // Experimental, opt-in (HACK-3478): restart a detached run in place through
  // its live owner. `undefined` means nothing changed: run the full restart.
  // `--wait` keeps the full restart: its readiness verifies HTTPS routes and
  // published ports through the replacement frontend's own lease.
  if (
    !recovery &&
    args.options.wait !== true &&
    // A forced rebuild would run before a refusal and again in the fallback.
    !nativeRebuildRequested() &&
    nativeInPlaceRestartRequested() &&
    isNativeDetachedOwnerProcess() &&
    nativeInPlaceRestartLifecycleEligible(cfg.lifecycle)
  ) {
    const inPlace = await tryNativeInPlaceRestart({
      scope: startup.scope,
      ownerLifecycleEligible: () =>
        nativeInPlaceRestartOwnerLifecycleEligible({
          lifecycle: cfg.lifecycle,
          projectDir: project.projectDir,
          composeProject,
        }),
      // As the full restart's coordinator stops a run: capture its frontend
      // lifetime, stop it without sleep (deferFinalization), then wait for
      // that frontend's finalizers.
      settleRolledBack: async (run) => {
        const token = await captureNativeProjectFinalization({
          scope: startup.scope,
          run,
        });
        const code = await handleDown({
          ctx,
          deferFinalization: true,
          invoke: (request) =>
            invokeNativeRuntime({ ...request, processGroup: "own" }),
          args: {
            options: {
              path: args.options.path,
              project: args.options.project,
              branch: args.options.branch,
              env: undefined,
              profile: undefined,
              target: undefined,
              expectComposeProject: undefined,
              service: undefined,
              timeout: undefined,
              json: false,
              pruneCaches: false,
              removeData: false,
              yes: false,
              recoverNativeCompose: false,
              progress: false,
              timings: false,
              timingsFile: undefined,
            },
            positionals: {},
            raw: args.raw,
          },
        });
        if (code !== 0) {
          return false;
        }
        await waitNativeProjectFinalization({
          scope: startup.scope,
          run,
          token,
          timeoutMs: 150_000,
        });
        return true;
      },
      envName: startup.envName,
      profiles:
        nativeProfileOption(args.options.profile) === undefined
          ? undefined
          : startup.profiles,
      start: async ({ run, signal, onDispatch, onApplied, onHandOff }) => {
        // The full restart's network and runtime admission, before anything
        // is sent; a refusal falls back and the full restart reports it.
        const [status, probe] = await Promise.all([
          invokeNativeRuntime({
            runtime: native,
            cwd: startup.scope.projectRoot,
            args: ["runtime", "status", "--json"],
            signal,
          }),
          invokeNativeRuntime({
            runtime: native,
            cwd: startup.scope.projectRoot,
            args: ["runtime", "probe", "--profile", "development", "--json"],
            signal,
          }),
        ]);
        requireNativeRestartNetwork(status, startup.allowedHosts);
        requireNativeRestartAdmission(probe);
        return await startNativeProject({
          ...startup,
          ...nativeRestartSelection({ run }),
          signal,
          // The start's own stop handling owns later requests (as a full
          // restart's start does), so one signal is never delivered twice.
          onStopSignals: onHandOff,
          inPlaceRestart: run,
          onInPlaceDispatch: onDispatch,
          onInPlaceApplied: onApplied,
          // The running frontend keeps its own env record for this run.
          onEnvironmentReady: undefined,
        });
      },
    });
    if (inPlace !== undefined) {
      return inPlace;
    }
  }
  let verifiedBuildImages:
    | Awaited<ReturnType<typeof preflightNativeRestart>>
    | undefined;
  let verifiedStaticReview: NativeVerifiedStaticStartReview | undefined;
  return await restartNativeProject({
    scope: startup.scope,
    envName: startup.envName,
    profiles:
      nativeProfileOption(args.options.profile) === undefined
        ? undefined
        : startup.profiles,
    recovery: recovery
      ? {
          ...recovery,
          verifyEffects: async ({ run, token }) =>
            await verifyNativeFrontendRecovery({
              runtime: native,
              scope: startup.scope,
              run,
              httpsPort:
                token.version !== 1
                  ? token.httpsPort
                  : (startup.https?.httpsPort ?? null),
              legacy: token.version === 1,
              httpsLease: token.version === 3 ? token.httpsLease : undefined,
              cleanupLifecycle: async () =>
                await stopLifecycleProcesses({
                  project,
                  cfg,
                  projectName: sanitizeProjectSlug(projectName),
                  branch,
                  composeProject,
                }),
            }),
          retirePublisher: async (run) =>
            await retireNativeRecoveredPublisher({
              runtime: native,
              scope: startup.scope,
              run,
            }),
        }
      : undefined,
    // A VM lost during the preflight (its image pulls, before the restart saves
    // its intent or stops anything) gets the stage message (HACK-2096 real-VM
    // row 6). The old run is still the live run, so a loss is retired like a
    // ready one; a retry of a cleaned restart has its old run stopped; a
    // prepared one has an unconfirmed stop, which no command retires yet. A
    // live old run with no published port and an unsettled relay startup
    // cannot be retired either, as the runtime's selection then shows
    // (HACK-2731).
    preflight: async (run, { cleanedRetry, preparedRetry, signal }) => {
      const loss = restartPreflightLossStage({ cleanedRetry, preparedRetry });
      return await routeNativeLostVm({
        home: startup.runtime.home,
        signal,
        loss,
        resolveLoss: () =>
          nativeLostStartRetirable({
            loss,
            runtime: native,
            projectRoot: startup.scope.projectRoot,
            run,
            invoke: invokeNativeRuntime,
          }),
        run: async () => {
          await preflightNativeProjectSource({
            runtime: native,
            projectRoot: startup.scope.projectRoot,
          });
          // The replacement start pins exactly the build images checked here,
          // so nothing is built after the old graph stopped (HACK-2533).
          verifiedStaticReview = undefined;
          verifiedBuildImages = await preflightNativeRestart({
            signal,
            runtime: native,
            scope: startup.scope,
            composeFile: startup.composeFile,
            adaptationFile: startup.adaptationFile,
            adaptationFileByEnv: startup.adaptationFileByEnv,
            dependencyFile: startup.dependencyFile,
            dependencyFileByEnv: startup.dependencyFileByEnv,
            internalExtraHosts: startup.internalExtraHosts,
            dependencyOwners: startup.dependencyOwners,
            internalExtraHostSources: startup.internalExtraHostSources,
            allowedHosts: startup.allowedHosts,
            runtimeMetadata: startup.runtimeMetadata,
            httpsPort: startup.https?.httpsPort ?? null,
            run,
            cleanedRetry,
            preparedRetry,
            recoverStopped: recovery !== undefined,
            onStaticReviewVerified: (witness) => {
              verifiedStaticReview = witness;
            },
          });
        },
      });
    },
    down: async () => {
      dropEnvFingerprint();
      const code = await handleDown({
        ctx,
        deferFinalization: true,
        // The restart handles Ctrl-C itself and lets this committed stop
        // finish; its runtime requests must not die with the terminal's
        // process group (HACK-1953).
        invoke: (request) =>
          invokeNativeRuntime({ ...request, processGroup: "own" }),
        args: {
          options: {
            path: args.options.path,
            project: args.options.project,
            branch: args.options.branch,
            env: undefined,
            profile: undefined,
            target: undefined,
            expectComposeProject: undefined,
            service: undefined,
            timeout: undefined,
            json: false,
            pruneCaches: false,
            removeData: false,
            yes: false,
            recoverNativeCompose: false,
            progress: false,
            timings: false,
            timingsFile: undefined,
          },
          positionals: {},
          raw: args.raw,
        },
      });
      if (code !== 0) {
        throw new HackCliError({
          code: "E_LIFECYCLE_FAILED",
          message:
            "Native restart cleanup failed; retained data was not replaced.",
        });
      }
    },
    progress,
    start: ({
      run,
      onReady,
      signal,
      onStopSignals,
      onStopRequested,
      releaseLock,
    }) =>
      startNativeProject({
        ...startup,
        ...nativeRestartSelection({ run }),
        restore: run,
        verifiedBuildImages,
        verifiedStaticReview,
        // A replacement that ends the process on a lost VM must not leave the
        // restart's operation lock held (HACK-2096).
        beforeLostExit: releaseLock,
        // The restart's own bookkeeping first, then the startup's ready
        // report: a detached owner (`restart --json`) tells its launcher here.
        onReady: async (services, addresses) => {
          await onReady();
          await startup.onReady?.(services, addresses);
        },
        signal,
        onStopSignals,
        onProgress: (event) => {
          if (event.phase === "stopping") {
            onStopRequested();
          }
          progress(event);
        },
      }),
  });
}

/** Publish explicit user intent before runtime effects so a subsequent login respects down. */
async function updateAutostartIntent(opts: {
  readonly ctx: CliContext;
  readonly action: "up" | "down";
  readonly resolvedDownTarget?: { readonly branch: string | null };
  readonly args: {
    readonly options: {
      readonly path?: string;
      readonly project?: string;
      readonly branch?: string;
      readonly always?: boolean;
      readonly expectComposeProject?: string;
    };
  };
}): Promise<void> {
  // A name from another home can identify a checkout for this command.
  // It cannot supply the local registration that --always marks at login.
  if (opts.args.options.always && selectedRegistration.getStore()) {
    throw new CliUsageError(
      "The selected home has no registration for this name. To use --always on Compose, select the checkout with --path."
    );
  }
  const login = process.env.HACK_AUTOSTART_LOGIN === "1";
  const registry = await readProjectsRegistry();
  const selector =
    opts.args.options.project === undefined
      ? null
      : parseProjectSelectorOption({ projectOpt: opts.args.options.project });
  const requestedStartDir = resolveStartDir(opts.ctx, opts.args.options.path);
  const startDir = await realpath(requestedStartDir).catch(
    () => requestedStartDir
  );
  const marked = findAutostartRegistration({
    projects: commandRegistrations(registry.projects, selector?.name ?? null),
    selectorName: selector?.name,
    startDir,
  });
  if (!(login || opts.args.options.always || marked)) {
    return;
  }
  if (
    marked &&
    opts.args.options.expectComposeProject === undefined &&
    (await updateNativeAutostartIntent({
      project: marked,
      selectedRoot: selector ? marked.repoRoot : startDir,
      action: opts.action,
      branch: opts.args.options.branch,
      always: opts.args.options.always,
      login,
    }))
  ) {
    return;
  }
  const project = await resolveProjectForArgs({
    ctx: opts.ctx,
    pathOpt: opts.args.options.path,
    projectOpt: opts.args.options.project,
    touchRegistration: false,
  });
  if (login) {
    await assertAutostartEnvironment({ project });
    return;
  }
  // Inspect selection without printing the normal up/down worktree notice twice.
  const cfg = await readProjectConfig(project);
  const resolvedBranch =
    opts.resolvedDownTarget ??
    (await resolveEffectiveBranch({
      explicitBranch: resolveBranchSlug(opts.args.options.branch),
      projectRoot: project.projectRoot,
      autoBranchEnabled: resolveWorktreeAutoBranch(cfg),
    }));
  if (
    "source" in resolvedBranch &&
    resolvedBranch.source === "detached-worktree"
  ) {
    throw new CliUsageError(
      "Detached linked worktree requires an explicit --branch <name>."
    );
  }
  const { branch } = resolvedBranch;
  const expected = opts.args.options.expectComposeProject;
  if (expected !== undefined) {
    const base = await requireResolvedComposeBase({
      project,
      cfg,
      forBranch: branch !== null,
    });
    desktopComposeTarget({
      expected,
      base,
      computed: branch ? `${base}--${branch}` : null,
    });
    const markerRoot =
      marked && (await realpath(marked.repoRoot).catch(() => marked.repoRoot));
    const actualRoot = await realpath(project.projectRoot).catch(
      () => project.projectRoot
    );
    if (marked && markerRoot !== actualRoot) {
      // A worktree cannot change the primary checkout's intent.
      return;
    }
  }
  if (opts.action === "up" && opts.args.options.always) {
    await enableAutostartForUp({
      project,
      startDir: resolveStartDir(opts.ctx, opts.args.options.path),
      selectorName: selector?.name,
      branch,
      registry,
    });
    return;
  }
  const projectDir = await realpath(project.projectDir).catch(
    () => project.projectDir
  );
  const projectRoot = await realpath(project.projectRoot).catch(
    () => project.projectRoot
  );
  const registered = registry.projects.find(
    (entry) =>
      entry.projectDir === projectDir ||
      entry.worktrees?.some((worktree) => worktree.path === projectRoot)
  );
  if (registered?.autostart && registered.autostart.branch === branch) {
    await setProjectAutostartPaused({
      id: registered.id,
      paused: opts.action === "down",
    });
  }
}

async function handlePull({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: CommandArgs<typeof pullOptions, readonly []>;
}): Promise<number> {
  const json = args.options.json === true;
  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const native = resolveNativeRuntimeSelection();
  const envName = resolveRequestedEnvName({ envOption: args.options.env });
  if (native) {
    const { tryDirectPull } = await import("../backends/native-direct-pull.ts");
    const direct = await tryDirectPull({
      project: { ...project, envName },
      runtime: native,
      select: async () => {
        const { branch } = await resolveEffectiveBranchIdentityForCommand({
          project,
          branchOption: undefined,
          quiet: true,
        });
        const { profiles } = await resolveNativeProfileSelectionForProject({
          project,
          envName,
          cliProfile: args.options.profile,
        });
        const cfg = await readProjectConfig(project);
        if (cfg.parseError) {
          throw new CliUsageError(
            "Native pull requires valid project configuration."
          );
        }
        const devHost = await resolveRuntimeDevHost({ project, branch });
        return {
          profiles,
          branch,
          metadata: {
            devHost,
            aliasHost: resolveBranchAliasHost({ devHost, cfg }),
            projectName: await resolveComposeProjectName({ project, cfg }),
          },
        };
      },
    });
    if (direct !== undefined) {
      if (json) {
        emitCliResult({ result: okResult({ data: { images: direct } }) });
      }
      return 0;
    }
    const setup = await requireNativeSetup({
      runtime: native,
      cwd: ctx.cwd,
      json,
    });
    if (setup !== 0) {
      return setup;
    }
    const { profiles } = await resolveNativeProfileSelectionForProject({
      project,
      envName,
      cliProfile: args.options.profile,
    });
    const images = await pullNativeProjectImages({
      runtime: native,
      project: { ...project, envName },
      profiles,
    });
    if (json) {
      emitCliResult({ result: okResult({ data: { images } }) });
    }
    return 0;
  }
  const cfg = await readProjectConfig(project);
  const composeProject = await resolveComposeProjectName({ project, cfg });
  const composeEnv = await resolveComposeProcessEnv({ project, envName });
  const exitCode = await runShell(
    [
      ...buildComposeArgs({
        composeFiles: [project.composeFile],
        composeProject,
        profiles: parseCsvList(args.options.profile),
        cwd: dirname(project.composeFile),
      }),
      "pull",
    ],
    {
      cwd: dirname(project.composeFile),
      env: composeEnv,
      forwardSignals: true,
      stdout: json ? "stderr" : "inherit",
    }
  );
  if (json) {
    emitCliResult({
      result:
        exitCode === 0
          ? okResult({ data: { backend: "compose" } })
          : errorResult({
              code: "E_LIFECYCLE_FAILED",
              message: "Compose pull failed.",
            }),
    });
  }
  return exitCode;
}

function nativeImageTagMode(
  options: UpArgs["options"]
): "refresh" | "offline" | undefined {
  if (options.refreshImages && options.offline) {
    throw new CliUsageError("Use either --refresh-images or --offline.");
  }
  if (options.refreshImages) {
    return "refresh";
  }
  if (options.offline) {
    return "offline";
  }
}

async function handleUp(
  input: Parameters<typeof handleUpUnlocked>[0]
): Promise<number> {
  const raw = input.args.options.hostCaBundle;
  if (raw === undefined) {
    await noteHostCaBundleOnNative({ json: input.args.options.json === true });
    return await handleUpWithHostCaBundle(input);
  }
  if (activeRuntimeEngine().engine === "native") {
    throw new CliUsageError(
      `${HOST_CA_BUNDLE_FLAG} requires the Compose backend (${HOST_CA_BUNDLE_NATIVE_REASON}).`
    );
  }
  let setting: ReturnType<typeof parseHostCaBundleSetting>;
  try {
    setting = parseHostCaBundleSetting(raw, { cwd: input.ctx.cwd });
  } catch {
    throw new CliUsageError(
      `${HOST_CA_BUNDLE_FLAG} must be auto, off or the path of a CA bundle file.`
    );
  }
  return await withHostCaBundleRequest(setting, () =>
    handleUpWithHostCaBundle(input)
  );
}

/**
 * A native start does not apply `containers.host_ca_bundle`: say so once, in
 * the foreground, when the setting would otherwise have changed the services.
 */
async function noteHostCaBundleOnNative(opts: {
  readonly json: boolean;
}): Promise<void> {
  if (
    activeRuntimeEngine().engine !== "native" ||
    isNativeDetachedOwnerProcess()
  ) {
    return;
  }
  const { source } = await resolveHostCaBundleSource();
  if (source !== null) {
    nativeLocalDirectoriesWarn(opts.json)(hostCaBundleNativeNotice(source));
  }
}

async function handleUpWithHostCaBundle(
  input: Parameters<typeof handleUpUnlocked>[0]
): Promise<number> {
  validateComposeExpectation(input.args.options);
  const { json, timings, timingsFile } = input.args.options;
  if (timings || timingsFile !== undefined || json) {
    const native = activeRuntimeEngine().engine === "native";
    if (!native && (timings || timingsFile !== undefined)) {
      throw new CliUsageError(
        "--timings and --timings-file require the native backend."
      );
    }
    if (native && !isNativeDetachedOwnerProcess()) {
      return await withCommandTimings(
        timingsFile,
        () => runUpWithAutostart(input),
        timings && !json ? printUpTimings : undefined
      );
    }
  }
  return await runUpWithAutostart(input);
}

async function runUpWithAutostart(
  input: Parameters<typeof handleUpUnlocked>[0]
): Promise<number> {
  const autostartTiming = beginUpTiming("cli.autostart");
  parseRequestedTarget({ raw: input.args.options.target });
  nativeImageTagMode(input.args.options);
  const login = process.env.HACK_AUTOSTART_LOGIN === "1";
  if (!login) {
    await updateAutostartIntent({ ...input, action: "up" });
  }
  const run = async (loginComposeBase?: string, lockedComposeName?: string) => {
    if (login) {
      await updateAutostartIntent({ ...input, action: "up" });
    }
    autostartTiming?.();
    return await handleUpUnlocked({
      ...input,
      loginComposeBase,
      lockedComposeName,
    });
  };
  // Local Compose startup admits its copy after resolving the final name,
  // so it can release both locks around attached hooks. Login admits here
  // to preserve the trusted unattended intent check.
  if (!login) {
    return await run();
  }
  return await withAutostartCommandLock({
    action: "up",
    cwd: input.ctx.cwd,
    path: input.args.options.path,
    project: input.args.options.project,
    branch: input.args.options.branch,
    expectComposeProject: input.args.options.expectComposeProject,
    resolveLoginComposeBase: ({ project, cfg, branch }) =>
      resolveLoginComposeBase({
        project,
        cfg,
        branch,
        envOption: input.args.options.env,
      }),
    run,
  });
}

/**
 * Starts the detached native owner. An unconfirmed start is explained by the
 * instance's run mapping when another native home owns it (HACK-2339).
 */
async function launchNativeDetachedUp(opts: {
  readonly cwd: string;
  readonly args: readonly string[];
  readonly json: boolean;
  readonly targeted?: boolean;
  readonly action?: "up" | "restart";
  readonly diagnosticScope?: NativeOwnerDiagnosticScope;
  readonly scope: Parameters<
    typeof explainUnconfirmedNativeDetachedStart
  >[0]["scope"];
}): Promise<number> {
  // The detached owner's output is not shown, so a native-format project's
  // start deadline over the native engine's cap refuses here (HACK-2854).
  const projectRoot =
    opts.diagnosticScope?.projectRoot ?? opts.scope?.projectRoot;
  if (projectRoot !== undefined) {
    await assertNativeAuthoredStartTimeoutWithinCap({
      projectRoot,
      env: process.env,
    });
  }
  try {
    return await startNativeDetachedUp({
      cwd: opts.cwd,
      args: opts.args,
      json: opts.json,
      targeted: opts.targeted,
      action: opts.action,
      diagnosticScope: opts.diagnosticScope ?? opts.scope ?? undefined,
    });
  } catch (error) {
    throw await explainUnconfirmedNativeDetachedStart({
      error,
      scope: opts.scope,
    });
  }
}

/** The Compose-file project and instance this detached command selects. */
async function resolveNativeDetachedLaunchScope(opts: {
  readonly ctx: CliContext;
  readonly quiet?: boolean;
  readonly args: RestartArgs | UpArgs;
  readonly native: NonNullable<
    ReturnType<typeof resolveNativeRuntimeSelection>
  >;
}): Promise<NativeProjectRunScope> {
  const project = await resolveProjectForArgs({
    ctx: opts.ctx,
    pathOpt: opts.args.options.path,
    projectOpt: opts.args.options.project,
    touchRegistration: false,
  });
  const identity = await resolveEffectiveBranchIdentityForCommand({
    project,
    branchOption: opts.args.options.branch,
    noticeToStderr: true,
    quiet: opts.quiet,
  });
  return {
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    nativeHome: opts.native.home,
    branch: identity.branch,
  };
}

async function handleUpUnlocked({
  ctx,
  args,
  loginComposeBase,
  lockedComposeName,
}: {
  readonly ctx: CliContext;
  readonly args: UpArgs;
  readonly loginComposeBase?: string;
  readonly lockedComposeName?: string;
}): Promise<number> {
  prepareLifecycleProgress({
    action: "up",
    progress: args.options.progress,
    json: args.options.json,
    backend: activeRuntimeEngine().engine,
  });
  // Refuse a malformed --target before any project or runtime work.
  parseRequestedTarget({ raw: args.options.target });
  if (resolveNativeRuntimeSelection()) {
    // Once per `hack up`, whichever native start path follows (HACK-2026).
    noteNativeBackendBeta({ json: args.options.json === true });
  }
  const native = resolveNativeRuntimeSelection();
  if ((args.options.refreshImages || args.options.offline) && !native) {
    throw new CliUsageError(
      "--refresh-images and --offline require the native backend."
    );
  }
  if (args.options.refreshImages && args.options.offline) {
    throw new CliUsageError("Use either --refresh-images or --offline.");
  }
  if (native && args.options.use !== undefined) {
    throw new CliUsageError("--use requires the Compose backend.");
  }
  let authoredScope: NativeOwnerDiagnosticScope | undefined;
  const resolveAuthored = async () => {
    // Interactive setup can run between the first probe and a fresh selection.
    authoredScope = undefined;
    const authored = await selectNativeAuthoredUp({
      cwd: ctx.cwd,
      path: args.options.path,
      project: args.options.project,
      branch: args.options.branch,
      profiles:
        args.options.profile === undefined
          ? undefined
          : parseCsvList(args.options.profile),
    });
    if (authored && native) {
      authoredScope = {
        authored: true,
        projectRoot: authored.projectRoot,
        projectDir: resolve(authored.projectRoot, ".hack"),
        nativeHome: native.home,
        branch: authored.branch,
      };
    }
    return authored;
  };
  const requestedSelection = () => ({
    path: args.options.path,
    project: args.options.project,
    branch: args.options.branch,
    env: resolveRequestedEnvName({ envOption: args.options.env }),
    profiles:
      nativeProfileOption(args.options.profile) === undefined
        ? undefined
        : parseCsvList(args.options.profile),
  });
  const validateRunning = (projectRoot: string, branch: string | null) => {
    if (args.options.refreshImages) {
      const selection = [
        `--path=${quoteShellWord(projectRoot)}`,
        ...(branch ? [`--branch=${quoteShellWord(branch)}`] : []),
      ].join(" ");
      throw new CliUsageError(
        `Stop the running project with hack down ${selection}, then run hack up ${selection} --refresh-images.`
      );
    }
  };
  if (native) {
    refuseUnsupportedNativeUpOptions({
      restart: false,
      target: args.options.target,
      services: args.positionals.services,
    });
    let answered = false;
    const setupExit = await requireNativeSetup({
      runtime: native,
      cwd: ctx.cwd,
      json: args.options.json === true,
      prepareDirect: async () => {
        const { directProjectAvailable, prepareDirectHome } = await import(
          "../backends/native-direct-project.ts"
        );
        if (
          !(await directProjectAvailable(native)) ||
          args.positionals.services?.length
        ) {
          return false;
        }
        const authored = await resolveAuthored();
        if (authored) {
          if (!(args.options.detach || args.options.json)) {
            return false;
          }
          // No setup exemption for a new launch. Complete the read-only
          // answer here, while a miss still takes the ordinary setup path.
          answered =
            (await answerAuthoredAlreadyRunning({
              native,
              json: args.options.json === true,
              selection: requestedSelection(),
              authored,
              startedAtMs: Date.now(),
              directOnly: true,
              validateRunning,
            })) === 0;
          return answered;
        }
        const project = await resolveProjectForArgs({
          ctx,
          pathOpt: args.options.path,
          projectOpt: args.options.project,
          touchRegistration: false,
        });
        return await prepareDirectHome({
          runtime: native,
          projectRoot: project.projectRoot,
          projectDir: project.projectDir,
        });
      },
    });
    if (answered) {
      await reportAuthoredSettingsNotApplied({
        scope: authoredScope,
        json: args.options.json === true,
      });
      return 0;
    }
    if (setupExit !== 0) {
      return setupExit;
    }
    // Detached children and setup continuations use exactly the selected home.
    process.env.HACK_NATIVE_HOME = native.home;
    noteActivityPhase("native.up");
  }
  if ((args.options.detach || args.options.json) && native) {
    refuseUnsupportedNativeUpOptions({
      restart: false,
      target: args.options.target,
      services: args.positionals.services,
    });
    const childArgs = nativeDetachedOwnerArgs({
      action: "up",
      options: args.options,
    });
    if (args.positionals.services?.length) {
      await refuseAuthoredTargetedUp({
        cwd: ctx.cwd,
        path: args.options.path,
        project: args.options.project,
      });
      await reportNativeLocalDirectoriesBeforeLaunch({
        ctx,
        path: args.options.path,
        project: args.options.project,
        json: args.options.json === true,
      });
      return await launchNativeDetachedUp({
        cwd: ctx.cwd,
        args: [...childArgs, "--", ...args.positionals.services],
        json: args.options.json === true,
        targeted: true,
        diagnosticScope: await resolveNativeDetachedLaunchScope({
          ctx,
          args,
          native,
          quiet: true,
        }).catch(() => undefined),
        scope: null,
      });
    }
    // The instance the child will start, for explaining an unconfirmed start.
    let launchScope: Parameters<
      typeof explainUnconfirmedNativeDetachedStart
    >[0]["scope"] = null;
    let launchBranch: string | null = null;
    const alreadyRunning = await answerNativeAlreadyRunning({
      native,
      json: args.options.json === true,
      wait: args.options.wait === true,
      resolveAuthored,
      selection: requestedSelection(),
      resolveProject: () =>
        resolveProjectForArgs({
          ctx,
          pathOpt: args.options.path,
          projectOpt: args.options.project,
          touchRegistration: false,
        }),
      resolveBranch: async (project) => {
        const identity = await resolveEffectiveBranchIdentityForCommand({
          project,
          branchOption: args.options.branch,
          noticeToStderr: args.options.json === true,
        });
        // The detached child only sees the slug, so the launcher records
        // the name and the child keeps it.
        await recordBranchUsageIfNeeded({
          project,
          branch: identity.branch,
          name: isNativeDetachedOwnerProcess() ? null : identity.name,
        });
        launchScope = {
          projectRoot: project.projectRoot,
          projectDir: project.projectDir,
          nativeHome: native.home,
          branch: identity.branch,
        };
        return identity.branch;
      },
      onBranchResolved: (branch) => {
        launchBranch = branch;
        if (args.options.branch === undefined && branch !== null) {
          childArgs.push(`--branch=${branch}`);
        }
      },
      validateRunning,
      notifyRunning: async (saved, project) => {
        await trackNativeLocalDirectories({
          project,
          branch: launchBranch ?? args.options.branch ?? null,
          mode: "running",
          warn: nativeLocalDirectoriesWarn(args.options.json === true),
        });
        if (nativeProfileOption(args.options.profile) !== undefined) {
          return;
        }
        const notice = await nativeRetainedProfilesDrift({
          project,
          saved,
        });
        if (notice) {
          process.stderr.write(`${notice}\n`);
        }
      },
    });
    // A native-format project's settings that the native engine does not
    // apply yet (HACK-2854): reported once here, by the launcher, for both a
    // fresh launch and an already-running instance. The detached owner's
    // output is not shown, and it stays quiet.
    await reportAuthoredSettingsNotApplied({
      scope: authoredScope,
      json: args.options.json === true,
    });
    if (alreadyRunning !== null) {
      const scope = authoredScope ?? launchScope;
      if (scope) {
        await retireNativeOwnerStderr(scope);
      }
      return alreadyRunning;
    }
    const ownerTiming = beginUpTiming("cli.owner.prepare");
    await reportNativeLocalDirectoriesBeforeLaunch({
      ctx,
      path: args.options.path,
      project: args.options.project,
      json: args.options.json === true,
      track: {
        branch: launchBranch ?? args.options.branch ?? null,
        mode: "start",
      },
    });
    ownerTiming?.();
    return await launchNativeDetachedUp({
      cwd: ctx.cwd,
      args: childArgs,
      json: args.options.json === true,
      scope: launchScope,
      diagnosticScope: authoredScope,
    });
  }
  const authored = await tryNativeComposeCommand({
    cwd: ctx.cwd,
    path: args.options.path,
    project: args.options.project,
    operation: "up",
    instance: args.options.branch,
    profiles: parseCsvList(args.options.profile),
    overlay: args.options.env,
    json: args.options.json,
    detach: args.options.detach,
    services: args.positionals.services,
    imageTagMode: nativeImageTagMode(args.options),
    ...refusedNativeFormatOptions({
      "--target": args.options.target,
      "--progress": args.options.progress,
    }),
    // Raised only on the Compose backend, as a usage error ahead of the
    // project's prerequisites, like the Compose-format path below.
    ...composeUpUsageRefusal({
      wait: args.options.wait,
      detach: args.options.detach,
      json: args.options.json,
    }),
  });
  if (authored !== null) {
    return authored;
  }
  if (native) {
    return await handleNativeUp({ ctx, args, native });
  }
  const json = args.options.json === true;
  if (!json) {
    return await runUpCommand({
      ctx,
      args,
      json: false,
      loginComposeBase,
      lockedComposeName,
    });
  }

  // `--json`: keep stdout reserved for the result envelope.
  setLoggerBackendOverride({ backend: "console" });
  const startedAtMs = Date.now();
  try {
    return await runUpCommand({
      ctx,
      args,
      json: true,
      startedAtMs,
      loginComposeBase,
      lockedComposeName,
    });
  } catch (error: unknown) {
    return emitLifecycleResult({
      result: buildLifecycleJsonErrorResult({ error }),
      exitCode: 1,
    });
  }
}

function abortableReceiptDelay(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal.addEventListener("abort", done, { once: true });
  });
}

const UP_RETRY_VALUE_OPTIONS = new Set([
  "--path",
  "-p",
  "--project",
  "--branch",
  "--env",
  "--profile",
  "--target",
  "--timings-file",
]);

function printedUpRetry(argv: readonly string[]): string {
  const words = [currentCandidateLauncher().command];
  for (let index = 0; index < argv.length; index += 1) {
    const word = argv[index];
    if (word === undefined) {
      break;
    }
    if (word === "--") {
      words.push(...argv.slice(index));
      break;
    }
    const value = argv[index + 1];
    if (UP_RETRY_VALUE_OPTIONS.has(word) && value !== undefined) {
      words.push(`${word === "-p" ? "--path" : word}=${value}`);
      index += 1;
    } else {
      words.push(word);
    }
  }
  return printedShellCommand(words);
}

// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: `up` resolves remote routing and local launch inputs in one flow.
async function runUpCommand({
  ctx,
  args,
  json,
  startedAtMs,
  loginComposeBase,
  lockedComposeName,
}: {
  readonly ctx: CliContext;
  readonly args: UpArgs;
  readonly json: boolean;
  readonly startedAtMs?: number;
  readonly loginComposeBase?: string;
  readonly lockedComposeName?: string;
}): Promise<number> {
  const detach = args.options.detach || json;
  // An attached Compose `up` does not return; `--wait` applies with -d.
  const waitRefusal = composeUpWaitRefusal({
    wait: args.options.wait,
    detach,
  });
  if (waitRefusal !== undefined) {
    throw new CliUsageError(waitRefusal);
  }
  const startedAt = performance.now();
  let budgets = resolveDetachedComposeBudgets(detach);
  let project: Awaited<ReturnType<typeof requireProjectContext>>;
  try {
    project = await resolveProjectForArgs({
      ctx,
      pathOpt: args.options.path,
      projectOpt: args.options.project,
    });
  } catch (error: unknown) {
    // Without --json the error reaches the CLI's closed-error renderer, like
    // `down` and `restart`: one `E_PROJECT_NOT_FOUND: ...` line, no stack.
    if (json && error instanceof MissingProjectContextError) {
      return emitLifecycleResult({
        result: errorResult({
          code: "E_PROJECT_NOT_FOUND",
          message: error.message,
        }),
        exitCode: 1,
      });
    }
    throw error;
  }
  project = await pinComposeCheckout(project);
  const cfg = await readProjectConfig(project);
  const choices = await prepareRemoteChoices({
    projectDir: project.projectDir,
    defaults: cfg.prerequisites?.config?.selected ?? [],
    services: args.positionals.services,
    use: args.options.use,
  });
  if (
    !(await enforceProjectPrerequisites(
      remotePrerequisites(cfg, choices),
      json,
      project.projectRoot,
      { composeFile: project.composeFile, services: args.positionals.services }
    ))
  ) {
    return 1;
  }
  budgets = await withProjectComposeBudgets({ budgets, detach, project });
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });
  // Before anything is recorded, rewritten or started.
  await prepareProjectReferenceDelivery({
    command: "up",
    project,
    cfg,
    envName,
  });
  const branchIdentity = await resolveEffectiveBranchIdentityForCommand({
    project,
    branchOption: args.options.branch,
    noticeToStderr: json,
    warnOnRetarget: true,
  });
  const branch = branchIdentity.branch;
  const profiles = parseCsvList(args.options.profile);

  await recordBranchUsageIfNeeded({
    project,
    branch,
    // The detached native child sees only the slug; its launcher recorded
    // the name.
    name: isNativeDetachedOwnerProcess() ? null : branchIdentity.name,
  });
  const remoteUpCode = await runRemoteLifecycleCommand({
    project,
    action: "up",
    branch,
    profiles,
    envName,
    requestedTarget: args.options.target,
    detach,
    services: args.positionals.services,
  });
  if (remoteUpCode !== null) {
    if (json) {
      return emitRemoteLifecycleJson({
        action: "up",
        exitCode: remoteUpCode,
        project: defaultProjectSlugFromPath(
          project.selectedRoot ?? project.projectRoot
        ),
        branch,
        startedAtMs,
      });
    }
    return remoteUpCode;
  }
  await maybeSyncOauthAliasesInCompose({ project });
  // Keep machine-local generated files (.internal/, .branch/, .env, env
  // state) out of git status without writing into the user's tree: the rules
  // go into the repository's info/exclude. Only init and doctor --fix write
  // the committed .hack/.gitignore (HACK-1278).
  await ensureHackGitInfoExclude({ projectDir: project.projectDir });

  // Refused before the parse warning, which carries the same message.
  const localDirectoriesRefusal = refuseInvalidLocalDirectories({ cfg, json });
  if (localDirectoriesRefusal !== null) {
    return localDirectoriesRefusal;
  }
  if (cfg.parseError) {
    const configPath = cfg.configPath ?? project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${cfg.parseError}`,
    });
  }
  const sharedHelperRefusal = refuseInvalidSharedHelpers({ cfg, json });
  if (sharedHelperRefusal !== null) {
    return sharedHelperRefusal;
  }
  if (
    resolveLifecycleRunner({ runner: cfg.lifecycle?.runner }) === "supervisor"
  ) {
    await preflightLifecycleSupervisor();
  }

  const rawComposeBase = await resolveComposeProjectName({ project, cfg });
  const configuredComposeBase =
    loginComposeBase ??
    (await resolveCommandComposeBase({
      project,
      cfg,
      forBranch: branch !== null,
      expected: args.options.expectComposeProject,
    }));
  const projectName = sanitizeProjectSlug(rawComposeBase);
  const devHost = await resolveRuntimeDevHost({ project, branch });
  const aliasHost = resolveBranchAliasHost({ devHost, cfg });
  const internalSettings = resolveInternalSettings(cfg);
  await maybePromptToStartGlobal({ internal: internalSettings });

  const allServiceNames = await readComposeServiceNames(project.composeFile);
  const requestedServices = resolveRequestedComposeServices({
    requested: args.positionals.services,
    available: allServiceNames,
  });
  const serviceScoped = requestedServices.length > 0;
  const scopedDependencyCache = serviceScoped
    ? await resolveDependencyCacheOverride({
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        projectName,
        composeFile: project.composeFile,
      })
    : null;
  const resolveInputs = async (
    remoteStartup?: Awaited<ReturnType<typeof prepareRemoteStartup>>
  ) => {
    const targetServices =
      remoteStartup?.targets ??
      (serviceScoped ? requestedServices : allServiceNames);
    const cacheBootstrapServices = scopedDependencyCache
      ? await resolveDependencyCacheBootstrapServices({
          composeFile: project.composeFile,
          cache: scopedDependencyCache,
          targetServices,
        })
      : [];
    const preparedServices = [
      ...new Set([...targetServices, ...cacheBootstrapServices]),
    ];
    const managed = await resolveComposeEnvOverrides({
      project,
      projectName,
      targetServices: preparedServices,
      allServiceNames,
      envName,
      persist: !(detach || serviceScoped),
    });
    return {
      targetServices,
      cacheBootstrapServices,
      preparedServices,
      envOverrides: extendRemoteEnv(managed, remoteStartup, choices),
    };
  };
  const initialInputs = choices.length ? undefined : await resolveInputs();
  const nameEnv =
    initialInputs?.envOverrides.env ??
    (
      await resolveProjectExecutionEnv({
        project,
        projectName,
        envName,
        readOnly: true,
      })
    ).env;
  const baseProjectName = await resolveUpComposeBase({
    project,
    cfg,
    configured: configuredComposeBase,
    forBranch: branch !== null,
    env: nameEnv,
    alreadyResolved:
      args.options.expectComposeProject !== undefined ||
      loginComposeBase !== undefined,
  });
  const target = resolveRestartTarget({ baseProjectName, branch });
  const finalName = target.composeProjectName ?? baseProjectName;
  if (lockedComposeName !== undefined && lockedComposeName !== finalName) {
    throw new HackCliError({
      code: "E_CANCELLED",
      message: "The Compose project changed during startup. Retry the command.",
    });
  }
  const admission =
    (detach || serviceScoped || choices.length > 0) &&
    lockedComposeName === undefined
      ? createComposeAdmission({
          projectDir: project.projectDir,
          branch,
          resolveTarget: async () => ({ name: finalName, target: undefined }),
        })
      : undefined;
  try {
    await admission?.enter();
    const remoteStartup = await prepareRemoteStartup({
      project,
      baseProjectName,
      composeProject: target.composeProjectName,
      profiles,
      envName,
      choices,
    });
    const inputs = initialInputs ?? (await resolveInputs(remoteStartup));
    return await runResolvedComposeUp({
      args,
      json,
      startedAtMs,
      startedAt,
      detach,
      budgets,
      project,
      cfg,
      branch,
      profiles,
      projectName,
      rawComposeBase,
      baseProjectName,
      loginComposeBase,
      target,
      devHost,
      aliasHost,
      allServiceNames,
      requestedServices,
      scopedDependencyCache,
      ...inputs,
      remoteStartup,
      choices,
      admission,
    });
  } finally {
    await admission?.leave();
  }
}

/** Hold checkout then name during effects. Attached hooks can reenter the CLI. */
function createComposeAdmission<Target>(opts: {
  readonly projectDir: string;
  readonly branch: string | null;
  readonly resolveTarget: () => Promise<{
    readonly name: string;
    readonly target: Target;
  }>;
}) {
  let selected: Awaited<ReturnType<typeof opts.resolveTarget>> | undefined;
  return createReleasableAdmission<Target>((run, signal) =>
    withComposeCopyLock({
      ...opts,
      signal,
      run: async () => {
        const selection = (selected ??= await opts.resolveTarget());
        return await withComposeNameLock(
          selection.name,
          () => run(selection.target),
          signal
        );
      },
    })
  );
}

function createReleasableAdmission<Target>(
  withLocks: <T>(
    run: (target: Target) => Promise<T>,
    signal?: AbortSignal
  ) => Promise<T>
) {
  let owner:
    | { readonly release: () => void; readonly settled: Promise<void> }
    | undefined;
  return {
    withLocks,
    async enter(): Promise<Target> {
      const entered = Promise.withResolvers<Target>();
      const release = Promise.withResolvers<void>();
      const cancellation = new AbortController();
      const settled = withLocks((target) => {
        entered.resolve(target);
        return release.promise;
      }, cancellation.signal);
      const signals = installLifecycleSignalCleanup({
        cleanup: async () => {
          cancellation.abort();
          release.resolve();
          await settled.catch(() => undefined);
        },
      });
      try {
        const target = await Promise.race([
          entered.promise,
          settled.then(() => entered.promise),
        ]);
        cancellation.signal.throwIfAborted();
        owner = { release: release.resolve, settled };
        return target;
      } finally {
        signals.dispose();
      }
    },
    async leave(): Promise<void> {
      const held = owner;
      owner = undefined;
      held?.release();
      await held?.settled;
    },
  };
}

/** Release both locks for an attached hook, then resume the same copy on success. */
type ComposeHookAdmission = Pick<
  ReturnType<typeof createReleasableAdmission>,
  "enter" | "leave"
>;

async function runAttachedComposeHook(opts: {
  readonly admission: ComposeHookAdmission;
  readonly run: () => Promise<number>;
  readonly onReadmission: () => void | Promise<void>;
}): Promise<number> {
  await opts.admission.leave();
  const code = await opts.run();
  if (code === 0) {
    await opts.admission.enter();
    await opts.onReadmission();
  }
  return code;
}

class ComposeLaunchSupersededError extends HackCliError {
  constructor() {
    super({
      code: "E_CANCELLED",
      message: "The Compose copy changed while its lifecycle hook was running.",
    });
  }
}

/** Compare published launches after a hook temporarily released admission. */
async function captureComposeLaunchCheck(opts: {
  readonly projectDir: string;
  readonly branch: string | null;
  readonly keys: readonly string[];
}): Promise<() => Promise<void>> {
  const readCopy = async () =>
    (await readProjectRuntimeState(opts)).filter(
      (record) =>
        record.launchBranch === opts.branch ||
        opts.keys.includes(record.composeProject)
    );
  const before = new Map(
    (await readCopy()).map((record) => [record.composeProject, record])
  );
  return async () => {
    for (const current of await readCopy()) {
      const previous = before.get(current.composeProject);
      // A hook can stop the copy. A replacement belongs to its own command.
      if (
        current.launchId !== previous?.launchId ||
        current.updatedAt !== previous?.updatedAt
      ) {
        throw new ComposeLaunchSupersededError();
      }
    }
  };
}

async function resumePublishedComposeLaunch(opts: {
  readonly admission: ReturnType<typeof createComposeAdmission>;
  readonly isCurrent: () => Promise<boolean>;
}): Promise<void> {
  await opts.admission.enter();
  try {
    if (!(await opts.isCurrent())) {
      throw new ComposeLaunchSupersededError();
    }
  } catch (error: unknown) {
    await opts.admission.leave();
    throw error;
  }
}

async function cleanupComposeLifecycle(opts: {
  readonly releasedForHook: boolean;
  readonly admission?: ReturnType<typeof createComposeAdmission>;
  readonly isCurrent: () => Promise<boolean>;
  readonly assertEngine: () => Promise<void>;
  readonly cleanup: LifecycleOperationCleanup | null;
  readonly options?: Parameters<LifecycleOperationCleanup>[0];
}): Promise<unknown> {
  const { cleanup } = opts;
  if (!cleanup) {
    return;
  }
  if (!(opts.releasedForHook && opts.admission)) {
    return await cleanup(opts.options);
  }
  return await opts.admission.withLocks(async () => {
    // A successor can start while the attached hook holds no locks. The mux
    // controller also checks adoption that occurred before Compose dispatch.
    if (await opts.isCurrent()) {
      await opts.assertEngine();
      return await cleanup(opts.options);
    }
  }, opts.options?.force);
}

/** Resolve saved launch and process ownership only after name-lock admission. */
// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: Compose startup settles hooks, managed processes and detached dispatch in one flow.
async function runResolvedComposeUp({
  args,
  json,
  startedAtMs,
  startedAt,
  detach,
  budgets,
  project,
  cfg,
  branch,
  profiles,
  projectName,
  rawComposeBase,
  baseProjectName,
  loginComposeBase,
  target,
  devHost,
  aliasHost,
  allServiceNames,
  requestedServices,
  targetServices,
  preparedServices,
  cacheBootstrapServices,
  scopedDependencyCache,
  envOverrides,
  remoteStartup,
  choices,
  admission,
}: {
  readonly args: UpArgs;
  readonly json: boolean;
  readonly startedAtMs?: number;
  readonly startedAt: number;
  readonly detach: boolean;
  readonly budgets: ReturnType<typeof resolveDetachedComposeBudgets>;
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly profiles: readonly string[];
  readonly projectName: string;
  readonly rawComposeBase: string;
  readonly baseProjectName: string;
  readonly loginComposeBase?: string;
  readonly target: ReturnType<typeof resolveRestartTarget>;
  readonly devHost: Awaited<ReturnType<typeof resolveRuntimeDevHost>>;
  readonly aliasHost: ReturnType<typeof resolveBranchAliasHost>;
  readonly allServiceNames: readonly string[];
  readonly requestedServices: readonly string[];
  readonly targetServices: readonly string[];
  readonly preparedServices: readonly string[];
  readonly cacheBootstrapServices: readonly string[];
  readonly scopedDependencyCache: Awaited<
    ReturnType<typeof resolveDependencyCacheOverride>
  > | null;
  readonly envOverrides: Awaited<ReturnType<typeof resolveComposeEnvOverrides>>;
  readonly remoteStartup: Awaited<ReturnType<typeof prepareRemoteStartup>>;
  readonly choices: Parameters<typeof recordStartedRemotes>[2];
  readonly admission?: ReturnType<typeof createComposeAdmission>;
}): Promise<number> {
  const { startupTimeoutMs } = budgets;
  const {
    lifecycleComposeProject: exactLifecycleKey,
    composeProjectName: branchProjectName,
  } = target;
  const serviceScoped = requestedServices.length > 0;
  const readSavedLifecycle = () =>
    resolveStoredComposeLifecycleKey({
      project,
      branch,
      base: baseProjectName,
      legacyBase: rawComposeBase,
      executionEnv: envOverrides.env,
      allowFreshStart: !serviceScoped,
    });
  const savedLifecycle = await readSavedLifecycle();
  const { lifecycleComposeProject: savedLifecycleKey } = savedLifecycle;
  const pinnedBase =
    loginComposeBase ??
    (baseProjectName !== rawComposeBase ||
    savedLifecycle.verifiedLegacy ||
    savedLifecycle.staleLegacyKey
      ? baseProjectName
      : null);
  const composeProjectName = desktopComposeTarget({
    expected: args.options.expectComposeProject,
    base: baseProjectName,
    computed:
      branchProjectName ??
      pinnedBase ??
      (detach || serviceScoped || remoteStartup ? baseProjectName : null),
  });
  const expectedComposeProject =
    args.options.expectComposeProject ??
    (detach || serviceScoped || pinnedBase || remoteStartup
      ? (composeProjectName ?? undefined)
      : undefined);
  beginLifecycleProgress({ project: composeProjectName ?? baseProjectName });
  const foregroundEnvFile =
    !detach && serviceScoped
      ? await prepareForegroundComposeEnvOverride({
          projectDir: project.projectDir,
          text: envOverrides.referenceText,
        })
      : undefined;

  // Preserve the owner of a live upgraded session. Its controller must see
  // the existing key to verify, reuse or replace it under its ownership lock.
  const legacyOwner =
    savedLifecycleKey !== exactLifecycleKey &&
    (await readLifecycleState(project)).some(
      (entry) => entry.composeProject === savedLifecycleKey
    );
  const lifecycleComposeProject =
    serviceScoped || legacyOwner ? savedLifecycleKey : exactLifecycleKey;
  const originalLaunch = await readProjectRuntimeStateEntry({
    projectDir: project.projectDir,
    composeProject: savedLifecycleKey,
  });
  const engineOptions = {
    record: originalLaunch,
    projectDir: project.projectDir,
    env: envOverrides.env,
  };
  await assertDockerLaunchEngine({ ...engineOptions, settingsOnly: true });
  const engine = createDockerLaunchGuard(engineOptions);

  let admissionNeedsRefresh = false;
  const runAttachedHook = admission
    ? (run: () => Promise<number>) =>
        runAttachedComposeHook({
          admission,
          run,
          onReadmission: () => {
            admissionNeedsRefresh = true;
          },
        })
    : undefined;
  const captureRuntime = async (checkOwnership: boolean) => {
    if (admissionNeedsRefresh) {
      const current = await readSavedLifecycle();
      if (current.lifecycleComposeProject !== savedLifecycleKey) {
        throw new HackCliError({
          code: "E_CANCELLED",
          message:
            "The saved lifecycle changed during startup. Retry the command.",
        });
      }
      const record = await readProjectRuntimeStateEntry({
        projectDir: project.projectDir,
        composeProject: savedLifecycleKey,
      });
      await assertDockerLaunchEngine({ ...engineOptions, record });
      admissionNeedsRefresh = false;
    }
    const captured = await engine.capture();
    if (checkOwnership && admission) {
      await assertDesktopComposeOwnership({
        expected: expectedComposeProject,
        project,
        composeProjectName,
        profiles,
        env: envOverrides.env,
        action: "start",
      });
      await engine.verify();
    }
    return captured;
  };

  await assertRegistryCredentialsAvailable({
    projectRoot: project.projectRoot,
    composeFile: project.composeFile,
    targetServices: preparedServices,
    envByService: envOverrides.preflightEnvByService,
  });

  await assertDesktopComposeOwnership({
    expected: args.options.expectComposeProject,
    project,
    composeProjectName,
    profiles,
    env: envOverrides.env,
    action: "start",
  });
  let publishedLaunch: RuntimeLaunchPublication | undefined;
  let composeDispatched = false;
  const scopedMutation = serviceScoped
    ? createServiceMutationPublication({
        projectDir: project.projectDir,
        composeProject: lifecycleComposeProject,
      })
    : undefined;
  let foregroundRelease: Promise<void> | undefined;
  const cancellation = new AbortController();
  const publicationSettled = Promise.withResolvers<void>();
  const settlePublication = async () => {
    try {
      await scopedMutation?.settle();
      if (publishedLaunch && !composeDispatched) {
        await restoreUndispatchedRuntimeLaunch({
          ...publishedLaunch,
          projectDir: project.projectDir,
          composeProject: lifecycleComposeProject,
        });
        publishedLaunch = undefined;
      }
    } finally {
      publicationSettled.resolve();
    }
  };
  const publishRuntimeSelection = async () => {
    const captured = await engine.capture();
    cancellation.signal.throwIfAborted();
    if (serviceScoped) {
      return;
    }
    publishedLaunch ??= await persistProjectRuntimeEnvSelection({
      projectDir: project.projectDir,
      composeProject: lifecycleComposeProject,
      launchComposeBase: baseProjectName,
      launchBranch: branch,
      envProjectName: projectName,
      replaceComposeProject:
        savedLifecycleKey === lifecycleComposeProject
          ? savedLifecycle.staleLegacyKey
          : savedLifecycleKey,
      pinnedComposeBase: expectedComposeProject ? baseProjectName : undefined,
      envName: envOverrides.effectiveEnvName,
      engine: captured,
      services: preparedServices,
      envByService: envOverrides.preflightEnvByService,
      composeProfiles: resolveEffectiveComposeProfiles({
        cliProfiles: profiles,
        composeEnv: envOverrides.env,
      }),
    });
  };
  const isCurrentLaunch = async () => {
    const record = await readProjectRuntimeStateEntry({
      projectDir: project.projectDir,
      composeProject: lifecycleComposeProject,
    });
    return (
      publishedLaunch !== undefined &&
      record?.launchId === publishedLaunch.launchId &&
      record.serviceMutationId === undefined
    );
  };
  const discardPublishedRuntimeSelection = () =>
    discardAbsentRuntimeLaunch({
      project,
      composeProject: composeProjectName ?? baseProjectName,
      lifecycleComposeProject,
      env: envOverrides.env,
      launchId: composeDispatched ? publishedLaunch?.launchId : undefined,
    });

  const progress =
    detach && !json
      ? createComposeUpProgress({
          services: targetServices,
          before: serviceScoped ? undefined : cfg.lifecycle?.up?.before,
          after: serviceScoped ? undefined : cfg.lifecycle?.up?.after,
        })
      : undefined;
  let lifecycleCleanup: LifecycleOperationCleanup | null = null;
  let lifecycleSignalCleanup: { readonly dispose: () => void } | null = null;
  let assertHelpersCurrent: LifecycleUpResult["assertSharedHelpersCurrent"];
  let keepSharedHelpers: LifecycleUpResult["keepSharedHelpers"];
  const retainHelpersIfContainersMayRun = (): Promise<void> =>
    retainHelpersUnlessContainersAbsent({
      assertEngine: engine.verify,
      probe: () =>
        probeComposeContainers({
          project,
          composeProjectName,
          profiles,
          env: envOverrides.env,
        }),
      keepSharedHelpers,
    });
  let failedHook: string | undefined;
  let failedHookReason: string | undefined;
  const retryCommand = canPrintStartSelection({
    path: args.options.path,
    project: args.options.project,
    branch: args.options.branch,
    services: args.positionals.services,
  })
    ? printedUpRetry(args.raw.argv)
    : undefined;
  const summarizeFailure = json
    ? undefined
    : (name: string, reason?: string) => {
        failedHook = name;
        failedHookReason = reason;
      };
  try {
    const lifecycleUp: LifecycleUpResult = serviceScoped
      ? { code: 0, cleanup: null, signalCleanup: null, sessionName: null }
      : await runLifecycleUpBeforeAndProcesses({
          title: "Lifecycle (up before)",
          onHookStart: progress?.beforeStart,
          onHookComplete: progress?.before,
          summarizeFailure,
          project,
          cfg,
          projectName,
          branch,
          env: envOverrides.lifecycleEnv,
          effectiveEnvName: envOverrides.effectiveEnvName,
          composeProject: lifecycleComposeProject,
          beforeManagedProcesses: () => captureRuntime(true),
          runAttachedHook,
        });
    if (lifecycleUp.code !== 0) {
      const hookFailure = lifecycleUp.hookFailure;
      if (json) {
        const humanRequired = isHumanActionLifecycleExitCode(lifecycleUp.code);
        return emitLifecycleResult({
          result: errorResult({
            code: lifecycleHookErrorCode(lifecycleUp.code),
            message: humanRequired
              ? formatLifecycleHookErrorMessage({
                  fallbackMessage: `Lifecycle (up before) requires human action (exit ${lifecycleUp.code}).`,
                  failure: hookFailure,
                })
              : `Lifecycle (up before) failed (exit ${lifecycleUp.code})`,
            detail: buildLifecycleHookErrorDetail({
              exitCode: lifecycleUp.code,
              failure: hookFailure,
              phase: "before",
            }),
          }),
          exitCode: lifecycleUp.code,
        });
      }
      writeUpHookBlocker(
        "before",
        lifecycleUp.code,
        failedHook,
        retryCommand,
        failedHookReason,
        hookFailure
      );
      return lifecycleUp.code;
    }
    if (lifecycleUp.sessionName) {
      logger.info({
        message: `Lifecycle processes running in session: ${lifecycleUp.sessionName}`,
      });
    }
    lifecycleCleanup = lifecycleUp.cleanup;
    lifecycleSignalCleanup = lifecycleUp.signalCleanup;
    assertHelpersCurrent = lifecycleUp.assertSharedHelpersCurrent;
    keepSharedHelpers = lifecycleUp.keepSharedHelpers;
  } catch (error: unknown) {
    const message =
      error instanceof Error
        ? error.message
        : "Failed to start lifecycle setup";
    if (json) {
      return emitLifecycleResult({
        result: errorResult({ code: "E_LIFECYCLE_FAILED", message }),
        exitCode: 1,
      });
    }
    writeStartBlocker({
      thing: "lifecycle",
      problem: "setup failed",
      which: message,
      needs: "resolve the setup failure and retry this start",
      command: retryCommand,
    });
    return 1;
  }

  const { recordLaunchCheckout, recordResourceReceipts } =
    createComposeResourceRecorder({
      project,
      projectName,
      composeProject: lifecycleComposeProject,
      branch,
      env: envOverrides.env,
      capture: engine.capture,
    });
  let foregroundReceipts: Promise<void> | undefined;
  const foregroundReceiptStop = new AbortController();

  // Set right before Compose may start containers. A signal from then on
  // keeps the shared helpers: a start still in flight can start services
  // after any snapshot, so no probe could prove them absent.
  let containerStartBegun = false;
  const foregroundTermination: {
    guard: ReturnType<typeof installForegroundTerminationGuard> | null;
  } = { guard: null };
  let detachedComposeSucceeded = false;
  let releasedForAfterHook = false;
  let afterHooks: Promise<number> | undefined;
  const cleanupLifecycle: LifecycleOperationCleanup = (options) =>
    cleanupComposeLifecycle({
      releasedForHook: releasedForAfterHook,
      admission,
      isCurrent: isCurrentLaunch,
      assertEngine: engine.verify,
      cleanup: lifecycleCleanup,
      options,
    });
  const cleanupOnSignal = signalCleanupKeepingStartedHelpers({
    cleanup: lifecycleCleanup ? cleanupLifecycle : null,
    containerStartBegun: () => containerStartBegun,
    keepSharedHelpers: () => keepSharedHelpers,
  });
  const installOperationSignalCleanup = () =>
    installLifecycleSignalCleanup({
      cleanup: async (cleanupOptions) => {
        cancellation.abort();
        await publicationSettled.promise;
        await afterHooks?.catch(() => undefined);
        return await cleanupOnSignal?.(cleanupOptions);
      },
    });
  lifecycleSignalCleanup?.dispose();
  let signalCleanup = installOperationSignalCleanup();
  let clientOutput: ComposeClientCapture | undefined;
  try {
    // After `up.before` hooks, which may start the engine, open the tunnel
    // DOCKER_HOST needs or create a shared network, and before any pull: name
    // a missing engine, socket permission, Compose plugin or shared network
    // Compose will need (HACK-2356). The reads use Compose's engine selection
    // from the project env, never its application values. A refusal here
    // runs the same cleanup as other failures; it renders as the JSON
    // envelope or one line.
    const preflightDeps = composeEnginePreflightDeps(envOverrides.env);
    const preflightRedactValues = composeEnvValuesToRedact({
      env: envOverrides.env,
    });
    const preflightRefusal =
      (await preflightComposeEngine({
        deps: preflightDeps,
        redactValues: preflightRedactValues,
      })) ??
      (await preflightSharedNetworks({
        composeYaml: await readTextFile(project.composeFile),
        selection: {
          requested: requestedServices,
          profiles: resolveEffectiveComposeProfiles({
            cliProfiles: profiles,
            composeEnv: envOverrides.env,
          }),
        },
        deps: preflightDeps,
        redactValues: preflightRedactValues,
      })) ??
      (await projectStoppedProxyError({
        cfg,
        composeFile: project.composeFile,
        services: requestedServices,
        profiles,
        env: envOverrides.env,
      }));
    if (preflightRefusal !== null) {
      throw preflightRefusal;
    }
    // Hooks may register or remove runtime aliases; render overrides only after
    // successful preparation, while lifecycle cleanup remains installed.
    const internalOverride = await resolveInternalComposeOverride({
      project,
      cfg,
      branch,
      devHost,
      aliasHost,
      addresses: "fresh",
    });
    const dependencyCache =
      scopedDependencyCache ??
      (await resolveDependencyCacheOverride({
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        projectName,
        composeFile: project.composeFile,
      }));
    reportDependencyCacheFallback(dependencyCache);
    // The env override files are added per launch below (detached starts
    // write them as a reference override), so the shared stack stops at the
    // runtime host metadata override here.
    const composeFilesWithMetadata = await stackComposeRuntimeFiles({
      project,
      branch,
      devHost,
      aliasHost,
      composeProject: composeProjectName ?? baseProjectName,
      internalOverride,
      dependencyCacheOverride: dependencyCache.overridePath,
      envComposeFiles: [],
      notify: (message) => logger.warn({ message }),
    });
    if (!progress) {
      reportComposeStartupBudget({ budgets, detach });
    }
    // Human detached starts print Hack's rows instead of the client's lines.
    clientOutput = progress ? openComposeClientCapture() : undefined;
    // The quoted lines keep values the env layers mark non-secret.
    const quoteRedactValues = composeQuoteRedactValues({
      redactValues: preflightRedactValues,
      plainValues: envOverrides.plainValues,
    });
    const upPhase = trackComposeStartupPhase();
    const launch = async (localFiles: readonly string[]) => {
      const composeFilesWithEnv = remoteStartup
        ? [...localFiles, remoteStartup.path]
        : localFiles;
      const verifyOwnership = () =>
        assertDesktopComposeOwnership({
          expected: expectedComposeProject,
          project,
          composeProjectName,
          profiles,
          env: envOverrides.env,
          composeFiles: composeFilesWithEnv,
          action: "start",
        });
      cancellation.signal.throwIfAborted();
      await captureRuntime(false);
      if (serviceScoped) {
        await updateProjectRuntimeServiceEnvFingerprints({
          projectDir: project.projectDir,
          composeProject: lifecycleComposeProject,
          effectiveEnvName: envOverrides.effectiveEnvName,
          services: targetServices,
          envByService: envOverrides.preflightEnvByService,
          outcome: "applied",
        });
      }
      const bootstrapCode = await bootstrapDependencyCaches({
        timeoutMs: detach ? startupTimeoutMs : undefined,
        services: cacheBootstrapServices,
        composeFiles: composeFilesWithEnv,
        composeProject: composeProjectName,
        profiles,
        cwd: dirname(project.composeFile),
        env: envOverrides.env,
        beforeService: async () => {
          await verifyOwnership();
          await engine.verify();
          cancellation.signal.throwIfAborted();
        },
      });
      if (bootstrapCode !== 0) {
        return { bootstrapCode };
      }
      if (remoteStartup) {
        await verifyOwnership();
        await engine.verify();
        cancellation.signal.throwIfAborted();
        await remoteStartup.stopInactive(composeProjectName);
      }
      containerStartBegun = true;
      return await composeUpGuardedBySharedHelpers({
        assertCurrent: assertHelpersCurrent,
        up: (beforeStart) =>
          composeRuntimeBackend.up({
            signal: cancellation.signal,
            wait: detach && args.options.wait === true,
            unattended:
              process.env.HACK_AUTOSTART_LOGIN === "1" ? true : undefined,
            unattendedTrustedBinds:
              process.env.HACK_AUTOSTART_LOGIN === "1"
                ? resolveAutostartTrustedTlsBinds
                : undefined,
            beforeCreate: async () => {
              const prepare = async () => {
                await verifyOwnership();
                await scopedMutation?.stage();
                await publishRuntimeSelection();
                await recordLaunchCheckout();
                await engine.verify();
              };
              // Its warnings must not land on the transient `images` wait.
              await (progress ? progress.quiet(prepare) : prepare());
            },
            onCreateDispatched: () => {
              composeDispatched = true;
              scopedMutation?.dispatched();
              if (!detach) {
                // From dispatch, Compose owns foreground signal forwarding.
                foregroundTermination.guard =
                  installForegroundTerminationGuard();
                signalCleanup.dispose();
                foregroundRelease = admission?.leave();
                // Compose still owns the terminal. Observe release errors
                // after it exits, without an unhandled promise in the interim.
                foregroundRelease?.catch(() => undefined);
                foregroundReceipts = (async () => {
                  for (const delay of [250, 750, 2000, 5000, 10_000]) {
                    await abortableReceiptDelay(
                      delay,
                      foregroundReceiptStop.signal
                    );
                    if (foregroundReceiptStop.signal.aborted) {
                      return;
                    }
                    await recordResourceReceipts();
                  }
                })();
              }
            },
            beforeStart: async () => {
              await verifyOwnership();
              await assertLoginAutostartCurrent(branch, project.projectRoot);
              await beforeStart?.();
              if (detach) {
                await engine.verify();
              } else {
                await scopedMutation?.stage();
                await publishRuntimeSelection();
                await recordLaunchCheckout();
                await engine.verify();
              }
            },
            dependencyProgress: resolveDependencyCacheProgress({
              cache: dependencyCache,
              project: composeProjectName,
              baseProject: baseProjectName,
            }),
            startupTimeoutMs,
            imageTimeoutMs: budgets.imageTimeoutMs,
            startupCeilingMs: budgets.startupCeilingMs,
            onStartupPhase: (phase) => {
              upPhase.onStartupPhase(phase);
              progress?.phase(phase);
            },
            onStartupProgress: upPhase.onStartupProgress,
            onStartupStalled: upPhase.onStartupStalled,
            onStartupNotice: progress?.notice,
            composeFiles: composeFilesWithEnv,
            composeProject: composeProjectName,
            profiles,
            detach,
            clientOutput,
            cwd: dirname(project.composeFile),
            env: envOverrides.env,
            routeStdoutToStderr: json,
            services:
              serviceScoped || remoteStartup ? targetServices : undefined,
            noDeps: serviceScoped,
          }),
      });
    };
    const launchWithEnv = async () => {
      if (!detach && serviceScoped) {
        return await launch(
          foregroundEnvFile
            ? [...composeFilesWithMetadata, foregroundEnvFile]
            : composeFilesWithMetadata
        );
      }
      if (!detach) {
        return await launch([
          ...composeFilesWithMetadata,
          ...envOverrides.composeFiles,
        ]);
      }
      if (!envOverrides.referenceText) {
        await clearComposeEnvOverride({ projectDir: project.projectDir });
        return await launch(composeFilesWithMetadata);
      }
      return await withComposeEnvOverride({
        projectDir: project.projectDir,
        text: envOverrides.referenceText,
        signal: cancellation.signal,
        run: (path) => launch([...composeFilesWithMetadata, path]),
      });
    };
    noteActivityPhase("compose.up");
    const guarded = await launchWithEnv().finally(async () => {
      progress?.settle();
      foregroundReceiptStop.abort();
      try {
        await settlePublication();
      } finally {
        await foregroundReceipts;
      }
      if (!detach && composeDispatched) {
        await recordResourceReceipts();
      }
    });
    cancellation.signal.throwIfAborted();
    if ("bootstrapCode" in guarded) {
      const { bootstrapCode } = guarded;
      // Release whatever this operation started, like every later failure.
      // (Today the cache bootstrap only runs for a service-scoped up, which
      // starts no lifecycle work, so this cleanup is null there.)
      await lifecycleCleanup?.();
      const failure = dependencyCacheBootstrapFailure({
        code: bootstrapCode,
        timeoutMs: detach ? startupTimeoutMs : undefined,
      });
      noteActivityErrorCode(failure.code);
      if (json) {
        return emitLifecycleResult({
          result: errorResult(failure),
          exitCode: bootstrapCode,
        });
      }
      logger.error({ message: failure.message });
      return bootstrapCode;
    }
    if ("superseded" in guarded) {
      const error = guarded.superseded;
      await lifecycleCleanup?.();
      await discardPublishedRuntimeSelection();
      noteActivityErrorCode("E_LIFECYCLE_FAILED");
      if (json) {
        return emitLifecycleResult({
          result: errorResult({
            code: "E_LIFECYCLE_FAILED",
            message: error.message,
            detail: { sharedHelpers: "superseded" },
          }),
          exitCode: 1,
        });
      }
      logger.error({ message: error.message });
      return 1;
    }
    const upCode = foregroundTermination.guard?.exitCode() ?? guarded.code;
    if (foregroundTermination.guard?.exitCode() === null) {
      // Normal completion hands later signals back to lifecycle handling.
      signalCleanup = installOperationSignalCleanup();
      foregroundTermination.guard.dispose();
      foregroundTermination.guard = null;
    }
    if (upCode !== 0) {
      // Compose may have started some services before it failed or timed
      // out: their helpers stay unless no container may run.
      await retainHelpersIfContainersMayRun();
      await lifecycleCleanup?.({ force: foregroundTermination.guard?.force });
      await discardPublishedRuntimeSelection();
      if (foregroundTermination.guard?.exitCode() != null) {
        const message = "Project startup interrupted.";
        noteActivityErrorCode("E_CANCELLED");
        if (json) {
          return emitLifecycleResult({
            result: errorResult({ code: "E_CANCELLED", message }),
            exitCode: upCode,
          });
        }
        logger.info({ message });
        return upCode;
      }
      const failure = composeStartupFailure({
        code: upCode,
        action: "docker compose up",
        phase: upPhase.phase(),
        budgets,
        inProgress: upPhase.inProgress(),
      });
      noteActivityErrorCode(failure.code);
      if (json) {
        return emitLifecycleResult({
          result: errorResult({
            code: failure.code,
            message: failure.message,
            detail: composeStartupFailureDetail({ failure, exitCode: upCode }),
          }),
          exitCode: upCode,
        });
      }
      if (clientOutput && upCode !== 130 && upCode !== 143) {
        // Enough of the client's own words to diagnose the failure.
        writeComposeClientFailure({
          capture: clientOutput,
          phase: upPhase.phase(),
          redactValues: quoteRedactValues,
        });
      }
      logger.error({ message: failure.message });
      return upCode;
    }
    if (clientOutput) {
      writeComposeClientWarnings(
        clientOutput.warnings({ redactValues: quoteRedactValues })
      );
      // Compose went on with its default answer to each of these.
      writeComposeClientQuestions(
        clientOutput.questions({ redactValues: quoteRedactValues })
      );
    }

    const containersStartedAt = performance.now();
    if (detach) {
      detachedComposeSucceeded = true;
      // The containers now run: a later failure keeps their helpers.
      keepSharedHelpers?.();
      await recordResourceReceipts();
    }
    const observationBudgetMs = detach
      ? Math.max(
          0,
          budgets.startupTimeoutMs - (performance.now() - upPhase.progressAt())
        )
      : budgets.startupTimeoutMs;
    const readStartup = (strict: boolean) =>
      readComposeServiceStates({
        project,
        composeProjectName,
        profiles,
        services: targetServices,
        env: envOverrides.env,
        strict,
      });
    const completionServices = async () =>
      new Set(
        await discoverSuccessfulCompletionServices({
          composeFile: project.composeFile,
          activeProfiles: resolveEffectiveComposeProfiles({
            cliProfiles: profiles,
            composeEnv: envOverrides.env,
          }),
          selectedServices: serviceScoped ? targetServices : undefined,
        })
      );
    const showBeforeAfter =
      progress && !serviceScoped && (cfg.lifecycle?.up?.after?.length ?? 0) > 0;
    if (showBeforeAfter) {
      // Display a snapshot before hooks without moving the authoritative
      // post-hook confirmation or making the display read a startup gate.
      const clear = progress.serviceWait();
      const snapshot = await Promise.all([
        withProcessDeadline(Date.now() + 1000, () => readStartup(false)),
        completionServices(),
      ])
        .catch(() => null)
        .finally(clear);
      if (snapshot) {
        progress.services(
          classifyComposeStartupState(snapshot[0], {
            successfulCompletionServices: snapshot[1],
          })
        );
      }
    }
    noteActivityPhase(null);
    let afterFailure: LifecycleHookFailureInfo | undefined;
    if (!serviceScoped) {
      if (admission && cfg.lifecycle?.up?.after?.length) {
        releasedForAfterHook = true;
        await admission.leave();
      }
      afterHooks = runLifecycleCommands({
        title: "Lifecycle (up after)",
        onHookStart: progress?.afterStart,
        onHookComplete: progress?.after,
        summarizeFailure,
        onFailureDetail: (failure) => {
          afterFailure = failure;
        },
        commands: cfg.lifecycle?.up?.after,
        projectRoot: project.projectRoot,
        env: envOverrides.lifecycleEnv,
        projectDir: project.projectDir,
        composeProject: lifecycleComposeProject,
        signal: cancellation.signal,
        inheritStdin: true,
      });
    }
    const afterCode = (await afterHooks) ?? 0;
    cancellation.signal.throwIfAborted();

    if (afterCode !== 0) {
      await engine.verify();
      await cleanupLifecycle();
      if (!json) {
        writeUpHookBlocker(
          "after",
          afterCode,
          failedHook,
          retryCommand,
          failedHookReason,
          afterFailure
        );
        return afterCode;
      }
      const humanRequired = isHumanActionLifecycleExitCode(afterCode);
      return emitLifecycleResult({
        result: errorResult({
          code: lifecycleHookErrorCode(afterCode),
          message: humanRequired
            ? formatLifecycleHookErrorMessage({
                fallbackMessage: `Lifecycle (up after) requires human action (exit ${afterCode}).`,
                failure: afterFailure,
              })
            : `Lifecycle (up after) failed (exit ${afterCode})`,
          detail: buildLifecycleHookErrorDetail({
            exitCode: afterCode,
            failure: afterFailure,
            phase: "after",
          }),
        }),
        exitCode: afterCode,
      });
    }

    if (releasedForAfterHook && admission) {
      await resumePublishedComposeLaunch({
        admission,
        isCurrent: isCurrentLaunch,
      });
      releasedForAfterHook = false;
      cancellation.signal.throwIfAborted();
    }

    const successfulCompletionServices = await completionServices();
    const clearServiceWait = progress?.serviceWait();
    const { states, startup } = await waitForComposeStartupState({
      successfulCompletionServices,
      deadlineMs: performance.now() + observationBudgetMs,
      read: () =>
        readOnCapturedDockerEngine(engine.verify, () => readStartup(true)),
    }).finally(clearServiceWait);
    if (startupSnapshotIsIncomplete({ states, failed: startup.failed })) {
      await cleanupLifecycle();
      await discardPublishedRuntimeSelection();
      const message = composeStartupIncompleteMessage({
        composeProject: composeProjectName ?? baseProjectName,
        failed: startup.failed,
      });
      if (!json) {
        logger.error({ message });
        return 1;
      }
      return emitLifecycleResult({
        result: errorResult({
          code: "E_STARTUP_INCOMPLETE",
          message,
          detail: {
            running: startup.running,
            completed: startup.completed,
            failed: startup.failed,
            ...(states.length === 0
              ? { inspection: "no_services_reported" }
              : {}),
          },
        }),
        exitCode: 1,
      });
    }
    await recordStartedRemotes(
      project.projectDir,
      lifecycleComposeProject,
      choices
    );
    if (!showBeforeAfter) {
      progress?.services(startup);
    }
    if (!serviceScoped) {
      await recordEnvMigrationProjectRun({
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        projectName: baseProjectName,
        serviceNames: allServiceNames,
      }).catch(() =>
        logger.warn({
          message:
            "Could not record successful env migration startup; legacy cleanup remains blocked (values omitted).",
        })
      );
    }
    // HACK-2284: two running instances must not claim one Caddy host.
    await warnSharedCaddyHosts({
      composeProject: composeProjectName ?? baseProjectName,
      warn: (message) => logger.warn({ message }),
    });
    if (!json) {
      if (detach) {
        const addresses = await readProjectServiceAddresses({
          project,
          cfg,
          branch,
          native: false,
        });
        const routes = await inspectComposeUpRoutes({
          composeFile: project.composeFile,
          addresses,
          running: startup.running,
          states,
        });
        writeComposeStarted({
          addresses,
          running: startup.running,
          primaryHost:
            branch && devHost
              ? applyBranchToHost({
                  branch,
                  host: devHost,
                  baseHosts: resolveProjectRouteBaseHosts({
                    devHost,
                    aliasHost,
                  }),
                })
              : devHost,
          durationMs: containersStartedAt - startedAt,
          routes,
        });
      }
      return 0;
    }
    const addresses = await readProjectServiceAddresses({
      project,
      cfg,
      branch,
      native: false,
    });
    const routes = await inspectComposeUpRoutes({
      composeFile: project.composeFile,
      addresses,
      running: startup.running,
      states,
    });
    return emitLifecycleResult({
      result: okResult({
        data: buildLifecycleJsonData({
          action: "up",
          project: baseProjectName,
          branch,
          composeProject: composeProjectName ?? baseProjectName,
          started: startup.running,
          completed: startup.completed,
          ...(routes.length > 0 ? { routes } : {}),
          durationMs: Date.now() - (startedAtMs ?? Date.now()),
        }),
      }),
      exitCode: 0,
    });
  } catch (error: unknown) {
    if (
      cancellation.signal.aborted ||
      error instanceof ComposeLaunchSupersededError ||
      (detachedComposeSucceeded && error instanceof DockerLaunchConnectionError)
    ) {
      throw error;
    }
    await retainHelpersIfContainersMayRun();
    await cleanupLifecycle();
    await discardPublishedRuntimeSelection();
    throw error;
  } finally {
    try {
      await settlePublication();
      await foregroundRelease;
    } finally {
      foregroundTermination.guard?.dispose();
      signalCleanup.dispose();
      // Every Compose phase that fed the capture has settled by now.
      clientOutput?.close();
    }
  }
}

/**
 * Real Docker reads for the `up` preflight. `env` is the environment Compose
 * will get; the reads see only its platform and engine-transport settings
 * (the Docker helper projection: DOCKER_*, Podman's CONTAINER_*, SSH agent,
 * proxies), so they check the engine Compose will use while decrypted
 * application values reach only the processes that deliver them.
 */
export function composeEnginePreflightDeps(
  env: Readonly<Record<string, string>> | undefined
): ComposeEnginePreflightDeps {
  const runEnvironment = dockerHelperRunEnvironment(env);
  return {
    dockerOnPath: () => findExecutableInPath("docker") !== null,
    run: async (argv, timeoutMs) =>
      await exec(argv, { stdin: "ignore", timeoutMs, ...runEnvironment }),
  };
}

async function projectStoppedProxyError(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly composeFile: string;
  readonly services: readonly string[];
  readonly profiles: readonly string[];
  readonly env: Readonly<Record<string, string>>;
}) {
  const internal = resolveInternalSettings(opts.cfg);
  if (!(internal.dns || internal.tls)) {
    const networks = sharedExternalNetworks(
      await readTextFile(opts.composeFile),
      {
        requested: opts.services,
        profiles: resolveEffectiveComposeProfiles({
          cliProfiles: opts.profiles,
          composeEnv: opts.env,
        }),
      }
    );
    if (!networks.includes(DEFAULT_INGRESS_NETWORK)) {
      return null;
    }
  }
  return await stoppedGlobalProxyError(composeEnginePreflightDeps(opts.env));
}

async function maybePromptToStartGlobal(opts: {
  readonly internal: { readonly dns: boolean; readonly tls: boolean };
}): Promise<void> {
  if (!opts.internal.dns) {
    return;
  }
  // Non-interactive runs (no TTY, HACK_NO_INTERACTIVE, --no-interactive)
  // skip this prompt entirely; global infra stays untouched.
  if (!canPrompt()) {
    return;
  }

  const dnsServer = await resolveCoreDnsServer();
  if (dnsServer) {
    return;
  }

  const ok = await confirm({
    message:
      "Global DNS/TLS is not running. Start it now? (runs `hack global up`, may prompt for sudo)",
    initialValue: true,
  });
  if (isCancel(ok)) {
    throw new Error("Canceled");
  }
  if (!ok) {
    return;
  }

  const exitCode = await globalUp();
  // The stack just started: its addresses are new.
  globalIngressReads.clear();
  if (exitCode !== 0) {
    logger.warn({
      message:
        "Global infra failed to start. Run `hack global up` to restore internal DNS/TLS.",
    });
  }
}

function writeDownNotice(opts: {
  readonly json: boolean;
  readonly level: "info" | "warn";
  readonly message: string;
}): void {
  if (opts.json) {
    process.stderr.write(
      `${opts.level === "warn" ? "WARNING: " : ""}${opts.message}\n`
    );
    return;
  }
  if (opts.level === "warn") {
    logger.warn({ message: opts.message });
  } else {
    logger.info({ message: opts.message });
  }
}

function refuseLegacyNativeRecovery(recover: boolean): void {
  if (recover) {
    throw new CliUsageError("--recover requires the native backend.");
  }
}

/** Native down accepts --yes only to confirm --remove-data. */
function refuseNativeDownOptions(options: DownArgs["options"]): void {
  const removeData = options.removeData === true;
  if (removeData && options.recoverNativeCompose) {
    throw new CliUsageError(
      "Native down --recover retains data; it cannot be combined with --remove-data."
    );
  }
  if (
    [
      options.env,
      options.profile,
      options.target,
      options.timeout !== undefined,
      options.pruneCaches,
      !removeData && options.yes,
    ].some(Boolean)
  ) {
    throw new CliUsageError(
      removeData
        ? "Native down --remove-data does not support --env, --profile, --target, --timeout or --prune-caches."
        : "Native down preserves data and does not support --env, --profile, --target, --timeout, --prune-caches or --yes (--yes confirms --remove-data)."
    );
  }
}

/**
 * The project half of a native down: lifecycle hooks, host process retirement
 * and shared-helper marking. Shared by `hack down` and by `hack up`, which
 * runs `hack down --recover` when the pool stopped under its run (HACK-2456).
 */
async function nativeDownRequest(opts: {
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly native: NonNullable<
    ReturnType<typeof resolveNativeRuntimeSelection>
  >;
  readonly scope: Parameters<typeof nativeProjectDown>[0]["scope"];
  readonly branch: string | null;
  readonly routeStdoutToStderr: boolean;
}): Promise<
  Pick<
    Parameters<typeof nativeProjectDown>[0],
    | "runtime"
    | "scope"
    | "retireHostProcesses"
    | "hooks"
    | "beforeCleanup"
    | "directLifecycle"
  >
> {
  const { project, scope, branch } = opts;
  const cfg = await readProjectConfig(project);
  if (cfg.parseError) {
    throw new CliUsageError(
      "Native down requires valid lifecycle configuration; values omitted."
    );
  }
  let lifecycleEnv: Readonly<Record<string, string>> | undefined;
  const hasHooks = Boolean(
    cfg.lifecycle?.down?.before?.length || cfg.lifecycle?.down?.after?.length
  );
  const projectName = sanitizeProjectSlug(
    await resolveComposeProjectName({ project, cfg })
  );
  const composeProject = resolveLifecycleComposeProjectName({
    projectName,
    branch,
  });
  const hook = async (phase: "before" | "after", graphStopped: boolean) => {
    const code = await runLifecycleCommands({
      title: `Lifecycle (native down ${phase})`,
      commands: cfg.lifecycle?.down?.[phase],
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      composeProject,
      env: lifecycleEnv ?? {},
      routeStdoutToStderr: opts.routeStdoutToStderr,
    });
    if (code !== 0) {
      throw new Error(
        `Native down ${phase} hook failed (exit ${code})${graphStopped ? "; native graph cleanup was confirmed and data retained" : "; cleanup was not requested"}.`
      );
    }
  };
  return {
    runtime: opts.native,
    scope,
    directLifecycle: {
      projectName,
      composeProject,
      helpers: cfg.lifecycle?.sharedHelpers,
      stopSession: (assertFresh) =>
        stopLifecycleSession({
          project,
          cfg,
          projectName,
          branch,
          composeProject,
          assertFresh,
        }),
    },
    retireHostProcesses: async () => {
      await stopLifecycleProcesses({
        project,
        cfg,
        projectName,
        branch,
        composeProject,
      });
    },
    // Journaled: a foreground Ctrl-C may already have run them, or left
    // them owed after a crash; unknown completion refuses.
    hooks: {
      configured: hasHooks,
      run: async ({ phase, run, graphStopped }) => {
        if (!hasHooks) {
          return;
        }
        lifecycleEnv ??= await nativeDownEnvironment({
          scope,
          run,
          serviceNames: await readComposeServiceNames(project.composeFile),
        });
        await hook(phase, graphStopped);
      },
    },
    // Only a committed down (its before hook succeeded and the ownership
    // and finalization rechecks passed) may supersede a concurrent up.
    beforeCleanup: () =>
      markLifecycleSharedHelpersStopping({ cfg, composeProject }),
  };
}

async function handleDown(
  input: Parameters<typeof handleDownUnlocked>[0]
): Promise<number> {
  return await withNativeCommandTimings({
    command: "down",
    timings: input.args.options.timings,
    timingsFile: input.args.options.timingsFile,
    run: () => handleDownSelected(input),
  });
}

async function handleDownSelected(
  input: Parameters<typeof handleDownUnlocked>[0]
): Promise<number> {
  validateComposeExpectation(input.args.options);
  parseRequestedTarget({ raw: input.args.options.target });
  if (input.args.options.service !== undefined) {
    return await withComposeCheckoutLock({
      cwd: input.ctx.cwd,
      path: input.args.options.path,
      project: input.args.options.project,
      branch: input.args.options.branch,
      run: (lockedCopy) =>
        withComposeNameLock(input.args.options.expectComposeProject, () =>
          handleServiceDown({ ...input, lockedCopy })
        ),
    });
  }
  const isNativeBackend = activeRuntimeEngine().engine === "native";
  if (isNativeBackend && input.args.options.timeout !== undefined) {
    refuseNativeDownOptions(input.args.options);
  }
  const flagTimeoutSeconds = isNativeBackend
    ? undefined
    : parseComposeDownTimeoutFlag(input.args.options.timeout);
  if (isNativeBackend) {
    return await runWholeDown({ input, flagTimeoutSeconds });
  }
  const admission = createDownComposeAdmission(input);
  try {
    const resolvedDownTarget = await admission.enter();
    return await handleDownUnlocked({
      ...input,
      flagTimeoutSeconds,
      args: { ...input.args, resolvedAutostartBranch: resolvedDownTarget },
      admission,
    });
  } finally {
    await admission.leave();
  }
}

function createDownComposeAdmission(
  input: Parameters<typeof handleDownUnlocked>[0]
) {
  const selection = {
    cwd: input.ctx.cwd,
    path: input.args.options.path,
    project: input.args.options.project,
    branch: input.args.options.branch,
    beforeLock: (resolvedDownTarget: { readonly branch: string | null }) =>
      updateAutostartIntent({ ...input, action: "down", resolvedDownTarget }),
  };
  let held:
    | {
        readonly target?: AutostartDownTarget;
        readonly branch: string | null;
        readonly projectDir?: string;
        readonly name?: string;
      }
    | undefined;
  return createReleasableAdmission<AutostartDownTarget | undefined>(
    async (run, signal) => {
      if (held) {
        const { target, branch, projectDir, name } = held;
        const runSelected = () =>
          withComposeNameLock(name, () => run(target), signal);
        return projectDir
          ? await withComposeCopyLock({
              projectDir,
              branch,
              signal,
              run: runSelected,
            })
          : await runSelected();
      }
      const enterName = async (
        resolvedDownTarget: AutostartDownTarget | undefined,
        copy: ComposeCheckoutCopy | undefined,
        projectDir: string | undefined
      ) => {
        await updateAutostartIntent({
          ...input,
          action: "down",
          resolvedDownTarget,
        });
        return await withAutostartCommandLock({
          ...selection,
          action: "down",
          resolvedDownTarget,
          expectComposeProject: input.args.options.expectComposeProject,
          signal,
          run: async (_, name) => {
            held = {
              target: resolvedDownTarget,
              branch: copy?.branch ?? null,
              projectDir,
              name,
            };
            return await run(resolvedDownTarget);
          },
        });
      };
      const result = await withComposeCheckoutLock({
        ...selection,
        signal,
        run: async (lockedCopy, projectDir) => {
          const target =
            input.args.options.expectComposeProject === undefined
              ? await resolveDownCopy({ input, lockedCopy })
              : lockedCopy;
          if (lockedCopy && target && target.branch !== lockedCopy.branch) {
            return { kind: "reconciled", target } as const;
          }
          return {
            kind: "entered",
            value: await enterName(target, lockedCopy, projectDir),
          } as const;
        },
      });
      if (result.kind === "entered") {
        return result.value;
      }
      // Move to the observed copy before reading its saved environment.
      return await withComposeCheckoutLock({
        ...selection,
        signal,
        selectedCopy: result.target,
        run: async (copy, projectDir) =>
          await enterName(
            await resolveDownCopy({ input, selectedCopy: result.target }),
            copy,
            projectDir
          ),
      });
    }
  );
}

async function resolveDownCopy({
  input,
  lockedCopy,
  selectedCopy,
}: {
  readonly input: Parameters<typeof handleDownUnlocked>[0];
  readonly lockedCopy?: ComposeCheckoutCopy;
  readonly selectedCopy?: AutostartDownTarget;
}): Promise<AutostartDownTarget | undefined> {
  return await resolveFinalAutostartDownTarget(
    {
      cwd: input.ctx.cwd,
      path: input.args.options.path,
      project: input.args.options.project,
      branch: input.args.options.branch,
      selectedCopy,
      lockedCopy,
      writeNotice: (notice) =>
        writeDownNotice({ json: input.args.options.json === true, ...notice }),
    },
    {
      resolveComposeTarget: async (target) => {
        if (lockedCopy && target.branch !== lockedCopy.branch) {
          return undefined;
        }
        return await resolveLocalComposeTarget({
          ...target,
          target: input.args.options.target,
          envOption: input.args.options.env,
        });
      },
      isLocalTarget: async (project) =>
        (
          await resolveProjectLifecycleTarget({
            project,
            requestedTarget: input.args.options.target,
          })
        ).resolvedTarget === "local",
    }
  );
}

async function runWholeDown({
  input,
  flagTimeoutSeconds,
  resolvedDownTarget,
}: {
  readonly input: Parameters<typeof handleDownUnlocked>[0];
  readonly flagTimeoutSeconds?: number;
  readonly resolvedDownTarget?: AutostartDownTarget;
}): Promise<number> {
  // Publish stop intent before waiting for an earlier start to release its lock.
  const pinned = {
    ...input,
    flagTimeoutSeconds,
    args: { ...input.args, resolvedAutostartBranch: resolvedDownTarget },
  };
  await updateAutostartIntent({
    ...pinned,
    action: "down",
    resolvedDownTarget,
  });
  return await withAutostartCommandLock({
    action: "down",
    cwd: input.ctx.cwd,
    path: input.args.options.path,
    project: input.args.options.project,
    branch: input.args.options.branch,
    resolvedDownTarget,
    expectComposeProject: input.args.options.expectComposeProject,
    run: () => handleDownUnlocked(pinned),
  });
}

/** Stop only the selected service. Keep the instance's env, hooks and autostart state. */
async function handleServiceDown({
  ctx,
  args,
  lockedCopy,
}: Parameters<typeof handleDownUnlocked>[0] & {
  readonly lockedCopy?: ComposeCheckoutCopy;
}): Promise<number> {
  const { service, json, timeout } = args.options;
  if (json) {
    setLoggerBackendOverride({ backend: "console" });
  }
  try {
    if (!service?.trim()) {
      throw new CliUsageError("--service requires a Compose service name.");
    }
    if (
      args.options.pruneCaches ||
      args.options.removeData ||
      args.options.yes ||
      args.options.progress ||
      args.options.recoverNativeCompose ||
      resolveNativeRuntimeSelection()
    ) {
      throw new CliUsageError(
        "down --service only stops a service on the local Compose backend."
      );
    }
    const selected = await resolveProjectForArgs({
      ctx,
      pathOpt: args.options.path,
      projectOpt: args.options.project,
      touchRegistration: false,
    });
    const project = await pinComposeCheckout(selected);
    const target = await resolveProjectLifecycleTarget({
      project,
      requestedTarget: args.options.target,
    });
    if (target.resolvedTarget !== "local") {
      throw new CliUsageError("down --service only supports the local target.");
    }
    const { branch } = await resolveEffectiveBranchIdentityForCommand({
      project,
      branchOption: args.options.branch,
      lockedCopy,
      noticeToStderr: json === true,
    });
    const cfg = await readProjectConfig(project);
    const executeDocker = createProjectDockerExec();
    const compose = await resolveComposeCommandTarget({
      project,
      cfg,
      branch,
      options: args.options,
      executeProjectDocker: executeDocker,
    });
    const { base, lifecycle, envName } = compose;
    const composeProjectName = compose.composeProjectName ?? base;
    const { env } =
      compose.selected ??
      (await resolveProjectExecutionEnv({
        project,
        projectName: lifecycle.projectName,
        envName,
      }));
    const assertEngine = () =>
      assertSavedDockerEngine({
        projectDir: project.projectDir,
        lifecycleComposeProject: lifecycle.lifecycleComposeProject,
        env: { ...env, HOME: process.env.HOME ?? "" },
        executeDocker,
      });
    const timeoutSeconds = resolveComposeDownTimeoutSeconds({
      flagTimeoutSeconds: parseComposeDownTimeoutFlag(timeout),
      projectValue: cfg.compose?.downTimeoutSeconds,
    });
    return await withComposeNameLock(
      args.options.expectComposeProject === undefined
        ? composeProjectName
        : undefined,
      () =>
        runServiceStop({
          project,
          composeProjectName,
          base,
          branch,
          env,
          executeDocker,
          service,
          timeoutSeconds,
          json: json === true,
          assertEngine,
          lifecycleComposeProject: lifecycle.lifecycleComposeProject,
        })
    );
  } catch (error) {
    if (!json) {
      throw error;
    }
    return emitLifecycleResult({
      result: buildLifecycleJsonErrorResult({ error }),
      exitCode: 1,
    });
  }
}

async function runServiceStop(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeProjectName: string;
  readonly env: Readonly<Record<string, string>>;
  readonly executeDocker: typeof exec;
  readonly base: string;
  readonly branch: string | null;
  readonly service: string;
  readonly timeoutSeconds: number | undefined;
  readonly json: boolean;
  readonly assertEngine: () => Promise<unknown>;
  readonly lifecycleComposeProject: string;
}): Promise<number> {
  const startedAt = Date.now();
  await opts.assertEngine();
  const cwd = dirname(opts.project.composeFile);
  const listing = await listDockerProjectContainers({
    composeProject: opts.composeProjectName,
    cwd,
    env: opts.env,
    timeoutMs: INSTANCE_STOP_DOCKER_TIMEOUT_MS,
    executeDocker: opts.executeDocker,
  });
  const owned = requireOwnedContainers({
    listing,
    projectDir: opts.project.projectDir,
    action: "stop",
    services: [opts.service],
  });
  if (
    owned.length === 0 &&
    !(await readComposeServiceNames(opts.project.composeFile)).includes(
      opts.service
    )
  ) {
    throw new CliUsageError(`Unknown service ${opts.service}.`);
  }
  const active = owned.filter(
    (container) => !["created", "exited", "dead"].includes(container.state)
  );
  const stoppedContainerIds = active.map((container) => container.id);
  const executions =
    !opts.json || stoppedContainerIds.length === 0
      ? new Map<string, string>()
      : await readServiceStopExecutions({
          ids: stoppedContainerIds,
          cwd,
          env: opts.env,
          timeoutMs: INSTANCE_STOP_DOCKER_TIMEOUT_MS,
          executeDocker: opts.executeDocker,
        });
  const receipt = (ids: readonly string[]) => ({
    stoppedContainerIds: ids,
    stoppedContainers: ids.flatMap((id) => {
      const startedAt = executions.get(id);
      return startedAt ? [{ id, startedAt }] : [];
    }),
    stoppedAt: new Date().toISOString(),
  });
  let killTimeouts: readonly StopKillTimeoutEntry[] = [];
  if (active.length) {
    const mutation = createServiceMutationPublication({
      projectDir: opts.project.projectDir,
      composeProject: opts.lifecycleComposeProject,
    });
    await mutation.stage();
    const stopWindowSinceMs = Date.now();
    const stop = async () => {
      await opts.assertEngine();
      return await opts.executeDocker(
        [
          "docker",
          "stop",
          ...(opts.timeoutSeconds === undefined
            ? []
            : ["--timeout", String(opts.timeoutSeconds)]),
          "--",
          ...stoppedContainerIds,
        ],
        {
          cwd,
          stdin: "ignore",
          env: { ...opts.env },
          timeoutMs: INSTANCE_STOP_GRACE_CAP_MS,
          onSpawn: mutation.dispatched,
        }
      );
    };
    const result = await stop().finally(mutation.settle);
    const stopWindowUntilMs = Date.now();
    if (result.exitCode !== 0) {
      // Docker prints one requested ID per successful stop, even when other
      // replicas fail. Only exact matches are receipts for this action.
      const confirmed = new Set(
        result.stdout.split("\n").map((id) => id.trim())
      );
      const confirmedIds = stoppedContainerIds.filter((id) =>
        confirmed.has(id)
      );
      throw new HackCliError({
        code: "E_COMPOSE_FAILED",
        message: `Could not stop ${opts.service} (Docker exit ${result.exitCode}).`,
        detail: confirmedIds.length ? receipt(confirmedIds) : undefined,
      });
    }
    killTimeouts = await collectComposeKillTimeouts({
      composeProject: opts.composeProjectName,
      sinceMs: stopWindowSinceMs,
      untilMs: stopWindowUntilMs,
      cwd,
      env: opts.env,
      service: opts.service,
      containerIds: stoppedContainerIds,
      executeDocker: opts.executeDocker,
    });
  }
  if (!opts.json) {
    logger.info({ message: `${opts.service} stopped` });
    writeLifecycleKillTimeouts(killTimeouts);
    return 0;
  }
  return emitLifecycleResult({
    result: okResult({
      data: {
        ...buildLifecycleJsonData({
          action: "down",
          project: opts.base,
          branch: opts.branch,
          composeProject: opts.composeProjectName ?? opts.base,
          stopped: active.length > 0 ? [opts.service] : [],
          killTimeouts,
          durationMs: Date.now() - startedAt,
        }),
        ...receipt(stoppedContainerIds),
      },
    }),
    exitCode: 0,
  });
}

/** Read every selected replica before a scoped action can change containers. */
async function requireOwnedServiceContainers(
  opts: Parameters<typeof listInstanceContainers>[0] &
    Pick<Parameters<typeof requireOwnedContainers>[0], "action" | "services">
): Promise<readonly InstanceContainer[]> {
  const listing = await listInstanceContainers(opts);
  return requireOwnedContainers({
    ...opts,
    listing,
    projectDir: opts.project.projectDir,
  });
}

function requireOwnedContainers(opts: {
  readonly listing: InstanceContainerListing;
  readonly projectDir: string;
  readonly action:
    | "start"
    | "stop"
    | "restart"
    | "read logs for"
    | "run a command in";
  readonly services?: readonly string[];
}): readonly InstanceContainer[] {
  const { listing } = opts;
  if (!listing.ok) {
    throw new HackCliError({
      code: "E_COMPOSE_FAILED",
      message: listing.reason,
    });
  }
  const matching = listing.containers.filter(
    (container) =>
      !container.oneOff &&
      (!opts.services || opts.services.includes(container.service))
  );
  const owned = selectOwnedInstanceContainers({
    containers: matching,
    projectDir: opts.projectDir,
  });
  if (owned.length !== matching.length) {
    throw new HackCliError({
      code: "E_COMPOSE_FAILED",
      message: `Cannot ${opts.action} ${opts.services?.join(", ") ?? "this copy"}: its containers do not all belong to this checkout.`,
    });
  }
  return owned;
}

export async function resolveCommandComposeBase(
  opts: Parameters<typeof resolveComposeProjectName>[0] & {
    readonly expected?: string;
    readonly forBranch?: boolean;
  }
): Promise<string> {
  if (opts.expected === undefined) {
    return await resolveComposeProjectName(opts);
  }
  return await requireResolvedComposeBase(opts);
}

async function requireResolvedComposeBase(
  opts: Parameters<typeof resolveDesktopComposeProjectName>[0]
): Promise<string> {
  const base = await resolveDesktopComposeProjectName(opts);
  if (base === null) {
    throw new HackCliError({
      code: "E_COMPOSE_FAILED",
      message: "Could not resolve the Compose project name.",
    });
  }
  return base;
}

async function resolveUpComposeBase(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly configured: string;
  readonly forBranch: boolean;
  readonly env: Readonly<Record<string, string>>;
  readonly alreadyResolved: boolean;
}): Promise<string> {
  return opts.alreadyResolved
    ? opts.configured
    : await requireResolvedComposeBase(opts);
}

async function resolveLoginComposeBase(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly envOption?: string;
}): Promise<string | undefined> {
  if (resolveNativeRuntimeSelection()) {
    return undefined;
  }
  const { project, cfg } = opts;
  const configured = await resolveComposeProjectName({ project, cfg });
  const forBranch = opts.branch !== null;
  await assertAutostartEnvironment({ project });
  const allServiceNames = await readComposeServiceNames(project.composeFile);
  const env = await resolveComposeEnvOverrides({
    project,
    projectName: sanitizeProjectSlug(configured),
    allServiceNames,
    targetServices: allServiceNames,
    envName: resolveRequestedEnvName({ envOption: opts.envOption }),
    persist: false,
    references: "omit",
  });
  const input = {
    project,
    cfg,
    env: env.env,
    disableEnvFile: true,
    forBranch,
  };
  const base = await requireResolvedComposeBase(input);
  return base !== configured ||
    (await shouldResolveComposeProjectName({
      ...input,
      composeFile: project.composeFile,
      configuredName: configured,
    }))
    ? base
    : undefined;
}

async function resolveLocalComposeTarget(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly target?: string;
  readonly envOption?: string;
  readonly observedComposeProject?: string;
  readonly readOnly?: boolean;
  readonly serviceNames?: readonly string[];
  readonly executeProjectDocker?: typeof exec;
}): Promise<LocalComposeTarget | undefined> {
  const { project, cfg, branch } = opts;
  const configured = await resolveComposeProjectName({ project, cfg });
  const forBranch = branch !== null;
  if (
    (
      await resolveProjectLifecycleTarget({
        project,
        requestedTarget: opts.target,
      })
    ).resolvedTarget !== "local"
  ) {
    return undefined;
  }
  const requestedEnvName = resolveRequestedEnvName({
    envOption: opts.envOption,
  });
  const configuredProjectName = sanitizeProjectSlug(configured);
  const readExecutionEnv = (
    projectName: string,
    envName: string | null | undefined
  ) =>
    resolveProjectExecutionEnv({
      project,
      projectName,
      envName,
      readOnly: opts.readOnly,
      serviceNames: opts.serviceNames,
    });
  const requestedExecution =
    requestedEnvName === undefined
      ? undefined
      : await readExecutionEnv(configuredProjectName, requestedEnvName);
  const associated =
    requestedEnvName === undefined &&
    opts.observedComposeProject === undefined &&
    !process.env.COMPOSE_PROJECT_NAME?.trim()
      ? await readProjectRuntimeCopyLaunch({
          projectDir: project.projectDir,
          branch,
        })
      : undefined;
  const savedBase = associated?.launchComposeBase;
  if (associated && savedBase && isComposeProjectName(savedBase)) {
    const projectName = associated.envProjectName ?? configuredProjectName;
    const execution = await readExecutionEnv(projectName, associated.envName);
    const pin =
      associated.pinnedComposeBase !== undefined ||
      savedBase !== configured ||
      associated.envName !== null ||
      (await shouldResolveComposeProjectName({
        composeFile: project.composeFile,
        configuredName: configured,
        env: execution.env,
        forBranch,
      }));
    return {
      ...execution,
      projectDir: project.projectDir,
      lifecycle: {
        lifecycleComposeProject: associated.composeProject,
        projectName,
      },
      envName: associated.envName,
      base: savedBase,
      pin,
      hasSavedLaunch: true,
    };
  }
  const observed = opts.observedComposeProject;
  const observedBase =
    observed && branch ? observed.slice(0, -(branch.length + 2)) : observed;
  const nameSelection = {
    project,
    cfg,
    forBranch,
    env: requestedExecution?.env,
    executeDocker: opts.executeProjectDocker,
  };
  const hinted =
    observedBase ??
    (requestedExecution
      ? await requireResolvedComposeBase(nameSelection)
      : await resolveDesktopComposeProjectName(nameSelection));
  const lifecycle = await resolveStoredComposeLifecycleKey({
    project,
    branch,
    base: hinted ?? configured,
    legacyBase: configured,
    requestedEnvName,
    executeProjectDocker: opts.executeProjectDocker,
  });
  const readLaunch = async (key: typeof lifecycle) => {
    const stored = await readProjectRuntimeStateEntry({
      projectDir: project.projectDir,
      composeProject: key.lifecycleComposeProject,
    });
    const envName = selectEnvForRunningInstance({
      requestedEnvName,
      running: stored,
    });
    return {
      stored,
      envName,
      execution:
        key.legacyExecution ??
        (requestedExecution && key.projectName === configuredProjectName
          ? requestedExecution
          : await readExecutionEnv(key.projectName, envName)),
    };
  };
  const { stored, execution, envName } = await readLaunch(lifecycle);
  const target = {
    ...execution,
    projectDir: project.projectDir,
    lifecycle,
    envName,
    hasSavedLaunch: stored !== null,
  };
  if (observedBase !== undefined) {
    return { ...target, base: observedBase, pin: true };
  }
  // A pinned Start owns its saved name even if Compose would interpret the
  // same launch overlay as an override during an unbound Down.
  const pinnedBase = stored?.pinnedComposeBase;
  if (
    requestedEnvName === undefined &&
    pinnedBase &&
    isComposeProjectName(pinnedBase)
  ) {
    return { ...target, base: pinnedBase, pin: true };
  }
  const nameInput = {
    project,
    cfg,
    env: execution.env,
    forBranch,
    executeDocker: opts.executeProjectDocker,
  };
  const base = await requireResolvedComposeBase(nameInput);
  // An unnamed, unsaved base uses the directory name naturally. The resolved
  // name still identifies the shared lock, without adding a pin to plain Down.
  const pin = await shouldResolveComposeProjectName({
    ...nameInput,
    composeFile: project.composeFile,
    configuredName: configured,
  });
  if (base === (hinted ?? configured)) {
    return { ...target, base, pin: pin || lifecycle.verifiedLegacy === true };
  }
  const resolvedLifecycle = await resolveStoredComposeLifecycleKey({
    project,
    branch,
    base,
    legacyBase: configured,
    requestedEnvName,
    executeProjectDocker: opts.executeProjectDocker,
  });
  if (
    resolvedLifecycle.lifecycleComposeProject ===
    lifecycle.lifecycleComposeProject
  ) {
    return {
      ...target,
      base,
      pin: pin || resolvedLifecycle.verifiedLegacy === true,
    };
  }
  const resolvedLaunch = await readLaunch(resolvedLifecycle);
  return {
    ...target,
    ...(resolvedLaunch.stored
      ? { ...resolvedLaunch.execution, envName: resolvedLaunch.envName }
      : {}),
    lifecycle: resolvedLifecycle,
    base,
    pin: pin || resolvedLifecycle.verifiedLegacy === true,
    hasSavedLaunch: resolvedLaunch.stored !== null,
  };
}

export async function resolveComposeCommandTarget(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly options: {
    readonly target?: string;
    readonly env?: string;
    readonly expectComposeProject?: string;
  };
  readonly readOnly?: boolean;
  readonly serviceNames?: readonly string[];
  readonly executeProjectDocker?: typeof exec;
}) {
  const { project, cfg, branch, options } = opts;
  const explicit = options.expectComposeProject;
  const selected =
    explicit === undefined
      ? await resolveLocalComposeTarget({
          project,
          cfg,
          branch,
          target: options.target,
          envOption: options.env,
          readOnly: opts.readOnly,
          serviceNames: opts.serviceNames,
          executeProjectDocker: opts.executeProjectDocker,
        })
      : undefined;
  if (selected) {
    const { base, pin, lifecycle, envName } = selected;
    const { composeProjectName: branchName } = resolveRestartTarget({
      baseProjectName: base,
      branch,
    });
    const expected = pin ? (branchName ?? base) : undefined;
    return {
      base,
      composeProjectName: expected ?? branchName,
      expected,
      lifecycle,
      envName,
      selected,
    };
  }
  const configured = await resolveComposeProjectName({ project, cfg });
  const base =
    explicit === undefined
      ? configured
      : await requireResolvedComposeBase({
          project,
          cfg,
          forBranch: branch !== null,
          executeDocker: opts.executeProjectDocker,
        });
  const { composeProjectName: branchName } = resolveRestartTarget({
    baseProjectName: base,
    branch,
  });
  const composeProjectName = desktopComposeTarget({
    expected: explicit,
    base,
    computed: branchName,
  });
  const lifecycle = await resolveStoredComposeLifecycleKey({
    project,
    branch,
    base,
    legacyBase: configured,
    requestedEnvName: resolveRequestedEnvName({ envOption: options.env }),
    executeProjectDocker: opts.executeProjectDocker,
  });
  const envName = await resolveStoredRuntimeEnvName({
    requestedEnvName: resolveRequestedEnvName({ envOption: options.env }),
    projectDir: project.projectDir,
    composeProject: lifecycle.lifecycleComposeProject,
  });
  return {
    base,
    composeProjectName,
    expected: explicit,
    lifecycle,
    envName,
    selected: lifecycle.legacyExecution
      ? {
          ...lifecycle.legacyExecution,
          projectDir: project.projectDir,
          base,
          pin: true,
          hasSavedLaunch: true,
          lifecycle,
          envName,
        }
      : selected,
  };
}

async function resolveDownRuntimeEnv(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
  readonly lifecycleComposeProject: string;
  readonly envName: string | null | undefined;
  readonly legacyExecution?: Awaited<
    ReturnType<typeof resolveProjectExecutionEnv>
  >;
}): ReturnType<typeof resolveProjectExecutionEnv> {
  if (opts.legacyExecution) {
    return opts.legacyExecution;
  }
  const envName = await resolveStoredRuntimeEnvName({
    requestedEnvName: opts.envName,
    projectDir: opts.project.projectDir,
    composeProject: opts.lifecycleComposeProject,
  });
  return await resolveProjectExecutionEnv({ ...opts, envName });
}

export async function resolveStoredComposeLifecycleKey(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string | null;
  readonly base: string;
  readonly legacyBase: string;
  readonly requestedEnvName?: string | null;
  readonly executionEnv?: Readonly<Record<string, string>>;
  readonly allowFreshStart?: boolean;
  readonly executeProjectDocker?: typeof exec;
}): Promise<{
  readonly projectName: string;
  readonly lifecycleComposeProject: string;
  readonly verifiedLegacy?: boolean;
  readonly legacyExecution?: Awaited<
    ReturnType<typeof resolveProjectExecutionEnv>
  >;
  readonly staleLegacyKey?: string;
}> {
  const current = {
    projectName: sanitizeProjectSlug(opts.legacyBase),
    lifecycleComposeProject: resolveRestartTarget({
      baseProjectName: opts.base,
      branch: opts.branch,
    }).lifecycleComposeProject,
  };
  const legacyProjectName = sanitizeProjectSlug(opts.legacyBase);
  const legacy = {
    projectName: legacyProjectName,
    lifecycleComposeProject: resolveLifecycleComposeProjectName({
      projectName: legacyProjectName,
      branch: opts.branch,
    }),
  };
  const location = { projectDir: opts.project.projectDir };
  const saved = await readProjectRuntimeState(location);
  const currentRecord = saved.find(
    (entry) => entry.composeProject === current.lifecycleComposeProject
  );
  const launchBase =
    currentRecord?.launchComposeBase ?? currentRecord?.pinnedComposeBase;
  const aliasesConfiguredName =
    current.lifecycleComposeProject === legacy.lifecycleComposeProject &&
    opts.base !== opts.legacyBase &&
    isComposeProjectName(opts.legacyBase);
  const ambiguousLegacyRecord =
    aliasesConfiguredName &&
    !launchBase &&
    (currentRecord !== undefined ||
      (await readLifecycleState(location)).some(
        (entry) => entry.composeProject === current.lifecycleComposeProject
      ));
  if (
    ambiguousLegacyRecord ||
    (launchBase !== undefined && launchBase !== opts.base)
  ) {
    throw new CliUsageError(
      "Saved runtime state has an ambiguous Compose project name."
    );
  }
  if (
    currentRecord ||
    current.lifecycleComposeProject === legacy.lifecycleComposeProject
  ) {
    return {
      ...current,
      projectName: currentRecord?.envProjectName ?? current.projectName,
    };
  }
  const lifecycle = await readLifecycleState(location);
  if (
    lifecycle.some(
      (entry) => entry.composeProject === current.lifecycleComposeProject
    )
  ) {
    return current;
  }
  const legacyRecord = saved.find(
    (entry) => entry.composeProject === legacy.lifecycleComposeProject
  );
  const legacyLaunchBase =
    legacyRecord?.launchComposeBase ?? legacyRecord?.pinnedComposeBase;
  const legacyEnvironment = {
    project: opts.project,
    projectName: legacyRecord?.envProjectName ?? legacy.projectName,
    envName: legacyRecord?.envName,
    requestedEnvName: opts.requestedEnvName,
    executionEnv: opts.executionEnv,
  };
  if (legacyLaunchBase) {
    return legacyLaunchBase === opts.base
      ? {
          ...legacy,
          projectName: legacyEnvironment.projectName,
          verifiedLegacy: true,
          legacyExecution:
            await resolveLegacyComposeExecution(legacyEnvironment),
        }
      : current;
  }
  const hasLegacyOwner = lifecycle.some(
    (entry) => entry.composeProject === legacy.lifecycleComposeProject
  );
  const hasLegacyState = legacyRecord !== undefined || hasLegacyOwner;
  // A lossy slug for a valid name can identify a different stack. Use the
  // older unpinned record only when normalization was not lossy for that name
  // or the old key came from an unresolved Compose expression.
  if (
    hasLegacyState &&
    isComposeProjectName(opts.legacyBase) &&
    opts.legacyBase !== legacy.projectName
  ) {
    if (opts.base === opts.legacyBase) {
      const recovered = await verifyLegacyComposeName({
        ...legacyEnvironment,
        exact: current.lifecycleComposeProject,
        normalized: legacy.lifecycleComposeProject,
        executeProjectDocker: opts.executeProjectDocker,
      });
      if (recovered.kind === "owned") {
        return {
          ...legacy,
          verifiedLegacy: true,
          legacyExecution: recovered.execution,
        };
      }
      if (
        recovered.kind === "absent" &&
        opts.allowFreshStart &&
        !hasLegacyOwner
      ) {
        return { ...current, staleLegacyKey: legacy.lifecycleComposeProject };
      }
    }
    throw new CliUsageError(
      "Saved runtime state has an ambiguous Compose project name."
    );
  }
  return hasLegacyState
    ? {
        ...legacy,
        legacyExecution: await resolveLegacyComposeExecution(legacyEnvironment),
      }
    : current;
}

async function resolveLegacyComposeExecution(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
  readonly envName?: string | null;
  readonly requestedEnvName?: string | null;
  readonly executionEnv?: Readonly<Record<string, string>>;
}): ReturnType<typeof resolveProjectExecutionEnv> {
  const saved = await resolveProjectExecutionEnv({ ...opts, readOnly: true });
  const execution =
    opts.requestedEnvName === undefined ||
    opts.requestedEnvName === opts.envName
      ? saved
      : await resolveProjectExecutionEnv({
          ...opts,
          envName: opts.requestedEnvName,
          readOnly: true,
        });
  const env = opts.executionEnv ?? execution.env;
  const savedTransport = dockerHelperEnvironment(saved.env);
  const actualTransport = dockerHelperEnvironment(env);
  if (
    Object.keys(savedTransport).length !==
      Object.keys(actualTransport).length ||
    Object.entries(savedTransport).some(
      ([name, value]) => actualTransport[name] !== value
    )
  ) {
    throw new CliUsageError(
      "Saved legacy runtime uses different Docker connection settings. Select its saved environment to recover it."
    );
  }
  return { ...execution, env };
}

/** A lossy legacy key can be reused only with positive ownership and a
 * confirmed-empty competing Compose identity in the saved Docker context. */
async function verifyLegacyComposeName(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectName: string;
  readonly envName?: string | null;
  readonly requestedEnvName?: string | null;
  readonly executionEnv?: Readonly<Record<string, string>>;
  readonly exact: string;
  readonly normalized: string;
  readonly executeProjectDocker?: typeof exec;
}): Promise<
  | {
      readonly kind: "owned";
      readonly execution: Awaited<
        ReturnType<typeof resolveProjectExecutionEnv>
      >;
    }
  | { readonly kind: "absent" | "ambiguous" }
> {
  const execution = await resolveLegacyComposeExecution(opts);
  const { env } = execution;
  const common = { project: opts.project, profiles: ["*"], env };
  const cwd = dirname(opts.project.composeFile);
  const list = (name: string) =>
    opts.executeProjectDocker
      ? listDockerProjectContainers({
          composeProject: name,
          cwd,
          env,
          timeoutMs: INSTANCE_STOP_DOCKER_TIMEOUT_MS,
          executeDocker: opts.executeProjectDocker,
        })
      : listInstanceContainers({ ...common, composeProjectName: name });
  const [exact, normalized] = await Promise.all([
    list(opts.exact),
    list(opts.normalized),
  ]);
  if (!(exact.ok && normalized.ok) || normalized.containers.length > 0) {
    return { kind: "ambiguous" };
  }
  if (exact.containers.length === 0) {
    const networks = await Promise.all(
      [opts.exact, opts.normalized].map((composeProject) =>
        listInstanceNetworks({
          composeProject,
          env,
          cwd,
          executeDocker: opts.executeProjectDocker,
        })
      )
    );
    return {
      kind: networks.every(
        (listing) => listing.ok && listing.networks.length === 0
      )
        ? "absent"
        : "ambiguous",
    };
  }
  const owned =
    selectOwnedInstanceContainers({
      containers: exact.containers,
      projectDir: opts.project.projectDir,
    }).length === exact.containers.length;
  return owned ? { kind: "owned", execution } : { kind: "ambiguous" };
}

/** Pin the same Compose identity the desktop displayed, before lifecycle env is delivered. */
export function desktopComposeTarget(opts: {
  readonly expected?: string;
  readonly base: string;
  readonly computed: string | null;
}): string | null {
  const expected = opts.expected;
  if (expected !== undefined && expected !== (opts.computed ?? opts.base)) {
    throw new HackCliError({
      code: "E_COMPOSE_FAILED",
      message:
        "The Compose project changed since the desktop listing. Refresh and try again.",
    });
  }
  return expected || opts.computed;
}

async function assertDesktopComposeOwnership(
  opts: Parameters<typeof requireOwnedServiceContainers>[0] & {
    readonly expected?: string;
  }
): Promise<void> {
  if (opts.expected !== undefined) {
    await requireOwnedServiceContainers(opts);
  }
}

async function handleDownUnlocked({
  ctx,
  args,
  deferFinalization,
  invoke,
  flagTimeoutSeconds,
  admission,
}: {
  readonly ctx: CliContext;
  readonly args: DownArgs;
  readonly deferFinalization?: boolean;
  /** The native runtime requests of this down; a restart starts them in their own process group. */
  readonly invoke?: typeof invokeNativeRuntime;
  readonly flagTimeoutSeconds?: number;
  readonly admission?: ComposeHookAdmission;
}): Promise<number> {
  const startedAt = performance.now();
  prepareLifecycleProgress({
    action: "down",
    progress: args.options.progress,
    json: args.options.json,
    backend: activeRuntimeEngine().engine,
  });
  // Refuse a malformed --target before any project or runtime work.
  parseRequestedTarget({ raw: args.options.target });
  const authored = await tryNativeComposeCommand({
    cwd: ctx.cwd,
    path: args.options.path,
    project: args.options.project,
    operation: "down",
    instance: args.options.branch,
    profiles:
      args.options.profile === undefined
        ? undefined
        : parseCsvList(args.options.profile),
    overlay: args.options.env,
    json: args.options.json,
    recover: args.options.recoverNativeCompose,
    // The Compose backend takes these two (HACK-3019); they stay in the
    // refused list below for the paths that do not.
    removeData: args.options.removeData === true,
    yes: args.options.yes === true,
    ...refusedNativeFormatOptions({
      "--target": args.options.target,
      "--timeout": args.options.timeout !== undefined,
      "--prune-caches": args.options.pruneCaches,
      "--remove-data": args.options.removeData,
      "--yes": args.options.yes,
      "--progress": args.options.progress,
    }),
  });
  if (authored !== null) {
    return authored;
  }
  const native = resolveNativeRuntimeSelection();
  if (native) {
    if (args.options.json) {
      setLoggerBackendOverride({ backend: "console" });
    }
    refuseNativeDownOptions(args.options);
    const project = await resolveProjectForArgs({
      ctx,
      pathOpt: args.options.path,
      projectOpt: args.options.project,
      touchRegistration: false,
    });
    const branch = await resolveEffectiveBranchForCommand({
      project,
      branchOption: args.options.branch,
      noticeToStderr: args.options.json === true,
    });
    const scope = {
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      nativeHome: native.home,
      branch,
    };
    await retireNativeOwnerStderr(scope);
    if (args.options.removeData) {
      // Removal never stops compute or runs hooks; a running project refuses.
      return await runNativeDownRemoveData({
        runtime: native,
        scope,
        yes: args.options.yes === true,
        json: args.options.json === true,
      });
    }
    noteActivityPhase("native.down");
    const result = await nativeProjectDown({
      ...(await nativeDownRequest({
        project,
        native,
        scope,
        branch,
        routeStdoutToStderr: args.options.json === true,
      })),
      recover: args.options.recoverNativeCompose,
      deferFinalization,
      invoke,
    });
    if (args.options.json) {
      process.stdout.write(`${JSON.stringify(result)}\n`);
    } else {
      writeLifecycleStopped(performance.now() - startedAt, {
        retained: result.status === "stopped",
        unchanged: result.status === "not_started",
        killTimeouts:
          result.status === "stopped" ? result.killTimeouts : undefined,
      });
      if (result.runtimeStarted) {
        logger.info({ message: nativeRecoveryRuntimeStartedNote() });
      }
    }
    return 0;
  }
  refuseLegacyNativeRecovery(args.options.recoverNativeCompose);
  const json = args.options.json === true;
  if (!json) {
    return await runDownCommand({
      ctx,
      args,
      json: false,
      flagTimeoutSeconds,
      admission,
    });
  }

  // `--json`: keep stdout reserved for the result envelope.
  setLoggerBackendOverride({ backend: "console" });
  const startedAtMs = Date.now();
  try {
    return await runDownCommand({
      ctx,
      args,
      json: true,
      startedAtMs,
      flagTimeoutSeconds,
      admission,
    });
  } catch (error: unknown) {
    if (error instanceof MissingProjectContextError) {
      return emitLifecycleResult({
        result: errorResult({
          code: "E_PROJECT_NOT_FOUND",
          message: error.message,
        }),
        exitCode: 1,
      });
    }
    return emitLifecycleResult({
      result: buildLifecycleJsonErrorResult({ error }),
      exitCode: 1,
    });
  }
}

// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: Down coordinates remote routing, ownership reconciliation, lifecycle hooks, Compose teardown, optional cache cleanup, and JSON reporting in one ordered transaction.
async function runDownCommand({
  ctx,
  args,
  json,
  startedAtMs,
  flagTimeoutSeconds,
  admission,
}: {
  readonly ctx: CliContext;
  readonly args: DownArgs;
  readonly json: boolean;
  readonly startedAtMs?: number;
  readonly flagTimeoutSeconds?: number;
  readonly admission?: ComposeHookAdmission;
}): Promise<number> {
  const startedAt = performance.now();
  const selected = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const project = await pinComposeCheckout(selected);
  const lockedTarget = args.resolvedAutostartBranch?.compose;
  if (lockedTarget && lockedTarget.projectDir !== project.projectDir) {
    const [lockedDir, currentDir] = await Promise.all([
      realpath(lockedTarget.projectDir).catch(() => undefined),
      realpath(project.projectDir).catch(() => undefined),
    ]);
    if (!lockedDir || lockedDir !== currentDir) {
      throw new HackCliError({
        code: "E_COMPOSE_FAILED",
        message: "The checkout changed before Compose could stop.",
      });
    }
  }
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });
  let branch = args.resolvedAutostartBranch
    ? args.resolvedAutostartBranch.branch
    : await resolveEffectiveBranchForCommand({
        project,
        branchOption: args.options.branch,
        noticeToStderr: json,
      });
  const profiles = parseCsvList(args.options.profile);
  if (args.options.removeData) {
    throw new CliUsageError(
      "--remove-data applies to the native backend only; Compose-backend down keeps named volumes."
    );
  }
  const pruneCaches = args.options.pruneCaches === true;
  const confirmCachePrune = args.options.yes === true;
  if (confirmCachePrune && !pruneCaches) {
    throw new CliUsageError("--yes is only valid with --prune-caches.");
  }
  if (pruneCaches) {
    const target = await resolveProjectLifecycleTarget({
      project,
      requestedTarget: args.options.target,
    });
    if (target.resolvedTarget !== "local") {
      throw new CliUsageError(
        "--prune-caches is local-only; run the cleanup on the machine that owns the Docker volumes."
      );
    }
  }
  // An override written by an earlier Hack version can hold decrypted values.
  // Down never reads it, so it is removed first: a failed lifecycle hook, a
  // remote target or a failed Compose down cannot leave it behind.
  await scrubPlaintextComposeEnvOverride({ projectDir: project.projectDir });

  const remoteDownCode = await runRemoteLifecycleCommand({
    project,
    action: "down",
    branch,
    profiles,
    envName,
    requestedTarget: args.options.target,
  });
  if (remoteDownCode !== null) {
    await recordBranchUsageIfNeeded({ project, branch });
    if (json) {
      return emitRemoteLifecycleJson({
        action: "down",
        exitCode: remoteDownCode,
        project: defaultProjectSlugFromPath(selected.projectRoot),
        branch,
        startedAtMs,
      });
    }
    return remoteDownCode;
  }
  const cfg = await readProjectConfig(project);
  if (cfg.parseError) {
    const configPath = cfg.configPath ?? project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${cfg.parseError}`,
    });
  }
  const sharedHelperRefusal = refuseInvalidSharedHelpers({ cfg, json });
  if (sharedHelperRefusal !== null) {
    return sharedHelperRefusal;
  }
  const downTimeoutSeconds = resolveComposeDownTimeoutSeconds({
    flagTimeoutSeconds,
    projectValue: cfg.compose?.downTimeoutSeconds,
  });

  const baseProjectName =
    lockedTarget?.base ??
    (await resolveCommandComposeBase({
      project,
      cfg,
      forBranch: branch !== null,
      expected: args.options.expectComposeProject,
    }));
  let runtime: readonly RuntimeProject[] | null = null;
  const implicitLinkedWorktreeTarget =
    args.options.expectComposeProject === undefined &&
    !args.resolvedAutostartBranch &&
    resolveBranchSlug(args.options.branch) === null &&
    branch !== null;
  if (implicitLinkedWorktreeTarget || pruneCaches) {
    const runtimeResult = await readRuntimeProjects({ includeGlobal: false });
    if (!runtimeResult.ok) {
      throw new HackCliError({
        code: "E_DOCKER_UNAVAILABLE",
        message: `Cannot inspect runtime ownership before down: ${runtimeResult.error}`,
      });
    }
    runtime = runtimeResult.runtime;
  }
  if (implicitLinkedWorktreeTarget && branch !== null && runtime) {
    branch = reconcileImplicitDownTarget({
      baseProjectName,
      branch,
      projectDir: project.projectDir,
      runtime,
      writeNotice: ({ level, message }) => {
        writeDownNotice({ json, level, message });
      },
    }).branch;
  }
  // Include an already-pinned autostart target as well as implicit reconciliation.
  noteActivityBranch(branch);
  await recordBranchUsageIfNeeded({ project, branch });
  const runsBeforeHook = Boolean(
    admission && cfg.lifecycle?.down?.before?.length
  );
  const pinnedBase =
    lockedTarget?.pin || runsBeforeHook ? baseProjectName : null;
  const composeProjectName = desktopComposeTarget({
    expected: args.options.expectComposeProject,
    base: baseProjectName,
    computed:
      args.resolvedAutostartBranch?.observedComposeProject ??
      (branch ? `${baseProjectName}--${branch}` : pinnedBase),
  });
  const expectedComposeProject =
    args.options.expectComposeProject ??
    (lockedTarget?.pin ? (composeProjectName ?? undefined) : undefined);
  const cacheVolumesKept: CacheVolumeKept[] = [];
  const cachePruneCandidates =
    pruneCaches && runtime
      ? await prepareDisposableCachePrune({
          composeProject: composeProjectName ?? baseProjectName,
          json,
          projectDir: project.projectDir,
          runtime,
          writeNotice: ({ level, message }) => {
            writeDownNotice({ json, level, message });
          },
          yes: confirmCachePrune,
          kept: cacheVolumesKept,
        })
      : [];
  const lifecycle =
    lockedTarget?.lifecycle ??
    (await resolveStoredComposeLifecycleKey({
      project,
      branch,
      base: baseProjectName,
      legacyBase:
        args.options.expectComposeProject === undefined
          ? baseProjectName
          : await resolveComposeProjectName({ project, cfg }),
      requestedEnvName: envName,
    }));
  const { projectName, lifecycleComposeProject } = lifecycle;
  beginLifecycleProgress({ project: composeProjectName ?? baseProjectName });
  const { lifecycleEnv, env: composeEnv } =
    lockedTarget ??
    (await resolveDownRuntimeEnv({
      project,
      ...lifecycle,
      envName,
    }));
  const beforeHookEngine = runsBeforeHook
    ? createDockerLaunchGuard({
        record: await readProjectRuntimeStateEntry({
          projectDir: project.projectDir,
          composeProject: lifecycleComposeProject,
        }),
        projectDir: project.projectDir,
        env: composeEnv,
      })
    : undefined;
  await beforeHookEngine?.capture();
  const assertDownEngine =
    beforeHookEngine?.verify ??
    (() =>
      assertSavedDockerEngine({
        projectDir: project.projectDir,
        lifecycleComposeProject,
        env: composeEnv,
      }));
  await assertDownEngine();

  const hookEnv = await prepareRemoteDown({
    project,
    cfg,
    branch,
    composeProjectName,
    lifecycleComposeProject,
    env: lifecycleEnv,
  });
  let interruptionCheck = await checkOneShotInterruption({
    project,
    composeProjectName,
    profiles,
    action: "down",
    json,
    env: composeEnv,
    deferWarning: runsBeforeHook,
  });
  if (!interruptionCheck.proceed) {
    return 1;
  }
  // Snapshot what was running before down so the JSON payload can report
  // which services were actually stopped.
  const stopSelection = await resolveInstanceStopSelection({
    projectDir: project.projectDir,
    lifecycleComposeProject,
    cliProfiles: profiles,
    composeEnv,
  });
  await assertDesktopComposeOwnership({
    expected: expectedComposeProject,
    project,
    composeProjectName,
    profiles: stopSelection.profiles,
    env: composeEnv,
    action: "stop",
  });
  const statesBeforeDown =
    json || (downTimeoutSeconds !== undefined && downTimeoutSeconds > 0)
      ? await readComposeServiceStates({
          project,
          composeProjectName,
          profiles: stopSelection.profiles,
          env: composeEnv,
        })
      : [];
  const runningServicesBeforeDown =
    classifyComposeStartupState(statesBeforeDown).running;
  const downCapMs = resolveComposeDownCapMs({
    timeoutSeconds: downTimeoutSeconds,
    runningServiceCount: countDistinctRunningServices(
      runningServicesBeforeDown
    ),
  });

  // Holders are released only once Compose confirmed the containers
  // stopped; an interrupted or failed shutdown keeps them for the next down.
  const lifecycleDownCleanup = async (
    containers: ContainerShutdown
  ): Promise<readonly string[]> =>
    await stopLifecycleProcessesBestEffort({
      project,
      cfg,
      projectName,
      branch,
      composeProject: lifecycleComposeProject,
      containers,
    });
  const assertUnchangedLaunch = runsBeforeHook
    ? await captureComposeLaunchCheck({
        projectDir: project.projectDir,
        branch,
        keys: [lifecycleComposeProject, composeProjectName ?? baseProjectName],
      })
    : undefined;
  const assertDownOwnership = () =>
    readOnCapturedDockerEngine(assertDownEngine, () =>
      assertDesktopComposeOwnership({
        expected: runsBeforeHook
          ? (composeProjectName ?? baseProjectName)
          : expectedComposeProject,
        project,
        composeProjectName,
        profiles: stopSelection.profiles,
        env: composeEnv,
        action: "stop",
      })
    );
  let beforeFailure: LifecycleHookFailureInfo | undefined;
  const beforeCode = await runLifecycleCommands({
    title: "Lifecycle (down before)",
    commands: cfg.lifecycle?.down?.before,
    projectRoot: project.projectRoot,
    env: hookEnv,
    projectDir: project.projectDir,
    composeProject: lifecycleComposeProject,
    routeStdoutToStderr: json,
    onFailureDetail: (failure) => {
      beforeFailure = failure;
    },
    runAttachedHook: admission
      ? (run) =>
          runAttachedComposeHook({
            admission,
            run,
            onReadmission: async () => {
              await assertUnchangedLaunch?.();
              await assertDownOwnership();
            },
          })
      : undefined,
  });
  if (beforeCode !== 0) {
    if (!json) {
      return beforeCode;
    }
    const humanRequired = isHumanActionLifecycleExitCode(beforeCode);
    return emitLifecycleResult({
      result: errorResult({
        code: lifecycleHookErrorCode(beforeCode),
        message: humanRequired
          ? formatLifecycleHookErrorMessage({
              fallbackMessage: `Lifecycle (down before) requires human action (exit ${beforeCode}).`,
              failure: beforeFailure,
            })
          : `Lifecycle (down before) failed (exit ${beforeCode})`,
        detail: buildLifecycleHookErrorDetail({
          exitCode: beforeCode,
          failure: beforeFailure,
          phase: "before",
        }),
      }),
      exitCode: beforeCode,
    });
  }
  if (runsBeforeHook) {
    interruptionCheck = await checkOneShotInterruption({
      project,
      composeProjectName,
      profiles: stopSelection.profiles,
      action: "down",
      json,
      env: composeEnv,
      previousObservation: interruptionCheck.interruption,
    });
    if (!interruptionCheck.proceed) {
      return 1;
    }
  }

  const signalCleanup = installLifecycleSignalCleanup({
    cleanup: async () => {
      await lifecycleDownCleanup("unconfirmed");
    },
  });
  let code: number;
  let downTimedOut = false;
  let stopObservation: DownObservation = { complete: true };
  let retryFailure: ComposeDownRetryFailure | null = null;
  let helperReleaseFailures: readonly string[] = [];
  let stopWindowSinceMs = Date.now();
  try {
    await assertDownEngine();
    await markLifecycleSharedHelpersStopping({
      cfg,
      composeProject: lifecycleComposeProject,
    });
    reportLifecycleProgress({ service: null, phase: "stopping" });
    await assertDownOwnership();
    noteActivityPhase("compose.down");
    stopWindowSinceMs = Date.now();
    code = await composeRuntimeBackend.down({
      composeFiles: [project.composeFile],
      composeProject: composeProjectName,
      profiles: stopSelection.profiles,
      cwd: dirname(project.composeFile),
      env: composeEnv,
      routeStdoutToStderr: json,
      timeoutSeconds: downTimeoutSeconds,
      capMs: downCapMs,
      onOutcome: (outcome) => {
        downTimedOut = outcome.timedOut;
      },
    });
    await assertDownEngine();
    if (code === 0) {
      const finish = await finishInstanceStop({
        project,
        composeProjectName,
        composeProjectLabel: composeProjectName ?? baseProjectName,
        profiles: stopSelection.profiles,
        env: composeEnv,
        routeStdoutToStderr: json,
        timeoutSeconds: downTimeoutSeconds,
      });
      if (finish.ok) {
        stopObservation = finish.observation;
      } else {
        code = finish.exitCode;
        retryFailure = finish;
      }
    }
    helperReleaseFailures = await lifecycleDownCleanup(
      await confirmComposeDownForHelpers({
        cfg,
        lifecycleComposeProject,
        composeProject: composeProjectName ?? baseProjectName,
        downCode: code,
      })
    );
  } finally {
    signalCleanup.dispose();
  }

  if (code !== 0) {
    noteActivityErrorCode("E_COMPOSE_FAILED");
    const failure =
      retryFailure ??
      buildComposeDownFailure({
        exitCode: code,
        timedOut: downTimedOut,
        capMs: downCapMs,
      });
    if (!json && retryFailure) {
      logger.error({ message: failure.message });
    } else if (!json && "capWarning" in failure && failure.capWarning) {
      logger.warn({ message: failure.capWarning });
    }
    if (json) {
      return emitLifecycleResult({
        result: errorResult({
          code: "E_COMPOSE_FAILED",
          message: failure.message,
          detail: failure.detail,
        }),
        exitCode: code,
      });
    }
    return code;
  }
  if (!stopObservation.complete) {
    noteActivityErrorCode("E_DOWN_INCOMPLETE");
    // Compose exited 0, but the instance is not down: report what was
    // observed. The runtime state entry is kept for the next down.
    const message = downIncompleteMessage({ observation: stopObservation });
    if (json) {
      return emitLifecycleResult({
        result: errorResult({
          code: "E_DOWN_INCOMPLETE",
          message,
          detail: {
            running: [...stopObservation.running],
            ...(stopObservation.unremoved
              ? { unremoved: stopObservation.unremoved }
              : {}),
            foreign: stopObservation.foreign.map((entry) => ({
              service: entry.service,
              workingDir: entry.workingDir,
            })),
            ...(stopObservation.networks && stopObservation.networks.length > 0
              ? { networks: [...stopObservation.networks] }
              : {}),
            ...(stopObservation.unknownReason === undefined
              ? {}
              : { unknown: true, reason: stopObservation.unknownReason }),
            ...(stopObservation.networksUnknownReason === undefined
              ? {}
              : {
                  networksUnknown: true,
                  networksUnknownReason: stopObservation.networksUnknownReason,
                }),
          },
        }),
        exitCode: 1,
      });
    }
    logger.error({ message });
    return 1;
  }
  reportLifecycleProgress({ service: null, phase: "stopped" });
  const killTimeouts = await collectComposeKillTimeouts({
    composeProject: composeProjectName ?? baseProjectName,
    sinceMs: stopWindowSinceMs,
    untilMs: Date.now(),
    cwd: dirname(project.composeFile),
    env: composeEnv,
  });
  if (helperReleaseFailures.length > 0) {
    const message = sharedHelperReleaseFailureMessage(helperReleaseFailures);
    if (json) {
      return emitLifecycleResult({
        result: errorResult({
          code: "E_LIFECYCLE_FAILED",
          message,
          detail: { sharedHelpers: [...helperReleaseFailures] },
        }),
        exitCode: 1,
      });
    }
    logger.error({ message });
    return 1;
  }
  const cacheRemoval = await removeDisposableCacheVolumes({
    candidates: cachePruneCandidates,
    kept: cacheVolumesKept,
  });
  for (const volume of cacheVolumesKept) {
    if (volume.reason === "identity-changed") {
      writeDownNotice({
        json,
        level: "warn",
        message: `Kept volume "${volume.name}": its identity could not be verified after stopping.`,
      });
    }
  }
  cacheVolumesKept.sort((left, right) => left.name.localeCompare(right.name));
  await removeProjectRuntimeStateEntry({
    projectDir: project.projectDir,
    composeProject: lifecycleComposeProject,
  });
  await maybeManageProjectLogsAfterDown({ project, branch });
  noteActivityPhase(null);

  if (cfg.lifecycle?.down?.after?.length) {
    // All teardown effects are complete. An after-hook can start the copy.
    await admission?.leave();
  }
  let afterFailure: LifecycleHookFailureInfo | undefined;
  const afterCode = await runLifecycleCommands({
    title: "Lifecycle (down after)",
    commands: cfg.lifecycle?.down?.after,
    projectRoot: project.projectRoot,
    env: hookEnv,
    projectDir: project.projectDir,
    composeProject: lifecycleComposeProject,
    routeStdoutToStderr: json,
    onFailureDetail: (failure) => {
      afterFailure = failure;
    },
  });

  if (!json) {
    if (cacheRemoval.removed.length > 0) {
      logger.success({
        message: `Removed disposable cache volumes: ${cacheRemoval.removed.join(", ")}`,
      });
    }
    if (cacheRemoval.failed.length > 0) {
      logger.error({
        message: `Project stopped, but cache volume removal failed: ${cacheRemoval.failed.map((failure) => `${failure.name} (${failure.error})`).join(", ")}`,
      });
      return 1;
    }
    if (afterCode === 0) {
      writeLifecycleStopped(performance.now() - startedAt, { killTimeouts });
    }
    return afterCode;
  }

  if (afterCode !== 0) {
    const humanRequired = isHumanActionLifecycleExitCode(afterCode);
    return emitLifecycleResult({
      result: errorResult({
        code: lifecycleHookErrorCode(afterCode),
        message: humanRequired
          ? formatLifecycleHookErrorMessage({
              fallbackMessage: `Lifecycle (down after) requires human action (exit ${afterCode}).`,
              failure: afterFailure,
            })
          : `Lifecycle (down after) failed (exit ${afterCode})`,
        detail: buildLifecycleHookErrorDetail({
          exitCode: afterCode,
          failure: afterFailure,
          phase: "after",
        }),
      }),
      exitCode: afterCode,
    });
  }
  if (cacheRemoval.failed.length > 0) {
    return emitLifecycleResult({
      result: errorResult({
        code: "E_COMPOSE_FAILED",
        message:
          "Project stopped, but one or more disposable cache volumes could not be removed.",
        detail: {
          removed: cacheRemoval.removed,
          failed: cacheRemoval.failed,
          kept: cacheVolumesKept,
        },
      }),
      exitCode: 1,
    });
  }

  return emitLifecycleResult({
    result: okResult({
      data: buildLifecycleJsonData({
        action: "down",
        project: baseProjectName,
        branch,
        composeProject: composeProjectName ?? baseProjectName,
        stopped: runningServicesBeforeDown,
        killTimeouts,
        cacheVolumesRemoved: cacheRemoval.removed,
        cacheVolumesKept: pruneCaches ? cacheVolumesKept : undefined,
        interruption: interruptionCheck.interruption,
        durationMs: Date.now() - (startedAtMs ?? Date.now()),
      }),
    }),
    exitCode: 0,
  });
}

async function runRestartDownPhase(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly projectName: string;
  readonly composeProjectName: string | null;
  /** The Compose project label value: `composeProjectName` or the base name. */
  readonly composeProjectLabel: string;
  readonly lifecycleComposeProject: string;
  readonly profiles: readonly string[];
  readonly branch: string | null;
  readonly routeStdoutToStderr?: boolean;
  readonly envForCompose: Readonly<Record<string, string>>;
  readonly assertEngine: () => Promise<void>;
  readonly runAttachedHook: (run: () => Promise<number>) => Promise<number>;
  readonly preserveComposeRuntime?: boolean;
}): Promise<{
  readonly code: number;
  readonly hookFailure?: LifecycleHookFailureInfo;
  readonly hookPhase?: "before" | "after";
  /** Helpers whose release failed; the restart must stop. */
  readonly sharedHelperFailures?: readonly string[];
}> {
  // As in hack down: holders are released only once the containers are
  // confirmed stopped. A restart that preserves the Compose runtime keeps
  // the containers running, so it keeps their holders (not a failure); the
  // up phase then reuses the helpers.
  const lifecycleDownCleanup = async (
    containers: ContainerShutdown
  ): Promise<readonly string[]> =>
    await stopLifecycleProcessesBestEffort({
      project: opts.project,
      cfg: opts.cfg,
      projectName: opts.projectName,
      branch: opts.branch,
      composeProject: opts.lifecycleComposeProject,
      containers,
    });
  let downBeforeFailure: LifecycleHookFailureInfo | undefined;
  const downBefore = await runLifecycleCommands({
    title: "Lifecycle (restart down before)",
    commands: opts.cfg.lifecycle?.down?.before,
    projectRoot: opts.project.projectRoot,
    env: opts.envForCompose,
    projectDir: opts.project.projectDir,
    composeProject: opts.lifecycleComposeProject,
    routeStdoutToStderr: opts.routeStdoutToStderr,
    runAttachedHook: opts.runAttachedHook,
    onFailureDetail: (failure) => {
      downBeforeFailure = failure;
    },
  });
  if (downBefore !== 0) {
    return {
      code: downBefore,
      hookFailure: downBeforeFailure,
      hookPhase: "before",
    };
  }

  await opts.assertEngine();
  const signalCleanup = installLifecycleSignalCleanup({
    cleanup: async () => {
      await lifecycleDownCleanup("unconfirmed");
    },
  });
  let downCode: number;
  let helperReleaseFailures: readonly string[] = [];
  try {
    await markLifecycleSharedHelpersStopping({
      cfg: opts.cfg,
      composeProject: opts.lifecycleComposeProject,
    });
    if (!opts.preserveComposeRuntime) {
      noteActivityPhase("compose.down");
    }
    downCode = opts.preserveComposeRuntime
      ? 0
      : await composeRuntimeBackend.down({
          composeFiles: [opts.project.composeFile],
          composeProject: opts.composeProjectName,
          profiles: opts.profiles,
          cwd: dirname(opts.project.composeFile),
          routeStdoutToStderr: opts.routeStdoutToStderr === true,
        });
    // A preserved Compose runtime was never shut down: its containers are
    // kept, so their helpers stay held.
    helperReleaseFailures = await lifecycleDownCleanup(
      opts.preserveComposeRuntime
        ? "kept"
        : await confirmComposeDownForHelpers({
            cfg: opts.cfg,
            lifecycleComposeProject: opts.lifecycleComposeProject,
            composeProject: opts.composeProjectLabel,
            downCode,
          })
    );
  } finally {
    signalCleanup.dispose();
  }
  if (downCode !== 0) {
    return { code: downCode };
  }
  if (helperReleaseFailures.length > 0) {
    // An unreleased helper keeps running with its claim kept: restarting on
    // top of it would hide that, so the restart stops here.
    logger.error({
      message: sharedHelperReleaseFailureMessage(helperReleaseFailures),
    });
    return { code: 1, sharedHelperFailures: helperReleaseFailures };
  }
  noteActivityPhase(null);

  if (!opts.preserveComposeRuntime) {
    await maybeManageProjectLogsAfterDown({
      project: opts.project,
      branch: opts.branch,
    });
  }

  let downAfterFailure: LifecycleHookFailureInfo | undefined;
  const downAfter = await runLifecycleCommands({
    title: "Lifecycle (restart down after)",
    commands: opts.cfg.lifecycle?.down?.after,
    projectRoot: opts.project.projectRoot,
    env: opts.envForCompose,
    projectDir: opts.project.projectDir,
    composeProject: opts.lifecycleComposeProject,
    routeStdoutToStderr: opts.routeStdoutToStderr,
    runAttachedHook: opts.runAttachedHook,
    onFailureDetail: (failure) => {
      downAfterFailure = failure;
    },
  });
  return {
    code: downAfter,
    ...(downAfter !== 0
      ? { hookFailure: downAfterFailure, hookPhase: "after" as const }
      : {}),
  };
}

/** Native-path shared helper check: cleans up, then fails with a lifecycle error. */
async function assertNativeSharedHelpersCurrent(opts: {
  readonly lifecycle: LifecycleUpResult;
  readonly cleanup: () => Promise<void>;
  readonly servicesStarted?: boolean;
}): Promise<void> {
  try {
    await opts.lifecycle.assertSharedHelpersCurrent?.({
      servicesStarted: opts.servicesStarted === true,
    });
  } catch (error: unknown) {
    if (!(error instanceof SharedHelperSupersededError)) {
      throw error;
    }
    await opts.cleanup();
    throw new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message: error.message,
    });
  }
}

/**
 * After a failed restart start, attempt one repair start so the runtime is
 * left startable. The repair launches containers, so it runs behind the same
 * shared helper guard as the first attempt.
 */
export async function repairFailedRestart(opts: {
  readonly budgets: ComposeStartupBudgets;
  readonly upCode: number;
  readonly composePhase: ComposeStartupPhase;
  /** One-shots the cut-short start left running (HACK-2310). */
  readonly inProgress?: readonly string[];
  readonly assertCurrent: LifecycleUpResult["assertSharedHelpersCurrent"];
  readonly cleanup: LifecycleOperationCleanup | null;
  /**
   * Runs before the cleanup of a failed repair: keeps the shared helpers
   * when the failed starts may have left containers running.
   */
  readonly retainHelpersIfContainersMayRun?: () => Promise<void>;
  readonly discardAbsentLaunch: () => Promise<void>;
  readonly up: (beforeStart?: () => Promise<void>) => Promise<number>;
  readonly onRepaired?: () => Promise<void>;
}): Promise<{
  readonly code: number;
  readonly phase: "compose" | "lifecycle";
  readonly composePhase?: ComposeStartupPhase;
  readonly inProgress?: readonly string[];
}> {
  reportComposeStartupBudget({
    budgets: opts.budgets,
    detach: true,
    repair: true,
  });
  const repair = await composeUpGuardedBySharedHelpers({
    assertCurrent: opts.assertCurrent,
    up: opts.up,
  });
  if ("superseded" in repair) {
    return await abandonSupersededRestart({
      error: repair.superseded,
      cleanup: opts.cleanup,
      discardAbsentLaunch: opts.discardAbsentLaunch,
    });
  }
  if (repair.code === 0) {
    // A repair can replace the container even though restart returns the
    // original failure. Only a verified, successful repair can publish it.
    await opts.onRepaired?.();
    logger.warn({
      message:
        "Restart failed, but Hack repaired the Compose runtime to a startable state.",
    });
  } else {
    logger.error({
      message: `Restart failed and automatic runtime repair also failed (exit ${repair.code}). Run 'hack doctor --fix'.`,
    });
    await opts.retainHelpersIfContainersMayRun?.();
    await opts.cleanup?.();
    await opts.discardAbsentLaunch();
  }
  return {
    code: opts.upCode,
    phase: "compose",
    composePhase: opts.composePhase,
    ...(opts.inProgress ? { inProgress: opts.inProgress } : {}),
  };
}

/**
 * Refuse a command when `lifecycle.sharedHelpers` is invalid, before any
 * lifecycle or runtime effect. Other config parse errors only warn on the
 * Compose path, but running without the helpers would launch services that
 * need them (or leave a down unable to name what to release). Returns the
 * exit code to return, or null to continue.
 */
function refuseInvalidSharedHelpers(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly json: boolean;
}): number | null {
  let runnerError = opts.cfg.lifecycleRunnerError;
  try {
    resolveLifecycleRunner({ runner: opts.cfg.lifecycle?.runner });
  } catch {
    runnerError = "Invalid lifecycle runner; use mux or supervisor.";
  }
  if (!(opts.cfg.sharedHelpersError || runnerError)) {
    return null;
  }
  const message =
    runnerError ??
    `Invalid lifecycle.sharedHelpers; nothing was changed: ${opts.cfg.sharedHelpersError}`;
  if (opts.json) {
    return emitLifecycleResult({
      result: errorResult({ code: "E_LIFECYCLE_FAILED", message }),
      exitCode: 1,
    });
  }
  logger.error({ message });
  return 1;
}

/**
 * Before a detached owner starts (its output is not shown): refuse an invalid
 * `localDirectories` and print its notices. Only an ordinary Compose project
 * reads the setting; for an authored or imported project the lookup fails
 * here and the child dispatches it, as `answerNativeAlreadyRunning` does.
 */
export async function reportNativeLocalDirectoriesBeforeLaunch(opts: {
  readonly ctx: CliContext;
  readonly path: string | undefined;
  readonly project: string | undefined;
  readonly json: boolean;
  /** Records the plan this launch starts, and says when a restart changes it. */
  readonly track?: {
    readonly branch: string | null;
    readonly mode: "start" | "restart";
  };
}): Promise<void> {
  let project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  try {
    project = await resolveProjectForArgs({
      ctx: opts.ctx,
      pathOpt: opts.path,
      projectOpt: opts.project,
      touchRegistration: false,
    });
  } catch {
    return;
  }
  const warn = nativeLocalDirectoriesWarn(opts.json);
  await reportNativeLocalDirectories({ project, warn });
  await ensureHackGitInfoExclude({ projectDir: project.projectDir });
  if (opts.track) {
    await trackNativeLocalDirectories({
      project,
      branch: opts.track.branch,
      mode: opts.track.mode,
      warn,
    });
  }
}

/**
 * Where native `localDirectories` notices go: stderr under `--json`, so the
 * result envelope stays the only thing on stdout; the logger otherwise.
 */
/** The not-applied settings of an authored project, when one was selected. */
async function reportAuthoredSettingsNotApplied(opts: {
  readonly scope: NativeOwnerDiagnosticScope | undefined;
  readonly json: boolean;
}): Promise<void> {
  if (opts.scope === undefined) {
    return;
  }
  await warnNativeSettingsNotApplied({
    projectRoot: opts.scope.projectRoot,
    backend: "native",
    warn: nativeLocalDirectoriesWarn(opts.json),
  });
}

export function nativeLocalDirectoriesWarn(
  json: boolean
): (message: string) => void {
  return json
    ? (message) => process.stderr.write(`${message}\n`)
    : (message) => logger.warn({ message });
}

/**
 * HACK-2358: an invalid `localDirectories` refuses before anything starts or
 * stops (a restart would otherwise stop the project and then refuse).
 */
function refuseInvalidLocalDirectories(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly json: boolean;
}): number | null {
  const message = opts.cfg.localDirectoriesError;
  if (!message) {
    return null;
  }
  if (opts.json) {
    return emitLifecycleResult({
      result: errorResult({ code: "E_CONFIG_INVALID", message }),
      exitCode: 1,
    });
  }
  logger.error({ message });
  return 1;
}

/** `hack run`: warn on a config parse error, refuse an invalid `localDirectories`. */
function reviewRunConfig(opts: {
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly project: { readonly configFile: string };
}): number | null {
  // Refused before the parse warning, which carries the same message.
  const refusal = refuseInvalidLocalDirectories({ cfg: opts.cfg, json: false });
  if (refusal !== null) {
    return refusal;
  }
  if (opts.cfg.parseError) {
    const configPath = opts.cfg.configPath ?? opts.project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${opts.cfg.parseError}`,
    });
  }
  return null;
}

/** Restart's response to a concurrent down: clean up this start and stop. */
async function abandonSupersededRestart(opts: {
  readonly error: SharedHelperSupersededError;
  readonly cleanup: LifecycleOperationCleanup | null;
  readonly discardAbsentLaunch: () => Promise<void>;
}): Promise<{ readonly code: number; readonly phase: "lifecycle" }> {
  await opts.cleanup?.();
  await opts.discardAbsentLaunch();
  logger.error({ message: opts.error.message });
  return { code: 1, phase: "lifecycle" };
}

function reportLifecycleSession(sessionName: string | null): void {
  if (sessionName) {
    logger.info({
      message: `Lifecycle processes running in session: ${sessionName}`,
    });
  }
}

async function runRestartUpPhase(opts: {
  readonly budgets: ComposeStartupBudgets;
  readonly expectComposeProject?: string;
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly baseProjectName: string;
  readonly projectName: string;
  readonly composeProjectName: string;
  readonly lifecycleComposeProject: string;
  readonly profiles: readonly string[];
  readonly branch: string | null;
  readonly envOverrides: Awaited<ReturnType<typeof resolveComposeEnvOverrides>>;
  readonly admission: ReturnType<typeof createComposeAdmission>;
  readonly assertUnchangedLaunch: () => Promise<void>;
  readonly isCurrentLaunch: () => Promise<boolean>;
  readonly assertEngine: () => Promise<void>;
  readonly publishLaunch: () => Promise<void>;
  readonly resources: ReturnType<typeof createComposeResourceRecorder>;
  readonly onCreateDispatched: () => void;
  readonly publicationSettled: Promise<void>;
  readonly settlePublication: () => Promise<void>;
  readonly discardAbsentLaunch: () => Promise<void>;
  readonly detach?: boolean;
  readonly routeStdoutToStderr?: boolean;
}): Promise<{
  readonly code: number;
  readonly phase: "compose" | "lifecycle";
  readonly hookFailure?: LifecycleHookFailureInfo;
  readonly hookPhase?: "before" | "after";
  readonly composePhase?: ComposeStartupPhase;
  readonly inProgress?: readonly string[];
  readonly observationBudgetMs?: number;
}> {
  await maybeSyncOauthAliasesInCompose({ project: opts.project });

  const devHost = await resolveRuntimeDevHost({
    project: opts.project,
    branch: opts.branch,
  });
  const aliasHost = resolveBranchAliasHost({ devHost, cfg: opts.cfg });

  const { envOverrides } = opts;
  const cancellation = new AbortController();
  const restartComposeUp = (
    upOpts: Parameters<typeof composeRuntimeBackend.up>[0]
  ) => {
    const run = () => {
      cancellation.signal.throwIfAborted();
      return composeRuntimeBackend.up({
        ...upOpts,
        signal: cancellation.signal,
      });
    };
    return envOverrides.referenceText
      ? withComposeEnvOverride({
          projectDir: opts.project.projectDir,
          text: envOverrides.referenceText,
          signal: cancellation.signal,
          run,
        })
      : run();
  };

  let lifecycleCleanup: LifecycleOperationCleanup | null = null;
  let lifecycleSignalCleanup: { readonly dispose: () => void } | null = null;
  let assertHelpersCurrent: LifecycleUpResult["assertSharedHelpersCurrent"];
  let keepSharedHelpers: LifecycleUpResult["keepSharedHelpers"];
  let readmitted = false;
  const verifyResumedRuntime = async () => {
    if (!readmitted) {
      return;
    }
    await opts.assertUnchangedLaunch();
    await assertDesktopComposeOwnership({
      expected: opts.composeProjectName,
      project: opts.project,
      composeProjectName: opts.composeProjectName,
      profiles: opts.profiles,
      env: envOverrides.env,
      action: "restart",
    });
    await opts.assertEngine();
    readmitted = false;
  };
  const retainHelpersIfContainersMayRun = (): Promise<void> =>
    retainHelpersUnlessContainersAbsent({
      assertEngine: opts.assertEngine,
      probe: () =>
        probeComposeContainers({
          project: opts.project,
          composeProjectName: opts.composeProjectName,
          profiles: opts.profiles,
          env: envOverrides.env,
        }),
      keepSharedHelpers,
    });
  try {
    const lifecycleUp = await runLifecycleUpBeforeAndProcesses({
      title: "Lifecycle (restart up before)",
      project: opts.project,
      cfg: opts.cfg,
      projectName: opts.projectName,
      branch: opts.branch,
      env: envOverrides.lifecycleEnv,
      effectiveEnvName: envOverrides.effectiveEnvName,
      composeProject: opts.lifecycleComposeProject,
      beforeManagedProcesses: async () => {
        await opts.assertEngine();
        await verifyResumedRuntime();
      },
      runAttachedHook: (run) =>
        runAttachedComposeHook({
          admission: opts.admission,
          run,
          onReadmission: () => {
            readmitted = true;
          },
        }),
    });
    if (lifecycleUp.code !== 0) {
      return {
        code: lifecycleUp.code,
        phase: "lifecycle",
        hookFailure: lifecycleUp.hookFailure,
        hookPhase: "before",
      };
    }
    reportLifecycleSession(lifecycleUp.sessionName);
    lifecycleCleanup = lifecycleUp.cleanup;
    lifecycleSignalCleanup = lifecycleUp.signalCleanup;
    assertHelpersCurrent = lifecycleUp.assertSharedHelpersCurrent;
    keepSharedHelpers = lifecycleUp.keepSharedHelpers;
  } catch (error: unknown) {
    if (error instanceof HackCliError && error.code === "E_CANCELLED") {
      throw error;
    }
    if (
      error instanceof LifecycleSessionRetainedError &&
      error.original instanceof ComposeLaunchSupersededError
    ) {
      throw error.original;
    }
    const message =
      error instanceof Error
        ? error.message
        : "Failed to start lifecycle setup";
    logger.error({ message });
    return { code: 1, phase: "lifecycle" };
  }

  // Set right before Compose may start containers. A signal from then on
  // keeps the shared helpers: a start still in flight can start services
  // after any snapshot, so no probe could prove them absent.
  let containerStartBegun = false;
  let detachedComposeSucceeded = false;
  let releasedForAfterHook = false;
  let afterHooks: Promise<number> | undefined;
  const cleanupLifecycle: LifecycleOperationCleanup = (options) =>
    cleanupComposeLifecycle({
      releasedForHook: releasedForAfterHook,
      admission: opts.admission,
      isCurrent: opts.isCurrentLaunch,
      assertEngine: opts.assertEngine,
      cleanup: lifecycleCleanup,
      options,
    });
  const cleanupOnSignal = signalCleanupKeepingStartedHelpers({
    cleanup: lifecycleCleanup ? cleanupLifecycle : null,
    containerStartBegun: () => containerStartBegun,
    keepSharedHelpers: () => keepSharedHelpers,
  });
  lifecycleSignalCleanup?.dispose();
  const signalCleanup = installLifecycleSignalCleanup({
    cleanup: async (cleanupOptions) => {
      cancellation.abort();
      await opts.publicationSettled;
      await afterHooks?.catch(() => undefined);
      return await cleanupOnSignal?.(cleanupOptions);
    },
  });
  try {
    // Hooks may register or remove runtime aliases; render overrides only after
    // successful preparation, while lifecycle cleanup remains installed.
    const internalOverride = await resolveInternalComposeOverride({
      project: opts.project,
      cfg: opts.cfg,
      branch: opts.branch,
      devHost,
      aliasHost,
      addresses: "fresh",
    });
    const composeFiles =
      opts.branch && devHost
        ? await resolveBranchComposeFiles({
            project: opts.project,
            branch: opts.branch,
            devHost,
            aliasHost,
          })
        : [opts.project.composeFile];
    const composeFilesWithInternal = internalOverride
      ? [...composeFiles, internalOverride]
      : composeFiles;
    const dependencyCache = await resolveDependencyCacheOverride({
      projectRoot: opts.project.projectRoot,
      projectDir: opts.project.projectDir,
      projectName: opts.projectName,
      composeFile: opts.project.composeFile,
    });
    reportDependencyCacheFallback(dependencyCache);
    const composeFilesWithRuntimeOverrides = await withProjectLocalDirectories({
      project: opts.project,
      composeFiles: dependencyCache.overridePath
        ? [...composeFilesWithInternal, dependencyCache.overridePath]
        : composeFilesWithInternal,
      notify: (message) => logger.warn({ message }),
    });
    const runtimeMetadataOverride = await resolveRuntimeHostMetadataOverride({
      project: opts.project,
      composeFiles: composeFilesWithRuntimeOverrides,
      branch: opts.branch,
      devHost,
      aliasHost,
      composeProject: opts.composeProjectName,
    });
    const composeFilesWithEnv = [
      ...composeFilesWithRuntimeOverrides,
      ...(runtimeMetadataOverride ? [runtimeMetadataOverride] : []),
      ...envOverrides.composeFiles,
    ];
    const verifyOwnership = async () => {
      await opts.assertEngine();
      await verifyResumedRuntime();
      await assertDesktopComposeOwnership({
        expected: opts.expectComposeProject,
        project: opts.project,
        composeProjectName: opts.composeProjectName,
        profiles: opts.profiles,
        env: envOverrides.env,
        composeFiles: composeFilesWithEnv,
        action: "restart",
      });
    };
    reportComposeStartupBudget({
      budgets: opts.budgets,
      detach: opts.detach === true,
    });
    const upPhase = trackComposeStartupPhase();
    containerStartBegun = true;
    noteActivityPhase("compose.up");
    const guarded = await composeUpGuardedBySharedHelpers({
      assertCurrent: assertHelpersCurrent,
      up: (beforeStart) =>
        restartComposeUp({
          beforeCreate: async () => {
            await verifyOwnership();
            cancellation.signal.throwIfAborted();
            await opts.publishLaunch();
            await opts.resources.recordLaunchCheckout();
            await opts.assertEngine();
          },
          onCreateDispatched: opts.onCreateDispatched,
          beforeStart: async () => {
            await verifyOwnership();
            await beforeStart?.();
          },
          dependencyProgress: resolveDependencyCacheProgress({
            cache: dependencyCache,
            project: opts.composeProjectName,
            baseProject: opts.baseProjectName,
          }),
          startupTimeoutMs: opts.budgets.startupTimeoutMs,
          imageTimeoutMs: opts.budgets.imageTimeoutMs,
          startupCeilingMs: opts.budgets.startupCeilingMs,
          onStartupPhase: upPhase.onStartupPhase,
          onStartupProgress: upPhase.onStartupProgress,
          onStartupStalled: upPhase.onStartupStalled,
          composeFiles: composeFilesWithEnv,
          composeProject: opts.composeProjectName,
          profiles: opts.profiles,
          detach: opts.detach === true,
          cwd: dirname(opts.project.composeFile),
          env: envOverrides.env,
          routeStdoutToStderr: opts.routeStdoutToStderr === true,
          forceRecreate: true,
        }),
    });
    if ("superseded" in guarded) {
      return await abandonSupersededRestart({
        error: guarded.superseded,
        cleanup: lifecycleCleanup,
        discardAbsentLaunch: opts.discardAbsentLaunch,
      });
    }
    const upCode = guarded.code;
    if (upCode !== 0) {
      return await repairFailedRestart({
        budgets: opts.budgets,
        upCode,
        composePhase: upPhase.phase(),
        inProgress: upPhase.inProgress(),
        assertCurrent: assertHelpersCurrent,
        cleanup: lifecycleCleanup,
        retainHelpersIfContainersMayRun,
        discardAbsentLaunch: opts.discardAbsentLaunch,
        onRepaired: opts.resources.recordResourceReceipts,
        up: (beforeStart) =>
          restartComposeUp({
            beforeCreate: async () => {
              await verifyOwnership();
              cancellation.signal.throwIfAborted();
              await opts.publishLaunch();
              await opts.resources.recordLaunchCheckout();
              await opts.assertEngine();
            },
            onCreateDispatched: opts.onCreateDispatched,
            beforeStart: async () => {
              await verifyOwnership();
              await beforeStart?.();
            },
            dependencyProgress: resolveDependencyCacheProgress({
              cache: dependencyCache,
              project: opts.composeProjectName,
              baseProject: opts.baseProjectName,
            }),
            startupTimeoutMs: opts.budgets.startupTimeoutMs,
            imageTimeoutMs: opts.budgets.imageTimeoutMs,
            // The repair keeps the project's resolved ceiling (HACK-2310).
            startupCeilingMs: opts.budgets.startupCeilingMs,
            composeFiles: composeFilesWithEnv,
            composeProject: opts.composeProjectName,
            profiles: opts.profiles,
            detach: true,
            cwd: dirname(opts.project.composeFile),
            env: envOverrides.env,
            routeStdoutToStderr: opts.routeStdoutToStderr === true,
          }),
      });
    }

    if (opts.detach === true) {
      detachedComposeSucceeded = true;
      // The containers now run: a later failure keeps their helpers.
      keepSharedHelpers?.();
      await opts.resources.recordResourceReceipts();
    }
    const observationBudgetMs = Math.max(
      0,
      opts.budgets.startupTimeoutMs - (performance.now() - upPhase.progressAt())
    );
    await opts.settlePublication();
    cancellation.signal.throwIfAborted();
    noteActivityPhase(null);
    if (opts.cfg.lifecycle?.up?.after?.length) {
      releasedForAfterHook = true;
      await opts.admission.leave();
    }
    let afterFailure: LifecycleHookFailureInfo | undefined;
    afterHooks = runLifecycleCommands({
      title: "Lifecycle (restart up after)",
      commands: opts.cfg.lifecycle?.up?.after,
      projectRoot: opts.project.projectRoot,
      env: envOverrides.lifecycleEnv,
      projectDir: opts.project.projectDir,
      composeProject: opts.lifecycleComposeProject,
      signal: cancellation.signal,
      inheritStdin: true,
      onFailureDetail: (failure) => {
        afterFailure = failure;
      },
    });
    const upAfter = await afterHooks;
    cancellation.signal.throwIfAborted();
    if (upAfter !== 0) {
      await opts.assertEngine();
      await cleanupLifecycle();
      await opts.discardAbsentLaunch();
    } else if (releasedForAfterHook) {
      await resumePublishedComposeLaunch({
        admission: opts.admission,
        isCurrent: opts.isCurrentLaunch,
      });
      releasedForAfterHook = false;
      cancellation.signal.throwIfAborted();
    }
    return {
      code: upAfter,
      phase: "lifecycle",
      ...(upAfter !== 0
        ? { hookFailure: afterFailure, hookPhase: "after" as const }
        : {}),
      observationBudgetMs,
    };
  } catch (error: unknown) {
    if (
      !(
        cancellation.signal.aborted ||
        error instanceof ComposeLaunchSupersededError ||
        (detachedComposeSucceeded &&
          error instanceof DockerLaunchConnectionError)
      )
    ) {
      await retainHelpersIfContainersMayRun();
      await cleanupLifecycle();
      await opts.discardAbsentLaunch();
    }
    throw error;
  } finally {
    signalCleanup.dispose();
  }
}

type TargetedServiceRestartResult =
  | {
      readonly ok: true;
      readonly code: 0;
      readonly running: readonly string[];
      readonly completed: readonly string[];
      /** One-shots among the restarted services it stopped mid-run. */
      readonly interruption?: OneShotInterruption;
    }
  | {
      readonly ok: false;
      readonly code: number;
      readonly errorCode:
        | "E_COMPOSE_FAILED"
        | "E_STARTUP_INCOMPLETE"
        | "E_DEPENDENCY_BOOTSTRAP_FAILED"
        | "E_STARTUP_TIMEOUT"
        | "E_CANCELLED";
      readonly message: string;
      readonly running: readonly string[];
      readonly completed: readonly string[];
    };

/**
 * Recreate only the explicitly selected services. Project lifecycle hooks are
 * intentionally not run because their scope is the whole runtime, not an
 * individual Compose service.
 */
async function runTargetedServiceRestart(opts: {
  readonly budgets: ComposeStartupBudgets;
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly baseProjectName: string;
  readonly projectName: string;
  readonly composeProjectName: string | null;
  readonly lifecycleComposeProject: string;
  readonly profiles: readonly string[];
  readonly branch: string | null;
  readonly envName?: string | null;
  readonly services: readonly string[];
  readonly allServiceNames: readonly string[];
  readonly routeStdoutToStderr: boolean;
  readonly json: boolean;
}): Promise<TargetedServiceRestartResult> {
  await maybeSyncOauthAliasesInCompose({ project: opts.project });
  const devHost = await resolveRuntimeDevHost({
    project: opts.project,
    branch: opts.branch,
  });
  const aliasHost = resolveBranchAliasHost({ devHost, cfg: opts.cfg });
  const internalOverride = await resolveInternalComposeOverride({
    project: opts.project,
    cfg: opts.cfg,
    branch: opts.branch,
    devHost,
    aliasHost,
    addresses: "fresh",
  });
  const composeFiles =
    opts.branch && devHost
      ? await resolveBranchComposeFiles({
          project: opts.project,
          branch: opts.branch,
          devHost,
          aliasHost,
        })
      : [opts.project.composeFile];
  const dependencyCache = await resolveDependencyCacheOverride({
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    projectName: opts.projectName,
    composeFile: opts.project.composeFile,
  });
  const cacheBootstrapServices = await resolveDependencyCacheBootstrapServices({
    composeFile: opts.project.composeFile,
    cache: dependencyCache,
    targetServices: opts.services,
  });
  const preparedServices = [
    ...new Set([...opts.services, ...cacheBootstrapServices]),
  ];
  const envOverrides = await resolveComposeEnvOverrides({
    project: opts.project,
    projectName: opts.projectName,
    targetServices: preparedServices,
    allServiceNames: opts.allServiceNames,
    envName: opts.envName,
  });
  const engine = createDockerLaunchGuard({
    projectDir: opts.project.projectDir,
    record: await readProjectRuntimeStateEntry({
      projectDir: opts.project.projectDir,
      composeProject: opts.lifecycleComposeProject,
    }),
    env: envOverrides.env,
  });
  await engine.capture();
  const stoppedProxy = await projectStoppedProxyError({
    cfg: opts.cfg,
    composeFile: opts.project.composeFile,
    services: opts.services,
    profiles: opts.profiles,
    env: envOverrides.env,
  });
  if (stoppedProxy) {
    throw stoppedProxy;
  }
  await assertRegistryCredentialsAvailable({
    projectRoot: opts.project.projectRoot,
    composeFile: opts.project.composeFile,
    targetServices: preparedServices,
    envByService: envOverrides.preflightEnvByService,
  });
  // Before anything is recreated, with the environment its own reads use.
  const interruptionCheck = await checkOneShotInterruption({
    project: opts.project,
    composeProjectName: opts.composeProjectName,
    profiles: opts.profiles,
    action: "restart",
    json: opts.json,
    services: opts.services,
    env: envOverrides.env,
  });
  if (!interruptionCheck.proceed) {
    return {
      ok: false,
      code: 1,
      errorCode: "E_CANCELLED",
      message: "Restart cancelled; nothing was stopped.",
      running: [],
      completed: [],
    };
  }
  reportDependencyCacheFallback(dependencyCache);
  const composeFilesWithRuntimeOverrides = await withProjectLocalDirectories({
    project: opts.project,
    composeFiles: [
      ...composeFiles,
      ...(internalOverride ? [internalOverride] : []),
      ...(dependencyCache.overridePath ? [dependencyCache.overridePath] : []),
    ],
  });
  const runtimeMetadataOverride = await resolveRuntimeHostMetadataOverride({
    project: opts.project,
    composeFiles: composeFilesWithRuntimeOverrides,
    branch: opts.branch,
    devHost,
    aliasHost,
    composeProject: opts.composeProjectName ?? opts.baseProjectName,
  });
  const composeFilesWithEnv = [
    ...composeFilesWithRuntimeOverrides,
    ...(runtimeMetadataOverride ? [runtimeMetadataOverride] : []),
    ...envOverrides.composeFiles,
  ];
  const verifyOwnership = async (services: readonly string[]) => {
    await readOnCapturedDockerEngine(engine.verify, () =>
      requireOwnedServiceContainers({
        project: opts.project,
        composeProjectName: opts.composeProjectName,
        composeFiles: composeFilesWithEnv,
        profiles: opts.profiles,
        env: envOverrides.env,
        action: "restart",
        services,
      })
    );
  };
  await verifyOwnership(preparedServices);
  const bootstrapCode = await bootstrapDependencyCaches({
    timeoutMs: opts.budgets.startupTimeoutMs,
    services: cacheBootstrapServices,
    composeFiles: composeFilesWithEnv,
    composeProject: opts.composeProjectName,
    profiles: opts.profiles,
    cwd: dirname(opts.project.composeFile),
    env: envOverrides.env,
    beforeService: engine.verify,
  });
  if (bootstrapCode !== 0) {
    const failure = dependencyCacheBootstrapFailure({
      code: bootstrapCode,
      timeoutMs: opts.budgets.startupTimeoutMs,
    });
    return {
      ok: false,
      code: bootstrapCode,
      errorCode: failure.code,
      message: failure.message,
      running: [],
      completed: [],
    };
  }
  reportComposeStartupBudget({
    budgets: opts.budgets,
    detach: true,
  });
  const upPhase = trackComposeStartupPhase();
  const mutation = createServiceMutationPublication({
    projectDir: opts.project.projectDir,
    composeProject: opts.lifecycleComposeProject,
  });
  const code = await composeRuntimeBackend
    .up({
      beforeCreate: async () => {
        await verifyOwnership(opts.services);
        await mutation.stage();
        await engine.verify();
      },
      onCreateDispatched: mutation.dispatched,
      beforeStart: async () => {
        await verifyOwnership(opts.services);
      },
      dependencyProgress: resolveDependencyCacheProgress({
        cache: dependencyCache,
        project: opts.composeProjectName,
        baseProject: opts.baseProjectName,
      }),
      startupTimeoutMs: opts.budgets.startupTimeoutMs,
      imageTimeoutMs: opts.budgets.imageTimeoutMs,
      startupCeilingMs: opts.budgets.startupCeilingMs,
      onStartupPhase: upPhase.onStartupPhase,
      onStartupProgress: upPhase.onStartupProgress,
      onStartupStalled: upPhase.onStartupStalled,
      composeFiles: composeFilesWithEnv,
      composeProject: opts.composeProjectName,
      profiles: opts.profiles,
      detach: true,
      noDeps: true,
      forceRecreate: true,
      services: opts.services,
      cwd: dirname(opts.project.composeFile),
      env: envOverrides.env,
      routeStdoutToStderr: opts.routeStdoutToStderr,
    })
    .finally(mutation.settle);
  // Force-recreate applies the env resolved above; after a failure the
  // services' delivered env is unknown, so their digests are dropped.
  await updateProjectRuntimeServiceEnvFingerprints({
    projectDir: opts.project.projectDir,
    composeProject: opts.lifecycleComposeProject,
    effectiveEnvName: envOverrides.effectiveEnvName,
    services: opts.services,
    envByService: envOverrides.preflightEnvByService,
    outcome: code === 0 ? "applied" : "unknown",
  });
  if (code !== 0) {
    const failure = composeStartupFailure({
      code,
      action: "Targeted service restart",
      phase: upPhase.phase(),
      budgets: opts.budgets,
      inProgress: upPhase.inProgress(),
    });
    return {
      ok: false,
      code,
      errorCode: failure.code,
      message: failure.message,
      running: [],
      completed: [],
    };
  }

  const effectiveProfiles = resolveEffectiveComposeProfiles({
    cliProfiles: opts.profiles,
    composeEnv: envOverrides.env,
  });
  const successfulCompletionServices = new Set(
    await discoverSuccessfulCompletionServices({
      composeFile: opts.project.composeFile,
      activeProfiles: effectiveProfiles,
      selectedServices: opts.services,
    })
  );
  const { states, startup } = await waitForComposeStartupState({
    successfulCompletionServices,
    deadlineMs: upPhase.progressAt() + opts.budgets.startupTimeoutMs,
    read: () =>
      readOnCapturedDockerEngine(engine.verify, () =>
        readComposeServiceStates({
          project: opts.project,
          composeProjectName: opts.composeProjectName,
          profiles: opts.profiles,
          services: opts.services,
          env: envOverrides.env,
          strict: true,
        })
      ),
  });
  if (startupSnapshotIsIncomplete({ states, failed: startup.failed })) {
    return {
      ok: false,
      code: 1,
      errorCode: "E_STARTUP_INCOMPLETE",
      message: composeStartupIncompleteMessage({
        composeProject:
          opts.composeProjectName ??
          defaultProjectSlugFromPath(opts.project.projectRoot),
        failed: startup.failed,
      }),
      running: startup.running,
      completed: startup.completed,
    };
  }
  return {
    ok: true,
    code: 0,
    running: startup.running,
    completed: startup.completed,
    ...(interruptionCheck.interruption
      ? { interruption: interruptionCheck.interruption }
      : {}),
  };
}

function validateFrontendRecoveryOptions(opts: {
  readonly recover: boolean;
  readonly expectAttempt: string | undefined;
  readonly legacyPid: number | undefined;
}): void {
  const { recover, expectAttempt, legacyPid } = opts;
  if (
    (recover &&
      (typeof expectAttempt !== "string" ||
        !FINALIZATION_ATTEMPT.test(expectAttempt) ||
        (legacyPid !== undefined &&
          (!Number.isSafeInteger(legacyPid) || legacyPid <= 1)))) ||
    (!recover && (expectAttempt !== undefined || legacyPid !== undefined))
  ) {
    throw new CliUsageError(
      "Native frontend recovery requires --recover-frontend and the exact --expect-finalization-attempt; legacy state also requires --expect-frontend-pid."
    );
  }
}

/** Compose restart waits for running containers only; --wait is native. */
const RESTART_WAIT_ON_COMPOSE_REFUSAL =
  "hack restart --wait applies to the native backend. On Compose, run hack up -d --wait after the restart.";

async function handleRestart({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: RestartArgs;
}): Promise<number> {
  const recover = args.options.recoverFrontend === true;
  const expectAttempt = args.options.expectFinalizationAttempt;
  const legacyPid = args.options.expectFrontendPid;
  validateFrontendRecoveryOptions({ recover, expectAttempt, legacyPid });
  prepareLifecycleProgress({
    action: "restart",
    progress: args.options.progress,
    json: args.options.json,
    backend: activeRuntimeEngine().engine,
  });
  // Refuse a malformed --target before any project or runtime work.
  validateComposeExpectation(args.options);
  parseRequestedTarget({ raw: args.options.target });
  const authored = await tryNativeComposeCommand({
    cwd: ctx.cwd,
    path: args.options.path,
    project: args.options.project,
    operation: "restart",
    instance: args.options.branch,
    profiles: parseCsvList(args.options.profile),
    overlay: args.options.env,
    json: args.options.json,
    services: args.positionals.services,
    ...refusedNativeFormatOptions({
      "--target": args.options.target,
      "--recover-frontend": recover,
      "--expect-finalization-attempt": expectAttempt,
      "--expect-frontend-pid": legacyPid,
      "--progress": args.options.progress,
    }),
    ...(args.options.wait
      ? { composeUsageRefusal: RESTART_WAIT_ON_COMPOSE_REFUSAL }
      : {}),
  });
  if (authored !== null) {
    return authored;
  }
  const native = resolveNativeRuntimeSelection();
  if (!native && args.options.wait) {
    throw new CliUsageError(RESTART_WAIT_ON_COMPOSE_REFUSAL);
  }
  if (native && !recover && !isNativeDetachedOwnerProcess()) {
    refuseUnsupportedNativeUpOptions({
      restart: true,
      target: args.options.target,
      services: args.positionals.services,
    });
    const scope = await resolveNativeDetachedLaunchScope({ ctx, args, native });
    const json = args.options.json === true;
    if (json || (await nativeRestartWasDetached(scope))) {
      nativeHotReloadEnvironment(["runtime", "up"], process.env);
      nativeAdmissionReuseEnvironment(["runtime", "up"], process.env);
      nativeVmmBackendEnvironment(["runtime", "up"], process.env);
      const foreign = await nativeForeignHomeRefusal(scope);
      if (foreign) {
        throw foreign;
      }
      // The detached owner's output is not shown: refuse or report here.
      await reportNativeLocalDirectoriesBeforeLaunch({
        ctx,
        path: args.options.path,
        project: args.options.project,
        json,
        track: { branch: scope?.branch ?? null, mode: "restart" },
      });
      return await launchNativeDetachedUp({
        cwd: ctx.cwd,
        args: nativeDetachedOwnerArgs({
          action: "restart",
          options: args.options,
        }),
        json,
        action: "restart",
        scope,
      });
    }
  }
  if (native) {
    return await handleNativeUp({
      ctx,
      args: {
        ...args,
        options: {
          ...args.options,
          use: undefined,
          detach: false,
          always: false,
          hostCaBundle: undefined,
          refreshImages: false,
          timings: false,
          timingsFile: undefined,
          offline: false,
        },
      },
      native,
      restart: true,
      recovery:
        recover && expectAttempt
          ? { expectAttempt, ...(legacyPid ? { legacyPid } : {}) }
          : undefined,
    });
  }
  if (recover) {
    throw new CliUsageError(
      "Frontend recovery is available only for the native runtime."
    );
  }
  requireComposeOperationAvailable("restart");
  const json = args.options.json === true;
  const run = (startedAtMs?: number) =>
    runRestartCommand({ ctx, args, json, startedAtMs });
  if (!json) {
    return await run();
  }

  // `--json`: keep stdout reserved for the result envelope.
  setLoggerBackendOverride({ backend: "console" });
  const startedAtMs = Date.now();
  try {
    return await run(startedAtMs);
  } catch (error: unknown) {
    if (error instanceof MissingProjectContextError) {
      return emitLifecycleResult({
        result: errorResult({
          code: "E_PROJECT_NOT_FOUND",
          message: error.message,
        }),
        exitCode: 1,
      });
    }
    return emitLifecycleResult({
      result: buildLifecycleJsonErrorResult({ error }),
      exitCode: 1,
    });
  }
}

async function runRestartCommand({
  ctx,
  args,
  json,
  startedAtMs,
}: {
  readonly ctx: CliContext;
  readonly args: RestartArgs;
  readonly json: boolean;
  readonly startedAtMs?: number;
}): Promise<number> {
  const selected = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const project = await pinComposeCheckout(selected);
  const cfg = await readProjectConfig(project);
  refuseRemoteStart(cfg.prerequisites?.config?.selected, "hack restart");
  if (
    !(await enforceProjectPrerequisites(
      cfg.prerequisites,
      json,
      project.projectRoot,
      { composeFile: project.composeFile, services: args.positionals.services }
    ))
  ) {
    return 1;
  }
  const budgets = await withProjectComposeBudgets({
    budgets: resolveDetachedComposeBudgets(true),
    detach: true,
    project,
  });
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });
  const branchIdentity = await resolveEffectiveBranchIdentityForCommand({
    project,
    branchOption: args.options.branch,
    noticeToStderr: json,
    warnOnRetarget: true,
  });
  const branch = branchIdentity.branch;
  const profiles = parseCsvList(args.options.profile);

  await recordBranchUsageIfNeeded({
    project,
    branch,
    name: branchIdentity.name,
  });
  const remoteRestartCode = await runRemoteLifecycleCommand({
    project,
    action: "restart",
    branch,
    profiles,
    envName,
    requestedTarget: args.options.target,
    services: args.positionals.services,
  });
  if (remoteRestartCode !== null) {
    if (json) {
      return emitRemoteLifecycleJson({
        action: "restart",
        exitCode: remoteRestartCode,
        project: defaultProjectSlugFromPath(selected.projectRoot),
        branch,
        startedAtMs,
      });
    }
    return remoteRestartCode;
  }
  // Refused before the parse warning, which carries the same message.
  const localDirectoriesRefusal = refuseInvalidLocalDirectories({ cfg, json });
  if (localDirectoriesRefusal !== null) {
    return localDirectoriesRefusal;
  }
  if (cfg.parseError) {
    const configPath = cfg.configPath ?? project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${cfg.parseError}`,
    });
  }
  const sharedHelperRefusal = refuseInvalidSharedHelpers({ cfg, json });
  if (sharedHelperRefusal !== null) {
    return sharedHelperRefusal;
  }

  const admission = createComposeAdmission({
    projectDir: project.projectDir,
    branch,
    resolveTarget: async () => {
      const target = await resolveComposeCommandTarget({
        project,
        cfg,
        branch,
        options: args.options,
      });
      return { name: target.composeProjectName ?? target.base, target };
    },
  });
  try {
    const compose = await admission.enter();
    return await runLocalRestart({
      project,
      cfg,
      budgets,
      branch,
      profiles,
      args,
      compose,
      admission,
      json,
      startedAtMs,
    });
  } finally {
    await admission.leave();
  }
}

// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: restart coordinates scoped recreation, lifecycle preparation, repair, and JSON reporting under the selected Compose lock.
async function runLocalRestart({
  project,
  cfg,
  budgets,
  branch,
  profiles,
  args,
  compose,
  admission,
  json,
  startedAtMs,
}: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly budgets: ComposeStartupBudgets;
  readonly branch: string | null;
  readonly profiles: readonly string[];
  readonly args: RestartArgs;
  readonly compose: Awaited<ReturnType<typeof resolveComposeCommandTarget>>;
  readonly admission: ReturnType<typeof createComposeAdmission>;
  readonly json: boolean;
  readonly startedAtMs?: number;
}): Promise<number> {
  const {
    base: baseProjectName,
    composeProjectName: selectedComposeProjectName,
    lifecycle,
    envName: effectiveEnvName,
  } = compose;
  const { projectName, lifecycleComposeProject } = lifecycle;
  // Before any override file is rewritten or any service is touched.
  await prepareProjectReferenceDelivery({
    command: "restart",
    project,
    cfg,
    envName: effectiveEnvName,
  });
  if (
    resolveLifecycleRunner({ runner: cfg.lifecycle?.runner }) === "supervisor"
  ) {
    await preflightLifecycleSupervisor();
  }
  const composeProjectName = selectedComposeProjectName ?? baseProjectName;
  beginLifecycleProgress({ project: composeProjectName });
  const allServiceNames = await readComposeServiceNames(project.composeFile);
  const requestedServices = resolveRequestedComposeServices({
    requested: args.positionals.services,
    available: allServiceNames,
  });
  if (requestedServices.length > 0) {
    const result = await runTargetedServiceRestart({
      budgets,
      project,
      cfg,
      baseProjectName,
      projectName,
      composeProjectName: selectedComposeProjectName,
      lifecycleComposeProject,
      profiles,
      branch,
      envName: effectiveEnvName,
      services: requestedServices,
      allServiceNames,
      routeStdoutToStderr: json,
      json,
    });
    if (!json) {
      if (!result.ok) {
        logger.error({ message: result.message });
      }
      return result.code;
    }
    if (!result.ok) {
      return emitLifecycleResult({
        result: errorResult({
          code: result.errorCode,
          message: result.message,
          detail: { services: requestedServices },
        }),
        exitCode: result.code,
      });
    }
    return emitLifecycleResult({
      result: okResult({
        data: buildLifecycleJsonData({
          action: "restart",
          project: baseProjectName,
          branch,
          composeProject: composeProjectName,
          started: result.running,
          completed: result.completed,
          interruption: result.interruption,
          durationMs: Date.now() - (startedAtMs ?? Date.now()),
        }),
      }),
      exitCode: 0,
    });
  }
  const preflightEnv = await resolveComposeEnvOverrides({
    project,
    projectName,
    targetServices: allServiceNames,
    allServiceNames,
    envName: effectiveEnvName,
  });
  const engine = createDockerLaunchGuard({
    record: await readProjectRuntimeStateEntry({
      projectDir: project.projectDir,
      composeProject: lifecycleComposeProject,
    }),
    env: preflightEnv.env,
    projectDir: project.projectDir,
  });
  const captured = await engine.capture();
  const stoppedProxy = await projectStoppedProxyError({
    cfg,
    composeFile: project.composeFile,
    services: requestedServices,
    profiles,
    env: preflightEnv.env,
  });
  if (stoppedProxy) {
    throw stoppedProxy;
  }
  const assertEngine = engine.verify;
  await assertRegistryCredentialsAvailable({
    projectRoot: project.projectRoot,
    composeFile: project.composeFile,
    targetServices: allServiceNames,
    envByService: preflightEnv.preflightEnvByService,
  });

  const interruptionCheck = await checkOneShotInterruption({
    project,
    composeProjectName,
    profiles,
    action: "restart",
    json,
    env: preflightEnv.env,
  });
  if (!interruptionCheck.proceed) {
    return 1;
  }
  reportLifecycleProgress({ service: null, phase: "stopping" });
  const nextLifecycleKey = resolveRestartTarget({
    baseProjectName,
    branch,
  }).lifecycleComposeProject;
  const readLaunch = (composeProject: string) =>
    readProjectRuntimeStateEntry({
      projectDir: project.projectDir,
      composeProject,
    });
  const assertUnchangedLaunch = await captureComposeLaunchCheck({
    projectDir: project.projectDir,
    branch,
    keys: [lifecycleComposeProject, nextLifecycleKey],
  });
  const assertRestartOwnership = () =>
    readOnCapturedDockerEngine(assertEngine, () =>
      assertDesktopComposeOwnership({
        expected: composeProjectName,
        project,
        composeProjectName,
        profiles,
        env: preflightEnv.env,
        action: "restart",
      })
    );
  await assertRestartOwnership();
  const downPhase = await runRestartDownPhase({
    project,
    cfg,
    projectName,
    composeProjectName,
    composeProjectLabel: composeProjectName,
    lifecycleComposeProject,
    profiles,
    branch,
    envForCompose: preflightEnv.lifecycleEnv,
    assertEngine,
    runAttachedHook: (run) =>
      runAttachedComposeHook({
        admission,
        run,
        onReadmission: async () => {
          await assertUnchangedLaunch();
          await assertRestartOwnership();
        },
      }),
    routeStdoutToStderr: json,
    preserveComposeRuntime: true,
  });
  const downCode = downPhase.code;
  if (downPhase.sharedHelperFailures) {
    if (json) {
      return emitLifecycleResult({
        result: errorResult({
          code: "E_LIFECYCLE_FAILED",
          message: sharedHelperReleaseFailureMessage(
            downPhase.sharedHelperFailures
          ),
          detail: {
            sharedHelpers: [...downPhase.sharedHelperFailures],
            phase: "down",
          },
        }),
        exitCode: 1,
      });
    }
    return 1;
  }
  if (downCode !== 0) {
    if (json) {
      if (downPhase.hookPhase) {
        const humanRequired = isHumanActionLifecycleExitCode(downCode);
        return emitLifecycleResult({
          result: errorResult({
            code: lifecycleHookErrorCode(downCode),
            message: humanRequired
              ? formatLifecycleHookErrorMessage({
                  fallbackMessage: `Restart down phase requires human action (exit ${downCode}).`,
                  failure: downPhase.hookFailure,
                })
              : `Restart down phase failed (exit ${downCode})`,
            detail: {
              ...buildLifecycleHookErrorDetail({
                exitCode: downCode,
                failure: downPhase.hookFailure,
                phase: "down",
              }),
              hookPhase: downPhase.hookPhase,
            },
          }),
          exitCode: downCode,
        });
      }
      return emitLifecycleResult({
        result: errorResult({
          code: "E_COMPOSE_FAILED",
          message: `Restart down phase failed (exit ${downCode})`,
          detail: { exitCode: downCode, phase: "down" },
        }),
        exitCode: downCode,
      });
    }
    return downCode;
  }

  reportLifecycleProgress({ service: null, phase: "stopped" });
  const effectiveProfiles = resolveEffectiveComposeProfiles({
    cliProfiles: profiles,
    composeEnv: preflightEnv.env,
  });
  let publishedLaunch: RuntimeLaunchPublication | undefined;
  let dispatched = false;
  const publicationSettled = Promise.withResolvers<void>();
  const onCreateDispatched = () => {
    dispatched = true;
  };
  const publishLaunch = async () => {
    publishedLaunch ??= await persistProjectRuntimeEnvSelection({
      projectDir: project.projectDir,
      composeProject: nextLifecycleKey,
      replaceComposeProject:
        lifecycleComposeProject === nextLifecycleKey
          ? undefined
          : lifecycleComposeProject,
      launchComposeBase: baseProjectName,
      launchBranch: branch,
      envProjectName: projectName,
      pinnedComposeBase: baseProjectName,
      envName: preflightEnv.effectiveEnvName,
      engine: captured,
      services: allServiceNames,
      envByService: preflightEnv.preflightEnvByService,
      composeProfiles: effectiveProfiles,
    });
  };
  const discardAbsentLaunch = async () => {
    if (!dispatched) {
      return;
    }
    await discardAbsentRuntimeLaunch({
      project,
      composeProject: composeProjectName,
      lifecycleComposeProject: nextLifecycleKey,
      env: preflightEnv.env,
      launchId: publishedLaunch?.launchId,
    });
  };
  const isCurrentLaunch = async () => {
    const record = await readLaunch(nextLifecycleKey);
    return (
      publishedLaunch !== undefined &&
      record?.launchId === publishedLaunch.launchId &&
      record.serviceMutationId === undefined
    );
  };

  const settlePublication = async () => {
    try {
      if (publishedLaunch && !dispatched) {
        await restoreUndispatchedRuntimeLaunch({
          ...publishedLaunch,
          projectDir: project.projectDir,
          composeProject: nextLifecycleKey,
        });
        publishedLaunch = undefined;
      }
    } finally {
      publicationSettled.resolve();
    }
  };
  const upOutcome = await runRestartUpPhase({
    expectComposeProject: compose.expected,
    budgets,
    project,
    cfg,
    baseProjectName,
    projectName,
    composeProjectName,
    lifecycleComposeProject: nextLifecycleKey,
    profiles,
    branch,
    envOverrides: preflightEnv,
    admission,
    assertUnchangedLaunch,
    isCurrentLaunch,
    assertEngine,
    publishLaunch,
    resources: createComposeResourceRecorder({
      project,
      projectName,
      composeProject: nextLifecycleKey,
      branch,
      env: preflightEnv.env,
      capture: engine.capture,
    }),
    onCreateDispatched,
    publicationSettled: publicationSettled.promise,
    settlePublication,
    discardAbsentLaunch,
    detach: true,
    routeStdoutToStderr: json,
  }).finally(settlePublication);

  const upCode = upOutcome.code;
  if (upCode !== 0) {
    if (upOutcome.phase === "lifecycle") {
      const humanRequired = isHumanActionLifecycleExitCode(upCode);
      const code = lifecycleHookErrorCode(upCode);
      const message = humanRequired
        ? formatLifecycleHookErrorMessage({
            fallbackMessage: `Restart lifecycle hook requires human action (exit ${upCode}).`,
            failure: upOutcome.hookFailure,
          })
        : `Restart lifecycle hook failed (exit ${upCode})`;
      if (!json) {
        if (humanRequired && upOutcome.hookFailure) {
          writeUpHookBlocker(
            upOutcome.hookPhase ?? "before",
            upCode,
            upOutcome.hookFailure.hookName,
            undefined,
            undefined,
            upOutcome.hookFailure
          );
        } else {
          logger.error({ message });
        }
        return upCode;
      }
      return emitLifecycleResult({
        result: errorResult({
          code,
          message,
          detail: {
            ...buildLifecycleHookErrorDetail({
              exitCode: upCode,
              failure: upOutcome.hookFailure,
              phase: "up",
            }),
            ...(upOutcome.hookPhase ? { hookPhase: upOutcome.hookPhase } : {}),
          },
        }),
        exitCode: upCode,
      });
    }
    const failure = composeStartupFailure({
      code: upCode,
      action: "Restart up phase",
      phase: upOutcome.composePhase ?? "start",
      budgets,
      inProgress: upOutcome.inProgress,
    });
    if (!json) {
      logger.error({ message: failure.message });
      return upCode;
    }
    return emitLifecycleResult({
      result: errorResult({
        code: failure.code,
        message: failure.message,
        detail: {
          ...composeStartupFailureDetail({ failure, exitCode: upCode }),
          phase: "up",
        },
      }),
      exitCode: upCode,
    });
  }

  const successfulCompletionServices = new Set(
    await discoverSuccessfulCompletionServices({
      composeFile: project.composeFile,
      activeProfiles: effectiveProfiles,
    })
  );
  const cleanupIncompleteStartup = async () => {
    // Some containers may still run: keep the helper holders for hack down.
    await stopLifecycleProcessesBestEffort({
      project,
      cfg,
      projectName,
      branch,
      composeProject: nextLifecycleKey,
      containers: "unconfirmed",
    });
    await discardAbsentLaunch();
  };
  const { states, startup } = await waitForComposeStartupState({
    successfulCompletionServices,
    deadlineMs: performance.now() + (upOutcome.observationBudgetMs ?? 0),
    read: () =>
      readOnCapturedDockerEngine(assertEngine, () =>
        readComposeServiceStates({
          project,
          composeProjectName,
          profiles,
          env: preflightEnv.env,
          strict: true,
        })
      ),
  }).catch(async (error: unknown) => {
    if (!(error instanceof DockerLaunchConnectionError)) {
      await cleanupIncompleteStartup();
    }
    throw error;
  });
  if (startupSnapshotIsIncomplete({ states, failed: startup.failed })) {
    await cleanupIncompleteStartup();
    const message = composeStartupIncompleteMessage({
      composeProject: composeProjectName,
      failed: startup.failed,
    });
    if (!json) {
      logger.error({ message });
      return 1;
    }
    return emitLifecycleResult({
      result: errorResult({
        code: "E_STARTUP_INCOMPLETE",
        message,
        detail: {
          running: startup.running,
          completed: startup.completed,
          failed: startup.failed,
          ...(states.length === 0
            ? { inspection: "no_services_reported" }
            : {}),
        },
      }),
      exitCode: 1,
    });
  }
  if (!json) {
    return 0;
  }
  return emitLifecycleResult({
    result: okResult({
      data: buildLifecycleJsonData({
        action: "restart",
        project: baseProjectName,
        branch,
        composeProject: composeProjectName,
        started: startup.running,
        completed: startup.completed,
        interruption: interruptionCheck.interruption,
        durationMs: Date.now() - (startedAtMs ?? Date.now()),
      }),
    }),
    exitCode: 0,
  });
}

/**
 * The overlay a command against a running instance uses: an explicit
 * `--env`, else the instance's recorded running selection (base included),
 * else `undefined` so the configured default applies. See
 * {@link selectEnvForRunningInstance}.
 */
export async function resolveStoredRuntimeEnvName(opts: {
  readonly requestedEnvName: string | null | undefined;
  readonly projectDir: string;
  readonly composeProject: string;
}): Promise<string | null | undefined> {
  if (opts.requestedEnvName !== undefined) {
    return opts.requestedEnvName;
  }

  const state = await readProjectRuntimeStateEntry({
    projectDir: opts.projectDir,
    composeProject: opts.composeProject,
  });
  return selectEnvForRunningInstance({
    requestedEnvName: undefined,
    running: state,
  });
}

export function resolveRestartTarget(opts: {
  readonly baseProjectName: string;
  readonly branch: string | null;
}): {
  readonly composeProjectName: string | null;
  readonly lifecycleComposeProject: string;
} {
  return {
    composeProjectName: opts.branch
      ? `${opts.baseProjectName}--${opts.branch}`
      : null,
    lifecycleComposeProject: resolveLifecycleComposeProjectName({
      projectName: isComposeProjectName(opts.baseProjectName)
        ? opts.baseProjectName
        : sanitizeProjectSlug(opts.baseProjectName),
      branch: opts.branch,
    }),
  };
}

/**
 * Record the env selection of a full-stack up/restart together with fresh,
 * value-free digests of the env set delivered to each prepared service, so
 * `hack exec` can warn when the resolved env later changes.
 *
 * Compose profiles accumulate while the entry exists: a full up with fewer
 * profiles does not stop the services of the others, so `down` must still
 * enable them. A complete `down` removes the entry, which clears them.
 */
async function persistProjectRuntimeEnvSelection(opts: {
  readonly projectDir: string;
  readonly composeProject: string;
  readonly launchComposeBase: string;
  readonly launchBranch: string | null;
  readonly envProjectName: string;
  readonly replaceComposeProject?: string;
  readonly pinnedComposeBase?: string;
  readonly envName: string | null;
  readonly engine: CapturedDockerEngine;
  readonly services: readonly string[];
  readonly envByService: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
  /** Profiles Compose activated, so `down` can enable them (HACK-2340). */
  readonly composeProfiles: readonly string[];
}): Promise<RuntimeLaunchPublication> {
  const { launchId, settings, daemon } = opts.engine;
  const previous = await stageProjectRuntimeLaunch({
    projectDir: opts.projectDir,
    composeProject: opts.composeProject,
    replaceComposeProject: opts.replaceComposeProject,
    buildEntry: (displaced) => ({
      composeProject: opts.composeProject,
      launchId,
      dockerEngineSelection: settings,
      ...(daemon.kind === "verified"
        ? {
            dockerDaemonIdentity: dockerDaemonIdentityFingerprint(
              daemon.id,
              launchId
            ),
          }
        : { dockerDaemonIdentityState: "unsupported" }),
      launchComposeBase: opts.launchComposeBase,
      launchBranch: opts.launchBranch,
      envProjectName: opts.envProjectName,
      ...(opts.pinnedComposeBase
        ? { pinnedComposeBase: opts.pinnedComposeBase }
        : {}),
      envName: opts.envName,
      updatedAt: new Date().toISOString(),
      envFingerprint: withComposeServiceEnvFingerprints({
        existing: undefined,
        services: opts.services,
        envByService: opts.envByService,
      }),
      composeProfiles: unionProfiles([
        ...(displaced?.composeProfiles ?? []),
        ...opts.composeProfiles,
      ]),
    }),
  });
  return { launchId, previous };
}

type RuntimeLaunchPublication = {
  readonly launchId: string;
  readonly previous: readonly ProjectRuntimeStateEntry[];
};

export async function assertSavedDockerEngine(opts: {
  readonly projectDir: string;
  readonly lifecycleComposeProject: string;
  readonly env: Readonly<Record<string, string>>;
  readonly executeDocker?: typeof exec;
}): Promise<void> {
  const record = await readProjectRuntimeStateEntry({
    projectDir: opts.projectDir,
    composeProject: opts.lifecycleComposeProject,
  });
  await assertDockerLaunchEngine({ ...opts, record });
}

async function assertDockerLaunchEngine(opts: {
  readonly record: ProjectRuntimeStateEntry | null;
  readonly projectDir: string;
  readonly env: Readonly<Record<string, string>>;
  readonly settingsOnly?: boolean;
  readonly captureIdentity?: boolean;
  readonly executeDocker?: typeof exec;
}): Promise<AdmittedDockerDaemon | undefined> {
  const { record } = opts;
  if (
    record?.dockerEngineSelection &&
    record.launchId &&
    record.dockerEngineSelection !==
      (await dockerEngineSelectionFingerprint({
        env: opts.env,
        cwd: opts.projectDir,
        launchId: record.launchId,
      }))
  ) {
    throw new CliUsageError(
      "This copy was started with different Docker connection settings. Restore those settings before changing the running copy."
    );
  }
  if (opts.settingsOnly) {
    return undefined;
  }
  if (record?.dockerDaemonIdentityState === "unverified") {
    throw new CliUsageError(
      "The Docker daemon could not be verified when this copy started."
    );
  }
  if (!(opts.captureIdentity || record?.dockerDaemonIdentity)) {
    return undefined;
  }
  const selection = {
    cwd: opts.projectDir,
    env: opts.env,
    executeDocker: opts.executeDocker,
  };
  const daemon = await checkDockerLaunchIdentity(
    selection,
    record?.dockerDaemonIdentity && record.launchId
      ? { fingerprint: record.dockerDaemonIdentity, launchId: record.launchId }
      : undefined
  );
  if (daemon.kind === "refused") {
    throw new CliUsageError(daemon.message);
  }
  return daemon;
}

type CapturedDockerEngine = {
  readonly launchId: string;
  readonly settings: string;
  readonly daemon: AdmittedDockerDaemon;
};

class DockerLaunchConnectionError extends HackCliError {
  constructor(message: string) {
    super({ code: "E_DOCKER_UNAVAILABLE", message });
  }
}

async function readOnCapturedDockerEngine<T>(
  verify: () => Promise<void>,
  read: () => Promise<T>
): Promise<T> {
  await verify();
  try {
    return await read();
  } finally {
    await verify();
  }
}

/** Observe the engine once before effects, then compare rather than rebinding it. */
function createDockerLaunchGuard(opts: {
  readonly record: ProjectRuntimeStateEntry | null;
  readonly projectDir: string;
  readonly env: Readonly<Record<string, string>>;
}): {
  readonly capture: () => Promise<CapturedDockerEngine>;
  readonly verify: () => Promise<void>;
} {
  const selection = {
    cwd: opts.projectDir,
    env: opts.env,
    launchId: crypto.randomUUID(),
  };
  let captured: CapturedDockerEngine | undefined;
  const assertSettings = async (settings: string) => {
    if ((await dockerEngineSelectionFingerprint(selection)) !== settings) {
      throw new DockerLaunchConnectionError(
        "The runtime now has different Docker connection settings. Restore the connection and retry."
      );
    }
  };
  const verify = async () => {
    if (!captured) {
      throw new DockerLaunchConnectionError(
        "The Docker daemon has not been verified for this operation."
      );
    }
    await assertSettings(captured.settings);
    if (captured.daemon.kind === "verified") {
      const daemon = await checkDockerLaunchIdentity(selection, {
        fingerprint: dockerDaemonIdentityFingerprint(
          captured.daemon.id,
          captured.launchId
        ),
        launchId: captured.launchId,
      });
      if (daemon.kind === "refused") {
        throw new DockerLaunchConnectionError(daemon.message);
      }
      await assertSettings(captured.settings);
    }
  };
  const capture = async () => {
    if (captured) {
      await verify();
      return captured;
    }
    const settings = await dockerEngineSelectionFingerprint(selection);
    const daemon = await assertDockerLaunchEngine({
      ...opts,
      captureIdentity: true,
    });
    if (!daemon) {
      throw new CliUsageError(
        "Could not verify the Docker daemon before starting this copy. Check Docker and retry."
      );
    }
    await assertSettings(settings);
    captured = { launchId: selection.launchId, settings, daemon };
    return captured;
  };
  return { capture, verify };
}

/** A failed launch remains selectable until all runtime owners are absent. */
async function discardAbsentRuntimeLaunch(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeProject: string;
  readonly lifecycleComposeProject: string;
  readonly env: Readonly<Record<string, string>>;
  readonly launchId: string | undefined;
}): Promise<void> {
  const { project, composeProject, lifecycleComposeProject, env, launchId } =
    opts;
  if (!launchId) {
    return;
  }
  const assertEngine = () =>
    assertSavedDockerEngine({
      projectDir: project.projectDir,
      lifecycleComposeProject,
      env,
    });
  const currentEngine = () =>
    assertEngine().then(
      () => true,
      () => false
    );
  if (!(await currentEngine())) {
    return;
  }
  const absent = await Promise.all([
    listInstanceContainers({
      project,
      composeProjectName: composeProject,
      profiles: ["*"],
      env,
    }),
    listInstanceNetworks({
      composeProject,
      env,
      cwd: dirname(project.composeFile),
    }),
    readLifecycleState(project),
  ])
    .then(
      ([containers, networks, owners]) =>
        containers.ok &&
        containers.containers.length === 0 &&
        networks.ok &&
        networks.networks.length === 0 &&
        !owners.some(
          (entry) => entry.composeProject === lifecycleComposeProject
        )
    )
    .catch(() => false);
  if (absent && (await currentEngine())) {
    await removeProjectRuntimeStateEntry({
      projectDir: project.projectDir,
      composeProject: lifecycleComposeProject,
      launchId,
    });
  }
}

/** Bound on one docker ps/rm call while finishing a stop. */
const INSTANCE_STOP_DOCKER_TIMEOUT_MS = 15_000;
/**
 * Bound on `docker stop` of leftovers. Each container keeps its own
 * `stop_grace_period` (Compose stores it as the container's stop timeout),
 * so this only caps a daemon that never answers.
 */
const INSTANCE_STOP_GRACE_CAP_MS = 10 * 60_000;

/**
 * The profiles a stop of the instance enables (HACK-2340): every profile it
 * may have started. Compose itself receives the env `down` resolved for its
 * hooks from the instance's recorded selection (the host-target global
 * env). That is close to, but not exactly, the env `up` gave Compose; the
 * recorded profiles and the leftover stop below do not depend on it.
 */
async function resolveInstanceStopSelection(opts: {
  readonly projectDir: string;
  readonly lifecycleComposeProject: string;
  readonly cliProfiles: readonly string[];
  readonly composeEnv: Readonly<Record<string, string>>;
}): Promise<{ readonly profiles: string[] }> {
  const recorded = await readProjectRuntimeStateEntry({
    projectDir: opts.projectDir,
    composeProject: opts.lifecycleComposeProject,
  });
  return {
    profiles: resolveInstanceStopProfiles({
      recorded: recorded?.composeProfiles,
      cliProfiles: opts.cliProfiles,
      currentProfiles: resolveEffectiveComposeProfiles({
        cliProfiles: [],
        composeEnv: opts.composeEnv,
      }),
    }),
  };
}

/**
 * Every container labelled with the instance's Compose project, any state,
 * with service and working dir, from `docker compose ps --all` (Compose
 * resolves the project name and lists profiled and orphaned containers
 * too). A failed or unreadable read is unknown, never empty.
 */
async function listInstanceContainers(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeProjectName: string | null;
  readonly profiles: readonly string[];
  readonly env: Readonly<Record<string, string>>;
  readonly composeFiles?: readonly string[];
}): Promise<InstanceContainerListing> {
  const res = await composeRuntimeBackend.psJson({
    composeFiles: opts.composeFiles ?? [opts.project.composeFile],
    composeProject: opts.composeProjectName,
    profiles: opts.profiles,
    cwd: dirname(opts.project.composeFile),
    all: true,
    noTrunc: true,
    env: opts.env,
  });
  if (res.exitCode !== 0) {
    return {
      ok: false,
      reason:
        res.exitCode === 124
          ? "docker compose ps timed out"
          : `docker compose ps failed (exit ${res.exitCode})`,
    };
  }
  return parseComposePsInstanceContainers(res.stdout);
}

/** Docker networks labelled with this Compose project; failed/timed-out read is unknown. */
async function listInstanceNetworks(opts: {
  readonly composeProject: string;
  readonly env: Readonly<Record<string, string>>;
  readonly cwd?: string;
  readonly executeDocker?: typeof exec;
}): Promise<InstanceNetworkListing> {
  const res = await (opts.executeDocker ?? exec)(
    [
      "docker",
      "network",
      "ls",
      "--filter",
      `label=com.docker.compose.project=${opts.composeProject}`,
      "--format",
      "{{.Name}}",
    ],
    {
      stdin: "ignore",
      ...dockerHelperRunEnvironment(opts.env),
      cwd: opts.cwd,
      timeoutMs: INSTANCE_STOP_DOCKER_TIMEOUT_MS,
    }
  ).catch(() => null);
  if (res === null || res.exitCode !== 0) {
    const reason =
      res?.exitCode === 124
        ? "docker network ls timed out"
        : `docker network ls failed${res ? ` (exit ${res.exitCode})` : ""}`;
    return { ok: false, reason };
  }
  return {
    ok: true,
    networks: res.stdout
      .split("\n")
      .map((line) => line.trim())
      .filter(Boolean),
  };
}

/**
 * After `docker compose down`: stop and remove the containers of the
 * instance that this checkout owns and Compose left behind (a profile the
 * down did not enable, an orphan), run down once more so the network goes
 * too, and carry its outcome together with what was observed. Containers of
 * another checkout are never stopped; while they run, the down is incomplete.
 */
async function finishInstanceStop(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly composeProjectName: string | null;
  readonly composeProjectLabel: string;
  readonly profiles: readonly string[];
  readonly env: Readonly<Record<string, string>>;
  readonly routeStdoutToStderr: boolean;
  readonly timeoutSeconds?: number;
}): Promise<
  | { readonly ok: true; readonly observation: DownObservation }
  | ({ readonly ok: false } & ComposeDownRetryFailure)
> {
  const leftovers = await listInstanceContainers(opts);
  if (leftovers.ok) {
    const owned = selectOwnedInstanceContainers({
      containers: leftovers.containers,
      projectDir: opts.project.projectDir,
    });
    if (owned.length > 0) {
      const ids = owned.map((container) => container.id);
      // The same env Compose ran with, so a managed DOCKER_HOST or
      // DOCKER_CONTEXT targets the same daemon.
      const stopCmd =
        opts.timeoutSeconds === undefined
          ? ["docker", "stop", ...ids]
          : ["docker", "stop", "-t", String(opts.timeoutSeconds), ...ids];
      await exec(stopCmd, {
        stdin: "ignore",
        env: { ...opts.env },
        timeoutMs: Math.max(
          INSTANCE_STOP_GRACE_CAP_MS,
          resolveComposeDownCapMs({
            timeoutSeconds: opts.timeoutSeconds,
            runningServiceCount: countDistinctRunningServices(
              owned.map((container) => container.service || container.id)
            ),
          })
        ),
      });
      await exec(["docker", "rm", ...ids], {
        stdin: "ignore",
        env: { ...opts.env },
        timeoutMs: INSTANCE_STOP_DOCKER_TIMEOUT_MS,
      });
      const retryCapMs = resolveComposeDownCapMs({
        timeoutSeconds: opts.timeoutSeconds,
      });
      let retryTimedOut = false;
      const retryExitCode = await composeRuntimeBackend.down({
        composeFiles: [opts.project.composeFile],
        composeProject: opts.composeProjectName,
        profiles: opts.profiles,
        cwd: dirname(opts.project.composeFile),
        env: opts.env,
        routeStdoutToStderr: opts.routeStdoutToStderr,
        timeoutSeconds: opts.timeoutSeconds,
        capMs: retryCapMs,
        onOutcome: (outcome) => {
          retryTimedOut = outcome.timedOut;
        },
      });
      const [listing, networks] = await Promise.all([
        listInstanceContainers(opts),
        listInstanceNetworks({
          composeProject: opts.composeProjectLabel,
          env: opts.env,
        }),
      ]);
      if (retryExitCode !== 0) {
        return {
          ok: false,
          ...buildComposeDownRetryFailure({
            exitCode: retryExitCode,
            timedOut: retryTimedOut,
            capMs: retryCapMs,
            listing,
            networks,
            projectDir: opts.project.projectDir,
          }),
        };
      }
      return {
        ok: true,
        observation: classifyDownObservation({
          listing,
          networks,
          projectDir: opts.project.projectDir,
        }),
      };
    }
  }
  return {
    ok: true,
    observation: classifyDownObservation({
      listing: await listInstanceContainers(opts),
      projectDir: opts.project.projectDir,
    }),
  };
}

async function maybeManageProjectLogsAfterDown(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string | null;
}): Promise<void> {
  const cfg = await readProjectConfig(opts.project);
  if (cfg.parseError) {
    const configPath = cfg.configPath ?? opts.project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${cfg.parseError}`,
    });
  }
  const baseName = await resolveComposeProjectName({
    project: opts.project,
    cfg,
  });
  const projectName = opts.branch ? `${baseName}--${opts.branch}` : baseName;
  const logsCfg = cfg.logs;

  if (!logsCfg) {
    return;
  }

  const baseUrl = lokiBaseUrl();
  const lokiReachable = await canReachLoki({ baseUrl });
  if (!lokiReachable) {
    return;
  }

  const selector = buildLogSelector({
    project: projectName.length > 0 ? projectName : null,
    services: [],
  });
  const now = Date.now();

  const lookbackMs = 30 * 24 * 60 * 60 * 1000; // 30d (covers the default global retention)
  const lookbackStart = new Date(now - lookbackMs);

  if (logsCfg.clearOnDown) {
    logger.step({ message: "Clearing Loki logs for this project…" });
    const res = await requestLokiDelete({
      baseUrl,
      query: selector,
      start: lookbackStart,
    });
    if (!res.ok) {
      logger.warn({ message: res.message });
      return;
    }
    logger.success({
      message:
        "Requested Loki log deletion (may take time due to cancellation window)",
    });
    return;
  }

  const retentionRaw = logsCfg.retentionPeriod;
  if (!retentionRaw) {
    return;
  }

  const retentionMs = parseDurationMs(retentionRaw);
  if (!retentionMs) {
    const configPath = cfg.configPath ?? opts.project.configFile;
    logger.warn({
      message: `Invalid logs.retention_period in ${configPath}: "${retentionRaw}" (expected e.g. "24h", "7d")`,
    });
    return;
  }

  const pruneEndMs = now - retentionMs;
  if (pruneEndMs <= lookbackStart.getTime()) {
    return;
  }

  logger.step({
    message: `Pruning Loki logs older than ${retentionRaw} for this project…`,
  });
  const res = await requestLokiDelete({
    baseUrl,
    query: selector,
    start: lookbackStart,
    end: new Date(pruneEndMs),
  });
  if (!res.ok) {
    logger.warn({ message: res.message });
    return;
  }

  logger.success({
    message:
      "Requested Loki log prune (may take time due to cancellation window)",
  });
}

async function handlePs(input: {
  readonly ctx: CliContext;
  readonly args: PsArgs;
}): Promise<number> {
  return await withNativeCommandTimings({
    command: "ps",
    timings: input.args.options.timings,
    timingsFile: input.args.options.timingsFile,
    run: () => handlePsSelected(input),
  });
}

async function handlePsSelected({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: PsArgs;
}): Promise<number> {
  if (args.options.copies) {
    if (
      args.options.branch !== undefined ||
      args.options.profile !== undefined ||
      args.options.wide
    ) {
      throw new CliUsageError(
        "--copies cannot be combined with --branch, --profile or --wide."
      );
    }
    return await runProjectCopies({
      cwd: ctx.cwd,
      path: args.options.path,
      project: args.options.project,
      json: args.options.json === true,
      legacyContext: () =>
        resolveProjectForArgs({
          ctx,
          pathOpt: args.options.path,
          projectOpt: args.options.project,
          touchRegistration: false,
        }),
      addresses: async (project, branch, native, direct) =>
        readProjectServiceAddresses({
          project,
          cfg: await readProjectConfig(project),
          branch,
          native,
          direct,
        }),
    });
  }
  const authored = await tryNativeComposeCommand({
    cwd: ctx.cwd,
    path: args.options.path,
    project: args.options.project,
    operation: "ps",
    instance: args.options.branch,
    profiles:
      args.options.profile === undefined
        ? undefined
        : parseCsvList(args.options.profile),
    json: args.options.json,
    psWide: args.options.wide === true,
  });
  if (authored !== null) {
    return authored;
  }
  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const json = args.options.json === true;
  const cfg = await readProjectConfig(project);
  const native = resolveNativeRuntimeSelection();
  if (
    args.options.branch === undefined &&
    process.env.HACK_AUTOSTART_LOGIN !== "1"
  ) {
    const resolved = await resolveEffectiveBranch({
      explicitBranch: null,
      projectRoot: project.projectRoot,
      autoBranchEnabled: resolveWorktreeAutoBranch(cfg),
    });
    if (resolved.source === "detached-worktree") {
      const readAddresses = async (
        branch: string | null,
        target?: {
          readonly project: typeof project;
          readonly cfg?: typeof cfg;
        },
        direct?: DirectPsObservation
      ) => {
        const targetProject = target?.project ?? project;
        const targetCfg =
          target?.cfg ??
          (target?.project && target.project.projectDir !== project.projectDir
            ? await readProjectConfig(target.project).catch(() => cfg)
            : cfg);
        return await readProjectServiceAddresses({
          project: targetProject,
          cfg: targetCfg,
          branch,
          native: native !== null,
          direct,
        }).catch(() => new Map<string, readonly string[]>());
      };
      if (native) {
        if (args.options.profile) {
          throw new CliUsageError(
            "Native ps does not support profile filtering."
          );
        }
        return await runDetachedWorktreeNativeStatus({
          project,
          native,
          baseProjectName: cfg.name ?? basename(project.projectRoot),
          json,
          wide: args.options.wide === true,
          readAddresses,
        });
      }
      const profiles = parseCsvList(args.options.profile);
      if (cfg.parseError) {
        const configPath = cfg.configPath ?? project.configFile;
        logger.warn({
          message: `Failed to parse ${configPath}: ${cfg.parseError}`,
        });
      }
      const baseProjectName = await resolveComposeProjectName({ project, cfg });
      return await runDetachedWorktreeComposePs({
        project,
        cfg,
        baseProjectName,
        profiles,
        wide: args.options.wide === true,
        json,
        readAddresses,
      });
    }
  }
  const branch = await resolveEffectiveBranchForCommand({
    project,
    branchOption: args.options.branch,
    noticeToStderr: json,
  });
  let addressUnavailable = false;
  const readAddresses = (direct?: DirectPsObservation) =>
    json
      ? new Map<string, readonly string[]>()
      : readProjectServiceAddresses({
          project,
          cfg,
          branch,
          native: native !== null,
          direct,
        }).catch((error: unknown) => {
          if (
            !(
              native &&
              error instanceof HackCliError &&
              (error.code === "E_CONFIG_INVALID" ||
                error.code === "E_PERMISSION")
            )
          ) {
            throw error;
          }
          addressUnavailable = true;
          return new Map<string, readonly string[]>();
        });
  if (native) {
    if (args.options.profile) {
      throw new CliUsageError("Native ps does not support profile filtering.");
    }
    const { result, direct } = await observeNativeProjectPs({
      runtime: native,
      scope: {
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        nativeHome: native.home,
        branch,
      },
      // Each service's goal, so a warming service shows as `warming`.
      includeReadiness: true,
    });
    const imageTags =
      json || args.options.wide
        ? await nativeImageTagStatuses({
            runtime: native,
            projectRoot: project.projectRoot,
            composeFile: project.composeFile,
          })
        : [];
    const nativeRunningServices = [
      ...new Set(
        result.items.flatMap((item) =>
          item.state === "running" ? [item.service] : []
        )
      ),
    ];
    const nativeEnvFreshness =
      result.run && nativeRunningServices.length > 0
        ? await inspectNativeInstanceEnvFreshness({
            projectRoot: project.projectRoot,
            projectDir: project.projectDir,
            composeFile: project.composeFile,
            owner: "image",
            branch,
            run: result.run,
            projectName: cfg.name,
            commandPath: args.options.path ?? null,
            commandProject: args.options.project ?? null,
            runningServices: nativeRunningServices,
          }).catch(() => null)
        : null;
    await displayNativePs(
      {
        ...result,
        ...(imageTags.length ? { imageTags } : {}),
        ...(nativeEnvFreshness
          ? { env: serializePsEnvFreshness(nativeEnvFreshness) }
          : {}),
      },
      json,
      {
        addresses: await readAddresses(direct),
        wide: args.options.wide,
        envFreshness: nativeEnvFreshness,
        recoveryCommand: scopedHackCommand("down", {
          path: args.options.path,
          project: args.options.project,
          branch: branch ?? undefined,
        }),
      }
    );
    if (addressUnavailable) {
      createTextOutput().line(
        "native https settings invalid · addresses unavailable",
        "faint"
      );
    }
    return 0;
  }
  const profiles = parseCsvList(args.options.profile);

  if (cfg.parseError) {
    const configPath = cfg.configPath ?? project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${cfg.parseError}`,
    });
  }

  const baseProjectName = await resolveComposeProjectName({ project, cfg });
  const composeProjectName = branch ? `${baseProjectName}--${branch}` : null;

  const cwd = dirname(project.composeFile);

  // Read Compose directly: the daemon cache omits state and exit codes and can
  // lag behind a failed startup. Both formats must observe the same containers.
  // A failed or unparsable read throws a coded error with the engine's cause
  // (envelope under --json, one line otherwise); see compose-ps-result.ts.
  const read = await readComposePs({
    run: () =>
      composeRuntimeBackend.psJson({
        composeFiles: [project.composeFile],
        composeProject: composeProjectName,
        profiles,
        cwd,
        all: true,
      }),
  });
  if (!read.ok) {
    if (!json && read.error.code === "E_DOCKER_UNAVAILABLE") {
      process.stderr.write("E_DOCKER_UNAVAILABLE: docker engine unavailable\n");
      return 1;
    }
    if (!json && read.error.code === "E_PERMISSION") {
      process.stderr.write(
        "E_PERMISSION: access denied while reading compose status\n"
      );
      return 1;
    }
    if (!json && composePsTextFallbackAllowed(read.error)) {
      process.stderr.write(
        `${read.error.code}: docker compose did not return a formatted service list\n`
      );
      return 1;
    }
    throw read.error;
  }
  const entries = read.entries;
  // A Created service whose one-shot dependency is still running starts only
  // when it completes and a Compose client waits for it (HACK-2310).
  const psInterpolationEnv = await readComposeInterpolationEnv({
    composeFiles: [project.composeFile],
    env: process.env,
  });
  const waiting = waitingDependents({
    graph: await readComposeOneShotGraph([project.composeFile], {
      activeProfiles: effectiveComposeProfiles({
        cliProfiles: profiles,
        env: psInterpolationEnv,
      }),
      interpolationEnv: psInterpolationEnv,
      presentServices: new Set(
        entries.flatMap((entry) =>
          typeof entry.Service === "string" ? [entry.Service] : []
        )
      ),
    }),
    entries,
  });
  const remotes = projectRemoteStatuses(
    cfg.prerequisites?.config?.selected,
    await observedRemoteChoices(project, cfg, composeProjectName, entries)
  );
  const runningServices = [
    ...new Set(
      entries.flatMap((entry) =>
        typeof entry.Service === "string" &&
        typeof entry.State === "string" &&
        entry.State.toLowerCase() === "running"
          ? [entry.Service]
          : []
      )
    ),
  ];
  const envFreshness = await inspectComposeInstanceEnvFreshness({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    composeFile: project.composeFile,
    composeProject: composeProjectName ?? baseProjectName,
    branch,
    projectName: cfg.name ?? baseProjectName,
    commandPath: args.options.path ?? null,
    commandProject: args.options.project ?? null,
    runningServices,
  }).catch(() => null);
  if (json) {
    const payload = {
      project: baseProjectName,
      branch,
      composeProject: composeProjectName ?? baseProjectName,
      items: await annotateEmulatedPsItems({ items: entries }),
      waiting,
      ...(remotes.length > 0 ? { remotes } : {}),
      ...(envFreshness ? { env: serializePsEnvFreshness(envFreshness) } : {}),
    };
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
    return 0;
  }
  displayComposePs({
    entries,
    addresses: await readAddresses(),
    waiting,
    remotes,
    wide: args.options.wide === true,
  });
  if (envFreshness?.stale && envFreshness.applyCommand) {
    createTextOutput().hint({
      text: `${formatStaleEnvSummary(envFreshness)}. apply with:`,
      command: envFreshness.applyCommand,
    });
  }
  return 0;
}

type ProjectRouteOptions = {
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly native: boolean;
};

async function readProjectServiceAddresses(
  opts: ProjectRouteOptions & { readonly direct?: DirectPsObservation }
): Promise<ReadonlyMap<string, readonly string[]>> {
  const routes = await readProjectServiceRoutes(opts);
  return routes.observed ? routes.observed(opts.direct) : routes.addresses;
}

async function readProjectServiceRoutes(opts: ProjectRouteOptions) {
  const { project, cfg, branch } = opts;
  const devHost = await readProjectDevHost(project);
  const aliasHost = devHost ? resolveBranchAliasHost({ devHost, cfg }) : null;
  const composeYaml = await Bun.file(project.composeFile)
    .text()
    .catch(() => "");
  const input = {
    composeYaml,
    branch,
    baseHosts: devHost
      ? resolveProjectRouteBaseHosts({ devHost, aliasHost })
      : [],
  };
  if (!opts.native) {
    return {
      composeYaml,
      addresses: composeServiceAddresses(input),
      observed: undefined,
    };
  }
  const routes = await nativeServiceRoutes({
    ...input,
    projectName: await resolveComposeProjectName({ project, cfg }),
    projectRoot: project.projectRoot,
  });
  return { composeYaml, ...routes };
}

/**
 * Compose runs need the Compose operation; a native one-off instead carries its
 * `--env`/`--profile` request. Omitted options inherit the running selection;
 * an empty value was already refused by {@link refuseEmptyNativeRunSelection};
 * given options must match it exactly, which the native backend checks before
 * any runtime request (no implicit restart).
 */
function runBackendSelection(
  native: boolean,
  args: RunArgs
): NativeRunSelection | undefined {
  if (!native) {
    requireComposeOperationAvailable("run");
    return;
  }
  return {
    envName: resolveRequestedEnvName({ envOption: args.options.env }),
    profiles:
      args.options.profile === undefined
        ? undefined
        : parseCsvList(args.options.profile),
  };
}

/**
 * On the native backend an empty `--env` or `--profile` is a usage error before
 * any dispatch, so authored, adopted and legacy projects all refuse it with the
 * same E_USAGE line, not the authored path's broader
 * E_NATIVE_PROJECT_UNSUPPORTED. The Compose backend keeps its meaning: there
 * an empty `--env` selects the base layers.
 */
function refuseEmptyNativeRunSelection(args: RunArgs): void {
  if (activeRuntimeEngine().engine !== "native") {
    return;
  }
  requireNonEmptyNativeRunOptions({
    env: args.options.env,
    profile: args.options.profile,
  });
}

async function handleRun({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: RunArgs;
}): Promise<number> {
  refuseEmptyNativeRunSelection(args);
  const background = parseBackgroundRequest(args.options);
  const authored = await startNativeBackgroundIfRequested({
    ctx,
    args,
    background,
    operation: "run",
    otherwise: () =>
      tryNativeComposeCommand({
        cwd: ctx.cwd,
        path: args.options.path,
        project: args.options.project,
        operation: "run",
        instance: args.options.branch,
        profiles: optionalCsvList(args.options.profile),
        overlay: args.options.env,
        service: args.positionals.service,
        command: args.positionals.cmd,
        workdir: args.options.workdir,
      }),
  });
  if (authored !== null) {
    return authored;
  }
  const native = resolveNativeRuntimeSelection();
  const selection = runBackendSelection(Boolean(native), args);
  const selected = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const project = native ? selected : await pinComposeCheckout(selected);
  const branch = await resolveEffectiveBranchForCommand({
    project,
    branchOption: args.options.branch,
    // run/exec pass the target command's stdout through; keep the worktree
    // notice on stderr so it never corrupts captured output.
    noticeToStderr: true,
  });
  if (native) {
    const result = await nativeProjectOneOff({
      runtime: native,
      scope: {
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        nativeHome: native.home,
        branch,
      },
      service: args.positionals.service ?? "",
      argv: args.positionals.cmd,
      workdir: args.options.workdir,
      composeFile: project.composeFile,
      selection,
    });
    process.stdout.write(result.stdout);
    process.stderr.write(result.stderr);
    if (result.truncated) {
      process.stderr.write(
        nativeCommandTruncatedMessage({
          operation: "run",
        })
      );
    }
    return result.exitCode;
  }
  await recordBranchUsageIfNeeded({ project, branch });
  const service = (args.positionals.service ?? "").trim();
  if (service.length === 0) {
    throw new CliUsageError("Missing required argument: service");
  }

  const workdir = (args.options.workdir ?? "").trim();
  const profiles = parseCsvList(args.options.profile);
  const cmdArgs = args.positionals.cmd;

  const cfg = await readProjectConfig(project);
  refuseRemoteStart(cfg.prerequisites?.config?.selected, "hack run");
  if (
    !(await enforceProjectPrerequisites(
      cfg.prerequisites,
      background?.json === true,
      project.projectRoot,
      { composeFile: project.composeFile, services: [service] }
    ))
  ) {
    return 1;
  }
  const configRefusal = reviewRunConfig({ cfg, project });
  if (configRefusal !== null) {
    return configRefusal;
  }

  const compose = await resolveComposeCommandTarget({
    project,
    cfg,
    branch,
    options: args.options,
  });
  const {
    base: baseProjectName,
    composeProjectName: selectedName,
    lifecycle,
    envName,
  } = compose;
  // Before any generated Compose file is written.
  await prepareProjectReferenceDelivery({
    command: "run",
    project,
    cfg,
    envName,
  });
  // One-offs without a saved base launch retain Compose's default selection.
  const composeProjectName =
    branch || compose.selected?.hasSavedLaunch ? selectedName : null;
  const devHost = await resolveRuntimeDevHost({ project, branch });
  const aliasHost = resolveBranchAliasHost({ devHost, cfg });
  const internalOverride = await resolveInternalComposeOverride({
    project,
    cfg,
    branch,
    devHost,
    aliasHost,
    // A background run cannot retry, so it reads Docker once up front.
    addresses: runAddressMode(background),
  });
  const composeFiles = branch
    ? await resolveBranchComposeFiles({ project, branch, devHost, aliasHost })
    : [project.composeFile];
  const composeFilesWithInternal = internalOverride
    ? [...composeFiles, internalOverride]
    : composeFiles;
  // Use the running instance's overlay so this one-off can reuse its dependencies.
  const { projectName, lifecycleComposeProject } = lifecycle;
  const dependencyCache = await resolveDependencyCacheOverride({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    projectName,
    composeFile: project.composeFile,
  });
  reportDependencyCacheFallback(dependencyCache);
  const composeFilesWithRuntimeOverrides = await withProjectLocalDirectories({
    project,
    composeFiles: dependencyCache.overridePath
      ? [...composeFilesWithInternal, dependencyCache.overridePath]
      : composeFilesWithInternal,
  });
  const runtimeMetadataOverride = await resolveRuntimeHostMetadataOverride({
    project,
    composeFiles: composeFilesWithRuntimeOverrides,
    branch,
    devHost,
    aliasHost,
    composeProject: composeProjectName ?? baseProjectName,
  });

  const cacheBootstrapServices = await resolveDependencyCacheBootstrapServices({
    composeFile: project.composeFile,
    cache: dependencyCache,
    targetServices: [service],
  });
  const preparedServices = [...new Set([service, ...cacheBootstrapServices])];
  const allServiceNames = await readComposeServiceNames(project.composeFile);
  const envOverrides = await resolveComposeEnvOverrides({
    project,
    projectName,
    targetServices: preparedServices,
    allServiceNames,
    envName,
  });
  const composeFilesWithEnv = [
    ...composeFilesWithRuntimeOverrides,
    ...(runtimeMetadataOverride ? [runtimeMetadataOverride] : []),
    ...envOverrides.composeFiles,
  ];
  await assertRegistryCredentialsAvailable({
    projectRoot: project.projectRoot,
    composeFile: project.composeFile,
    targetServices: preparedServices,
    envByService: envOverrides.preflightEnvByService,
  });
  refuseDetachedCacheBootstrap({
    background,
    services: cacheBootstrapServices,
  });
  const bootstrapCode = await bootstrapDependencyCaches({
    services: cacheBootstrapServices,
    composeFiles: composeFilesWithEnv,
    composeProject: composeProjectName,
    profiles,
    cwd: dirname(project.composeFile),
    env: envOverrides.env,
  });
  if (bootstrapCode !== 0) {
    return bootstrapCode;
  }
  const stackIsRunning =
    !dependencyCache.sharingDisabledReason &&
    (await resolveCanSkipRunDependencies({
      composeFiles: composeFilesWithEnv,
      composeProjectKey: composeProjectName ?? baseProjectName,
      runtimeStateKey: lifecycleComposeProject,
      composeProject: composeProjectName,
      project,
      profiles,
      effectiveEnvName: envOverrides.effectiveEnvName,
      cacheVolumeNames: dependencyCache.volumes.map(
        (volume) => volume.resolvedName
      ),
      env: envOverrides.env,
      service,
    }));
  const runOptions = {
    composeFiles: composeFilesWithEnv,
    composeProject: composeProjectName,
    profiles,
    service,
    noDeps: stackIsRunning,
    workdir: workdir.length > 0 ? workdir : undefined,
    cmdArgs,
    cwd: dirname(project.composeFile),
    env: envOverrides.env,
  };
  const dispatch = async (): Promise<number> =>
    await runOrStartComposeCommand({
      background,
      project,
      branch,
      compose: { operation: "run", options: runOptions },
      callerOptions: args.options,
      envOverrides,
    });
  return await runAndRefreshStaleAddresses({
    dispatch,
    background,
    internalOverride,
    rebuild: async () =>
      await resolveInternalComposeOverride({
        project,
        cfg,
        branch,
        devHost,
        aliasHost,
        addresses: "fresh",
      }),
  });
}

function runAddressMode(background: unknown): "recorded" | "fresh" {
  return background ? "fresh" : "recorded";
}

/**
 * Runs a foreground one-off. When it fails, checks the recorded global
 * addresses it used against Docker once (see
 * {@link refreshStaleInternalOverride}). The command is never run again:
 * a changed address does not show that it never started, and a one-off can
 * have side effects (a migration) before it fails.
 */
async function runAndRefreshStaleAddresses(opts: {
  readonly dispatch: () => Promise<number>;
  readonly background: unknown;
  readonly internalOverride: string | null;
  readonly rebuild: () => Promise<string | null>;
}): Promise<number> {
  const exitCode = await opts.dispatch();
  if (exitCode === 0 || opts.background || opts.internalOverride === null) {
    return exitCode;
  }
  try {
    await refreshStaleInternalOverride(opts.rebuild);
  } catch (error) {
    // The command's own result stands; the refresh is only for the next one.
    // stderr: a run's stdout is the command's own output.
    process.stderr.write(
      `Hack: could not check the recorded proxy and DNS addresses after the command failed: ${error instanceof Error ? error.message : String(error)}\n`
    );
  }
  return exitCode;
}

/**
 * Reads the global addresses once from Docker when the failed run used
 * recorded ones. When they differ (the proxy or DNS container came back with
 * new addresses outside Hack), rewrites (or removes) the stored override and
 * says so on stderr, so the next command gets the current addresses.
 */
async function refreshStaleInternalOverride(
  rebuild: () => Promise<string | null>
): Promise<void> {
  const used = await resolveGlobalIngressAddresses("recorded");
  if (!used.fromRecord) {
    return;
  }
  const current = await resolveGlobalIngressAddresses("fresh");
  if (current.coreDns === used.coreDns && current.caddy === used.caddy) {
    return;
  }
  await rebuild();
  process.stderr.write(
    "Hack: the global proxy or DNS address changed since Hack recorded it, so this run may have used the old one. The internal override is updated; run the command again if the failure was a name or connection error.\n"
  );
}

/**
 * On the native backend an empty exec `--env` or `--profile` refuses before
 * any dispatch, as for run, so authored and legacy projects give the same
 * closed E_USAGE line. A non-empty value refuses later: legacy projects with
 * that same line, authored projects with their E_NATIVE_PROJECT_UNSUPPORTED.
 */
function refuseEmptyNativeExecSelection(args: ExecArgs): void {
  if (activeRuntimeEngine().engine !== "native") {
    return;
  }
  requireNonEmptyNativeRunOptions({
    env: args.options.env,
    profile: args.options.profile,
    refusal: NATIVE_EXEC_SELECTION_REFUSAL,
  });
}

async function handleExec({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: ExecArgs;
}): Promise<number> {
  refuseEmptyNativeExecSelection(args);
  const background = parseBackgroundRequest(args.options);
  if (
    args.options.expectComposeProject !== undefined &&
    (background || activeRuntimeEngine().engine === "native")
  ) {
    throw new CliUsageError(
      "--expect-compose-project requires foreground Compose exec."
    );
  }
  const authored = await startNativeBackgroundIfRequested({
    ctx,
    args,
    background,
    operation: "exec",
    otherwise: () =>
      tryNativeComposeCommand({
        cwd: ctx.cwd,
        path: args.options.path,
        project: args.options.project,
        operation: "exec",
        instance: args.options.branch,
        profiles: optionalCsvList(args.options.profile),
        overlay: args.options.env,
        service: args.positionals.service,
        command: args.positionals.cmd,
        workdir: args.options.workdir,
        ...refusedNativeFormatOptions({
          "--expect-compose-project":
            args.options.expectComposeProject !== undefined,
        }),
      }),
  });
  if (authored !== null) {
    return authored;
  }
  const native = resolveNativeRuntimeSelection();
  // Any given value refuses, an empty one included, with the same closed
  // E_USAGE line (no usage hint) as native run's selection refusals.
  if (
    native &&
    (args.options.env !== undefined || args.options.profile !== undefined)
  ) {
    throw new HackCliError({
      code: "E_USAGE",
      message: NATIVE_EXEC_SELECTION_REFUSAL,
    });
  }
  const selected = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const project = native ? selected : await pinComposeCheckout(selected);
  const branch = await resolveEffectiveBranchForCommand({
    project,
    branchOption: args.options.branch,
    // run/exec pass the target command's stdout through; keep the worktree
    // notice on stderr so it never corrupts captured output.
    noticeToStderr: true,
  });
  if (native) {
    return await runNativeProjectExec({
      runtime: native,
      scope: {
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        nativeHome: native.home,
        branch,
      },
      service: args.positionals.service,
      argv: args.positionals.cmd,
      workdir: args.options.workdir,
      composeFile: project.composeFile,
    });
  }
  await recordBranchUsageIfNeeded({ project, branch });
  const service = (args.positionals.service ?? "").trim();
  if (service.length === 0) {
    throw new CliUsageError("Missing required argument: service");
  }

  const workdir = (args.options.workdir ?? "").trim();
  const profiles = parseCsvList(args.options.profile);
  const cmdArgs = args.positionals.cmd;
  if (cmdArgs.length === 0) {
    throw new CliUsageError("Command is required.");
  }

  const cfg = await readProjectConfig(project);
  if (cfg.parseError) {
    const configPath = cfg.configPath ?? project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${cfg.parseError}`,
    });
  }

  const compose = await resolveComposeCommandTarget({
    project,
    cfg,
    branch,
    options: args.options,
  });
  const {
    base: baseProjectName,
    composeProjectName,
    lifecycle,
    envName,
  } = compose;
  // The container already exists: DNS, host entries, trust and runtime
  // labels were applied when it was created, and Compose only needs the
  // service in its file list to find it. Pass the generated files `up` left
  // on disk; generate nothing and read no global address. A stored file that
  // still names a service the Compose file no longer has would make Compose
  // reject the whole model, so then regenerate them as before.
  const allServiceNames = await readComposeServiceNames(project.composeFile);
  const stored = await existingExecComposeFiles({ project, branch });
  const { composeFilesWithInternal, runtimeMetadataOverride } =
    (await generatedFilesMatchServices({
      files: stored.generated,
      serviceNames: allServiceNames,
    }))
      ? stored
      : await generateExecComposeFiles({
          project,
          cfg,
          branch,
          composeProject: composeProjectName ?? baseProjectName,
        });

  const { projectName, lifecycleComposeProject } = lifecycle;
  const envOverrides = await resolveComposeEnvOverrides({
    project,
    projectName,
    targetServices: [service],
    allServiceNames,
    envName,
    persist: false,
    references: "omit",
  });
  if (args.options.expectComposeProject !== undefined) {
    await assertSavedDockerEngine({
      projectDir: project.projectDir,
      lifecycleComposeProject,
      env: envOverrides.env,
    });
  }
  const composeFilesWithEnv = [
    ...composeFilesWithInternal,
    ...(runtimeMetadataOverride ? [runtimeMetadataOverride] : []),
    ...envOverrides.composeFiles,
  ];
  const readiness = {
    composeFiles: composeFilesWithEnv,
    composeProjectKey: lifecycleComposeProject,
    composeProject: composeProjectName,
    project,
    profiles,
    effectiveEnvName: envOverrides.effectiveEnvName,
    branchOption: args.options.branch,
    service,
    env: envOverrides.env,
  };
  await requireExecTargetReady({ readiness, background: background !== null });
  // exec stdout is the target command's output; keep the warning on stderr.
  const staleEnvWarning = await resolveComposeExecStaleEnvWarning({
    projectDir: project.projectDir,
    composeProject: lifecycleComposeProject,
    service,
    currentEnv: envOverrides.preflightEnvByService[service] ?? {},
  });
  if (staleEnvWarning) {
    process.stderr.write(`WARNING: ${staleEnvWarning}\n`);
  }

  const execOptions = {
    composeFiles: composeFilesWithEnv,
    composeProject: composeProjectName,
    profiles,
    service,
    workdir: workdir.length > 0 ? workdir : undefined,
    cmdArgs,
    cwd: dirname(project.composeFile),
    env: envOverrides.env,
  };
  await assertDesktopComposeOwnership({
    expected: args.options.expectComposeProject,
    project,
    composeProjectName,
    composeFiles: composeFilesWithEnv,
    profiles,
    env: envOverrides.env,
    services: [service],
    action: "run a command in",
  });
  const exitCode = await runOrStartComposeCommand({
    background,
    project,
    branch,
    compose: { operation: "exec", options: execOptions },
    callerOptions: args.options,
    envOverrides,
  });
  await explainRefusedForegroundExec({
    exitCode,
    readiness,
    background: background !== null,
  });
  return exitCode;
}

/**
 * Compose and Rust journal the physical checkout. Older clients could record
 * the exact spelling of --path. Only resolve the caller's selected checkout,
 * never a path supplied by the journal.
 */
export async function backgroundProjectRoots(
  project: ProjectContext
): Promise<readonly string[]> {
  const root = await realpath(project.projectRoot);
  return root === project.projectRoot ? [root] : [root, project.projectRoot];
}

async function answerExistingBackgroundRequest(opts: {
  readonly ctx: CliContext;
  readonly args: RunArgs;
  readonly background: NonNullable<ReturnType<typeof parseBackgroundRequest>>;
  readonly operation: "exec" | "run";
}): Promise<number | null> {
  if (opts.background.requestKey === null) {
    return null;
  }
  const { args } = opts;
  const project = await resolveProjectForArgs({
    ctx: opts.ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const branch = await resolveEffectiveBranchForCommand({
    project,
    branchOption: args.options.branch,
    noticeToStderr: true,
  });
  for (const projectRoot of await backgroundProjectRoots(project)) {
    const result = await answerExistingRequest({
      request: opts.background,
      projectRoot,
      instanceId: instanceIdFor(branch),
      identity: callerIdentity({
        request: opts.background,
        operation: opts.operation,
        projectRoot,
        branch,
        service: args.positionals.service ?? "",
        cmdArgs: args.positionals.cmd,
        options: args.options,
      }),
    });
    if (result !== null) {
      return result;
    }
  }
  return null;
}

/**
 * `--detach` on the native backend: the supervisor runs this same CLI in the
 * foreground (see background-command-start.ts). Otherwise runs `otherwise`.
 */
async function startNativeBackgroundIfRequested(opts: {
  readonly ctx: CliContext;
  readonly args: RunArgs;
  readonly background: ReturnType<typeof parseBackgroundRequest>;
  readonly operation: "exec" | "run";
  /** The ordinary authored/adopted dispatch, run when this does not apply. */
  readonly otherwise: () => Promise<number | null>;
}): Promise<number | null> {
  if (!opts.background) {
    return await opts.otherwise();
  }
  // Background start prints only the command id (or `--json` envelope) on
  // stdout; Hack's own notices go to stderr.
  setLoggerBackendOverride({ backend: "console" });
  const { args } = opts;
  await refuseDetachForAuthoredProject({
    cwd: opts.ctx.cwd,
    path: args.options.path,
    project: args.options.project,
  });
  // A retried request key is answered before any runtime check, so a retry
  // finds its command even if the service has stopped since.
  const existing = await answerExistingBackgroundRequest({
    ctx: opts.ctx,
    args,
    background: opts.background,
    operation: opts.operation,
  });
  if (existing !== null) {
    return existing;
  }
  if (activeRuntimeEngine().engine !== "native") {
    return await opts.otherwise();
  }
  // The synchronous refusals of the foreground native command, before any
  // acceptance: runtime selection, then exec's env/profile refusal or run's
  // selection parsing.
  const native = resolveNativeRuntimeSelection();
  if (
    opts.operation === "exec" &&
    (args.options.env !== undefined || args.options.profile !== undefined)
  ) {
    throw new HackCliError({
      code: "E_USAGE",
      message: NATIVE_EXEC_SELECTION_REFUSAL,
    });
  }
  if (opts.operation === "run") {
    runBackendSelection(Boolean(native), args);
  }
  const project = await resolveProjectForArgs({
    ctx: opts.ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const service = (args.positionals.service ?? "").trim();
  if (service.length === 0) {
    throw new CliUsageError("Missing required argument: service");
  }
  if (opts.operation === "exec" && args.positionals.cmd.length === 0) {
    throw new CliUsageError("Command is required.");
  }
  return await startNativeBackgroundCommand({
    request: opts.background,
    operation: opts.operation,
    project,
    branch: await resolveEffectiveBranchForCommand({
      project,
      branchOption: args.options.branch,
      noticeToStderr: true,
    }),
    cwd: opts.ctx.cwd,
    service,
    cmdArgs: args.positionals.cmd,
    options: args.options,
  });
}

function reportDependencyCacheFallback(cache: {
  readonly sharingDisabledReason?: string;
}): void {
  if (cache.sharingDisabledReason) {
    logger.warn({
      message:
        "Shared dependency cache disabled: installer image/build inputs and platform must be explicit and resolved. Using the original Compose volume configuration.",
    });
  }
}

async function resolveCanSkipRunDependencies(opts: {
  readonly composeFiles: readonly string[];
  /** The Compose project label the running containers carry. */
  readonly composeProjectKey: string;
  /** The instance's runtime-state key (the lifecycle compose project). */
  readonly runtimeStateKey: string;
  readonly composeProject: string | null;
  readonly profiles: readonly string[];
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly effectiveEnvName: string | null;
  readonly service: string;
  readonly cacheVolumeNames: readonly string[];
  readonly env?: Record<string, string>;
}): Promise<boolean> {
  const runtimeState = await readProjectRuntimeStateEntry({
    projectDir: opts.project.projectDir,
    composeProject: opts.runtimeStateKey,
  });
  if (runtimeState && runtimeState.envName !== opts.effectiveEnvName) {
    return false;
  }

  const psResult = await composeRuntimeBackend.psJson({
    composeFiles: opts.composeFiles,
    composeProject: opts.composeProject,
    profiles: opts.profiles,
    cwd: dirname(opts.project.composeFile),
    env: opts.env,
  });
  if (psResult.exitCode !== 0) {
    return false;
  }

  const runningServices = parseJsonLines(psResult.stdout);
  const runningTarget = runningServices.find((entry) => {
    const service = getString(entry, "Service")?.trim();
    const state = getString(entry, "State")?.trim().toLowerCase();
    return service === opts.service && state === "running";
  });
  return (
    runningTarget !== undefined &&
    (await canReuseRunningDependencyCache({
      containerId: getString(runningTarget, "ID"),
      composeProject: opts.composeProjectKey,
      service: opts.service,
      volumeNames: opts.cacheVolumeNames,
      cwd: dirname(opts.project.composeFile),
      env: opts.env,
    }))
  );
}

/**
 * The generated Compose files an instance's `up` wrote, as far as they exist,
 * in `up`'s order: the branch override, the internal override (stored, else
 * the in-project file of an older Hack), the runtime metadata override.
 */
async function existingExecComposeFiles(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly branch: string | null;
}): Promise<ExecComposeFiles & { readonly generated: readonly string[] }> {
  const { project, branch } = opts;
  const branchOverride = branch
    ? resolve(project.projectDir, ".branch", `compose.${branch}.override.yml`)
    : null;
  const runtimeOverride = branch
    ? resolve(
        project.projectDir,
        ".branch",
        `compose.${branch}.runtime.override.yml`
      )
    : resolve(project.projectDir, ".internal", "compose.runtime.override.yml");
  const [hasBranchOverride, internalOverride, hasRuntimeOverride] =
    await Promise.all([
      branchOverride ? pathExists(branchOverride) : false,
      existingInternalOverride({
        hackHome: resolveGlobalHackDir(),
        projectDir: project.projectDir,
        branch,
      }),
      pathExists(runtimeOverride),
    ]);
  const generated = [
    ...(hasBranchOverride && branchOverride ? [branchOverride] : []),
    ...(internalOverride ? [internalOverride] : []),
  ];
  return {
    composeFilesWithInternal: [project.composeFile, ...generated],
    runtimeMetadataOverride: hasRuntimeOverride ? runtimeOverride : null,
    generated: [...generated, ...(hasRuntimeOverride ? [runtimeOverride] : [])],
  };
}

interface ExecComposeFiles {
  readonly composeFilesWithInternal: readonly string[];
  readonly runtimeMetadataOverride: string | null;
}

/**
 * True when every service the generated `files` declare is still in
 * `serviceNames` (the Compose file's). A local YAML read, no Docker call.
 */
async function generatedFilesMatchServices(opts: {
  readonly files: readonly string[];
  readonly serviceNames: readonly string[];
}): Promise<boolean> {
  const known = new Set(opts.serviceNames);
  const declared = await Promise.all(opts.files.map(readComposeServiceNames));
  return declared.every((names) => names.every((name) => known.has(name)));
}

/** Renders the generated Compose files against the current graph, as `up` does. */
async function generateExecComposeFiles(opts: {
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly composeProject: string;
}): Promise<ExecComposeFiles> {
  const { project, cfg, branch } = opts;
  const devHost = await resolveRuntimeDevHost({ project, branch });
  const aliasHost = resolveBranchAliasHost({ devHost, cfg });
  const internalOverride = await resolveInternalComposeOverride({
    project,
    cfg,
    branch,
    devHost,
    aliasHost,
    // The container exists; its addresses were applied when it was created.
    addresses: "recorded",
  });
  const composeFiles = branch
    ? await resolveBranchComposeFiles({ project, branch, devHost, aliasHost })
    : [project.composeFile];
  const composeFilesWithInternal = internalOverride
    ? [...composeFiles, internalOverride]
    : composeFiles;
  const runtimeMetadataOverride = await resolveRuntimeHostMetadataOverride({
    project,
    composeFiles: composeFilesWithInternal,
    branch,
    devHost,
    aliasHost,
    composeProject: opts.composeProject,
  });
  return { composeFilesWithInternal, runtimeMetadataOverride };
}

/** Exit code of `docker compose exec` when the service is not running. */
const COMPOSE_EXEC_REFUSED_EXIT_CODE = 1;

interface ExecReadinessOptions {
  readonly composeFiles: readonly string[];
  readonly composeProjectKey: string;
  readonly composeProject: string | null;
  readonly profiles: readonly string[];
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly effectiveEnvName: string | null;
  readonly branchOption?: string | undefined;
  readonly service: string;
  /**
   * The Compose env, including the `HACK_ENV_*` values the env override
   * references. `ps` does not use them, but without them Compose warns once
   * per unset reference.
   */
  readonly env?: Record<string, string>;
}

/**
 * A background exec refuses before its supervisor starts. A foreground exec
 * checks only the env overlay (a state file read) up front: Compose itself
 * refuses a stopped service, and {@link explainRefusedForegroundExec} adds
 * the hint after that exit, so a ready service costs no `compose ps`.
 */
async function requireExecTargetReady(opts: {
  readonly readiness: ExecReadinessOptions;
  readonly background: boolean;
}): Promise<void> {
  const message = await resolveExecEnvMismatch(opts.readiness);
  if (message !== null) {
    throw new CliUsageError(message);
  }
  if (opts.background) {
    await requireExecTargetRunning(opts.readiness);
  }
}

/**
 * After a foreground `compose exec` exits with Compose's refusal code, throws
 * the usage error naming `hack up -d` and `hack run` when the service is not
 * running, or the read's coded error (an unreachable engine, a failed
 * Compose) when the listing cannot be read. A command that itself exited 1 in
 * a running service gets nothing added.
 */
async function explainRefusedForegroundExec(opts: {
  readonly exitCode: number;
  readonly readiness: ExecReadinessOptions;
  readonly background: boolean;
}): Promise<void> {
  if (opts.background || opts.exitCode !== COMPOSE_EXEC_REFUSED_EXIT_CODE) {
    return;
  }
  // A stopped service gets the `hack up -d` / `hack run` hint; an engine that
  // cannot be reached gets its coded cause, as `hack ps` reports it.
  await requireExecTargetRunning(opts.readiness);
}

/** The refusal when the instance runs another env overlay; no Docker read. */
async function resolveExecEnvMismatch(
  opts: ExecReadinessOptions
): Promise<string | null> {
  const runtimeState = await readProjectRuntimeStateEntry({
    projectDir: opts.project.projectDir,
    composeProject: opts.composeProjectKey,
  });
  // Reached only with an explicit --env: an omitted one already resolved to
  // the running selection.
  if (runtimeState && runtimeState.envName !== opts.effectiveEnvName) {
    return buildRunningEnvMismatchMessage({
      command: "exec",
      runningEnvName: runtimeState.envName,
      requestedEnvName: opts.effectiveEnvName,
      branchOption: opts.branchOption,
    });
  }
  return null;
}

/**
 * Throws a usage error naming `hack up -d` and `hack run` when the target
 * service is not running; an engine or Compose failure keeps its own code.
 */
async function requireExecTargetRunning(
  opts: ExecReadinessOptions
): Promise<void> {
  const read = await readComposePs({
    run: () =>
      composeRuntimeBackend.psJson({
        composeFiles: opts.composeFiles,
        composeProject: opts.composeProject,
        profiles: opts.profiles,
        cwd: dirname(opts.project.composeFile),
        env: opts.env,
      }),
    redactValues: composeEnvValuesToRedact({ env: opts.env }),
  });
  if (!read.ok) {
    throw read.error;
  }

  const targetIsRunning = read.entries.some((entry) => {
    const service = getString(entry, "Service")?.trim();
    const state = getString(entry, "State")?.trim().toLowerCase();
    return service === opts.service && state === "running";
  });
  if (!targetIsRunning) {
    throw new CliUsageError(
      `Service "${opts.service}" is not running. Start the stack with \`hack up -d\` or use \`hack run ${opts.service} ...\` for a one-off container.`
    );
  }
}

function computeWantsLokiExplicit(opts: {
  readonly options: {
    readonly loki: boolean | undefined;
    readonly query: string | undefined;
    readonly since: string | undefined;
    readonly until: string | undefined;
  };
}): boolean {
  return (
    opts.options.loki === true ||
    opts.options.query !== undefined ||
    opts.options.since !== undefined ||
    opts.options.until !== undefined
  );
}

function validateLogsArgs(opts: {
  readonly forceCompose: boolean;
  readonly wantsLokiExplicit: boolean;
  readonly json: boolean;
  readonly pretty: boolean | undefined;
  readonly follow: boolean;
  readonly timeRange: ReturnType<typeof parseLogTimeRange>;
  readonly maxLineBytes: number | undefined;
}): { readonly ok: true } | { readonly ok: false; readonly message: string } {
  if (opts.forceCompose && opts.wantsLokiExplicit) {
    return {
      ok: false,
      message: "Cannot combine --compose with --loki/--query/--since/--until.",
    };
  }
  const maxLineBytes = validateMaxLineBytes({
    value: opts.maxLineBytes,
    json: opts.json,
  });
  if (!maxLineBytes.ok) {
    return maxLineBytes;
  }
  if (opts.json && opts.pretty) {
    return { ok: false, message: "Cannot combine --json with --pretty." };
  }
  if (opts.timeRange.error) {
    return { ok: false, message: opts.timeRange.error };
  }
  if (opts.follow && opts.timeRange.end) {
    return { ok: false, message: "Cannot combine --until with --follow." };
  }

  return { ok: true };
}

/**
 * `--max-line-bytes` bounds JSON entries only, so it requires `--json`, and it
 * must be a whole number of bytes from 1 to {@link MAX_LINE_BYTES_LIMIT}.
 */
function validateMaxLineBytes(opts: {
  readonly value: number | undefined;
  readonly json: boolean;
}): { readonly ok: true } | { readonly ok: false; readonly message: string } {
  if (opts.value === undefined) {
    return { ok: true };
  }
  if (!opts.json) {
    return { ok: false, message: "--max-line-bytes requires --json." };
  }
  if (
    !Number.isSafeInteger(opts.value) ||
    opts.value < 1 ||
    opts.value > MAX_LINE_BYTES_LIMIT
  ) {
    return {
      ok: false,
      message: `--max-line-bytes requires a whole number from 1 to ${MAX_LINE_BYTES_LIMIT}.`,
    };
  }
  return { ok: true };
}

/** `--services` plus the positional service, deduplicated in that order. */
function resolveRequestedServices(opts: {
  readonly servicesOpt: readonly string[];
  readonly positionalService: string | undefined;
}): string[] {
  const serviceFromPositional = (opts.positionalService ?? "").trim();
  if (serviceFromPositional.length === 0) {
    return [...opts.servicesOpt];
  }
  if (opts.servicesOpt.includes(serviceFromPositional)) {
    return [...opts.servicesOpt];
  }
  return [...opts.servicesOpt, serviceFromPositional];
}

function buildLogStreamContext(opts: {
  readonly json: boolean;
  readonly backend: "loki" | "compose";
  readonly projectNameForPrefix: string;
  readonly branch: string | null;
  readonly services: readonly string[] | undefined;
  readonly follow: boolean;
  readonly since: string | undefined;
  readonly until: string | undefined;
  readonly maxLineBytes: number | undefined;
}): LogStreamContext | undefined {
  if (!opts.json) {
    return undefined;
  }

  return {
    backend: opts.backend,
    project:
      opts.projectNameForPrefix.length > 0
        ? opts.projectNameForPrefix
        : undefined,
    branch: opts.branch ?? undefined,
    services:
      opts.services && opts.services.length > 0
        ? [...opts.services]
        : undefined,
    follow: opts.follow,
    since: opts.since,
    until: opts.until,
    maxLineBytes: opts.maxLineBytes,
  };
}

function resolveLokiQuery(opts: {
  readonly queryOpt: string | undefined;
  readonly projectNameForPrefix: string;
  readonly services: readonly string[];
}): string {
  const queryRaw = (opts.queryOpt ?? "").trim();
  if (queryRaw.length > 0) {
    return queryRaw;
  }

  return buildLogSelector({
    project:
      opts.projectNameForPrefix.length > 0 ? opts.projectNameForPrefix : null,
    services: [...opts.services],
  });
}

/**
 * Whether `hack logs` can use Loki. The local logging stack is opt-in: with
 * it off there is nothing to probe, and the logs come from the containers. A
 * Loki named by `HACK_LOKI_URL` is the user's own, so the setting does not
 * apply to it.
 */
/**
 * The backend for `hack logs`. With the opt-in logging stack off, a request
 * that only asks for a time range (`--since`/`--until`) reads container logs,
 * which take both; `--loki` and `--query` still need Loki and say so.
 */
async function decideLogsBackend(opts: {
  readonly shouldTryLoki: boolean;
  readonly baseUrl: string;
  readonly forceCompose: boolean;
  readonly wantsLokiExplicit: boolean;
  readonly onlyTimeRange: boolean;
}): Promise<{
  readonly loggingOff: boolean;
  readonly lokiReachable: boolean;
  readonly useLoki: boolean;
}> {
  const availability = await resolveLokiAvailability(opts);
  const useLoki =
    resolveUseLoki({ ...opts, lokiReachable: availability.lokiReachable }) &&
    !(availability.loggingOff && opts.onlyTimeRange);
  return { ...availability, useLoki };
}

async function resolveLokiAvailability(opts: {
  readonly shouldTryLoki: boolean;
  readonly baseUrl: string;
}): Promise<{ readonly loggingOff: boolean; readonly lokiReachable: boolean }> {
  if (!opts.shouldTryLoki) {
    return { loggingOff: false, lokiReachable: false };
  }
  if (
    process.env.HACK_LOKI_URL === undefined &&
    !(await resolveGlobalLoggingForHome()).enabled
  ) {
    return { loggingOff: true, lokiReachable: false };
  }
  return {
    loggingOff: false,
    lokiReachable: await lokiLogBackend.isAvailable({ baseUrl: opts.baseUrl }),
  };
}

async function runLogsWithLoki(opts: {
  readonly baseUrl: string;
  readonly lokiReachable: boolean;
  /** The global logging stack is turned off (it is opt-in). */
  readonly loggingOff: boolean;
  readonly projectNameForPrefix: string;
  readonly branch: string | null;
  readonly json: boolean;
  readonly follow: boolean;
  readonly tail: number;
  readonly format: ReturnType<typeof resolveLogFormat>;
  readonly timeRange: ReturnType<typeof parseLogTimeRange>;
  readonly servicesOpt: string | undefined;
  readonly positionalService: string | undefined;
  readonly queryOpt: string | undefined;
  readonly since: string | undefined;
  readonly until: string | undefined;
  readonly wantsLokiExplicit: boolean;
  readonly maxLineBytes: number | undefined;
  /** Project selection repeated in suggested `hack logs --compose` commands. */
  readonly target: LogsCommandTarget;
  /** `--tail` as passed; undefined when the user left the default. */
  readonly tailOpt: number | undefined;
  readonly profiles: readonly string[];
  readonly pretty: boolean;
  /** Compose snapshot used when an implicit Loki snapshot comes back empty. */
  readonly runCompose: () => Promise<number>;
}): Promise<number> {
  if (isSlimExecutionMode()) {
    process.stderr.write(
      `${renderSlimModeUnavailableMessage({
        feature: "Loki-backed project logs",
        alternative:
          "Use `hack logs --compose` when a Docker-backed compose runtime is available.",
      })}\n`
    );
    return 1;
  }

  if (opts.loggingOff) {
    // Thrown so that `--json` gets the `{ ok: false }` envelope.
    throw new HackCliError({
      code: LOGGING_OFF_CODE,
      message: `${renderLoggingOffMessage({ feature: "Loki-backed logs (--loki, --query)" })}. Plain \`hack logs\` (with or without --since/--until) reads container logs without it.`,
    });
  }
  if (!opts.lokiReachable) {
    process.stderr.write(`Loki is not reachable at ${opts.baseUrl}.\n`);
    process.stderr.write(
      "Tip: run `hack global install` (or `hack global up`) and ensure Loki is reachable.\n"
    );
    return 1;
  }

  const services = resolveRequestedServices({
    servicesOpt: parseCsvList(opts.servicesOpt),
    positionalService: opts.positionalService,
  });

  const streamContext = buildLogStreamContext({
    json: opts.json,
    backend: "loki",
    projectNameForPrefix: opts.projectNameForPrefix,
    branch: opts.branch,
    services,
    follow: opts.follow,
    since: opts.since,
    until: opts.until,
    maxLineBytes: opts.maxLineBytes,
  });

  const query = resolveLokiQuery({
    queryOpt: opts.queryOpt,
    projectNameForPrefix: opts.projectNameForPrefix,
    services,
  });
  // Every selector the user passed, so an empty-result hint suggests the same
  // selection on the compose backend (HACK-1379).
  const selectors: LogsCommandSelectors = {
    services,
    tail: opts.tailOpt,
    profiles: opts.profiles,
    pretty: opts.pretty,
    json: opts.json,
    query: opts.queryOpt,
    since: opts.since,
    until: opts.until,
  };

  const lokiOptions = {
    baseUrl: opts.baseUrl,
    query,
    tail: opts.tail,
    format: opts.format,
    showProjectPrefix: true,
    streamContext,
    start: opts.timeRange.start ?? undefined,
    end: opts.timeRange.end ?? undefined,
  };
  if (opts.follow) {
    return await lokiLogBackend.run({
      ...lokiOptions,
      follow: true,
      noEntriesNotice: {
        afterMs: LOKI_FOLLOW_EMPTY_NOTICE_DELAY_MS,
        notify: () => {
          process.stderr.write(
            `${renderEmptyLokiFollowNotice({
              query,
              target: opts.target,
              selectors,
            })}\n`
          );
        },
      },
    });
  }

  return await runLokiSnapshotWithFallback({
    wantsLokiExplicit: opts.wantsLokiExplicit,
    query,
    target: opts.target,
    selectors,
    runLoki: async ({ deferEmpty }) =>
      await lokiLogBackend.snapshot({ ...lokiOptions, deferEmpty }),
    runCompose: opts.runCompose,
    writeNotice: (line) => {
      process.stderr.write(`${line}\n`);
    },
  });
}

async function readLokiAfterDriverFailure(
  opts: Parameters<typeof lokiLogBackend.run>[0]
): Promise<number> {
  const availability = await resolveLokiAvailability({
    shouldTryLoki: true,
    baseUrl: opts.baseUrl,
  });
  if (!availability.lokiReachable) {
    const fix = availability.loggingOff
      ? "hack global up --logging"
      : "hack global up";
    const message = `Docker's logging driver cannot read these logs and Loki is ${availability.loggingOff ? "disabled" : "unreachable"}. Run \`${fix}\`, then retry.`;
    process.stderr.write(`${message}\n`);
    if (opts.streamContext) {
      writeLogStreamEvent({
        event: buildLogStreamErrorEvent({
          context: opts.streamContext,
          message,
        }),
      });
    }
    return 1;
  }
  process.stderr.write(
    "Docker's logging driver cannot read these logs. Reading from Loki instead.\n"
  );
  const emptyNotice =
    "Loki has no matching entries. The logging driver may not have forwarded these logs.";
  let code: number;
  if (opts.follow) {
    code = await lokiLogBackend.run({
      ...opts,
      noEntriesNotice: {
        afterMs: LOKI_FOLLOW_EMPTY_NOTICE_DELAY_MS,
        notify: () => process.stderr.write(`${emptyNotice} Still following.\n`),
      },
    });
  } else {
    const result = await lokiLogBackend.snapshot({
      ...opts,
      deferEmpty: false,
    });
    code = result.exitCode;
    if (code === 0 && result.entryCount === 0) {
      process.stderr.write(`${emptyNotice}\n`);
    }
  }
  if (code !== 0) {
    process.stderr.write(
      "Loki could not read these logs. Run `hack global up` and check Loki.\n"
    );
  }
  return code;
}

async function runLogsWithCompose(opts: {
  readonly fallbackLoki?: {
    readonly baseUrl: string;
    readonly start?: Date;
    readonly end?: Date;
  };
  readonly project: Awaited<ReturnType<typeof requireProjectContext>>;
  readonly projectNameForPrefix: string;
  readonly composeProject: string | undefined;
  readonly lifecycleComposeProject?: string;
  readonly env?: Readonly<Record<string, string>>;
  readonly branch: string | null;
  readonly json: boolean;
  readonly follow: boolean;
  readonly tail: number;
  /** Requested services; empty reads every service. */
  readonly services: readonly string[];
  readonly profiles: readonly string[];
  readonly format: ReturnType<typeof resolveLogFormat>;
  readonly since: string | undefined;
  readonly until: string | undefined;
  readonly maxLineBytes: number | undefined;
}): Promise<number> {
  const lifecycleComposeProject =
    opts.lifecycleComposeProject ??
    opts.composeProject ??
    opts.projectNameForPrefix;
  const selection = await resolveLifecycleLogCompanion({
    projectDir: opts.project.projectDir,
    composeProject: lifecycleComposeProject,
    services: opts.services,
    follow: opts.follow,
  });
  const streamContext = buildLogStreamContext({
    json: opts.json,
    backend: "compose",
    projectNameForPrefix: opts.projectNameForPrefix,
    branch: opts.branch,
    services: opts.services,
    follow: opts.follow,
    since: opts.since,
    until: opts.until,
    maxLineBytes: opts.maxLineBytes,
  });

  const fallback = opts.fallbackLoki;
  return await composeLogBackend.run({
    onUnreadableDriver: fallback
      ? () =>
          readLokiAfterDriverFailure({
            ...fallback,
            query: buildLogSelector({
              project: opts.projectNameForPrefix,
              services: [...selection.composeServices],
            }),
            follow: opts.follow,
            tail: opts.tail,
            format: opts.format,
            showProjectPrefix: true,
            withinOpenStream: opts.json,
            streamContext: streamContext
              ? { ...streamContext, backend: "loki" }
              : undefined,
          })
      : undefined,
    composeFile: opts.project.composeFile,
    cwd: dirname(opts.project.composeFile),
    follow: opts.follow,
    tail: opts.tail,
    services: selection.composeServices,
    projectName:
      opts.projectNameForPrefix.length > 0
        ? opts.projectNameForPrefix
        : undefined,
    composeProject: opts.composeProject,
    profiles: opts.profiles,
    env: opts.env,
    since: opts.since,
    until: opts.until,
    format: opts.format,
    streamContext,
    lifecycle: selection.lifecycle,
  });
}

async function resolveComposeLogLifecycleKey(opts: {
  readonly projectDir: string;
  readonly current: string;
  readonly legacy: string;
}): Promise<string> {
  const { projectDir, current, legacy } = opts;
  if (current === legacy) {
    return current;
  }
  const logPath = (composeProject: string) =>
    resolveLifecycleLogPath({ projectDir, composeProject });
  const [saved, currentLog, legacyLog] = await Promise.all([
    readProjectRuntimeStateEntry({ projectDir, composeProject: current }),
    pathExists(logPath(current)),
    pathExists(logPath(legacy)),
  ]);
  // Older runtimes can leave only their log after Down cleared launch state.
  return !(saved || currentLog) && legacyLog ? legacy : current;
}

/**
 * Split requested services between `docker compose logs` and the lifecycle log
 * that persistent `hack up` processes write.
 *
 * - A persistent lifecycle process is read from the lifecycle log only.
 * - A Compose service is read from Compose (and the lifecycle log, if any).
 * - A name that is neither is passed to Compose, which refuses it, unless a
 *   lifecycle log exists or is being followed; then only that log is read.
 *
 * With no requested service, Compose reads every service and the lifecycle
 * log is included when it exists, has state, or is followed. Compose is
 * disabled only when services were requested and none of them is for Compose.
 */
async function resolveLifecycleLogCompanion(opts: {
  readonly projectDir: string;
  readonly composeProject: string;
  readonly services: readonly string[];
  readonly follow: boolean;
}): Promise<{
  readonly composeServices: readonly string[];
  readonly lifecycle:
    | {
        readonly logPath: string;
        readonly services?: readonly string[];
        readonly composeDisabled?: boolean;
      }
    | undefined;
}> {
  const logPath = resolveLifecycleLogPath({
    projectDir: opts.projectDir,
    composeProject: opts.composeProject,
  });
  const state = await readLifecycleState({ projectDir: opts.projectDir });
  const entry =
    state.find((item) => item.composeProject === opts.composeProject) ?? null;
  const hasLogFile = await pathExists(logPath);
  const lifecycleAvailable = Boolean(entry) || hasLogFile || opts.follow;

  if (opts.services.length === 0) {
    return {
      composeServices: [],
      lifecycle: lifecycleAvailable ? { logPath } : undefined,
    };
  }

  const persistentServices = new Set(
    (entry?.processes ?? []).map((process) => process.name)
  );
  const composeNames = new Set(
    await readComposeServiceNames(
      resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME)
    )
  );
  const composeServices = opts.services.filter(
    (service) =>
      !persistentServices.has(service) &&
      (composeNames.has(service) || !lifecycleAvailable)
  );
  const hasPersistent = opts.services.some((service) =>
    persistentServices.has(service)
  );
  if (!(hasPersistent || lifecycleAvailable)) {
    return { composeServices, lifecycle: undefined };
  }
  return {
    composeServices,
    lifecycle: {
      logPath,
      services: [...opts.services],
      ...(composeServices.length === 0 ? { composeDisabled: true } : {}),
    },
  };
}

async function handleNativeLogs({
  args,
  project,
  branch,
  native,
}: {
  readonly args: LogsArgs;
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly branch: string | null;
  readonly native: NonNullable<
    ReturnType<typeof resolveNativeRuntimeSelection>
  >;
}): Promise<number> {
  const json = args.options.json === true;
  const service = args.positionals.service;
  const tail = args.options.tail ?? 200;
  assertNativeLogFlags(args.options);
  const follow = resolveLogsFollow(args.options);
  const scope = {
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    nativeHome: native.home,
    branch,
  };
  if (follow) {
    return await followNativeProjectLogs({
      runtime: native,
      scope,
      service,
      tail,
      since: args.options.since,
      timestamps: args.options.timestamps,
      json,
      project: args.options.project,
    });
  }
  if (!service) {
    return writeNativeAllLogs({
      result: await nativeProjectAllLogs({ runtime: native, scope, tail }),
      json,
    });
  }
  const result = await nativeProjectLogs({
    runtime: native,
    scope,
    service,
    tail,
    follow,
  });
  if (json) {
    process.stdout.write(`${JSON.stringify(result)}\n`);
  } else {
    process.stderr.write(
      `Native logs: ${result.service}${result.truncated ? " (truncated; older lines omitted)" : ""}\n`
    );
    // Engine order interleaves the streams by time; each keeps its own descriptor.
    for (const line of result.lines) {
      (line.stream === "stdout" ? process.stdout : process.stderr).write(
        line.text
      );
    }
  }
  return 0;
}

/**
 * Prints every service's native log snapshot. Text output prefixes each line
 * with its service, Compose-style, keeping each line on its own stream; JSON
 * is one object with a `services` array.
 */
function writeNativeAllLogs(opts: {
  readonly result: Awaited<ReturnType<typeof nativeProjectAllLogs>>;
  readonly json: boolean;
}): number {
  const { result } = opts;
  if (opts.json) {
    process.stdout.write(`${JSON.stringify(result)}\n`);
    return 0;
  }
  const truncated = result.services
    .filter((entry) => entry.truncated)
    .map((entry) => entry.service);
  process.stderr.write(
    `Native logs: all services${truncated.length ? ` (truncated; older lines omitted for ${truncated.join(", ")})` : ""}\n`
  );
  const width = Math.max(0, ...result.services.map((e) => e.service.length));
  for (const entry of result.services) {
    const prefix = nativeLogPrefix({ service: entry.service, width });
    for (const line of entry.lines) {
      const text = line.text.endsWith("\n") ? line.text : `${line.text}\n`;
      const prefixed = text
        .slice(0, -1)
        .split("\n")
        .map((part) => `${prefix}${part}\n`)
        .join("");
      (line.stream === "stdout" ? process.stdout : process.stderr).write(
        prefixed
      );
    }
  }
  if (result.skipped.length > 0) {
    process.stderr.write(
      `No container to read for: ${result.skipped.join(", ")}.\n`
    );
  }
  return 0;
}

/**
 * Both forms of the options a native-format project refuses: the flag for the
 * native engine's own refusals, and the names for the Compose-backend line.
 */
function refusedNativeFormatOptions(flags: Readonly<Record<string, unknown>>): {
  readonly unsupportedOptions: boolean;
  readonly refusedOptions: readonly string[];
} {
  const refusedOptions = givenOptionNames(flags);
  return { unsupportedOptions: refusedOptions.length > 0, refusedOptions };
}

/** The given flags a native-format project's logs do not take, by flag. */
function logsUnsupportedNativeOptions(
  options: LogsArgs["options"]
): Record<string, boolean> {
  if (activeRuntimeEngine().engine === "native") {
    return {
      "--loki": Boolean(options.loki),
      "--compose": Boolean(options.compose),
      "--pretty": Boolean(options.pretty),
      "--query": options.query !== undefined,
      "--services": options.services !== undefined,
      "--max-line-bytes": options.maxLineBytes !== undefined,
      "--until": options.until !== undefined,
      "--follow with --no-follow": Boolean(options.follow && options.noFollow),
    };
  }
  return {
    "--loki": Boolean(options.loki),
    "--query": Boolean(options.query),
    "--services": Boolean(options.services),
    "--max-line-bytes": options.maxLineBytes !== undefined,
    "--since": Boolean(options.since),
    "--until": Boolean(options.until),
  };
}

async function handleLogs({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: LogsArgs;
}): Promise<number> {
  const expected = args.options.expectComposeProject;
  if (expected !== undefined && resolveNativeRuntimeSelection()) {
    throw new CliUsageError("--expect-compose-project requires Compose.");
  }
  const forceCompose = args.options.compose === true || expected !== undefined;
  if (activeRuntimeEngine().engine === "native") {
    assertNativeLogFlags(args.options);
  }
  if (activeRuntimeEngine().engine !== "native" && args.options.timestamps) {
    throw new CliUsageError("--timestamps currently requires native --follow.");
  }
  const authored = await tryNativeComposeCommand({
    cwd: ctx.cwd,
    path: args.options.path,
    project: args.options.project,
    operation: "logs",
    instance: args.options.branch,
    profiles:
      args.options.profile === undefined
        ? undefined
        : parseCsvList(args.options.profile),
    service: args.positionals.service,
    json: args.options.json,
    follow: resolveLogsFollow(args.options),
    tail: args.options.tail,
    since: args.options.since,
    timestamps: args.options.timestamps,
    logFormat: resolveLogFormat({
      json: args.options.json,
      pretty: args.options.pretty,
    }),
    ...refusedNativeFormatOptions({
      "--expect-compose-project": expected !== undefined,
      ...logsUnsupportedNativeOptions(args.options),
    }),
  });
  if (authored !== null) {
    return authored;
  }
  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const json = args.options.json === true;
  const branch = await resolveEffectiveBranchForCommand({
    project,
    branchOption: args.options.branch,
    noticeToStderr: json,
  });
  const follow = resolveLogsFollow(args.options);
  const tail = args.options.tail ?? 200;
  const service = args.positionals.service;
  const native = resolveNativeRuntimeSelection();
  if (native) {
    return await handleNativeLogs({ args, project, branch, native });
  }
  const profiles = parseCsvList(args.options.profile);
  const format = resolveLogFormat({ json, pretty: args.options.pretty });
  const timeRange = parseLogTimeRange({
    since: args.options.since,
    until: args.options.until,
  });

  const wantsLokiExplicit = computeWantsLokiExplicit({ options: args.options });
  const validation = validateLogsArgs({
    forceCompose,
    wantsLokiExplicit,
    json,
    pretty: args.options.pretty,
    follow,
    timeRange,
    maxLineBytes: args.options.maxLineBytes,
  });
  if (!validation.ok) {
    // Thrown so that `--json` refusals use the `{ ok: false }` envelope.
    throw new CliUsageError(validation.message);
  }
  const services = resolveRequestedServices({
    servicesOpt: parseCsvList(args.options.services),
    positionalService: typeof service === "string" ? service : undefined,
  });
  const baseUrl = lokiBaseUrl();
  const cfg = await readProjectConfig(project);
  if (cfg.parseError) {
    const configPath = cfg.configPath ?? project.configFile;
    logger.warn({
      message: `Failed to parse ${configPath}: ${cfg.parseError}`,
    });
  }
  const baseProjectName = await resolveComposeProjectName({ project, cfg });
  const projectNameForPrefix = branch
    ? `${baseProjectName}--${branch}`
    : baseProjectName;
  const followBackend = cfg.logs?.followBackend ?? "compose";
  const snapshotBackend = cfg.logs?.snapshotBackend ?? "loki";

  const shouldTryLoki = resolveShouldTryLoki({
    forceCompose,
    wantsLokiExplicit,
    follow,
    followBackend,
    snapshotBackend,
  });

  const { loggingOff, lokiReachable, useLoki } = await decideLogsBackend({
    shouldTryLoki,
    baseUrl,
    forceCompose,
    wantsLokiExplicit,
    // --since/--until alone can be served from container logs.
    onlyTimeRange:
      args.options.loki !== true && args.options.query === undefined,
  });

  const runCompose = async (): Promise<number> => {
    const executeDocker = createProjectDockerExec();
    const { base, composeProjectName, lifecycle, envName, selected } =
      await resolveComposeCommandTarget({
        project,
        cfg,
        branch,
        options: args.options,
        readOnly: true,
        executeProjectDocker: executeDocker,
      });
    const runtimeEnv =
      selected ??
      (expected === undefined
        ? undefined
        : await resolveProjectExecutionEnv({
            project,
            projectName: lifecycle.projectName,
            envName,
            readOnly: true,
          }));
    const env = projectDockerTransportEnvironment(runtimeEnv?.env);
    if (expected !== undefined) {
      const verifyEngine = () =>
        assertSavedDockerEngine({
          projectDir: project.projectDir,
          lifecycleComposeProject: lifecycle.lifecycleComposeProject,
          env,
          executeDocker,
        });
      const listing = await readOnCapturedDockerEngine(verifyEngine, () =>
        listDockerProjectContainers({
          composeProject: expected,
          cwd: dirname(project.composeFile),
          env,
          timeoutMs: INSTANCE_STOP_DOCKER_TIMEOUT_MS,
          executeDocker,
        })
      );
      requireOwnedContainers({
        listing,
        projectDir: project.projectDir,
        services: services.length ? services : undefined,
        action: "read logs for",
      });
    }
    const lifecycleComposeProject =
      expected === undefined
        ? await resolveComposeLogLifecycleKey({
            projectDir: project.projectDir,
            current: lifecycle.lifecycleComposeProject,
            legacy: resolveLifecycleComposeProjectName({
              projectName: sanitizeProjectSlug(baseProjectName),
              branch,
            }),
          })
        : lifecycle.lifecycleComposeProject;
    return await runLogsWithCompose({
      fallbackLoki:
        forceCompose || useLoki
          ? undefined
          : {
              baseUrl,
              start: timeRange.start ?? undefined,
              end: timeRange.end ?? undefined,
            },
      project,
      projectNameForPrefix: composeProjectName ?? base,
      // The already resolved name lets Compose read the stack by label.
      composeProject: composeProjectName ?? (selected ? base : undefined),
      lifecycleComposeProject,
      env,
      branch,
      json,
      follow,
      tail,
      services,
      profiles: resolveEffectiveComposeProfiles({
        cliProfiles: profiles,
        composeEnv: runtimeEnv?.env ?? {},
      }),
      format,
      since: args.options.since,
      until: args.options.until,
      maxLineBytes: args.options.maxLineBytes,
    });
  };

  if (useLoki) {
    return await runLogsWithLoki({
      baseUrl,
      lokiReachable,
      loggingOff,
      projectNameForPrefix,
      branch,
      json,
      follow,
      tail,
      format,
      timeRange,
      servicesOpt: args.options.services,
      positionalService: typeof service === "string" ? service : undefined,
      queryOpt: args.options.query,
      since: args.options.since,
      until: args.options.until,
      wantsLokiExplicit,
      maxLineBytes: args.options.maxLineBytes,
      target: {
        path: args.options.path,
        project: args.options.project,
        branch: args.options.branch,
      },
      tailOpt: args.options.tail,
      profiles,
      pretty: args.options.pretty === true,
      runCompose,
    });
  }

  // Fallback to docker compose logs when Loki isn't available.
  return await runCompose();
}

/** An omitted option stays omitted so native dispatch can distinguish it from an explicit empty list. */
function optionalCsvList(value: string | undefined): string[] | undefined {
  return value === undefined ? undefined : parseCsvList(value);
}
function parseCsvList(value: string | undefined): string[] {
  const raw = (value ?? "").trim();
  if (raw.length === 0) {
    return [];
  }
  const parts = raw
    .split(",")
    .map((p) => p.trim())
    .filter((p) => p.length > 0);
  const uniq = new Set<string>();
  const out: string[] = [];
  for (const p of parts) {
    if (uniq.has(p)) {
      continue;
    }
    uniq.add(p);
    out.push(p);
  }
  return out;
}

/** Resolve the profiles Compose activates after CLI-over-environment precedence. */
function resolveEffectiveComposeProfiles(opts: {
  readonly cliProfiles: readonly string[];
  readonly composeEnv: Readonly<Record<string, string>>;
}): string[] {
  return effectiveComposeProfiles({
    cliProfiles: opts.cliProfiles,
    env: opts.composeEnv,
  });
}

function parseLogTimeRange(opts: {
  readonly since: string | undefined;
  readonly until: string | undefined;
}): {
  readonly start: Date | null;
  readonly end: Date | null;
  readonly error?: string;
} {
  const sinceRaw = (opts.since ?? "").trim();
  const untilRaw = (opts.until ?? "").trim();

  if (sinceRaw.length === 0 && untilRaw.length === 0) {
    return { start: null, end: null };
  }

  const now = new Date();
  const start = sinceRaw.length > 0 ? parseTimeInput(sinceRaw, now) : null;
  if (sinceRaw.length > 0 && !start) {
    return {
      start: null,
      end: null,
      error: `Invalid --since: "${sinceRaw}" (expected RFC3339 or duration like 15m)`,
    };
  }

  const end = untilRaw.length > 0 ? parseTimeInput(untilRaw, now) : null;
  if (untilRaw.length > 0 && !end) {
    return {
      start: null,
      end: null,
      error: `Invalid --until: "${untilRaw}" (expected RFC3339 or duration like 15m)`,
    };
  }

  if (start && end && start.getTime() > end.getTime()) {
    return {
      start,
      end,
      error: "--since must be before --until.",
    };
  }

  return { start, end };
}

async function handleOpen({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: OpenArgs;
}): Promise<number> {
  const nativeOpenResult = await tryNativeComposeOpenResult({
    cwd: ctx.cwd,
    path: args.options.path,
    project: args.options.project,
    instance: args.options.branch,
    target: args.positionals.target,
    prefer: args.options.prefer,
  });
  if (nativeOpenResult !== null) {
    // Saved native-compose generations intentionally stay free of Docker and DNS
    // probes and emit `{ url }` (see native-compose-open.ts and native-compose-open.test.ts).
    const route =
      nativeOpenResult.kind === "authored"
        ? await inspectNativeAuthoredOpenRoute(nativeOpenResult)
        : undefined;
    return await emitOpenOrigin({
      url: nativeOpenResult.url,
      json: args.options.json === true,
      origin: "native",
      ...(route ? { route } : {}),
    });
  }
  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    touchRegistration: false,
  });
  const json = args.options.json === true;
  const branch = await resolveEffectiveBranchForCommand({
    project,
    branchOption: args.options.branch,
    noticeToStderr: json,
  });
  const derivedHost = `${defaultProjectSlugFromPath(project.projectRoot)}.${DEFAULT_PROJECT_TLD}`;
  const devHost = (await readProjectDevHost(project)) ?? derivedHost;
  const cfg = await readProjectConfig(project);
  if (cfg.parseError) {
    const configPath = cfg.configPath ?? project.configFile;
    if (json) {
      process.stderr.write(
        `Failed to parse ${configPath}: ${cfg.parseError}\n`
      );
    } else {
      logger.warn({
        message: `Failed to parse ${configPath}: ${cfg.parseError}`,
      });
    }
  }
  const aliasHost = resolveBranchAliasHost({ devHost, cfg });
  const baseHosts = resolveProjectRouteBaseHosts({ devHost, aliasHost });

  const targetRaw = (args.positionals.target ?? "").trim();
  const startupOrigin = await startupOpenOrigin({
    target: targetRaw,
    project,
    branch,
  });
  if (startupOrigin !== null) {
    return await emitOpenOrigin({
      url: startupOrigin,
      json,
      origin: "native",
    });
  }
  const preferenceRaw = args.options.prefer;
  const optionPreference = parseOpenHostPreference(preferenceRaw);
  if (preferenceRaw !== undefined && !optionPreference) {
    throw new CliUsageError("--prefer must be 'auto', 'alias', or 'dev'");
  }
  const usesProjectBaseHost =
    targetRaw === "" ||
    targetRaw === "www" ||
    (targetRaw !== "logs" &&
      !hasUrlScheme(targetRaw) &&
      !targetRaw.includes("."));
  const preferred = resolvePreferredOpenHost({
    devHost,
    aliasHost,
    configPreference: cfg.open?.prefer,
    ...(optionPreference ? { optionPreference } : {}),
  });
  if (usesProjectBaseHost && !preferred.ok) {
    throw new CliUsageError(
      "OAuth alias host is unavailable. Enable oauth.enabled or use --prefer dev."
    );
  }
  const baseHost =
    usesProjectBaseHost && preferred.ok ? preferred.host : devHost;
  const rawHost = resolveRawHost({ targetRaw, devHost: baseHost });
  const resolvedHost =
    branch && usesProjectBaseHost
      ? applyBranchToHost({ host: rawHost, branch, baseHosts })
      : rawHost;
  const grafanaHost = await resolveOpenGrafanaHost(targetRaw);
  const nativeOpen = await resolveNativeOpenPort({ targetRaw, project, cfg });
  const url = resolveOpenUrl({
    targetRaw,
    resolvedHost,
    grafanaHost,
    httpsPort: nativeOpen.httpsPort,
  });
  const origin: "compose" | "native" = nativeOpen.native ? "native" : "compose";
  const routeOrigin: "compose" | "native" =
    nativeOpen.native ||
    (targetRaw !== "logs" &&
      (activeRuntimeEngine().engine === "native" ||
        tryResolveNativeRuntimeSelection() !== null))
      ? "native"
      : "compose";
  const route = await inspectOpenRoute({
    url,
    origin: routeOrigin,
    targetRaw,
    project,
    cfg,
    branch,
    devHost,
    baseHosts,
  });

  return await emitOpenOrigin({
    url,
    json,
    origin: route ? routeOrigin : origin,
    ...(route ? { route } : {}),
  });
}

function tryResolveNativeRuntimeSelection() {
  try {
    return resolveNativeRuntimeSelection();
  } catch {
    return null;
  }
}

async function inspectNativeAuthoredOpenRoute(
  target: Extract<NativeComposeOpenResult, { readonly kind: "authored" }>
): Promise<RouteStatus> {
  const runtime = tryResolveNativeRuntimeSelection();
  const observed = runtime
    ? await observeNativeAuthoredRoutes(
        {
          runtime,
          scope: {
            projectRoot: target.projectRoot,
            projectDir: resolve(target.projectRoot, ".hack"),
            nativeHome: runtime.home,
            branch: target.instance ?? null,
          },
          ...(target.httpsPort === undefined
            ? {}
            : { httpsPort: target.httpsPort }),
          preferredHostname: target.preferredHostname,
        },
        { ps: nativeAuthoredProjectPs, open: target }
      ).catch(() => null)
    : null;
  let serving: RouteServingState = "unknown";
  if (observed !== null) {
    const { result: ps, direct } = observed;
    if (ps.status === "observed") {
      serving = ps.items.some(
        (item) =>
          item.service === target.service &&
          item.state === "running" &&
          (direct ? item.address === target.url : !target.selectedDirect)
      );
    } else if (isNativePsDefinitelyStopped(ps.status)) {
      serving = false;
    }
  }
  return await inspectRouteStatus({
    route: {
      url: target.url,
      service: target.service,
      serving,
      devHost: target.devHost,
    },
    backend: "native",
  });
}

async function inspectComposeUpRoutes(opts: {
  readonly composeFile: string;
  readonly addresses: ReadonlyMap<string, readonly string[]>;
  readonly running: readonly string[];
  readonly states: readonly ComposeServiceState[];
}): Promise<readonly RouteStatus[]> {
  if (opts.addresses.size === 0 || opts.running.length === 0) {
    return [];
  }
  const runningSet = new Set(opts.running);
  const [composeYaml, caddyIp] = await Promise.all([
    Bun.file(opts.composeFile)
      .text()
      .catch(() => ""),
    resolveGlobalCaddyIp().catch(() => null),
  ]);
  const observedPorts = new Map<string, DirectLoopbackPublication[]>();
  for (const state of opts.states) {
    if (state.state !== "running" || !state.loopbackPublications?.length) {
      continue;
    }
    const existing = observedPorts.get(state.service) ?? [];
    existing.push(...state.loopbackPublications);
    observedPorts.set(state.service, existing);
  }
  const upstreams = extractComposeServiceRouteUpstreams(composeYaml);
  const seenUrls = new Set<string>();
  const candidates: RouteCandidate[] = [];
  for (const [service, urls] of opts.addresses.entries()) {
    if (!runningSet.has(service)) {
      continue;
    }
    const publications = observedPorts.get(service) ?? [];
    for (const url of urls) {
      if (seenUrls.has(url)) {
        continue;
      }
      seenUrls.add(url);
      const upstream = resolveRouteUpstream({
        upstreams,
        service,
        url,
      });
      candidates.push({
        url,
        service,
        serving: true,
        directLoopback: selectDirectLoopbackEndpoint({
          publications,
          upstream,
        }),
      });
    }
  }
  return await inspectRoutesStatus({
    routes: candidates,
    backend: "compose",
    expectedAddresses: caddyIp ? [caddyIp] : undefined,
  });
}

function isNativePsDefinitelyStopped(
  status: Awaited<ReturnType<typeof nativeProjectPs>>["status"]
): boolean {
  return (
    status === "not_started" ||
    status === "runtime_not_set_up" ||
    status === "runtime_not_running"
  );
}

function openTargetMatchesProjectHost(opts: {
  readonly targetRaw: string;
  readonly url: string;
  readonly baseHosts: readonly string[];
  readonly addresses: ReadonlyMap<string, readonly string[]>;
}): boolean {
  if (
    opts.targetRaw === "" ||
    opts.targetRaw === "www" ||
    opts.targetRaw === "logs" ||
    !(hasUrlScheme(opts.targetRaw) || opts.targetRaw.includes("."))
  ) {
    return true;
  }
  const targetHost = URL.parse(opts.url)?.hostname.toLowerCase() ?? null;
  if (!targetHost) {
    return false;
  }
  for (const base of opts.baseHosts) {
    const normalizedBase = base.trim().toLowerCase();
    if (
      normalizedBase &&
      (targetHost === normalizedBase ||
        targetHost.endsWith(`.${normalizedBase}`))
    ) {
      return true;
    }
  }
  for (const urls of opts.addresses.values()) {
    for (const candidate of urls) {
      if (
        candidate === opts.url ||
        URL.parse(candidate)?.hostname.toLowerCase() === targetHost
      ) {
        return true;
      }
    }
  }
  return false;
}

async function resolveOpenComposeRuntimeProject(opts: {
  readonly runtimeProjects: readonly RuntimeProject[];
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
}): Promise<RuntimeProject | null> {
  const [baseComposeName, effectiveBaseName, canonicalProjectDir] =
    await Promise.all([
      resolveComposeProjectName({ project: opts.project, cfg: opts.cfg }),
      resolveDesktopComposeProjectName({
        project: opts.project,
        cfg: opts.cfg,
        forBranch: opts.branch !== null,
      }).catch(() => null),
      realpath(opts.project.projectDir).catch(() => opts.project.projectDir),
    ]);
  const expectedNames = new Set<string>();
  const addExpected = (base: string | null) => {
    if (!base) {
      return;
    }
    expectedNames.add(opts.branch ? `${base}--${opts.branch}` : base);
  };
  addExpected(baseComposeName);
  addExpected(effectiveBaseName);

  for (const entry of opts.runtimeProjects) {
    if (expectedNames.has(entry.project)) {
      return entry;
    }
  }
  for (const entry of opts.runtimeProjects) {
    if (!entry.workingDir) {
      continue;
    }
    const entryDir = await realpath(entry.workingDir).catch(
      () => entry.workingDir
    );
    if (entryDir !== canonicalProjectDir) {
      continue;
    }
    if (opts.branch === null && !entry.project.includes("--")) {
      return entry;
    }
    if (opts.branch !== null && entry.project.endsWith(`--${opts.branch}`)) {
      return entry;
    }
  }
  return null;
}

async function inspectOpenRoute(opts: {
  readonly url: string;
  readonly origin: "compose" | "native";
  readonly targetRaw: string;
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly devHost: string;
  readonly baseHosts: readonly string[];
}): Promise<RouteStatus | null> {
  const routes =
    opts.targetRaw === "logs"
      ? null
      : await readProjectServiceRoutes({
          project: opts.project,
          cfg: opts.cfg,
          branch: opts.branch,
          native: opts.origin === "native",
        }).catch(() => null);
  const addresses = routes?.addresses ?? new Map<string, readonly string[]>();
  const composeYaml = routes?.composeYaml ?? "";

  if (
    !openTargetMatchesProjectHost({
      targetRaw: opts.targetRaw,
      url: opts.url,
      baseHosts: opts.baseHosts,
      addresses,
    })
  ) {
    return null;
  }

  if (opts.origin === "native") {
    const runtime = tryResolveNativeRuntimeSelection();
    const observation = runtime
      ? await observeNativeProjectPs({
          runtime,
          scope: {
            projectRoot: opts.project.projectRoot,
            projectDir: opts.project.projectDir,
            nativeHome: runtime.home,
            branch: opts.branch,
          },
        }).catch(() => null)
      : null;
    const ps = observation?.result ?? null;
    const requestedService =
      opts.targetRaw &&
      opts.targetRaw !== "www" &&
      !opts.targetRaw.includes(".") &&
      !hasUrlScheme(opts.targetRaw)
        ? opts.targetRaw
        : null;
    const runningServices = (ps?.items ?? []).filter(
      (svc) => svc.state === "running"
    );
    const nativeTargetHost =
      URL.parse(opts.url)?.hostname.toLowerCase() ?? null;
    let hostMatchedService: string | null = null;
    if (!requestedService && nativeTargetHost) {
      for (const [service, urls] of addresses.entries()) {
        if (
          urls.some(
            (candidate) =>
              candidate === opts.url ||
              URL.parse(candidate)?.hostname.toLowerCase() === nativeTargetHost
          )
        ) {
          hostMatchedService = service;
          break;
        }
      }
    }
    const effectiveService = requestedService ?? hostMatchedService;
    const matchedService = effectiveService
      ? (runningServices.find((svc) => svc.service === effectiveService)
          ?.service ?? effectiveService)
      : (runningServices[0]?.service ?? null);
    let serving: RouteServingState = "unknown";
    if (ps !== null) {
      if (ps.status === "observed") {
        serving = effectiveService
          ? runningServices.some((svc) => svc.service === effectiveService)
          : runningServices.length > 0;
      } else if (isNativePsDefinitelyStopped(ps.status)) {
        serving = false;
      }
    }
    const upstreams = extractComposeServiceRouteUpstreams(composeYaml);
    const upstream = resolveRouteUpstream({
      upstreams,
      service: matchedService,
      url: opts.url,
    });
    if (observation?.direct && serving === true) {
      const published = await routes
        ?.observed?.(observation.direct)
        .catch(() => null);
      const origin = URL.parse(opts.url)?.origin;
      serving = Boolean(
        matchedService &&
          origin &&
          published
            ?.get(matchedService)
            ?.some((url) => URL.parse(url)?.origin === origin)
      );
    }
    const nativePubs =
      serving === true
        ? (ps?.ports ?? [])
            .filter(
              (port) =>
                port.state === "observed" &&
                (!matchedService || port.service === matchedService)
            )
            .map((port) => ({
              host: "127.0.0.1",
              port: port.port,
              targetPort: port.target,
            }))
        : [];
    return await inspectRouteStatus({
      route: {
        url: opts.url,
        service: matchedService,
        serving,
        directLoopback: selectDirectLoopbackEndpoint({
          publications: nativePubs,
          upstream,
        }),
        devHost: opts.devHost,
      },
      backend: "native",
    });
  }

  if (opts.targetRaw !== "logs") {
    const composeServicesState = await classifyComposeFileServicesForOpen(
      opts.project.composeFile
    );
    if (composeServicesState !== "may_have_services") {
      return await inspectRouteStatus({
        route: {
          url: opts.url,
          service: null,
          serving:
            composeServicesState === "explicitly_empty" ? false : "unknown",
          devHost: opts.devHost,
        },
        backend: "compose",
      });
    }
  }

  const runtime = await readRuntimeProjects({
    includeGlobal: opts.targetRaw === "logs",
  }).catch(() => ({
    ok: false as const,
    runtime: [] as readonly RuntimeProject[],
    error: "unavailable",
    checkedAtMs: Date.now(),
  }));
  const caddyIp = runtime.ok
    ? await resolveGlobalCaddyIp().catch(() => null)
    : null;

  if (opts.targetRaw === "logs") {
    const grafanaContainers = runtime.ok
      ? runtime.runtime.flatMap((entry) =>
          [...(entry.services.get("grafana")?.containers ?? [])].filter(
            (container) => container.state === "running"
          )
        )
      : [];
    const serving: RouteServingState = runtime.ok
      ? grafanaContainers.length > 0
      : "unknown";
    const grafanaPubs =
      serving === true
        ? grafanaContainers.flatMap((container) =>
            extractLoopbackPublicationsFromDockerPorts(container.ports)
          )
        : [];
    return await inspectRouteStatus({
      route: {
        url: opts.url,
        service: "grafana",
        serving,
        directLoopback: selectDirectLoopbackEndpoint({
          publications: grafanaPubs,
          upstream: { port: 3000, protocol: "http" },
        }),
      },
      backend: "compose",
      expectedAddresses: caddyIp ? [caddyIp] : undefined,
    });
  }

  const runtimeProject = runtime.ok
    ? await resolveOpenComposeRuntimeProject({
        runtimeProjects: runtime.runtime,
        project: opts.project,
        cfg: opts.cfg,
        branch: opts.branch,
      })
    : null;
  const targetHost = URL.parse(opts.url)?.hostname.toLowerCase() ?? null;
  let matchedService: string | null =
    opts.targetRaw &&
    opts.targetRaw !== "www" &&
    (addresses.has(opts.targetRaw) ||
      Boolean(runtimeProject?.services.has(opts.targetRaw)))
      ? opts.targetRaw
      : null;
  if (!matchedService && targetHost) {
    for (const [service, urls] of addresses.entries()) {
      if (
        urls.some(
          (candidate) =>
            candidate === opts.url ||
            URL.parse(candidate)?.hostname.toLowerCase() === targetHost
        )
      ) {
        matchedService = service;
        break;
      }
    }
  }
  const selectContainers = () => {
    if (!runtimeProject) {
      return [];
    }
    return matchedService
      ? (runtimeProject.services.get(matchedService)?.containers ?? [])
      : [...runtimeProject.services.values()].flatMap((svc) => svc.containers);
  };
  const runningContainers = selectContainers().filter(
    (container) => container.state === "running"
  );
  const serving: RouteServingState = runtime.ok
    ? runningContainers.length > 0
    : "unknown";
  let directLoopback: DirectLoopbackEndpoint | null = null;
  if (serving === true) {
    const upstreams = extractComposeServiceRouteUpstreams(composeYaml);
    const upstream = resolveRouteUpstream({
      upstreams,
      service: matchedService,
      url: opts.url,
    });
    const dockerPubs = runningContainers.flatMap((container) =>
      extractLoopbackPublicationsFromDockerPorts(container.ports)
    );
    directLoopback = selectDirectLoopbackEndpoint({
      publications: dockerPubs,
      upstream,
    });
  }
  return await inspectRouteStatus({
    route: {
      url: opts.url,
      service: matchedService,
      serving,
      directLoopback,
      devHost: opts.devHost,
    },
    backend: "compose",
    expectedAddresses: caddyIp ? [caddyIp] : undefined,
  });
}

export async function emitOpenOrigin(opts: {
  readonly url: string;
  readonly json: boolean;
  readonly origin: "compose" | "native";
  readonly route?: RouteStatus;
  readonly checkLoopback?: typeof openProxyLoopbackWarning;
  readonly checkResolution?: typeof openUnresolvedHostWarning;
  readonly openerAvailable?: () => boolean;
}): Promise<number> {
  const warning =
    opts.origin === "compose"
      ? await (opts.checkLoopback ?? openProxyLoopbackWarning)({
          url: opts.url,
        })
      : null;
  if (warning) {
    throw new HackCliError({ code: "E_GLOBAL_INFRA_DOWN", message: warning });
  }
  if (opts.route) {
    const hint = buildRouteHint(opts.route);
    if (opts.json) {
      const payload: Record<string, unknown> = {
        url: opts.url,
        serving: opts.route.serving,
        dns: opts.route.dns,
        ...(opts.route.resolved_addresses
          ? { resolved_addresses: opts.route.resolved_addresses }
          : {}),
        ...(opts.route.dns_fix_command
          ? { dns_fix_command: opts.route.dns_fix_command }
          : {}),
        ...(opts.route.loopback_url
          ? { loopback_url: opts.route.loopback_url }
          : {}),
        ...(hint ? { hint } : {}),
      };
      process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
      noteBrowserTargetsForLocalNetworkHint([opts.url]);
      return 0;
    }
    const statusLines = formatRouteStatusLines([opts.route]);
    if (!(opts.openerAvailable ?? urlOpenerAvailable)()) {
      for (const line of statusLines) {
        process.stderr.write(`${line}\n`);
      }
      process.stderr.write(
        "No program to open URLs on this machine (xdg-open is not installed), so open this URL yourself.\n"
      );
      process.stdout.write(`${opts.url}\n`);
      return 0;
    }
    for (const line of statusLines) {
      process.stdout.write(`${line}\n`);
    }
    if (opts.route.serving === false) {
      logger.warn({
        message:
          hint ??
          `${opts.url} is not serving right now (project is stopped; start it with \`hack up\`).`,
      });
      return 0;
    }
    if (hint) {
      logger.warn({ message: hint });
    }
    logger.step({ message: `Opening ${opts.url}` });
    noteBrowserTargetsForLocalNetworkHint([opts.url]);
    return await openUrl(opts.url);
  }
  // A URL whose host has no address is still the right URL, so this is a
  // warning, not a refusal: JSON keeps `url` and adds `dns` and `hint`.
  // Compose origins only, like the loopback check: native routes have their
  // own DNS path and checks, and a native open stays free of host probes.
  const unresolved =
    opts.origin === "compose"
      ? await (opts.checkResolution ?? openUnresolvedHostWarning)({
          url: opts.url,
        })
      : null;
  if (opts.json) {
    process.stdout.write(
      `${JSON.stringify(
        unresolved
          ? { url: opts.url, dns: unresolved.dns, hint: unresolved.hint }
          : { url: opts.url },
        null,
        2
      )}\n`
    );
    noteBrowserTargetsForLocalNetworkHint([opts.url]);
    return 0;
  }
  if (!(opts.openerAvailable ?? urlOpenerAvailable)()) {
    // No desktop here (a server, container or cloud sandbox): the URL is the
    // answer. Stdout carries only the URL, so `url=$(hack open)` works; every
    // note goes to stderr.
    if (unresolved) {
      process.stderr.write(`${unresolved.hint}\n`);
    }
    process.stderr.write(
      "No program to open URLs on this machine (xdg-open is not installed), so open this URL yourself.\n"
    );
    process.stdout.write(`${opts.url}\n`);
    return 0;
  }
  if (unresolved) {
    logger.warn({ message: unresolved.hint });
  }
  logger.step({ message: `Opening ${opts.url}` });
  noteBrowserTargetsForLocalNetworkHint([opts.url]);
  return await openUrl(opts.url);
}

function hasUrlScheme(value: string): boolean {
  return URL_SCHEME_PATTERN.test(value);
}

/**
 * Parses a potentially quoted string value and returns the quote character and inner value.
 */
function parseQuotedValue(valueTrimmed: string): {
  quote: string | null;
  value: string;
} {
  if (
    valueTrimmed.startsWith('"') &&
    valueTrimmed.endsWith('"') &&
    valueTrimmed.length >= 2
  ) {
    return { quote: '"', value: valueTrimmed.slice(1, -1) };
  }
  if (
    valueTrimmed.startsWith("'") &&
    valueTrimmed.endsWith("'") &&
    valueTrimmed.length >= 2
  ) {
    return { quote: "'", value: valueTrimmed.slice(1, -1) };
  }
  return { quote: null, value: valueTrimmed };
}

/**
 * Normalizes a relative path by removing "./" prefix if present.
 */
function normalizeRelativePath(relRaw: string): string {
  if (relRaw === ".") {
    return ".";
  }
  if (relRaw.startsWith("./")) {
    return relRaw.slice(2);
  }
  return relRaw;
}

/**
 * Resolves the log output format based on options.
 */
function resolveLogFormat(opts: {
  readonly json: boolean;
  readonly pretty: boolean | undefined;
}): "json" | "pretty" | "plain" {
  if (opts.json) {
    return "json";
  }
  if (opts.pretty) {
    return "pretty";
  }
  return "plain";
}

/**
 * Resolves the raw host from target input for the open command.
 */
function resolveRawHost(opts: {
  readonly targetRaw: string;
  readonly devHost: string;
}): string {
  if (opts.targetRaw === "" || opts.targetRaw === "www") {
    return opts.devHost;
  }
  if (opts.targetRaw.includes(".")) {
    return opts.targetRaw;
  }
  return `${opts.targetRaw}.${opts.devHost}`;
}

/**
 * Resolves the final URL to open based on target input.
 */
async function resolveOpenGrafanaHost(
  target: string
): Promise<string | undefined> {
  if (target !== "logs") {
    return undefined;
  }
  if (!(await resolveGlobalLoggingForHome()).enabled) {
    throw new HackCliError({
      code: LOGGING_OFF_CODE,
      message: renderLoggingOffMessage({ feature: "Grafana (hack open logs)" }),
    });
  }
  const host = await resolveInstalledGrafanaHost();
  if (!host) {
    throw new CliUsageError(
      "Cannot identify a configured global Grafana route; review the global logging Compose file or pass an explicit URL."
    );
  }
  return host;
}

export function resolveOpenUrl(opts: {
  readonly grafanaHost?: string;
  readonly targetRaw: string;
  readonly resolvedHost: string;
  /**
   * The native HTTPS frontend's port when the project runs on the native
   * backend; 443 and null stay implicit, any other port is written out.
   */
  readonly httpsPort?: number | null;
}): string {
  if (opts.targetRaw === "logs") {
    return `https://${opts.grafanaHost ?? DEFAULT_GRAFANA_HOST}`;
  }
  if (hasUrlScheme(opts.targetRaw)) {
    return opts.targetRaw;
  }
  return runtimeHostUrl({
    host: opts.resolvedHost,
    httpsPort: opts.httpsPort,
  });
}

/**
 * On the native backend a project host is served by native's own HTTPS
 * frontend, which may listen on another port (for example 18443). The target
 * is checked first: Grafana and full URLs never consult the native runtime.
 */
async function startupOpenOrigin(opts: {
  readonly target: string;
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly branch: string | null;
}): Promise<string | null> {
  const runtime = resolveNativeRuntimeSelection();
  if (!(runtime && openTargetIsProjectHost(opts.target))) {
    return null;
  }
  const scope = {
    projectRoot: opts.project.projectRoot,
    projectDir: opts.project.projectDir,
    nativeHome: runtime.home,
    branch: opts.branch,
  };
  if (!(await nativeProjectStartupPending(scope))) {
    return null;
  }
  const snapshot = await nativeStartupProjectPs({ runtime, scope });
  const ports = snapshot?.ports?.filter(
    (port) =>
      port.state === "observed" &&
      (!opts.target || port.service === opts.target)
  );
  if (ports?.length === 1) {
    return `http://127.0.0.1:${ports[0]?.port}`;
  }
  throw new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message:
      "Native project is still starting. The requested address is not available yet.",
  });
}

async function resolveNativeOpenPort(opts: {
  readonly targetRaw: string;
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
}): Promise<{ readonly native: boolean; readonly httpsPort?: number | null }> {
  if (
    !openTargetIsProjectHost(opts.targetRaw) ||
    resolveNativeRuntimeSelection() === null
  ) {
    return { native: false };
  }
  return { native: true, httpsPort: await resolveNativeProjectHttpsPort(opts) };
}

async function resolveNativeProjectHttpsPort(opts: {
  readonly project: Awaited<ReturnType<typeof resolveProjectForArgs>>;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
}): Promise<number | null> {
  const host = await resolveNativeHostSettings({
    env: process.env,
    projectName: await resolveComposeProjectName({
      project: opts.project,
      cfg: opts.cfg,
    }),
    projectRoot: opts.project.projectRoot,
  });
  return host.https?.httpsPort ?? null;
}

/** Whether `hack open <target>` names a project host, not Grafana or a URL. */
function openTargetIsProjectHost(targetRaw: string): boolean {
  return targetRaw !== "logs" && !hasUrlScheme(targetRaw);
}
