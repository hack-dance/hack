import { spawn } from "node:child_process";
import { isAbsolute } from "node:path";
import { fileURLToPath } from "node:url";
import {
  isNativeAdmissionRefusal,
  type NativeAdmissionRefusal,
  nativeAdmissionRefusalMessage,
  nativeAdmissionUnreadMessage,
} from "../backends/native-admission-refusal.ts";
import {
  type NativeHotReloadNotice,
  parseNativeHotReloadNotice,
  renderNativeHotReloadNotice,
} from "../backends/native-hot-reload-notice.ts";
import {
  type ImageFailure,
  imageBatchFailures,
  NativeImageBatchError,
  NativeImageBlocker,
  type NativeImageBlockerDetail,
  nativeImageBlockerDetail,
} from "../backends/native-image-policy.ts";
import {
  type NativeProfileNotice,
  parseNativeProfileNotice,
  renderNativeProfileNotice,
} from "../backends/native-profile-selection.ts";
import type { NativeBuildSettlement } from "../backends/native-project-builds.ts";
import {
  nativeFailureAfterStarted,
  nativeFailureRetryNotice,
} from "../backends/native-project-observe.ts";
import {
  NATIVE_ADMISSION_REJECTED,
  nativeBridgeCapacityGuidance,
  nativeIdlePoolNote,
  nativeProviderPinMessage,
} from "../backends/native-runtime-client.ts";
import {
  isNativeStartLeaseRefusal,
  NATIVE_START_LEASE_BUSY,
  nativeStartLeaseRefusal,
  nativeStartLeaseWaitLine,
} from "../backends/native-start-lease.ts";
import { CliUsageError } from "../cli/command.ts";
import {
  ownerCheckoutArgs,
  runWithOwnerCheckout,
} from "../cli/selected-checkout.ts";
import { writeLifecycleStarted } from "../ui/lifecycle-closing.ts";
import { formatDuration } from "../ui/text-output.ts";
import {
  noteActivityFailedServices,
  suppressActivityRecording,
} from "./activity-log.ts";
import type { BranchDroppedSites } from "./branch-hosts.ts";
import { currentLauncherCommand } from "./candidate-launcher.ts";
import { hackReexecEnvironment } from "./child-environment.ts";
import {
  ClosedCliError,
  emitCliResult,
  errorResult,
  HACK_ERROR_CODES,
  HackCliError,
  type HackErrorCode,
  okResult,
} from "./cli-result.ts";
import {
  acceptUpTimingOwnerRelay,
  beginUpTiming,
  closeUpTimingOwnerRelay,
  completeUpTimings,
  upTimingOwnerRelay,
} from "./command-timings.ts";
import { isRecord } from "./guards.ts";
import {
  type NativeAppendRollback,
  nativeAppendRollbackMessage,
  readNativeAppendRollback,
} from "./native-append-cancellation.ts";
import {
  isNativeDetachedStartPhase,
  NATIVE_DETACHED_HEARTBEAT_MS,
  NativeDetachedStartDeadline,
  type NativeDetachedStartLimits,
  type NativeDetachedStartPhase,
  resolveNativeDetachedStartLimits,
} from "./native-detached-start-deadline.ts";
import {
  captureNativeOwnerStderr,
  discardNativeOwnerStderr,
  type NativeOwnerDiagnosticScope,
  OWNER_STDERR_ARGUMENT,
  retireNativeOwnerStderr,
  saveNativeOwnerStderr,
} from "./native-detached-stderr.ts";
import { NATIVE_ROOT_DOTENV_IGNORED_NOTICE } from "./native-environment-notices.ts";
import {
  NATIVE_BUILD_COPY_PRIVATE_RECOVERY,
  NATIVE_BUILDER_NOT_PREPARED,
  nativeBuilderMissingDetachedRefusal,
} from "./native-image-builder.ts";
import {
  isNativeInPlaceRestartOutcome,
  NATIVE_IN_PLACE_RESTART_FAILED,
  NativeInPlaceRestartFailedError,
} from "./native-in-place-restart-failure.ts";
import {
  isNativeExitedServices,
  NATIVE_SERVICE_EXITED,
  type NativeExitedService,
  NativeServiceExitedError,
} from "./native-service-exited.ts";
import {
  NATIVE_AUTHORED_ATTEMPT_LIMIT,
  NativeAuthoredAttemptLimitError,
  nativeStartOutcomeUnknown,
} from "./native-up-refusals.ts";
import {
  formatRouteStatusLines,
  type HostAddressLookupResult,
  inspectRoutesStatus,
  type RouteServingState,
  type RouteStatus,
} from "./route-status.ts";

import {
  activeRuntimeEngine,
  bindStandardNative,
  type EngineSelection,
  runtimeEngineScope,
  standardNativeBinding,
  standardNativeIdentity,
} from "./runtime-engine.ts";

export const NATIVE_DETACHED_OWNER_ARGUMENT =
  "--internal-native-detached-owner";

// The private owner consumes this once before loading the CLI. Do not make
// the decision an environment override for hooks or nested Hack commands.
const OWNER_SELECTION = "HACK_INTERNAL_NATIVE_OWNER_SELECTION";

export function sendOwnerSelection(env: Record<string, string>): void {
  const { engine, engine_source } = activeRuntimeEngine();
  if (engine !== "native") {
    throw new Error("Missing native owner selection.");
  }
  env[OWNER_SELECTION] = JSON.stringify({
    source: engine_source,
    binding: standardNativeBinding(),
  });
}

export function takeOwnerSelection(
  env: Record<string, string | undefined>
): EngineSelection {
  const raw = env[OWNER_SELECTION];
  Reflect.deleteProperty(env, OWNER_SELECTION);
  let value: unknown;
  try {
    value = JSON.parse(raw ?? "");
  } catch {
    value = null;
  }
  if (isRecord(value)) {
    const { source, binding } = value;
    if (
      source === "default" &&
      isRecord(binding) &&
      typeof binding.binary === "string" &&
      isAbsolute(binding.binary) &&
      typeof binding.home === "string" &&
      isAbsolute(binding.home)
    ) {
      return bindStandardNative(binding.binary, binding.home);
    }
    if (
      binding === undefined &&
      (source === "environment" || source === "project" || source === "global")
    ) {
      return { engine: "native", engine_source: source };
    }
  }
  throw new Error("Invalid native owner selection.");
}

function detachedOwnerEnvironment() {
  const env = hackReexecEnvironment(process.env);
  if (standardNativeIdentity !== undefined) {
    sendOwnerSelection(env);
  }
  return env;
}
const SHELL_VARIABLE_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;

type Ready = {
  readonly project: string;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly address?: string;
  readonly started: readonly string[];
  readonly warnings?: readonly string[];
  readonly completed?: readonly string[];
  /** Absent from an older owner: `ready`. */
  readonly readiness?: "warming" | "ready";
  readonly warming?: readonly string[];
  /**
   * Experimental (HACK-3478): the run was restarted in place by its live
   * owner under the strict contract (every service ready), not replaced.
   */
  readonly restart?: "in-place";
};
let publishReady: ((ready: Ready) => void) | undefined;
let publishImageBlocker:
  | ((
      detail: NativeImageBlockerDetail | readonly ImageFailure[]
    ) => Promise<void>)
  | undefined;
let publishImageDownloadWait: ((reference: string | null) => void) | undefined;
let publishImageNotice: ((notice: string) => void) | undefined;
let publishProfileNotice: ((notice: NativeProfileNotice) => void) | undefined;
let publishBranchDropped: ((details: BranchDroppedSites) => void) | undefined;
let publishHotReload: ((notice: NativeHotReloadNotice) => void) | undefined;
let publishSupersededFailure: ((record: unknown) => void) | undefined;
let publishShellVariables:
  | ((names: readonly string[], ignoredRootDotenv?: boolean) => void)
  | undefined;
type StartupFailure = {
  readonly code: string;
  readonly causeCode?: string;
  readonly message?: string;
  readonly service?: string;
  /** Names only: services whose process failed during startup. Never their output. */
  readonly failedServices?: readonly string[];
  /** Only with `code: "service_exited"`: names and exit codes, never output. */
  readonly exitedServices?: readonly NativeExitedService[];
  readonly startupPhase?: "static-preflight";
  /**
   * Only with `code: "admission_rejected"` (HACK-3001): why the runtime refused
   * to boot its VM, as closed kinds and numbers. The launcher writes the
   * sentences from it, so no text for them crosses IPC.
   */
  readonly admission?: NativeAdmissionRefusal;
};
let publishFailure: ((failure: StartupFailure) => Promise<void>) | undefined;
let publishAppendCancelled: (() => Promise<void>) | undefined;
let publishProgress:
  | ((
      phase: Exclude<NativeDetachedStartPhase, "launching">,
      appendRollback?: NativeAppendRollback
    ) => void)
  | undefined;
type BuildProgress = NativeBuildSettlement & {
  readonly kind: "build-settled";
};
let publishBuildProgress: ((event: BuildProgress) => void) | undefined;
type UnitProgress =
  | { readonly kind: "pool-ready" }
  | { readonly kind: "image-ready"; readonly reference: string }
  | { readonly kind: "service-started"; readonly service: string };
let publishUnitProgress: ((event: UnitProgress) => void) | undefined;
const IMAGE_REFERENCE = /^[A-Za-z0-9._:/@-]{1,512}$/;

function unitProgressLine(value: unknown): string | undefined {
  if (!isRecord(value)) {
    return;
  }
  const count = Object.keys(value).length;
  if (value.kind === "pool-ready" && count === 1) {
    return "Pool: ready";
  }
  if (
    value.kind === "image-ready" &&
    count === 2 &&
    typeof value.reference === "string" &&
    IMAGE_REFERENCE.test(value.reference)
  ) {
    return `Image ${value.reference}: ready`;
  }
  if (
    value.kind === "service-started" &&
    count === 2 &&
    typeof value.service === "string" &&
    FAILURE_SERVICE.test(value.service)
  ) {
    return `Service ${value.service}: started`;
  }
  return;
}

/** Completion only. Phase transitions and image heartbeats still drive the deadline. */
export function nativeDetachedUnitFinished(event: UnitProgress): void {
  publishUnitProgress?.(event);
}
let workingImages: readonly string[] = [];
export function reportNativeImageWork(images: readonly string[]): void {
  workingImages = images;
}
let progressHeartbeat: ReturnType<typeof setInterval> | undefined;
let heartbeatIntervalMs = NATIVE_DETACHED_HEARTBEAT_MS;

/** Test fixtures may report image-work heartbeats faster than every 30 s. */
export function setNativeDetachedHeartbeatIntervalForTests(ms: number): void {
  heartbeatIntervalMs = ms;
}

function stopProgressHeartbeat(): void {
  clearInterval(progressHeartbeat);
  progressHeartbeat = undefined;
}

/**
 * Report a startup phase to the launcher (HACK-2351): its name only. While the
 * owner is in `images` (bounded build and load requests) it repeats that
 * report as a heartbeat, so the launcher does not count image work against its
 * budget. A foreground start has no launcher and reports nothing.
 */
export function nativeDetachedUpProgress(
  phase: string,
  appendRollback?: NativeAppendRollback
): void {
  if (!(publishProgress && isNativeDetachedStartPhase(phase))) {
    return;
  }
  stopProgressHeartbeat();
  publishProgress(phase, appendRollback);
  if (phase === "images") {
    const report = publishProgress;
    progressHeartbeat = setInterval(
      () => report("images"),
      heartbeatIntervalMs
    );
    progressHeartbeat.unref?.();
  }
}

/** The exact append owner confirmed no effect or completed scoped rollback. */
export async function nativeDetachedUpAppendCancelled(): Promise<void> {
  await publishAppendCancelled?.();
}
const FAILURE_CODE = /^[a-z][a-z0-9_]{0,63}$/;
const FAILURE_MESSAGE = /^[\x20-\x7e]{1,400}$/;
const FAILURE_SERVICE = /^[A-Za-z0-9_.-]{1,128}$/;
const FAILED_SERVICES_LIMIT = 32;
const MAX_BUILD_DURATION_MS = 24 * 60 * 60 * 1000;

function isBuildProgress(value: unknown): value is BuildProgress {
  return (
    isRecord(value) &&
    value.kind === "build-settled" &&
    Object.keys(value).length === 4 &&
    Array.isArray(value.services) &&
    value.services.length > 0 &&
    value.services.length <= FAILED_SERVICES_LIMIT &&
    value.services.every(
      (name: unknown) => typeof name === "string" && FAILURE_SERVICE.test(name)
    ) &&
    typeof value.durationMs === "number" &&
    Number.isFinite(value.durationMs) &&
    value.durationMs >= 0 &&
    value.durationMs <= MAX_BUILD_DURATION_MS &&
    (value.outcome === "built" ||
      value.outcome === "reused" ||
      value.outcome === "failed" ||
      value.outcome === "cancelled")
  );
}

export function nativeBuildProgressLine(event: NativeBuildSettlement): string {
  return `Build ${event.services.join(", ")}: ${event.outcome} in ${formatDuration(event.durationMs)}`;
}

/** A completion event carries names and timing only, without advancing the phase clock. */
export function nativeDetachedUpBuildProgress(
  event: NativeBuildSettlement
): void {
  const packet: BuildProgress = {
    kind: "build-settled",
    services: event.services.slice(0, FAILED_SERVICES_LIMIT),
    durationMs: event.durationMs,
    outcome: event.outcome,
  };
  if (publishBuildProgress && isBuildProgress(packet)) {
    publishBuildProgress(packet);
  }
}

let failedStartupServices: readonly string[] = [];

/**
 * A refusal raised before the detached owner started any VM work: the same
 * closed CLI error the foreground command would print (HACK-2339), and, for
 * a failed lifecycle hook, the lines the foreground printed about it.
 */
type PrestartRefusal = {
  readonly error: "hack" | "closed" | "usage";
  /** Registered `HackErrorCode`; only for `error: "hack"`. */
  readonly code?: string;
  readonly message: string;
  /** JSON detail of a `HackCliError`, bounded; never for other errors. */
  readonly detail?: unknown;
  /** The failed lifecycle hook's step line, output tail and failure line. */
  readonly hook?: readonly string[];
};
let publishPrestartRefusal:
  | ((refusal: PrestartRefusal) => Promise<void>)
  | undefined;
/** True while the owner is in `up`'s checks before any VM work. */
let prestart = false;
let failedHookLines: readonly string[] = [];
/** A control character other than tab or newline (escape sequences included). */
const CONTROL = /[^\P{Cc}\t\n]/u;
/** A control character other than tab: a hook line never holds a newline. */
const HOOK_CONTROL = /[^\P{Cc}\t]/u;
const HOOK_CONTROLS = /[^\P{Cc}\t]/gu;
/**
 * Above every bounded closed diagnostic, such as a source-size refusal that
 * names ten paths of up to 4096 characters each.
 */
const REFUSAL_MESSAGE_LIMIT = 64 * 1024;
const REFUSAL_DETAIL_LIMIT = 16 * 1024;
const HOOK_LINE_LIMIT = 500;
const HOOK_LINES_LIMIT = 60;
const HOOK_OUTPUT_TAIL = 40;

/**
 * What the launcher says when its owner's channel closed with no result and no
 * failure report: the owner was killed, crashed, or failed with an error that
 * is not a closed report. The launcher then knows nothing about what the start
 * left, so the text claims nothing (HACK-3012: it used to say that retained
 * owners and recovery evidence were preserved, also when nothing was kept).
 */
export const NATIVE_DETACHED_UNCONFIRMED =
  "Native detached startup was not confirmed: the start ended without reporting a result. Run hack ps to see what it left. If hack ps shows a run or retained state of this project, run hack down first, then start again.";

/** One display line: no control characters but tabs, bounded. */
function hookLine(value: string): string {
  return value.replace(HOOK_CONTROLS, "").slice(0, HOOK_LINE_LIMIT);
}

/**
 * Marks the phase of a detached owner's `up` in which a closed refusal
 * reaches the launcher as the foreground would print it; outside it nothing
 * changes. For a Compose-format project that is the pre-VM phase, from its
 * first project check until runtime work starts: a later failure crosses as
 * the runtime's validated detail. For a native-format project it is the whole
 * start (HACK-3012): its closed start error says what the start left behind
 * and which cause the graph owner named, so it is sent for every outcome.
 */
export function nativeDetachedUpPrestart(active: boolean): void {
  if (!publishPrestartRefusal) {
    return;
  }
  prestart = active;
  if (!active) {
    failedHookLines = [];
  }
}

/** Whether a lifecycle hook's output tail is kept: a detached owner before VM work. */
export function nativeDetachedUpKeepsHookOutput(): boolean {
  return publishPrestartRefusal !== undefined && prestart;
}

/**
 * Record the lines the foreground printed for a failed lifecycle hook: its
 * step line, the last lines of its output and its failure line. Kept only in
 * a detached owner's pre-VM phase, and sent only with that phase's refusal;
 * the launcher writes them to stderr, never into `--json` (HACK-2311).
 */
export function nativeDetachedUpHookFailed(opts: {
  readonly step: string;
  readonly output: readonly string[];
  readonly failure: string;
}): void {
  if (!(publishPrestartRefusal && prestart)) {
    return;
  }
  failedHookLines = [
    opts.step,
    ...opts.output.slice(-HOOK_OUTPUT_TAIL),
    opts.failure,
  ].map(hookLine);
}

/** The closed CLI error the foreground would print, or undefined for any other error. */
function prestartRefusal(error: unknown): PrestartRefusal | undefined {
  const hook = failedHookLines.length > 0 ? failedHookLines : undefined;
  if (error instanceof HackCliError) {
    const detail =
      error.detail === undefined ? undefined : JSON.stringify(error.detail);
    return {
      error: "hack",
      code: error.code,
      message: error.message,
      ...(detail !== undefined && detail.length <= REFUSAL_DETAIL_LIMIT
        ? { detail: JSON.parse(detail) as unknown }
        : {}),
      ...(hook ? { hook } : {}),
    };
  }
  if (error instanceof CliUsageError || error instanceof ClosedCliError) {
    return {
      error: error instanceof CliUsageError ? "usage" : "closed",
      message: error.message,
      ...(hook ? { hook } : {}),
    };
  }
  return;
}

function isRefusalMessage(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= REFUSAL_MESSAGE_LIMIT &&
    !CONTROL.test(value)
  );
}

/** A registered code for a `HackCliError`; no code or detail for the others. */
function isRefusalIdentity(value: Record<string, unknown>): boolean {
  if (value.error === "hack") {
    return (
      typeof value.code === "string" &&
      (HACK_ERROR_CODES as readonly string[]).includes(value.code) &&
      (value.detail === undefined ||
        JSON.stringify(value.detail).length <= REFUSAL_DETAIL_LIMIT)
    );
  }
  return (
    (value.error === "closed" || value.error === "usage") &&
    value.code === undefined &&
    value.detail === undefined
  );
}

function isHookLines(value: unknown): boolean {
  return (
    value === undefined ||
    (Array.isArray(value) &&
      value.length > 0 &&
      value.length <= HOOK_LINES_LIMIT &&
      value.every(
        (line) =>
          typeof line === "string" &&
          line.length <= HOOK_LINE_LIMIT &&
          !HOOK_CONTROL.test(line)
      ))
  );
}

function isPrestartRefusal(value: unknown): value is PrestartRefusal {
  return (
    isRecord(value) &&
    Object.keys(value).every((key) =>
      ["error", "code", "message", "detail", "hook"].includes(key)
    ) &&
    isRefusalMessage(value.message) &&
    isRefusalIdentity(value) &&
    isHookLines(value.hook)
  );
}

/** Written instead of a failed hook's lines when stderr is not a terminal. */
export const NATIVE_HOOK_OUTPUT_TERMINAL_ONLY =
  "The failed lifecycle hook's output is shown only on a terminal; run hack up without -d in a terminal to see it.";

/**
 * What the launcher writes to stderr for a failed hook. Its lines only on a
 * terminal, as the foreground printed them: hook output may carry values,
 * and a non-terminal stderr is often captured (for example as an agent tool's
 * result). Otherwise one fixed line says how to see them. Never stdout.
 */
export function nativePrestartHookLines(opts: {
  readonly lines: readonly string[] | undefined;
  readonly terminal: boolean;
}): readonly string[] {
  if (!opts.lines?.length) {
    return [];
  }
  return opts.terminal ? opts.lines : [NATIVE_HOOK_OUTPUT_TERMINAL_ONLY];
}

/** Write the failed hook's stderr lines and return the refusal's error. */
function reportPrestartRefusal(refusal: PrestartRefusal): Error {
  for (const line of nativePrestartHookLines({
    lines: refusal.hook,
    terminal: process.stderr.isTTY === true,
  })) {
    process.stderr.write(`${line}\n`);
  }
  return prestartRefusalError(refusal);
}

/** The launcher's error for a validated pre-VM refusal: the foreground's own class. */
function prestartRefusalError(refusal: PrestartRefusal): Error {
  if (refusal.error === "hack") {
    return new HackCliError({
      code: refusal.code as HackErrorCode,
      message: refusal.message,
      ...(refusal.detail === undefined ? {} : { detail: refusal.detail }),
    });
  }
  return refusal.error === "usage"
    ? new CliUsageError(refusal.message)
    : new ClosedCliError(refusal.message);
}

/**
 * Record which services failed during a detached startup. Names only: the
 * owner has no terminal, and service output never crosses IPC.
 */
export function nativeDetachedUpFailedServices(names: readonly string[]): void {
  // Only a detached owner reports names; a foreground start keeps none.
  if (!publishFailure) {
    return;
  }
  failedStartupServices = [...new Set(names)]
    .filter((name) => FAILURE_SERVICE.test(name))
    .sort()
    .slice(0, FAILED_SERVICES_LIMIT);
}

/** Only the runtime's validated fixed detail crosses IPC; never an Error's text or logs. */
export async function nativeDetachedUpFailure(error: unknown): Promise<void> {
  if (!publishFailure) {
    return;
  }
  if (error instanceof NativeImageBatchError) {
    await publishImageBlocker?.(error.failures);
    return;
  }
  if (error instanceof NativeImageBlocker) {
    await publishImageBlocker?.(error.observation);
    return;
  }
  if (error instanceof NativeAuthoredAttemptLimitError) {
    await publishFailure({ code: NATIVE_AUTHORED_ATTEMPT_LIMIT });
    return;
  }
  // An in-place restart's closed outcome; the launcher rebuilds its report.
  if (error instanceof NativeInPlaceRestartFailedError) {
    await publishFailure({
      code: NATIVE_IN_PLACE_RESTART_FAILED,
      causeCode: error.outcome,
    });
    return;
  }
  let runtimeError = error;
  if (error instanceof NativeServiceExitedError) {
    const failure: StartupFailure = {
      code: NATIVE_SERVICE_EXITED,
      exitedServices: error.exited,
      ...(error.alsoFailed.length > 0
        ? { failedServices: error.alsoFailed }
        : {}),
      ...(error.nativeCode ? { causeCode: error.nativeCode } : {}),
    };
    if (isStartupFailure(failure)) {
      await publishFailure(failure);
      return;
    }
    // Not admissible over IPC: report the runtime failure it replaced, as
    // before the service-exited reason existed.
    runtimeError = error.original;
  }
  const { nativeRuntimeFailure } = await import(
    "../backends/native-runtime-client.ts"
  );
  const failure = nativeRuntimeFailure(runtimeError);
  const closed = closedStartupFailure(runtimeError, failure);
  if (closed) {
    await publishFailure(closed);
    return;
  }
  if (isStartupFailure(failure)) {
    await publishFailure(
      failedStartupServices.length > 0 && failure.service === undefined
        ? { ...failure, failedServices: failedStartupServices }
        : failure
    );
    return;
  }
  // In the phase `nativeDetachedUpPrestart` marks, a closed refusal is exactly
  // what the foreground would print (HACK-2339, HACK-3012); anything else,
  // and anything outside it, stays unconfirmed.
  const refusal = prestart ? prestartRefusal(runtimeError) : undefined;
  if (refusal && isPrestartRefusal(refusal)) {
    await publishPrestartRefusal?.(refusal);
  }
}

/**
 * Only the start's own lease refusal crosses IPC as {@link NATIVE_START_LEASE_BUSY},
 * with the runtime's closed holder sentence (HACK-2724).
 */
function startLeaseFailure(
  error: unknown,
  message: string | undefined
): StartupFailure | undefined {
  if (!isNativeStartLeaseRefusal(error)) {
    return;
  }
  const failure = {
    code: NATIVE_START_LEASE_BUSY,
    ...(message ? { message } : {}),
  };
  return isStartupFailure(failure) ? failure : undefined;
}

/**
 * A failure reported in its own closed form instead of the runtime's detail:
 * the start's lease refusal (HACK-2724), or a start the runtime refused before
 * booting its VM (HACK-3001). For the second only the code and the closed
 * reasons cross IPC; the launcher writes the sentences from them.
 */
function closedStartupFailure(
  error: unknown,
  failure:
    | {
        readonly code: string;
        readonly message?: string;
        readonly admission?: NativeAdmissionRefusal;
      }
    | undefined
): StartupFailure | undefined {
  const lease = startLeaseFailure(error, failure?.message);
  if (lease || !failure?.admission) {
    return lease;
  }
  const refused = { code: failure.code, admission: failure.admission };
  return isStartupFailure(refused) ? refused : undefined;
}

function isStartupFailure(value: unknown): value is StartupFailure {
  return (
    isRecord(value) &&
    Object.keys(value).every((key) =>
      [
        "code",
        "causeCode",
        "message",
        "service",
        "failedServices",
        "exitedServices",
        "startupPhase",
        "admission",
      ].includes(key)
    ) &&
    // An admission refusal belongs to exactly its own code.
    (value.admission === undefined ||
      (value.code === NATIVE_ADMISSION_REJECTED &&
        isNativeAdmissionRefusal(value.admission))) &&
    // Exited services belong to exactly the service-exited reason.
    (value.exitedServices === undefined
      ? value.code !== NATIVE_SERVICE_EXITED
      : value.code === NATIVE_SERVICE_EXITED &&
        isNativeExitedServices(value.exitedServices)) &&
    typeof value.code === "string" &&
    FAILURE_CODE.test(value.code) &&
    (value.causeCode === undefined ||
      (typeof value.causeCode === "string" &&
        FAILURE_CODE.test(value.causeCode))) &&
    (value.message === undefined ||
      (typeof value.message === "string" &&
        FAILURE_MESSAGE.test(value.message))) &&
    (value.service === undefined ||
      (typeof value.service === "string" &&
        FAILURE_SERVICE.test(value.service))) &&
    (value.failedServices === undefined ||
      (Array.isArray(value.failedServices) &&
        value.failedServices.length > 0 &&
        value.failedServices.length <= FAILED_SERVICES_LIMIT &&
        value.failedServices.every(
          (name) => typeof name === "string" && FAILURE_SERVICE.test(name)
        ))) &&
    (value.startupPhase === undefined ||
      value.startupPhase === "static-preflight")
  );
}

/** The error for a validated startup failure or pre-VM refusal message, if it is one. */
function startupRefusal(value: unknown): Error | undefined {
  const failure = startupFailureMessage(value);
  if (failure) {
    return startupFailureError(failure);
  }
  const refusal = prestartRefusalMessage(value);
  return refusal ? reportPrestartRefusal(refusal) : undefined;
}

function prestartRefusalMessage(value: unknown): PrestartRefusal | undefined {
  return isRecord(value) &&
    Object.keys(value).length === 2 &&
    value.kind === "prestart-refusal" &&
    isPrestartRefusal(value.data)
    ? value.data
    : undefined;
}

function startupFailureMessage(value: unknown): StartupFailure | undefined {
  return isRecord(value) &&
    Object.keys(value).length === 2 &&
    value.kind === "failure" &&
    isStartupFailure(value.data)
    ? value.data
    : undefined;
}

/** The launcher's error for an owner's service-exited report (HACK-2194). */
function serviceExitedError(
  failure: StartupFailure
): NativeServiceExitedError | undefined {
  if (failure.code !== NATIVE_SERVICE_EXITED || !failure.exitedServices) {
    return;
  }
  // The owner confirmed the failed start's cleanup before reporting it.
  return new NativeServiceExitedError({
    exited: failure.exitedServices,
    ...(failure.failedServices ? { alsoFailed: failure.failedServices } : {}),
    ...(failure.causeCode ? { nativeCode: failure.causeCode } : {}),
    detached: true,
    // As every other detached startup failure says: the pool outlives it.
    note: nativeIdlePoolNote(),
  });
}

/**
 * The launcher's error for a start the runtime refused before booting its VM
 * (HACK-3001). Nothing was started and nothing is retained, so it names no
 * hack ps, no retained owner and no pool to stop: the reasons and their
 * numbers are the report, and `up --json` carries them as fields.
 */
function admissionRefusedError(
  failure: StartupFailure
): HackCliError | undefined {
  if (failure.code !== NATIVE_ADMISSION_REJECTED) {
    return;
  }
  if (!failure.admission) {
    // A runtime from another release: refused all the same, reasons unread.
    return new HackCliError({
      code: "E_STARTUP_INCOMPLETE",
      message: nativeAdmissionUnreadMessage(currentLauncherCommand(["doctor"])),
      detail: { nativeCode: failure.code },
    });
  }
  return new HackCliError({
    code: "E_STARTUP_INCOMPLETE",
    message: nativeAdmissionRefusalMessage(failure.admission),
    detail: { nativeCode: failure.code, admission: failure.admission },
  });
}

/** A failure whose own error is the whole report, or undefined for the rest. */
function wholeReportError(failure: StartupFailure): HackCliError | undefined {
  return (
    serviceExitedError(failure) ??
    admissionRefusedError(failure) ??
    inPlaceRestartReport(failure)
  );
}

/** An in-place restart's closed outcome, as its owner reported it. */
function inPlaceRestartReport(
  failure: StartupFailure
): HackCliError | undefined {
  return failure.code === NATIVE_IN_PLACE_RESTART_FAILED &&
    isNativeInPlaceRestartOutcome(failure.causeCode)
    ? new NativeInPlaceRestartFailedError(failure.causeCode)
    : undefined;
}

function startupFailureError(failure: StartupFailure): HackCliError {
  noteActivityFailedServices([
    ...(failure.exitedServices?.map((exited) => exited.service) ?? []),
    ...(failure.failedServices ?? []),
    failure.service,
  ]);
  const reported = wholeReportError(failure);
  if (reported) {
    return reported;
  }
  if (failure.code === NATIVE_AUTHORED_ATTEMPT_LIMIT) {
    return new NativeAuthoredAttemptLimitError();
  }

  if (failure.code === "provider_pin_changed") {
    return new HackCliError({
      code: "E_STARTUP_INCOMPLETE",
      message: `Native detached startup refused (provider_pin_changed); ${nativeProviderPinMessage()}`,
    });
  }
  if (failure.code === NATIVE_BUILDER_NOT_PREPARED) {
    // A detached owner passes only the code; the remedy is the same sentence
    // the foreground refusal, setup and doctor print.
    return new HackCliError({
      code: "E_STARTUP_INCOMPLETE",
      message: `${nativeBuilderMissingDetachedRefusal()} ${nativeIdlePoolNote()}`,
    });
  }
  if (failure.code === NATIVE_START_LEASE_BUSY) {
    // The start's own lease wait expired: nothing was admitted, and the pool
    // belongs to whoever holds the lock. Name the holder and a plain retry, not
    // hack ps or a pool stop (HACK-2724).
    return new HackCliError({
      code: "E_STARTUP_INCOMPLETE",
      message: nativeStartLeaseRefusal({
        nativeMessage: failure.message,
        command: "hack up -d",
      }),
    });
  }
  let detail = "";
  if (failure.message) {
    detail = failure.service
      ? ` Service ${failure.service}: ${failure.message}`
      : ` Runtime: ${failure.message}`;
  } else if (failure.service) {
    detail = ` Service: ${failure.service}.`;
  }
  if (failure.startupPhase === "static-preflight") {
    return new HackCliError({
      code: "E_STARTUP_INCOMPLETE",
      message: `Native detached startup refused (${failure.code}); nothing was started.${detail} Fix the reported configuration and retry; run hack doctor --native-preflight to list every static blocker.`,
    });
  }
  const failed = failure.failedServices?.length
    ? ` Failed during startup: ${failure.failedServices.join(", ")}. A detached start does not keep service output; run hack up without -d in a terminal to see each failed service's last lines (managed values redacted, not saved).`
    : "";
  const code = failure.causeCode ?? failure.code;
  const bridgeGuidance = nativeBridgeCapacityGuidance(failure);
  const recovery =
    code === "native_build_copy_private"
      ? `\n${NATIVE_BUILD_COPY_PRIVATE_RECOVERY}\n`
      : " ";
  return new HackCliError({
    ...(failure.causeCode
      ? {
          detail: {
            nativeCode: failure.code,
            causeCode: failure.causeCode,
            ...(failure.message ? { message: failure.message } : {}),
          },
        }
      : {}),
    code:
      code === "graph_starting"
        ? "E_NATIVE_STILL_STARTING"
        : "E_STARTUP_INCOMPLETE",
    message: `Native detached startup failed (${code}); inspect hack ps before retrying; retained owners and recovery evidence are preserved.${detail}${failed}${recovery}${bridgeGuidance ? `${bridgeGuidance} ` : ""}${nativeIdlePoolNote()}`,
  });
}

/**
 * Hands a profile notice to the launcher when this is a detached owner, whose
 * stderr is not shown; false otherwise, so the caller prints it itself.
 */
export function nativeDetachedUpProfileNotice(
  notice: NativeProfileNotice
): boolean {
  if (!publishProfileNotice) {
    return false;
  }
  publishProfileNotice(notice);
  return true;
}

/**
 * Prints an owner's validated profile notice; true when `value` was one
 * (shown or dropped), so the launcher handles nothing else for it.
 */
function writeProfileNotice(value: unknown): boolean {
  if (!(isRecord(value) && value.kind === "profile-notice")) {
    return false;
  }
  const notice = parseNativeProfileNotice(value.notice);
  const line = notice ? renderNativeProfileNotice(notice) : null;
  if (line) {
    process.stderr.write(`${line}\n`);
  }
  return true;
}

/**
 * Hands a dropped-branch-site notice to the launcher of a detached owner, as
 * names and a count (no hosts); false otherwise, so the caller prints it.
 */
export function nativeDetachedUpBranchDropped(
  details: BranchDroppedSites
): boolean {
  if (!publishBranchDropped) {
    return false;
  }
  publishBranchDropped(details);
  return true;
}

const BRANCH_SLUG = /^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$/;
const SERVICE_NAME = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/;
const SITE_LABEL = /^caddy(?:_\d{1,4})?$/;

/** Names and a bounded count only; anything else is dropped. */
function isBranchDroppedSites(details: unknown): details is BranchDroppedSites {
  if (!isRecord(details)) {
    return false;
  }
  const { branch, service, label, count } = details;
  return (
    typeof branch === "string" &&
    BRANCH_SLUG.test(branch) &&
    typeof service === "string" &&
    SERVICE_NAME.test(service) &&
    typeof label === "string" &&
    SITE_LABEL.test(label) &&
    Number.isSafeInteger(count) &&
    Number(count) > 0 &&
    Number(count) <= 256
  );
}

/** Prints a validated dropped-site notice; true when `value` was one. */
function writeBranchDropped(value: unknown): boolean {
  if (!(isRecord(value) && value.kind === "branch-dropped")) {
    return false;
  }
  const details = value.details;
  if (isBranchDroppedSites(details)) {
    const plural = details.count !== 1;
    process.stderr.write(
      `Branch ${details.branch}: service ${details.service} label ${details.label} drops ${details.count} site${plural ? "s" : ""} outside this project's route namespaces; ${plural ? "they stay" : "it stays"} with the base instance.\n`
    );
  }
  return true;
}

/**
 * Hands the pool's hot-reload notice to the launcher of a detached owner, as
 * two names and a number; false otherwise, so the caller prints it.
 */
/**
 * The start that took over a run which failed after `up` returned hands that
 * run's value-free failure record to the launcher, which prints the one retry
 * notice (the owner's own stderr stays private). False without a launcher.
 */
export function nativeDetachedUpSupersededFailure(record: unknown): boolean {
  if (!publishSupersededFailure) {
    return false;
  }
  publishSupersededFailure(record);
  return true;
}
function writeSupersededFailure(value: unknown): boolean {
  if (!(isRecord(value) && value.kind === "superseded-failure")) {
    return false;
  }
  // Validated by the same parser as `hack ps`; anything else is dropped whole.
  const failure = nativeFailureAfterStarted({
    failed_after_started: value.record,
  });
  if (failure) {
    process.stderr.write(`${nativeFailureRetryNotice(failure)}\n`);
  }
  return true;
}

export function nativeDetachedUpHotReload(
  notice: NativeHotReloadNotice
): boolean {
  if (!publishHotReload) {
    return false;
  }
  publishHotReload(notice);
  return true;
}

/** Prints a validated hot-reload notice; true when `value` was one. */
function writeHotReload(value: unknown): boolean {
  if (!(isRecord(value) && value.kind === "hot-reload")) {
    return false;
  }
  const notice = parseNativeHotReloadNotice(value.notice);
  if (notice) {
    process.stderr.write(`${renderNativeHotReloadNotice(notice)}\n`);
  }
  return true;
}

export function reportNativeImageDownloadWait(reference: string | null): void {
  publishImageDownloadWait?.(reference);
  if (reference) {
    const lock = reference === "image-cache" || reference === "image-reclaim";
    const line = lock
      ? `Waiting for the native ${reference === "image-cache" ? "image cache lock" : "image reclamation lock"}.`
      : `Waiting for another start to resolve or download ${reference}.`;
    if (!reportNativeImageNotice(line)) {
      process.stderr.write(`${line}\n`);
    }
  }
}

let startLeaseWaitReported = false;

/**
 * The one progress line of a start waiting on the native runtime lock
 * (HACK-2724), with the runtime's closed holder token. A detached owner hands
 * it to its launcher, which prints it; a foreground start prints it itself.
 */
export function reportNativeStartLeaseWait(holder: string): void {
  // One `hack up` makes several start requests that may each wait: say it once
  // per command (each command runs in its own process).
  if (startLeaseWaitReported) {
    return;
  }
  startLeaseWaitReported = true;
  const line = nativeStartLeaseWaitLine(holder);
  if (!reportNativeImageNotice(line)) {
    process.stderr.write(`${line}\n`);
  }
}

export function reportNativeImageNotice(notice: string): boolean {
  if (!publishImageNotice) {
    return false;
  }
  publishImageNotice(notice);
  return true;
}

function writeImageNotice(value: unknown): boolean {
  if (
    !(
      isRecord(value) &&
      value.kind === "image-notice" &&
      typeof value.notice === "string" &&
      value.notice.length <= 512 &&
      [...value.notice].every((character) => {
        const code = character.charCodeAt(0);
        return code >= 32 && code !== 127;
      })
    )
  ) {
    return false;
  }
  process.stderr.write(`${value.notice}\n`);
  return true;
}

/** Prints any validated owner notice; true when `value` was one. */
function writeOwnerNotice(value: unknown): boolean {
  return (
    writeImageNotice(value) ||
    writeProfileNotice(value) ||
    writeBranchDropped(value) ||
    writeHotReload(value) ||
    writeSupersededFailure(value)
  );
}

/** Names-only notice: never accepts or forwards an environment map or output text. */
export function nativeDetachedUpShellVariables(
  names: readonly string[],
  ignoredRootDotenv = false
): boolean {
  if (!publishShellVariables) {
    return false;
  }
  publishShellVariables(names, ignoredRootDotenv);
  return true;
}

export function nativeShellForwardingNotice(names: readonly string[]): string {
  return `Forwarding shell variables: ${names.length ? [...new Set(names)].sort().join(", ") : "(none)"}.`;
}

/** Bound and validate IPC metadata before it reaches a terminal, including on failure. */
function isShellVariables(value: unknown): value is string[] {
  return (
    Array.isArray(value) &&
    value.length <= 8192 &&
    value.every(
      (name: unknown) =>
        typeof name === "string" && SHELL_VARIABLE_NAME.test(name)
    ) &&
    Buffer.byteLength(JSON.stringify(value)) <= 256 * 1024
  );
}

/** Called only after durable readiness and up.after; contains no private values. */
export function nativeDetachedUpReady(ready: Ready): void {
  closeUpTimingOwnerRelay();
  if (!publishReady) {
    completeUpTimings();
  }
  if (publishUnitProgress) {
    for (const service of [
      ...ready.started,
      ...(ready.completed ?? []),
      ...(ready.warming ?? []),
    ]) {
      nativeDetachedUnitFinished({ kind: "service-started", service });
    }
  }
  publishReady?.(ready);
}

/**
 * Keep the existing frontend and Rust foreground owners alive in a new session.
 * IPC is admission to background operation, never runtime ownership authority.
 * Losing the launcher before acceptance requests ordinary owner-mediated stop.
 * After acceptance the existing authenticated down/recovery protocols own lifetime.
 */
let detachedOwnerProcess = false;

/**
 * True inside the detached native owner child. Its `up` arguments carry only
 * the branch slug the launcher resolved, so it must not record that slug as
 * the instance's name (the launcher already recorded the real one).
 */
export function isNativeDetachedOwnerProcess(): boolean {
  return detachedOwnerProcess;
}

export async function runNativeDetachedOwner(opts: {
  readonly args: string[];
  readonly run: (args: string[]) => Promise<number>;
}): Promise<number> {
  if (!(process.send && process.connected) || publishReady) {
    return 1;
  }
  const selection =
    standardNativeIdentity === undefined
      ? undefined
      : takeOwnerSelection(process.env);
  const carriesStderr = opts.args[0] === OWNER_STDERR_ARGUMENT;
  const args = carriesStderr ? opts.args.slice(1) : opts.args;
  let drain: ReturnType<typeof discardNativeOwnerStderr> | undefined;
  const takeStderr = () => {
    if (carriesStderr) {
      drain ??= discardNativeOwnerStderr();
    }
  };
  detachedOwnerProcess = true;
  // This owner re-runs `up` and lives as long as the services; the launcher
  // that started it records the action (HACK-2218).
  suppressActivityRecording();
  let ready = false;
  let accepted = false;
  let stopping = false;
  const handoff = Promise.withResolvers<void>();
  const requestStop = () => {
    if (!stopping) {
      stopping = true;
      process.kill(process.pid, "SIGTERM");
    }
  };
  const disconnected = () => {
    takeStderr();
    handoff.resolve();
    if (!accepted) {
      requestStop();
    }
  };
  const send = (
    value:
      | string
      | { readonly kind: "ready"; readonly data: Ready }
      | {
          readonly kind: "shell-variables";
          readonly names: readonly string[];
          readonly ignoredRootDotenv?: true;
        }
      | { readonly kind: "failure"; readonly data: StartupFailure }
      | {
          readonly kind: "profile-notice";
          readonly notice: NativeProfileNotice;
        }
      | {
          readonly kind: "branch-dropped";
          readonly details: BranchDroppedSites;
        }
      | {
          readonly kind: "hot-reload";
          readonly notice: NativeHotReloadNotice;
        }
      | {
          readonly kind: "image-blocker";
          readonly detail: NativeImageBlockerDetail | readonly ImageFailure[];
        }
      | {
          readonly kind: "superseded-failure";
          readonly record: unknown;
        }
      | {
          readonly kind: "image-download-wait";
          readonly reference: string | null;
        }
      | { readonly kind: "image-notice"; readonly notice: string }
      | { readonly kind: "prestart-refusal"; readonly data: PrestartRefusal }
      | UnitProgress
      | BuildProgress
      | {
          readonly kind: "progress";
          readonly images?: readonly string[];
          readonly appendRollback?: NativeAppendRollback;
          readonly phase: Exclude<NativeDetachedStartPhase, "launching">;
        }
  ): Promise<void> =>
    new Promise((resolve) => {
      if (!(process.send && process.connected)) {
        disconnected();
        resolve();
        return;
      }
      try {
        process.send(value, undefined, undefined, (error) => {
          if (error) {
            disconnected();
          }
          resolve();
        });
      } catch {
        disconnected();
        resolve();
      }
    });
  const message = (value: unknown) => {
    if (value === "cancel") {
      handoff.resolve();
      requestStop();
      return;
    }
    if (value === "force-append-cancel" && stopping) {
      process.kill(process.pid, "SIGINT");
      return;
    }
    if (value !== "accept" || !ready || accepted || stopping) {
      return;
    }
    accepted = true;
    takeStderr();
    void send("accepted").then(handoff.resolve);
  };
  process.on("disconnect", disconnected);
  process.on("message", message);
  publishReady = (data) => {
    if (ready || stopping) {
      return;
    }
    ready = true;
    send({ kind: "ready", data });
  };
  publishAppendCancelled = () => send("append-cancelled");
  publishShellVariables = (names, ignoredRootDotenv) => {
    if (!stopping) {
      send({
        kind: "shell-variables",
        names,
        ...(ignoredRootDotenv ? { ignoredRootDotenv: true as const } : {}),
      });
    }
  };
  publishImageBlocker = async (detail) => {
    if (!(ready || stopping)) {
      await send({ kind: "image-blocker", detail });
    }
  };
  publishImageDownloadWait = (reference) => {
    if (!(ready || stopping)) {
      void send({ kind: "image-download-wait", reference });
    }
  };
  publishImageNotice = (notice) => {
    if (!stopping) {
      send({ kind: "image-notice", notice });
    }
  };
  publishSupersededFailure = (record) => {
    if (!stopping) {
      send({ kind: "superseded-failure", record });
    }
  };
  publishProfileNotice = (notice) => {
    if (!stopping) {
      send({ kind: "profile-notice", notice });
    }
  };
  publishBranchDropped = (details) => {
    if (!stopping) {
      send({ kind: "branch-dropped", details });
    }
  };
  publishHotReload = (notice) => {
    if (!stopping) {
      send({ kind: "hot-reload", notice });
    }
  };
  // A fresh owner starts with no names from any earlier attempt.
  failedStartupServices = [];
  publishFailure = async (data) => {
    if (!(ready || stopping)) {
      await send({ kind: "failure", data });
    }
  };
  prestart = false;
  failedHookLines = [];
  publishPrestartRefusal = async (data) => {
    if (!(ready || stopping)) {
      await send({ kind: "prestart-refusal", data });
    }
  };
  publishUnitProgress = (event) => {
    if (!(ready || stopping)) {
      void send(event);
    }
  };
  publishBuildProgress = (event) => {
    if (!(ready || stopping)) {
      send(event);
    }
  };
  publishProgress = (phase, appendRollback) => {
    if (ready || stopping) {
      stopProgressHeartbeat();
      return;
    }
    send({
      kind: "progress",
      phase,
      ...(appendRollback ? { appendRollback } : {}),
      ...(phase === "images" && workingImages.length
        ? { images: workingImages }
        : {}),
    });
  };
  try {
    const run = async () =>
      runWithOwnerCheckout(await acceptUpTimingOwnerRelay(args), opts.run);
    const code = await (selection
      ? runtimeEngineScope.run(selection, run)
      : run());
    // A targeted append returns while the original graph owner stays alive.
    // Keep this IPC channel until the launcher acknowledges its ready frame.
    if (ready) {
      await handoff.promise;
    }
    return code;
  } finally {
    stopping = true;
    closeUpTimingOwnerRelay();
    workingImages = [];
    publishReady = undefined;
    publishAppendCancelled = undefined;
    publishShellVariables = undefined;
    publishProfileNotice = undefined;
    publishImageNotice = undefined;
    publishImageDownloadWait = undefined;
    publishImageBlocker = undefined;
    publishBranchDropped = undefined;
    publishHotReload = undefined;
    publishSupersededFailure = undefined;
    publishFailure = undefined;
    failedStartupServices = [];
    publishPrestartRefusal = undefined;
    prestart = false;
    failedHookLines = [];
    publishProgress = undefined;
    publishBuildProgress = undefined;
    publishUnitProgress = undefined;
    stopProgressHeartbeat();
    await drain?.close();
    process.off("disconnect", disconnected);
    process.off("message", message);
    if (process.connected) {
      process.disconnect?.();
    }
  }
}

function isReady(value: unknown): value is Ready {
  return (
    isRecord(value) &&
    typeof value.project === "string" &&
    (value.branch === null || typeof value.branch === "string") &&
    typeof value.composeProject === "string" &&
    Array.isArray(value.started) &&
    value.started.length <= 256 &&
    value.started.every((name: unknown) => typeof name === "string") &&
    (value.completed === undefined ||
      (Array.isArray(value.completed) &&
        value.completed.length <= 256 &&
        value.completed.every((name: unknown) => typeof name === "string"))) &&
    (value.warnings === undefined ||
      (Array.isArray(value.warnings) &&
        value.warnings.length <= 256 &&
        value.warnings.every(
          (line: unknown) =>
            typeof line === "string" && FAILURE_MESSAGE.test(line)
        ))) &&
    (value.readiness === undefined ||
      value.readiness === "warming" ||
      value.readiness === "ready") &&
    (value.restart === undefined ||
      (value.restart === "in-place" && value.readiness === "ready")) &&
    (value.warming === undefined ||
      (Array.isArray(value.warming) &&
        value.warming.length <= 256 &&
        value.warming.every((name: unknown) => typeof name === "string")))
  );
}

/**
 * The detached owner child's arguments: the whole-project command and only the
 * selection options it needs, each as one `--name=value` argument. Values are
 * names and paths the caller already parsed; no shell, env value or secret.
 */
export function nativeDetachedOwnerArgs(opts: {
  readonly action: "up" | "restart";
  readonly options: {
    readonly path?: string;
    readonly project?: string;
    readonly branch?: string;
    readonly env?: string | null;
    readonly profile?: string;
    readonly refreshImages?: boolean;
    readonly offline?: boolean;
    readonly wait?: boolean;
  };
}): string[] {
  const args: string[] = [opts.action];
  for (const name of ["path", "project", "branch", "env", "profile"] as const) {
    const value = opts.options[name];
    if (value !== undefined) {
      args.push(`--${name}=${value ?? "base"}`);
    }
  }
  if (opts.options.refreshImages) {
    args.push("--refresh-images");
  }
  if (opts.options.offline) {
    args.push("--offline");
  }
  if (opts.options.wait) {
    args.push("--wait");
  }
  return ownerCheckoutArgs(args);
}

const LOOPBACK_ADDRESS = /^127\.0\.0\.1:([1-9]\d{0,4})$/;
function nativeReadyAddress(address: unknown): string | undefined {
  const loopback =
    typeof address === "string" ? LOOPBACK_ADDRESS.exec(address) : null;
  if (loopback && Number(loopback[1]) <= 65_535) {
    return loopback[0];
  }
  const url = typeof address === "string" ? URL.parse(address) : null;
  return url?.protocol === "https:" && !url.username && !url.password
    ? url.origin
    : undefined;
}

export async function inspectNativeDetachedReadyRoutes(opts: {
  readonly readyUrl: string | undefined;
  readonly started: readonly string[];
  readonly readiness?: "warming" | "ready";
  readonly warming?: readonly string[];
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<readonly RouteStatus[]> {
  if (!opts.readyUrl) {
    return [];
  }
  const routeUrl = LOOPBACK_ADDRESS.test(opts.readyUrl)
    ? `http://${opts.readyUrl}`
    : opts.readyUrl;
  const serving: RouteServingState =
    opts.readiness === "warming" || (opts.warming?.length ?? 0) > 0
      ? "unknown"
      : opts.started.length > 0;
  return await inspectRoutesStatus({
    routes: [
      {
        url: routeUrl,
        service: null,
        serving,
      },
    ],
    backend: "native",
    lookup: opts.lookup,
  });
}

/**
 * Feed the owner's phase reports into the start's clocks and reject through
 * `expire` once one runs out (HACK-2351). Phase reports never resolve a start.
 */
function watchStartDeadline(opts: {
  readonly child: ReturnType<typeof spawn>;
  readonly limits: NativeDetachedStartLimits;
  readonly heartbeatStaleMs: number | undefined;
  readonly now: (phase?: NativeDetachedStartPhase) => number;
  readonly expire: (error: HackCliError | NativeImageBlocker) => void;
}): ReturnType<typeof setInterval> {
  // One monotonic clock: a wall clock change must not move either limit.
  const deadline = new NativeDetachedStartDeadline({
    limits: opts.limits,
    now: opts.now(),
    heartbeatStaleMs: opts.heartbeatStaleMs,
  });
  let waiting: NativeImageBlockerDetail | undefined;
  opts.child.on("message", (value: unknown) => {
    if (isRecord(value) && value.kind === "image-download-wait") {
      const detail = {
        missing: value.reference,
        present: null,
        downloading: true,
      };
      waiting = nativeImageBlockerDetail(detail) ? detail : undefined;
    }
    if (
      isRecord(value) &&
      (Object.keys(value).length === 2 ||
        (value.phase === "services" &&
          readNativeAppendRollback(value.appendRollback)) ||
        (value.phase === "images" && Array.isArray(value.images))) &&
      value.kind === "progress" &&
      isNativeDetachedStartPhase(value.phase)
    ) {
      deadline.observe(value.phase, opts.now(value.phase));
    }
  });
  return setInterval(
    () => {
      const now = opts.now();
      const expiry = deadline.check(now);
      if (expiry) {
        opts.expire(
          waiting
            ? new NativeImageBlocker(waiting)
            : deadline.timeoutError(expiry, now)
        );
      }
    },
    Math.min(1000, Math.max(50, Math.floor(opts.limits.budgetMs / 20)))
  );
}

/** The launch's limits: an explicit override, else the configured ones. */
function launchLimits(
  override: NativeDetachedStartLimits | undefined
): NativeDetachedStartLimits {
  return override ?? resolveNativeDetachedStartLimits(process.env);
}

/** Upper bound for handing the `cancel` message to a live local IPC channel. */
const CANCEL_SEND_MS = 5000;

/** Wait for `promise`, but never longer than `ms` (default 120 s). */
async function settleWithin(
  promise: Promise<void>,
  ms = 120_000
): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([
    promise,
    new Promise<void>((resolve) => {
      timer = setTimeout(resolve, ms);
    }),
  ]);
  clearTimeout(timer);
}

/**
 * Launch only parsed native `up` or `restart` arguments; no
 * shell or secret argv. The child becomes the detached owner; this launcher
 * returns once the child reports durable readiness. With `json`, it prints
 * one result envelope with the same fields as Compose (`data.action`,
 * `data.services`, `durationMs`).
 */
export async function startNativeDetachedUp(opts: {
  readonly cwd: string;
  readonly args: readonly string[];
  readonly json: boolean;
  readonly targeted?: boolean;
  /** The command the child runs, reported as `data.action`. Defaults to `up`. */
  readonly action?: "up" | "restart";
  readonly diagnosticScope?: NativeOwnerDiagnosticScope;
  /** Synthetic process fixtures may replace the CLI invocation. */
  readonly invocation?: readonly string[];
  /** Overrides the configured limits; see `native-detached-start-deadline.ts`. */
  readonly limits?: NativeDetachedStartLimits;
  /** How long image work may go without a heartbeat (tests shorten it). */
  readonly heartbeatStaleMs?: number;
  /** Synthetic process fixtures can drive the clock from owner phase reports. */
  readonly deadlineNow?: (phase?: NativeDetachedStartPhase) => number;
  /** How long a timed-out launch waits for its owner to exit (tests shorten it). */
  readonly unwindMs?: number;
}): Promise<number> {
  const limits = launchLimits(opts.limits);
  const invocation = opts.invocation ?? [
    process.execPath,
    ...(Bun.main.startsWith("/$bunfs/")
      ? []
      : [fileURLToPath(new URL("../../index.ts", import.meta.url))]),
    NATIVE_DETACHED_OWNER_ARGUMENT,
  ];
  const startedAt = Date.now();
  const action = opts.action ?? "up";
  const executable = invocation[0];
  if (!executable) {
    throw new Error("Missing detached owner executable.");
  }
  const relay = upTimingOwnerRelay();
  const ownerArgs = [
    ...invocation.slice(1),
    ...(opts.diagnosticScope ? [OWNER_STDERR_ARGUMENT] : []),
    ...(relay ? [relay.argument] : []),
    ...opts.args,
  ];
  const scope = opts.diagnosticScope;
  if (scope) {
    await retireNativeOwnerStderr(scope);
  }
  const stderr = scope ? captureNativeOwnerStderr() : undefined;
  let child: ReturnType<typeof spawn>;
  try {
    child = spawn(executable, ownerArgs, {
      cwd: opts.cwd,
      detached: true,
      stdio: [
        "ignore",
        "ignore",
        stderr?.writer ?? "ignore",
        "ipc",
        relay?.fd ?? "ignore",
        ...(stderr ? [stderr.reader] : []),
      ],
      serialization: "json",
      env: detachedOwnerEnvironment(),
    });
    stderr?.spawned();
  } catch (error) {
    await stderr?.close();
    throw error;
  }
  const finished = new Set<string>();
  let failedBuild: readonly string[] | undefined;
  let ready: Ready | undefined;
  let acceptedTiming: (() => void) | undefined;
  let committed = false;
  const result = Promise.withResolvers<Ready>();
  let failed = false;
  let cancellationCode: number | undefined;
  let pendingAppendCancel: number | undefined;
  let appendCancelDeadline: ReturnType<typeof setTimeout> | undefined;
  let appendRollback: NativeAppendRollback | undefined;
  let forceSent: Promise<void> | undefined;
  let shellVariablesReported = false;
  let exitGrace: ReturnType<typeof setTimeout> | undefined;
  const exited = new Promise<void>((resolve) => {
    child.once("exit", () => resolve());
  });
  let timedOut = false;
  const rejectCancellation = (code: number, error: HackCliError) => {
    failed = true;
    cancellationCode = code;
    result.reject(error);
  };
  const fail = () => {
    if (committed || failed) {
      return;
    }
    if (pendingAppendCancel !== undefined) {
      rejectCancellation(1, nativeStartOutcomeUnknown());
      return;
    }
    failed = true;
    result.reject(
      new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message: NATIVE_DETACHED_UNCONFIRMED,
      })
    );
  };
  const cancel = (code: number) => {
    if (committed || failed) {
      return;
    }
    if (pendingAppendCancel !== undefined) {
      forceSent = new Promise((resolve) => {
        child.send("force-append-cancel", () => resolve());
      });
      fail();
      return;
    }
    if (appendRollback) {
      pendingAppendCancel = code;
      process.stderr.write(
        `${nativeAppendRollbackMessage(appendRollback.services)}\n`
      );
      // Leave IPC open for the frontend's bounded wait on the native owner.
      appendCancelDeadline = setTimeout(fail, appendRollback.waitMs + 1000);
      child.send("cancel", (error) => {
        if (error) {
          fail();
        }
      });
      return;
    }
    rejectCancellation(
      code,
      new HackCliError({
        code: "E_CANCELLED",
        message:
          "Native detached startup interrupted; ordinary owned stop was requested. Inspect hack ps before retrying.",
      })
    );
  };
  const interrupt = () => cancel(130);
  const terminate = () => cancel(143);
  child.on("error", fail);
  // Drain buffered IPC after exit, but don't wait for a descendant that
  // inherited the channel descriptor to release it on the full startup timer.
  child.on("exit", () => {
    if (!(committed || failed)) {
      exitGrace = setTimeout(fail, 1500);
    }
  });
  const channelClosed = () => {
    clearTimeout(exitGrace);
    fail();
  };
  child.on("close", channelClosed);
  child.on("disconnect", channelClosed);
  child.on("message", (value: unknown) => {
    if (failed) {
      return;
    }
    if (pendingAppendCancel !== undefined) {
      if (value === "append-cancelled") {
        rejectCancellation(
          pendingAppendCancel,
          new HackCliError({
            code: "E_CANCELLED",
            message: "Native project startup interrupted.",
          })
        );
      } else if (value === "accepted" && ready) {
        fail();
      }
      return;
    }
    if (
      isRecord(value) &&
      value.kind === "progress" &&
      value.phase === "services"
    ) {
      appendRollback = readNativeAppendRollback(value.appendRollback);
    }
    let imageBlocked: NativeImageBatchError | NativeImageBlocker | undefined;
    if (!ready && isRecord(value) && value.kind === "image-blocker") {
      if (imageBatchFailures(value.detail)) {
        imageBlocked = new NativeImageBatchError(value.detail);
      } else if (nativeImageBlockerDetail(value.detail)) {
        imageBlocked = new NativeImageBlocker(value.detail);
      }
    }
    const refused = ready ? undefined : (imageBlocked ?? startupRefusal(value));
    if (refused) {
      failed = true;
      result.reject(refused);
      return;
    }
    if (isBuildProgress(value)) {
      if (!ready) {
        if (value.outcome === "failed") {
          failedBuild ??= value.services;
        }
        process.stderr.write(`${nativeBuildProgressLine(value)}\n`);
      }
      return;
    }
    const line = unitProgressLine(value);
    if (line && !ready && !finished.has(line)) {
      finished.add(line);
      process.stderr.write(`${line}\n`);
      return;
    }
    if (writeOwnerNotice(value)) {
      return;
    }
    if (isRecord(value) && value.kind === "shell-variables") {
      if (
        !shellVariablesReported &&
        Object.keys(value).every((key) =>
          ["kind", "names", "ignoredRootDotenv"].includes(key)
        ) &&
        (value.ignoredRootDotenv === undefined ||
          value.ignoredRootDotenv === true) &&
        isShellVariables(value.names)
      ) {
        shellVariablesReported = true;
        process.stderr.write(`${nativeShellForwardingNotice(value.names)}\n`);
        if (value.ignoredRootDotenv === true) {
          process.stderr.write(`${NATIVE_ROOT_DOTENV_IGNORED_NOTICE}\n`);
        }
      }
      return;
    }
    if (
      !ready &&
      isRecord(value) &&
      value.kind === "ready" &&
      isReady(value.data)
    ) {
      ready = value.data;
      acceptedTiming = beginUpTiming("cli.owner.accept");
      child.send("accept", (error) => {
        if (error) {
          fail();
        }
      });
    } else if (value === "accepted" && ready) {
      committed = true;
      acceptedTiming?.();
      result.resolve(ready);
    }
  });
  process.on("SIGINT", interrupt);
  process.on("SIGTERM", terminate);
  const timer = watchStartDeadline({
    child,
    limits,
    heartbeatStaleMs: opts.heartbeatStaleMs,
    now: opts.deadlineNow ?? (() => performance.now()),
    expire: (error) => {
      if (!(committed || failed) && pendingAppendCancel === undefined) {
        failed = true;
        timedOut = true;
        result.reject(error);
      }
    },
  });
  let failure: Error | undefined;
  try {
    const data = await result.promise;
    const resultTiming = beginUpTiming("cli.result.prepare");
    const durationMs = Date.now() - startedAt;
    const readyUrl = nativeReadyAddress(data.address);
    const routes = await inspectNativeDetachedReadyRoutes({
      readyUrl,
      started: data.started,
      readiness: data.readiness,
      warming: data.warming,
    });
    if (opts.json) {
      const services = {
        started: [...data.started].sort(),
        completed: [...(data.completed ?? [])].sort(),
        ...(opts.targeted ? {} : { warming: [...(data.warming ?? [])].sort() }),
        stopped: [],
        failed: [],
      };
      resultTiming?.();
      const timings = completeUpTimings();
      emitCliResult({
        result: okResult({
          data: {
            action,
            project: data.project,
            branch: data.branch,
            composeProject: data.composeProject,
            services,
            ...(routes.length > 0 ? { routes } : {}),
            ...(data.warnings?.length ? { warnings: data.warnings } : {}),
            ...(opts.targeted ? {} : { readiness: data.readiness ?? "ready" }),
            ...(data.restart ? { restart: data.restart } : {}),
            durationMs,
            ...(opts.targeted ? {} : { timings }),
          },
        }),
      });
    } else if (action === "up") {
      for (const warning of data.warnings ?? []) {
        process.stderr.write(`${warning}
`);
      }
      resultTiming?.();
      completeUpTimings();
      writeLifecycleStarted({
        url: readyUrl,
        backend: "native",
        durationMs,
        warming: data.warming?.length ?? 0,
        routes,
      });
    } else {
      let status = "Project restarted and is ready.";
      if (data.restart === "in-place") {
        status = "Project restarted in place and is ready.";
      } else if (data.readiness === "warming") {
        status = "Project restarted; services and routes warm up now.";
      }
      process.stdout.write(
        `${readyUrl ? `${readyUrl}  ` : ""}${status} Use ${currentLauncherCommand(["ps"])}, ${currentLauncherCommand(["logs", "SERVICE", "--no-follow"])}, and ${currentLauncherCommand(["down"])}.\n`
      );
      for (const line of formatRouteStatusLines(routes)) {
        process.stdout.write(`${line}\n`);
      }
    }
    return 0;
  } catch (error) {
    if (cancellationCode === undefined || !(error instanceof HackCliError)) {
      if (failedBuild && error instanceof Error) {
        const original = error instanceof HackCliError ? error : undefined;
        noteActivityFailedServices(failedBuild);
        failure = new HackCliError({
          code: original?.code ?? "E_UNEXPECTED",
          message: `Build failed for ${failedBuild.join(", ")} (stage: build). ${error.message}`,
          detail: {
            ...(isRecord(original?.detail) ? original.detail : {}),
            stage: "build",
            service: failedBuild[0],
            failedServices: failedBuild,
          },
        });
      } else if (error instanceof Error) {
        failure = error;
      }
      throw failure ?? error;
    }
    if (opts.json) {
      emitCliResult({
        result: errorResult({ code: error.code, message: error.message }),
      });
    } else {
      process.stderr.write(`${error.message}\n`);
    }
    return cancellationCode;
  } finally {
    clearInterval(timer);
    clearTimeout(exitGrace);
    clearTimeout(appendCancelDeadline);
    process.off("SIGINT", interrupt);
    process.off("SIGTERM", terminate);
    if (forceSent) {
      await settleWithin(Promise.race([forceSent, exited]), 1000);
    }
    // Keep the launcher as the sole stderr reader through failure cleanup.
    // Disconnect transfers the FIFO to the owner even before acceptance.
    const savingStderr = Boolean(failure && stderr && scope);
    // A cancelling append already sent its stop request. Other uncommitted
    // launches request graceful shutdown before disconnecting.
    if (child.connected) {
      if (committed || pendingAppendCancel !== undefined) {
        child.disconnect();
      } else {
        // Acceptance may already be queued when the caller cancels. Explicit
        // cancellation requests stop even if the child accepted just before
        // it observed disconnection; disconnection alone cannot undo that.
        // The CLI exits explicitly once this command returns, so wait (bounded)
        // until the message has been handed to the channel.
        // A closed channel or an exited child ends the wait as well: then the
        // callback may never run, and there is nobody left to deliver to.
        const sent = new Promise<void>((resolve) => {
          child.once("disconnect", resolve);
          child.send("cancel", () => {
            if (child.connected && !savingStderr) {
              child.disconnect();
            }
            resolve();
          });
        });
        await settleWithin(Promise.race([sent, exited]), CANCEL_SEND_MS);
      }
    }
    // After a timeout, give the owner a bounded chance to stop what it started
    // before this command returns; `hack down` waits for a start still unwinding.
    await settleWithin(timedOut ? exited : Promise.resolve(), opts.unwindMs);
    if (failure && stderr && scope) {
      // The owner reports a typed failure before its CLI writes the last
      // stderr lines. A descendant holding fd 2 must not hold up the launcher.
      await settleWithin(stderr.settled, 1000);
      // HACK-2909: an owner that wrote nothing leaves no file to point at.
      const tail = stderr.tail();
      const path =
        tail.length > 0
          ? await saveNativeOwnerStderr(scope, tail).catch(() => undefined)
          : undefined;
      if (path) {
        failure.message += `\nOwner stderr: ${path}`;
      }
    }
    await stderr?.close();
    if (savingStderr && child.connected) {
      child.disconnect();
    }
    child.unref();
  }
}
