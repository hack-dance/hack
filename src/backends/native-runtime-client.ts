import { spawn as spawnNodeChild } from "node:child_process";
import {
  accessSync,
  closeSync,
  constants,
  fstatSync,
  lstatSync,
  openSync,
  readSync,
  realpathSync,
} from "node:fs";
import { createConnection, type Socket } from "node:net";
import { homedir } from "node:os";
import { dirname, isAbsolute, join } from "node:path";
import {
  currentCandidateLauncher,
  currentLauncherCommand,
  homeRelativeLauncherCommand,
} from "../lib/candidate-launcher.ts";
import { childEnvironment } from "../lib/child-environment.ts";
import { ClosedCliError, HackCliError } from "../lib/cli-result.ts";
import {
  beginServiceTimingRequest,
  startupTimingSpawn,
} from "../lib/command-timings.ts";
import { nativePoolStopCommand } from "../lib/doctor-native-pool.ts";
import { isRecord } from "../lib/guards.ts";
import { normalizeHomeDir, readAbsolutePathOverride } from "../lib/home-dir.ts";
import { NATIVE_APPEND_DEFAULT_WAIT_MS } from "../lib/native-append-cancellation.ts";
import {
  type NativeProcessRefusal,
  readNativeProcessRefusals,
} from "../lib/native-process-wrappers.ts";
import {
  activeRuntimeEngine,
  standardNativeBinding,
} from "../lib/runtime-engine.ts";
import { stepStoreRuntimeArgs } from "../lib/step-store/location.ts";
import type { SubprocessSignal } from "../lib/subprocess-signal.ts";
import {
  type NativeAdmissionRefusal,
  nativeAdmissionRefusalMessage,
  nativeAdmissionRefusalText,
  nativeAdmissionUnreadMessage,
  readNativeAdmissionRefusal,
} from "./native-admission-refusal.ts";
import { nativeAdmissionReuseEnvironment } from "./native-admission-reuse.ts";
import { nativeAuthoredExecOptions } from "./native-authored-exec-options.ts";
import {
  nativePlatformRefusal,
  nativeRuntimeUnavailableMessage,
} from "./native-beta.ts";
import {
  type NativeConfigurationRefusal,
  readNativeConfigurationRefusals,
} from "./native-configuration-refusals.ts";
import { nativeHotReloadEnvironment } from "./native-hot-reload-notice.ts";
import {
  nativeImageRegistryReason,
  networkRequestFailureMessage,
  pendingImageProofReason,
} from "./native-image-policy.ts";
import { nativePostStartReclaimEnvironment } from "./native-memory-reclaim.ts";
import {
  type NativePlanChange,
  nativePlanChangeGuidance,
  readNativePlanChange,
} from "./native-plan-change.ts";
import {
  NATIVE_STARTUP_FAILURE_REPLY_BYTES,
  type NativeStartupLogTail,
  readNativeStartupLogs,
} from "./native-startup-logs.ts";
import {
  type NativeStopFailure,
  nativeStopFailureSummary,
  readNativeStopFailures,
} from "./native-stop-diagnostics.ts";
import { nativeVmmBackendEnvironment } from "./native-vmm-backend.ts";

export const NATIVE_BUILD_RETENTION_TIMEOUT_MS = 30 * 60_000 + 5000;

const ERROR_CODE = /^[a-z][a-z0-9_]{0,63}$/;
const NATIVE_SERVICE = /^[A-Za-z0-9_.-]{1,128}$/;
const NATIVE_TAIL = /^[1-9][0-9]{0,3}$/;
const NATIVE_RUN = /^[a-f0-9]{32}$/;
const NATIVE_REVIEW = /^[a-f0-9]{64}$/;
const NATIVE_HASH = /^[a-f0-9]{64}$/;
/**
 * Native code of a pool start the runtime refused before booting its VM: free
 * disk or memory under the budget, memory pressure, a thermal warning or swap
 * activity during the check (HACK-3001).
 */
export const NATIVE_ADMISSION_REJECTED = "admission_rejected";
export interface NativeFailure {
  readonly configurationRefusals?: readonly NativeConfigurationRefusal[];
  readonly code: string;
  readonly logPhase?: NativeLogFailurePhase;
  readonly causeCode?: string;
  /** Fixed runtime text, or fixed guidance rendered from a validated diagnostic. */
  readonly message?: string;
  /** Admitted service the runtime named, as a plain service identifier. */
  readonly service?: string;
  readonly stopFailures?: readonly NativeStopFailure[];
  readonly startupLogs?: readonly NativeStartupLogTail[];
  /** Services and closed fields a process wrapper refused; value-free. */
  readonly processRefusals?: readonly NativeProcessRefusal[];
  readonly planChange?: NativePlanChange;
  /** Why a pool start was refused before boot (HACK-3001); closed kinds and numbers. */
  readonly admission?: NativeAdmissionRefusal;
}

const NATIVE_LOG_PHASES = [
  "admission",
  "periodic-check",
  "final-check",
  "status-line",
  "headers",
  "http-framing",
  "frame-header",
  "payload",
  "timestamp",
] as const;
export type NativeLogFailurePhase = (typeof NATIVE_LOG_PHASES)[number];
function nativeLogPhase(value: unknown): NativeLogFailurePhase | undefined {
  return NATIVE_LOG_PHASES.find((phase) => phase === value);
}

const FIXED_MESSAGE = /^[\x20-\x7e]{1,400}$/;
const FIXED_MESSAGE_LIMIT = 400;
const PROVIDER_SAID = "The provider's own error:";
const PROVIDER_LINE_MINIMUM = 40;
const TRAILING_SLASHES = /\/+$/;

/**
 * Keep a runtime message only when the runtime marked it fixed (a literal that
 * cannot carry runtime values) and it is one bounded printable line.
 */
function fixedNativeMessage(
  value: Record<string, unknown>
): string | undefined {
  const fixed =
    value.message_fixed === true &&
    typeof value.message === "string" &&
    FIXED_MESSAGE.test(value.message)
      ? value.message
      : undefined;
  const said = nativeProviderLine(value);
  if (said === undefined) {
    return fixed;
  }
  if (fixed === undefined) {
    return `${PROVIDER_SAID} ${said}`;
  }
  // Both, while they fit the one bounded line every failure channel accepts;
  // the fixed sentence wins and the provider's line is cut to what is left.
  const room = FIXED_MESSAGE_LIMIT - fixed.length - PROVIDER_SAID.length - 2;
  if (room < PROVIDER_LINE_MINIMUM) {
    return fixed;
  }
  const line = said.length <= room ? said : `${said.slice(0, room - 3)}...`;
  return `${fixed} ${PROVIDER_SAID} ${line}`;
}

/** The only failures a provider's line may accompany. */
const PROVIDER_FAILURES = new Set([
  "provider_command_failed",
  "provider_boot_stalled",
]);
/** A `key=value` token keeps its value only as a short number or one of these words. */
const PLAIN_VALUE = /^(?:\d{0,10}|on|off|true|false|yes|no|none)$/i;
// Up to the last `@` before the first `/`, `?` or `#`: a password may hold an
// `@`, and one in a query must not hide the query's `=` from the next rule.
const URL_CREDENTIALS = /(:\/\/)[^/?#\s]+@/g;
const WHITE_SPACE = /\s+/;
const PROVIDER_LINE_LIMIT = 200;
const LONG_HEX = /[0-9a-fA-F]{12,}/g;

/** One printable ASCII line of 1 to 200 characters, checked character by character. */
function boundedPrintableLine(value: unknown): value is string {
  if (typeof value !== "string" || value.length < 1 || value.length > 200) {
    return false;
  }
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 0x20 || code > 0x7e) {
      return false;
    }
  }
  return true;
}

/**
 * The provider's own last error line for a failed provider command (HACK-2418).
 * The runtime cleans it; this boundary does not rely on that. The line is
 * accepted only with a provider failure code and only as one printable ASCII
 * line of at most 200 characters, and it is redacted again here: the user's
 * home and temporary directory, the value of a `key=value` token unless it
 * is a short number or a fixed word such as `on` or `false`, a bearer token, a
 * user and password in a URL, and long hexadecimal identifiers.
 */
export function nativeProviderLine(
  value: Record<string, unknown>,
  env: Readonly<Record<string, string | undefined>> = process.env
): string | undefined {
  const line = value.provider_line;
  if (
    !(
      typeof value.code === "string" &&
      PROVIDER_FAILURES.has(value.code) &&
      boundedPrintableLine(line)
    )
  ) {
    return;
  }
  let text = line;
  for (const [path, word] of [
    [env.HOME, "~"],
    [env.TMPDIR?.replace(TRAILING_SLASHES, ""), "<tmp>"],
  ] as const) {
    if (path !== undefined && path.length > 2) {
      text = text.split(path).join(word);
    }
  }
  let afterBearer = false;
  const redacted = text
    .split(WHITE_SPACE)
    .filter((token) => token !== "")
    .map((token) => {
      const bearer = afterBearer;
      afterBearer = token.toLowerCase() === "bearer";
      if (bearer) {
        return "<value>";
      }
      // Anything after the first `=` is shown only when it is plainly not a
      // secret; a short value is not safe by being short.
      // URL credentials go first: a password may hold an equals sign.
      const safe = token.replace(URL_CREDENTIALS, "$1<credentials>@");
      const equals = safe.indexOf("=");
      const head = (equals < 0 ? safe : safe.slice(0, equals)).replace(
        LONG_HEX,
        "<id>"
      );
      if (equals < 0) {
        return head;
      }
      const value = safe.slice(equals + 1);
      return `${head}=${PLAIN_VALUE.test(value) ? value : "<value>"}`;
    })
    .join(" ");
  // Redaction can lengthen the line: the bound holds for what is shown.
  return redacted.length <= PROVIDER_LINE_LIMIT
    ? redacted
    : `${redacted.slice(0, PROVIDER_LINE_LIMIT - 3)}...`;
}

/** The native VM pool outlives a failed start; say how to stop it. */
export function nativeIdlePoolNote(): string {
  return `The native VM pool may still be running. Run ${currentLauncherCommand(["doctor"])} for its state and the idle pool stop command.`;
}

/** The runtime's sentence for a pool that was created with no bridge sockets. */
const NATIVE_POOL_WITHOUT_BRIDGES =
  "The pool has no application bridge capacity.";

/** The source check distinguishes occupied slots from a pool too small even when idle. */
export function nativeBridgeCapacityGuidance(failure: {
  readonly code: string;
  readonly causeCode?: string;
  readonly message?: string;
}): string | undefined {
  const code = failure.causeCode ?? failure.code;
  if (code === "bridge_capacity_exhausted") {
    return `Run ${currentLauncherCommand(["down"])} in a project using the bridge sockets, then retry this command. Its data is retained.`;
  }
  // HACK-3012: a pool created with no bridge sockets at all refuses a route or
  // a published port with its own code; the remedy is the same new home.
  const none =
    code === "bridge_unavailable" &&
    failure.message?.startsWith(NATIVE_POOL_WITHOUT_BRIDGES) === true;
  if (
    none ||
    (code === "bridge_conflict" &&
      failure.message?.startsWith(
        "Existing pool has insufficient bridge capacity."
      ))
  ) {
    const current = currentCandidateLauncher();
    const launcher =
      current.kind === "hack-next"
        ? { kind: "bundle" as const, command: current.bundle }
        : current;
    const setup = homeRelativeLauncherCommand({
      launcher,
      args: ["native", "setup"],
    });
    const up = homeRelativeLauncherCommand({ launcher, args: ["up", "-d"] });
    const why = none
      ? "The native VM of this home was created without capacity for routes and published ports, and an existing VM is not given more."
      : "Stopping a project cannot increase total capacity.";
    return `${why} To start with fresh volumes, open a new shell in this project and run export HACK_NATIVE_HOME="$(mktemp -d "$HOME/hack-native-XXXXXX")", then ${setup} and ${up}. Keep the original home for its data.`;
  }
  return undefined;
}

/** A state path relative to the native state root, or one final name; never absolute. */
const STATE_COMPONENT =
  /^(?!\/)(?!.*(?:^|\/)\.\.(?:\/|$))[A-Za-z0-9._-]+(?:\/[A-Za-z0-9._-]+){0,15}$/;

/**
 * Render the closed `invalid_state` location: which state path exists but is not a
 * directory, relative to the native home's `.hack-local` root. Never runtime text.
 */
function stateComponentFailureMessage(
  value: Record<string, unknown>
): string | undefined {
  const component = value.state_component;
  if (
    value.code !== "invalid_state" ||
    !isRecord(component) ||
    Object.keys(component).length !== 2 ||
    component.version !== 1 ||
    typeof component.path !== "string" ||
    component.path.length > 240 ||
    !STATE_COMPONENT.test(component.path)
  ) {
    return;
  }
  return `The native state path ${component.path} exists but is not a directory. Inspect it in the native home; do not delete it to retry.`;
}

const COUNT = (value: unknown, max: number): value is number =>
  typeof value === "number" &&
  Number.isInteger(value) &&
  value >= 0 &&
  value <= max;

/**
 * Render the closed `bridge_socket_timeout` counts (HACK-2341): how many of the pool's
 * bridge sockets were missing or not yet private when the fresh-boot deadline passed,
 * after the runtime's fixed recovery sentence. Counts only; never paths.
 */
function bridgeSocketsFailureMessage(
  value: Record<string, unknown>
): string | undefined {
  const sockets = value.bridge_sockets;
  if (
    value.code !== "bridge_socket_timeout" ||
    !isRecord(sockets) ||
    Object.keys(sockets).length !== 5 ||
    sockets.version !== 1 ||
    !COUNT(sockets.expected, 32) ||
    sockets.expected === 0 ||
    !COUNT(sockets.missing, 32) ||
    !COUNT(sockets.not_private, 32) ||
    sockets.missing + sockets.not_private > sockets.expected ||
    !COUNT(sockets.budget_seconds, 3600)
  ) {
    return;
  }
  const counts = `At the ${sockets.budget_seconds}-second deadline, bridge sockets missing: ${sockets.missing} of ${sockets.expected}; not yet private: ${sockets.not_private}.`;
  const fixed = fixedNativeMessage(value);
  return fixed ? `${fixed} ${counts}` : counts;
}

const EXEC_STAGES = new Set([
  "create",
  "connect",
  "start",
  "hello",
  "deliver",
  "release",
  "output",
  "inspect",
]);
const EXEC_REASONS: Readonly<Record<string, string>> = {
  deadline: "the deadline passed",
  closed: "the stream closed early",
  io: "a transport error",
  protocol: "an unexpected response",
};
/** Stages at which the environment launcher may already hold every value byte. */
const EXEC_MAY_HAVE_RUN = new Set(["release", "output", "inspect"]);

/**
 * Render the closed private exec step (HACK-2357) after the runtime's fixed sentence:
 * which step failed and why. Every field is a closed name; never argv, values or output.
 */
/** The closed `exec_stage` shape, consistent with the error code, or undefined. */
function closedExecStage(
  value: Record<string, unknown>
): { stage: string; reason: string } | undefined {
  const exec = value.exec_stage;
  const uncertain = value.code === "graph_service_exec_uncertain";
  if (!(uncertain || value.code === "graph_service_exec_not_run")) {
    return;
  }
  if (!isRecord(exec) || Object.keys(exec).length !== 4 || exec.version !== 1) {
    return;
  }
  const { stage, reason } = exec;
  if (
    typeof stage !== "string" ||
    !EXEC_STAGES.has(stage) ||
    typeof reason !== "string" ||
    !Object.hasOwn(EXEC_REASONS, reason)
  ) {
    return;
  }
  const mayHaveRun = EXEC_MAY_HAVE_RUN.has(stage);
  return exec.command_may_have_run === mayHaveRun && mayHaveRun === uncertain
    ? { stage, reason }
    : undefined;
}

function execStageFailureMessage(
  value: Record<string, unknown>
): string | undefined {
  const exec = closedExecStage(value);
  if (!exec) {
    return;
  }
  const step = `The ${exec.stage} step failed: ${EXEC_REASONS[exec.reason]}.`;
  const fixed = fixedNativeMessage(value);
  return fixed ? `${fixed} ${step}` : step;
}

/** What an unhealthy probe last observed (route probe diagnostic version 2, HACK-2416). */
// A Map, not an object literal: inherited keys such as "toString" are not reasons.
const PROBE_REASONS: ReadonlyMap<string, string> = new Map([
  ["exec_not_running", "the probe process inside the container was gone"],
  ["exec_exited", "the probe process inside the container exited"],
  ["sample_missing", "the probe never wrote a result"],
  ["sample_invalid", "the probe's result could not be read"],
  ["sample_clock_ahead", "the guest clock was ahead of the host's"],
  ["sample_stale", "the probe's last result was too old"],
  [
    "failures_exhausted",
    "the route answered no request in time, retries exhausted",
  ],
]);
const PROBE_COUNT = (value: unknown): value is number =>
  typeof value === "number" &&
  Number.isSafeInteger(value) &&
  value >= 0 &&
  value <= 1e12;

function routeProbeObservation(probe: Record<string, unknown>): string | null {
  const reason =
    typeof probe.reason === "string"
      ? PROBE_REASONS.get(probe.reason)
      : undefined;
  if (!(reason && PROBE_COUNT(probe.since_start_ms))) {
    return null;
  }
  for (const key of ["sequence", "failures", "last_elapsed_ms"]) {
    if (probe[key] !== undefined && !PROBE_COUNT(probe[key])) {
      return null;
    }
  }
  const allowed = new Set([
    "version",
    "port",
    "reason",
    "sequence",
    "failures",
    "last_elapsed_ms",
    "since_start_ms",
  ]);
  if (Object.keys(probe).some((key) => !allowed.has(key))) {
    return null;
  }
  const counts =
    typeof probe.sequence === "number"
      ? ` after ${probe.sequence} requests (${probe.failures ?? 0} failed in a row, the last took ${probe.last_elapsed_ms ?? 0} ms)`
      : "";
  return ` The probe observed that ${reason}${counts}, ${Math.round((probe.since_start_ms as number) / 1000)} s after it started.`;
}

/** Render only the closed inferred-route diagnostic; never runtime error text. */
function routeProbeFailureMessage(
  value: Record<string, unknown>,
  service: string | undefined
): string | undefined {
  const probe = value.route_probe;
  if (
    !(
      service &&
      ["graph_service_failed", "graph_startup_application_failed"].includes(
        typeof value.code === "string" ? value.code : ""
      ) &&
      isRecord(probe)
    ) ||
    typeof probe.port !== "number" ||
    !Number.isSafeInteger(probe.port) ||
    probe.port < 1 ||
    probe.port > 65_535
  ) {
    return;
  }
  let observed = "";
  if (probe.version === 1 && Object.keys(probe).length === 2) {
    observed = "";
  } else if (probe.version === 2) {
    const text = routeProbeObservation(probe);
    if (text === null) {
      return;
    }
    observed = text;
  } else {
    return;
  }
  return `Inferred route probe on port ${probe.port} is unhealthy.${observed} Check hack logs ${service} in the same project/branch, fix the route port, or declare healthcheck.x-hack-http with a longer start_period_ms and a readiness path, within the 300-second graph budget.`;
}

/** The closed admission refusal of an `admission_rejected` reply, or undefined. */
function admissionRefusalOf(
  value: Record<string, unknown>
): NativeAdmissionRefusal | undefined {
  return value.code === NATIVE_ADMISSION_REJECTED
    ? readNativeAdmissionRefusal(value.admission)
    : undefined;
}

/**
 * Render each reason in the closed admission refusal (HACK-3001) with
 * its numbers, in place of the runtime's own sentences, which carry none.
 */
function admissionFailureMessage(
  value: Record<string, unknown>
): string | undefined {
  const refusal = admissionRefusalOf(value);
  return refusal ? nativeAdmissionRefusalText(refusal) : undefined;
}

/** Fixed/closed diagnostic text and the validated service a failure carries. */
export function nativeFailureDetail(value: Record<string, unknown>): {
  message?: string;
  service?: string;
} {
  const service =
    typeof value.service === "string" && NATIVE_SERVICE.test(value.service)
      ? value.service
      : undefined;
  const message =
    networkRequestFailureMessage(value) ??
    stateComponentFailureMessage(value) ??
    pendingImageProofReason(value) ??
    bridgeSocketsFailureMessage(value) ??
    execStageFailureMessage(value) ??
    routeProbeFailureMessage(value, service) ??
    admissionFailureMessage(value) ??
    fixedNativeMessage(value);
  return {
    ...(message ? { message } : {}),
    ...(service ? { service } : {}),
  };
}

type SafeNativeFailure = Readonly<{
  code: string;
  causeCode?: string;
  message?: string;
  service?: string;
  /** Set only by the frontend's effect-free static review, never runtime output. */
  startupPhase?: "static-preflight";
  /** Why a pool start was refused before boot; see {@link NativeAdmissionRefusal}. */
  admission?: NativeAdmissionRefusal;
}>;
/** Opaque association: never retain an error, its text, logs, causes or getters. */
const retainedFailures = new WeakMap<object, SafeNativeFailure>();

export function nativeRuntimeFailure(
  error: unknown
): SafeNativeFailure | undefined {
  return typeof error === "object" && error !== null
    ? retainedFailures.get(error)
    : undefined;
}

/** Preserve safe detail through a closed cleanup wrapper without an Error cause. */
export function retainNativeRuntimeFailure<T extends Error>(opts: {
  readonly error: T;
  readonly original: unknown;
}): T {
  const detail = nativeRuntimeFailure(opts.original);
  if (detail) {
    retainedFailures.set(opts.error, detail);
  }
  return opts.error;
}

/**
 * Value-free runtime detail appended after a closed native failure sentence:
 * fixed runtime text or closed probe guidance, and its validated service.
 */
export function nativeFailureNote(detail: {
  readonly message?: string;
  readonly service?: string;
}): string {
  if (detail.service && detail.message) {
    return ` Service ${detail.service}: ${detail.message}`;
  }
  if (detail.message) {
    return ` Runtime: ${detail.message}`;
  }
  return detail.service ? ` Service: ${detail.service}.` : "";
}

/**
 * Structured native codes remain safe to inspect without exposing subprocess
 * diagnostics. The message is closed, so the CLI prints it without a stack.
 */
export class NativeRuntimeRequestError extends ClosedCliError {
  /** Owned request child ended by a terminal stop signal, independent of frontend event ordering. */
  readonly stopSignal: "SIGINT" | "SIGTERM" | undefined;
  readonly nativeCode: string | undefined;
  readonly nativeCauseCode: string | undefined;
  /** Fixed/closed diagnostic text; see {@link nativeFailureNote}. */
  readonly nativeMessage: string | undefined;
  readonly nativeService: string | undefined;
  readonly nativeStopFailures: readonly NativeStopFailure[] | undefined;
  readonly nativeConfigurationRefusals:
    | readonly NativeConfigurationRefusal[]
    | undefined;
  /** Why a pool start was refused before boot (HACK-3001); nothing was started. */
  readonly nativeAdmission: NativeAdmissionRefusal | undefined;

  constructor(opts: {
    readonly stopSignal?: "SIGINT" | "SIGTERM";
    readonly message: string;
    readonly nativeCode?: string;
    readonly nativeCauseCode?: string;
    /** Only safe text admitted by nativeFailureDetail; this can cross IPC. */
    readonly nativeMessage?: string;
    readonly nativeService?: string;
    readonly nativeStopFailures?: readonly NativeStopFailure[];
    readonly nativeConfigurationRefusals?: readonly NativeConfigurationRefusal[];
    readonly nativeStartupPhase?: "static-preflight";
    /** Only the validated diagnostic of an `admission_rejected` reply. */
    readonly nativeAdmission?: NativeAdmissionRefusal;
  }) {
    super(opts.message);
    this.stopSignal = opts.stopSignal;
    this.nativeCode = opts.nativeCode;
    this.nativeCauseCode = opts.nativeCauseCode;
    this.nativeMessage = opts.nativeMessage;
    this.nativeService = opts.nativeService;
    this.nativeStopFailures = opts.nativeStopFailures;
    this.nativeConfigurationRefusals = opts.nativeConfigurationRefusals;
    this.nativeAdmission =
      opts.nativeCode === NATIVE_ADMISSION_REJECTED
        ? opts.nativeAdmission
        : undefined;
    if (opts.nativeCode && ERROR_CODE.test(opts.nativeCode)) {
      retainedFailures.set(
        this,
        Object.freeze({
          code: opts.nativeCode,
          ...(opts.nativeCauseCode && ERROR_CODE.test(opts.nativeCauseCode)
            ? { causeCode: opts.nativeCauseCode }
            : {}),
          ...(opts.nativeStartupPhase === "static-preflight"
            ? { startupPhase: "static-preflight" as const }
            : {}),
          ...nativeFailureDetail({
            message: opts.nativeMessage,
            message_fixed: true,
            service: opts.nativeService,
          }),
          ...(this.nativeAdmission ? { admission: this.nativeAdmission } : {}),
        })
      );
    }
  }
}

/** Only a complete cache-image refusal can carry this guidance out of pull. */
export class NativeCacheImageRateLimitError extends NativeRuntimeRequestError {
  constructor() {
    super({
      message:
        "The registry rate-limited this pull (HTTP 429). Wait before retrying.",
      nativeCode: "registry_image",
      nativeCauseCode: "registry_http_429",
    });
  }
}

/** Preserve owned-child stop evidence through wrappers that replace other runtime failures. */
export function isNativeRuntimeStopError(
  error: unknown
): error is NativeRuntimeRequestError {
  return (
    error instanceof NativeRuntimeRequestError && error.stopSignal !== undefined
  );
}

/** Classify a child stop independently of when the frontend's signal handler is scheduled. */
function throwIfNativeRuntimeStopped(signal: SubprocessSignal | null): void {
  if (signal === "SIGINT" || signal === "SIGTERM") {
    throw new NativeRuntimeRequestError({
      message:
        "Native runtime request was interrupted; its outcome may be uncertain. No request was replayed.",
      stopSignal: signal,
    });
  }
}

/**
 * Native inspection code for a run whose journal is exactly absent and whose
 * foreground owner is not published: no runtime state was ever reserved. It is
 * point-in-time only; a caller must separately prove the run's consumer settled
 * (or cannot exist) before treating it as retirement authority.
 */
export const NATIVE_GRAPH_UNRESERVED = "native_graph_unreserved";

/** Native code for a read against a candidate runtime that is not running. */
export const NATIVE_RUNTIME_NOT_RUNNING = "runtime_not_running";

/**
 * True when a native request was refused because the candidate runtime is not
 * running. Direct requests report this before guest access. Authored foreground
 * control first authenticates its saved journal and owner, then wraps the same
 * runtime refusal in its fixed control code. Neither form supplies live health.
 * A read-only caller must still recheck its saved selection and executable.
 */
export function isNativeRuntimeNotRunning(error: unknown): boolean {
  return (
    error instanceof NativeRuntimeRequestError &&
    nativeCodesReportRuntimeNotRunning(error)
  );
}

/**
 * True when a bounded native code pair reports a stopped runtime, either
 * directly or wrapped by authored foreground control (see
 * {@link isNativeRuntimeNotRunning}). Callers that carry the codes without the
 * request error, such as a failed foreground start, classify with this.
 */
export function nativeCodesReportRuntimeNotRunning(codes: {
  readonly nativeCode?: string;
  readonly nativeCauseCode?: string;
}): boolean {
  return (
    codes.nativeCode === NATIVE_RUNTIME_NOT_RUNNING ||
    (codes.nativeCode === "native_graph_foreground" &&
      codes.nativeCauseCode === NATIVE_RUNTIME_NOT_RUNNING)
  );
}

export interface NativeRuntimeSelection {
  readonly binary: string;
  readonly home: string;
}

const MAX_OUTPUT_BYTES = 16 * 1024 * 1024;
const MAX_PRIVATE_INPUT_BYTES = 256 * 1024;
// Configuration refusals can originate during planning or startup, including
// authored graph native plan/frontend-plan. Keep the same bounded envelope for
// every structured error; startup output still requires its explicit decoder.
const MAX_NATIVE_FAILURE_BYTES = 1024 * 1024;

/**
 * Exit-relative bound on draining an owned native child's stdout and stderr.
 *
 * The native runtime writes its closed error code (and any response or
 * readiness line) before it exits, so those bytes are already in the pipes
 * when the exit is observed; with no other writer, EOF follows immediately
 * and the drain ends there. This bound only ends a drain that EOF cannot end:
 * a descendant that inherited a pipe and keeps it open. It is measured from
 * the observed exit, not from spawn, and is deliberately generous so that a
 * heavily oversubscribed host still schedules the pipe readers before it
 * expires. A 250 ms bound lost the closed code under load for the foreground
 * graph owner (HACK-1350) and for bounded one-shot requests (HACK-1387).
 * Shared by {@link invokeNativeRuntime} and the foreground graph owner. The
 * documented floor is 5 s; `tests/native-runtime-client.test.ts` fails if the
 * bound drops below it (HACK-1425).
 */
export const NATIVE_EXIT_DRAIN_BOUND_MS = 5000;
const REQUEST_BUDGET_REFUSAL =
  "Native runtime request exceeds its input or time budget.";
const SYSTEM_ENVIRONMENT = ["PATH", "HOME", "TMPDIR", "USER", "LOGNAME"];

/** Resolve the current invocation's runtime without creating runtime state. */
export function resolveNativeRuntimeSelection(
  env?: Readonly<Record<string, string | undefined>>
): NativeRuntimeSelection | null {
  if (
    (env ? env.HACK_RUNTIME_BACKEND : activeRuntimeEngine().engine) !== "native"
  ) {
    return null;
  }
  return resolveNativeSetupSelection(env);
}

/** Use the real executable location so Homebrew and user symlinks work. */
function bundledNativeBinary(
  env: Readonly<Record<string, string | undefined>>
): string | undefined {
  let executable: string;
  try {
    executable = realpathSync(process.execPath);
  } catch {
    return undefined;
  }
  const directory = dirname(executable);
  const configuredAssets = normalizeHomeDir(env.HACK_ASSETS_DIR);
  const hackHome = normalizeHomeDir(env.HACK_HOME);
  const userHome = normalizeHomeDir(env.HOME) ?? normalizeHomeDir(homedir());
  for (const path of [
    ...(configuredAssets ? [join(configuredAssets, "native/hack-native")] : []),
    join(directory, "assets/native/hack-native"),
    join(directory, "../assets/native/hack-native"),
    join(directory, "hack-native"),
    ...(hackHome ? [join(hackHome, "assets/native/hack-native")] : []),
    ...(userHome ? [join(userHome, ".hack/assets/native/hack-native")] : []),
  ]) {
    try {
      accessSync(path, constants.X_OK);
      return path;
    } catch {
      // Try the next supported archive or installed layout.
    }
  }
  return undefined;
}

export function installedNativeAvailable(): boolean {
  return (
    process.platform === "darwin" &&
    process.arch === "arm64" &&
    bundledNativeBinary(process.env) !== undefined
  );
}

/** Native setup is explicit even when the project uses the Compose backend. */
export function resolveNativeSetupSelection(
  env: Readonly<Record<string, string | undefined>> = process.env
): NativeRuntimeSelection {
  const platformRefusal = nativePlatformRefusal({
    platform: process.platform,
    arch: process.arch,
    env,
  });
  if (platformRefusal) {
    throw new HackCliError({
      code: "E_UNSUPPORTED_PLATFORM",
      message: platformRefusal,
    });
  }
  const bound = standardNativeBinding();
  if (bound) {
    return bound;
  }
  const binary = env.HACK_NATIVE_BINARY?.trim() || bundledNativeBinary(env);
  if (!(binary && isAbsolute(binary))) {
    throw new ClosedCliError(nativeRuntimeUnavailableMessage());
  }
  const home = resolveNativeHome(env);
  return { binary, home };
}

/** Selecting a home never creates it. Explicit isolation overrides fail closed. */
export function resolveNativeHome(
  env: Readonly<Record<string, string | undefined>> = process.env
): string {
  const explicit = readAbsolutePathOverride({
    name: "HACK_NATIVE_HOME",
    value: env.HACK_NATIVE_HOME,
  });
  if (explicit) {
    return explicit;
  }
  const hackHome = readAbsolutePathOverride({
    name: "HACK_HOME",
    value: env.HACK_HOME,
  });
  if (hackHome) {
    return join(hackHome, "native-runtime");
  }
  const userHome = normalizeHomeDir(env.HOME) ?? normalizeHomeDir(homedir());
  if (!userHome) {
    throw new ClosedCliError(
      "Native runtime needs an absolute HOME, HACK_HOME or HACK_NATIVE_HOME."
    );
  }
  return join(userHome, ".hack", "native-runtime");
}

/**
 * Bounded one-shot control requests. Private input travels only over stdin;
 * subprocess diagnostics are omitted because they can contain application data.
 * A failed or timed-out mutation has an uncertain outcome and is never replayed.
 */
export async function invokeNativeRuntime(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly args: readonly string[];
  readonly cwd: string;
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
  /** Graph append rollback wait and the second-interrupt cutoff. */
  readonly appendCancellation?: {
    readonly waitMs: number;
    readonly forceSignal: AbortSignal;
  };
  readonly onImageWait?: (
    waiting: boolean,
    reference?: string,
    working?: boolean
  ) => void;
  /**
   * A start's lease wait that lasted about 3 s (HACK-2724): called once per
   * wait with the runtime's closed holder token (`hack.lease-wait:begin`).
   * Only a request that sets this asks the runtime to report.
   */
  readonly onLeaseWait?: (holder: string) => void;
  readonly privateInput?: Uint8Array;
  /**
   * For `graph status`, request combined parallel owner cross-check via
   * `graph.status_with_owner` when supported by the warm runtime service.
   */
  readonly includeOwnerStatus?: boolean;
  /** Graph exec and run-service return command exit status alongside JSON. */
  readonly serviceExecResponse?: boolean;
  /** Native authored status must finish when its owned child exits or admission is canceled. */
  readonly boundNativeStatusDrain?: boolean;
  /** Finite authored logs bind output drains to their exact read child. */
  readonly boundNativeAuthoredLogsDrain?: boolean;
  /** Finite authored exec closes stdin and binds output to its exact request child. */
  readonly boundNativeAuthoredExecDrain?: boolean;
  /** Finite authored one-off run shares exec's closed argv domain under the one-off action. */
  readonly boundNativeAuthoredOneOffDrain?: boolean;
  /** Native source planning and journal inspection also bind pipe lifetime to their owned read child. */
  readonly boundNativeAuthoredReadDrain?: boolean;
  /** Explicit recovery requests have their own closed argv domain and never accept private input. */
  readonly boundNativeAuthoredRecoveryDrain?: "selection" | "cleanup";
  /**
   * Test seam for a bound drain: how long after the child's observed exit a
   * pipe a descendant still holds keeps being read. Production callers leave
   * it at {@link NATIVE_EXIT_DRAIN_BOUND_MS}; EOF ends the drain earlier.
   */
  readonly exitDrainBoundMs?: number;
  /**
   * `"own"` starts the request in its own process group, so a terminal's
   * Ctrl-C, which reaches the whole foreground group, reaches only the caller.
   * The caller then decides what the interrupt means. A restart stopping its
   * old run uses this (HACK-1953): its frontend handles SIGINT and lets the
   * committed stop finish. The caller's `signal`, timeout and cleanup still
   * end the child.
   */
  readonly processGroup?: "inherit" | "own";
}): Promise<unknown> {
  if (opts.signal?.aborted) {
    throw new NativeRuntimeRequestError({
      message:
        "Native runtime request was canceled before admission; no request was started.",
    });
  }
  const timeoutMs = opts.timeoutMs ?? 180_000;
  const bound = boundDrainSelection(opts);
  const exitDrainBoundMs = exitDrainBound(opts.exitDrainBoundMs);
  if (
    !(
      validExecResponseSelection(opts.args, opts.serviceExecResponse) &&
      validBoundDrainSelection(
        opts.args,
        bound,
        opts.privateInput !== undefined
      ) &&
      Number.isSafeInteger(exitDrainBoundMs) &&
      exitDrainBoundMs >= 1
    )
  ) {
    // Internal invariant: callers build these argv shapes; no user input selects them.
    throw new Error(REQUEST_BUDGET_REFUSAL);
  }
  const runtimeCommand = opts.args[0] === "runtime" ? opts.args[1] : undefined;
  const imageBatch = runtimeCommand === "ensure-images";
  const append = opts.args[0] === "graph" && opts.args[1] === "extend";
  const appendWaitMs =
    opts.appendCancellation?.waitMs ?? NATIVE_APPEND_DEFAULT_WAIT_MS;
  let maxTimeoutMs = 600_000;
  if (imageBatch) {
    maxTimeoutMs = 3_600_000;
  } else if (runtimeCommand === "retain-build-bases") {
    maxTimeoutMs = NATIVE_BUILD_RETENTION_TIMEOUT_MS;
  } else if (append) {
    // An in-place restart (HACK-3478) adds the stop's own 45 s allowance.
    maxTimeoutMs = opts.args.includes("--restart-in-place") ? 660_000 : 615_000;
  }
  if (
    !Number.isSafeInteger(timeoutMs) ||
    timeoutMs < 1 ||
    timeoutMs > maxTimeoutMs ||
    (opts.privateInput?.byteLength ?? 0) > MAX_PRIVATE_INPUT_BYTES
  ) {
    // A selected startup timeout or the managed environment size can exceed these bounds.
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: REQUEST_BUDGET_REFUSAL,
    });
  }
  const baseEnv: Record<string, string> = {};
  for (const key of SYSTEM_ENVIRONMENT) {
    const value = process.env[key];
    if (value !== undefined) {
      baseEnv[key] = value;
    }
  }
  const env: Record<string, string> = { ...baseEnv };
  // Validate request settings before choosing a transport or spawning.
  const hotReloadEnv = nativeHotReloadEnvironment(opts.args);
  const admissionReuseEnv = nativeAdmissionReuseEnvironment(opts.args);
  const vmmBackendEnv = nativeVmmBackendEnvironment(opts.args);
  const postStartReclaimEnv = nativePostStartReclaimEnvironment(opts.args);
  Object.assign(env, hotReloadEnv);
  Object.assign(env, admissionReuseEnv);
  Object.assign(env, vmmBackendEnv);
  Object.assign(env, postStartReclaimEnv);
  if (opts.onImageWait) {
    env.HACK_INTERNAL_REPORT_IMAGE_WAIT = imageBatch ? "batch" : "1";
  }
  if (opts.onLeaseWait) {
    env.HACK_INTERNAL_REPORT_LEASE_WAIT = "1";
  }
  if (opts.args[0] === "runtime" && opts.args[1] === "down") {
    closeNativeServicePool(opts.runtime.home);
  }
  const hasRuntimeUpEnv =
    Object.keys(hotReloadEnv).length > 0 ||
    Object.keys(admissionReuseEnv).length > 0 ||
    Object.keys(postStartReclaimEnv).length > 0;
  // The warm service cannot apply per-request provider settings.
  const serviceEligible =
    bound === undefined &&
    Object.keys(vmmBackendEnv).length === 0 &&
    (!opts.serviceExecResponse ||
      (opts.args[0] === "graph" && opts.args[1] === "exec")) &&
    stepStoreRuntimeArgs().length === 0 &&
    process.env.HACK_NATIVE_SERVICE_DISABLE !== "1" &&
    process.env.HACK_NATIVE_RUNTIME_SERVICE !== "0";
  const serviceRequest = serviceEligible
    ? selectNativeServiceRequest({
        args: opts.args,
        privateInput: opts.privateInput,
        includeOwnerStatus: opts.includeOwnerStatus,
        reportLeaseWait: opts.onLeaseWait !== undefined,
        hasImageWait: opts.onImageWait !== undefined,
        hasRuntimeUpEnv,
      })
    : undefined;
  const expectedBuildId = serviceRequest
    ? readSelectedBinaryBuildId(opts.runtime.binary)
    : undefined;
  let verifiedSocket =
    serviceRequest && expectedBuildId !== undefined
      ? resolveVerifiedServiceSocket(opts.runtime.home)
      : undefined;
  if (
    serviceRequest &&
    expectedBuildId !== undefined &&
    !verifiedSocket &&
    canAutoStartNativeService(opts.runtime)
  ) {
    await ensureNativeServiceStarted({
      runtime: opts.runtime,
      env: baseEnv,
      timeoutMs,
      signal: opts.signal,
    });
    if (opts.signal?.aborted) {
      throw new NativeRuntimeRequestError({
        message:
          "Native runtime request was canceled before admission; no request was started.",
      });
    }
    verifiedSocket = resolveVerifiedServiceSocket(opts.runtime.home);
  }
  if (serviceRequest && expectedBuildId !== undefined && verifiedSocket) {
    const serviceResult = await tryInvokeNativeService({
      home: opts.runtime.home,
      binary: opts.runtime.binary,
      expectedBuildId,
      verified: verifiedSocket,
      request: serviceRequest,
      args: opts.args,
      timeoutMs,
      signal: opts.signal,
    });
    if (serviceResult.handled) {
      if (serviceResult.uncertain) {
        const runId =
          typeof serviceRequest.args.run_id === "string"
            ? serviceRequest.args.run_id
            : undefined;
        const observedPhase =
          runId !== undefined && isGraphMutationServiceOp(serviceRequest.op)
            ? await inspectUncertainGraphRunPhase({
                runtime: opts.runtime,
                cwd: opts.cwd,
                runId,
                signal: opts.signal,
              })
            : undefined;
        throw serviceReplyUncertainError({
          op: serviceRequest.op,
          runId,
          observedPhase,
        });
      }
      return serviceResult.value;
    }
  }
  if (opts.signal?.aborted) {
    throw new NativeRuntimeRequestError({
      message:
        "Native runtime request was canceled before admission; no request was started.",
    });
  }
  const child = startupTimingSpawn(
    [
      opts.runtime.binary,
      "--candidate-root",
      opts.runtime.home,
      // HACK-2461: the per-user step store, only with HACK_STEP_STORE=on.
      ...stepStoreRuntimeArgs(),
      ...opts.args,
      ...(append ? ["--cancel-wait-ms", String(appendWaitMs)] : []),
    ],
    {
      cwd: opts.cwd,
      env: childEnvironment(env),
      stdin: opts.privateInput ? "pipe" : "ignore",
      stdout: "pipe",
      stderr: "pipe",
      // The frontend forwards Ctrl-C after isolating the append client from
      // terminal signals, so the client can keep draining the owner's reply.
      detached: append || opts.processGroup === "own",
    }
  );
  // A descendant may inherit a pipe after the owned child exits. The child's
  // exit, not that writer's EOF, bounds draining (see
  // NATIVE_EXIT_DRAIN_BOUND_MS); its own closed code and response are already
  // in the pipes at exit, so EOF normally ends the drain long before the bound.
  const drain =
    bound === undefined && !append ? undefined : new AbortController();
  let drainTimer: ReturnType<typeof setTimeout> | undefined;
  if (drain) {
    void child.exited.then(() => {
      drainTimer = setTimeout(() => drain.abort(), exitDrainBoundMs);
    });
  }
  const failureDetails =
    runtimeCommand === "cache-image"
      ? readCacheImageFailure(child.stderr)
      : readNativeFailure(
          child.stderr,
          drain?.signal,
          undefined,
          false,
          opts.onImageWait,
          opts.onLeaseWait
        );
  let timedOut = false;
  let canceled = false;
  let appendForced = false;
  let cancelTimer: ReturnType<typeof setTimeout> | undefined;
  const kill = () => {
    drain?.abort();
    child.kill("SIGKILL");
  };
  const timer = setTimeout(() => {
    timedOut = true;
    kill();
  }, timeoutMs);
  const forceAppend = () => {
    appendForced = true;
    kill();
  };
  const cancel = () => {
    canceled = true;
    if (append) {
      clearTimeout(timer);
      child.kill("SIGTERM");
      cancelTimer = setTimeout(forceAppend, appendWaitMs);
    } else {
      kill();
    }
  };
  const forceSignal = append ? opts.appendCancellation?.forceSignal : undefined;
  opts.signal?.addEventListener("abort", cancel, { once: true });
  forceSignal?.addEventListener("abort", forceAppend, { once: true });
  if (opts.signal?.aborted) {
    cancel();
  }
  if (forceSignal?.aborted) {
    forceAppend();
  }
  try {
    const inputFailure = await writeNativePrivateInput(
      child.stdin,
      opts.privateInput
    );
    const bytes = await readBoundedOutput(child.stdout, drain?.signal);
    const code = await child.exited;
    const failure = await failureDetails;
    if (appendForced || (canceled && !append)) {
      throw new NativeRuntimeRequestError({
        message:
          "Native runtime request was canceled; its outcome may be uncertain. No request was replayed.",
      });
    }
    throwIfNativeRuntimeStopped(child.signalCode);
    if (outputBound(bound) && drain?.signal.aborted) {
      throw new NativeRuntimeRequestError({
        message:
          "Native authored command output did not settle; no output was admitted. Command effects may have occurred; no request was replayed.",
      });
    }
    rethrowNativeInputFailure(inputFailure, {
      interrupted: timedOut,
      code,
      nativeCode: failure?.code,
    });
    return completionResponse(
      bytes,
      code,
      timedOut,
      failure,
      opts.args,
      opts.serviceExecResponse,
      opts.runtime
    );
  } finally {
    opts.signal?.removeEventListener("abort", cancel);
    forceSignal?.removeEventListener("abort", forceAppend);
    clearTimeout(timer);
    clearTimeout(cancelTimer);
    if (child.exitCode === null) {
      child.kill("SIGKILL");
      await child.exited;
    }
    clearTimeout(drainTimer);
    drain?.abort();
    if (commandBound(bound)) {
      await failureDetails;
    }
  }
}

/** The exit-relative drain bound in effect: the test seam's value, else the shared constant. */
function exitDrainBound(selected: number | undefined): number {
  return selected ?? NATIVE_EXIT_DRAIN_BOUND_MS;
}

/** One bound output drain per request; the public flags remain the callers' contract. */
type BoundDrain =
  | "status"
  | "exec"
  | "one-off"
  | "logs"
  | "read"
  | "recovery-selection"
  | "recovery-cleanup";
/** Exec and one-off run carry command output and join their failure reader after settlement. */
function commandBound(bound: BoundDrain | "conflict" | undefined): boolean {
  return bound === "exec" || bound === "one-off";
}
/** Logs and command drains must settle before any captured bytes are admitted. */
function outputBound(bound: BoundDrain | "conflict" | undefined): boolean {
  return bound === "logs" || commandBound(bound);
}

/**
 * Fold the drain flags into one selection. More than one selected flag is a
 * conflict that no argv shape can satisfy, so it reports a reserved value that
 * the validator refuses.
 */
function boundDrainSelection(opts: {
  readonly boundNativeStatusDrain?: boolean;
  readonly boundNativeAuthoredExecDrain?: boolean;
  readonly boundNativeAuthoredOneOffDrain?: boolean;
  readonly boundNativeAuthoredLogsDrain?: boolean;
  readonly boundNativeAuthoredReadDrain?: boolean;
  readonly boundNativeAuthoredRecoveryDrain?: "selection" | "cleanup";
}): BoundDrain | "conflict" | undefined {
  const selected: BoundDrain[] = [];
  if (opts.boundNativeStatusDrain) {
    selected.push("status");
  }
  if (opts.boundNativeAuthoredExecDrain) {
    selected.push("exec");
  }
  if (opts.boundNativeAuthoredOneOffDrain) {
    selected.push("one-off");
  }
  if (opts.boundNativeAuthoredLogsDrain) {
    selected.push("logs");
  }
  if (opts.boundNativeAuthoredReadDrain) {
    selected.push("read");
  }
  if (opts.boundNativeAuthoredRecoveryDrain !== undefined) {
    selected.push(`recovery-${opts.boundNativeAuthoredRecoveryDrain}`);
  }
  if (selected.length > 1) {
    return "conflict";
  }
  return selected[0];
}

function validBoundDrainSelection(
  args: readonly string[],
  bound: BoundDrain | "conflict" | undefined,
  privateInput: boolean
): boolean {
  switch (bound) {
    case undefined:
      return true;
    case "status":
      return validNativeStatusDrainSelection(args);
    case "exec":
      return validNativeAuthoredExecDrainSelection(args, privateInput, "exec");
    case "one-off":
      return validNativeAuthoredExecDrainSelection(
        args,
        privateInput,
        "one-off"
      );
    case "logs":
      return validNativeAuthoredLogsDrainSelection(args, privateInput);
    case "read":
      return validNativeAuthoredReadDrainSelection(args, privateInput);
    case "recovery-selection":
      return validNativeAuthoredRecoveryDrainSelection(
        args,
        "selection",
        privateInput
      );
    case "recovery-cleanup":
      return validNativeAuthoredRecoveryDrainSelection(
        args,
        "cleanup",
        privateInput
      );
    default:
      return false;
  }
}

function validNativeAuthoredLogsDrainSelection(
  args: readonly string[],
  privateInput: boolean
): boolean {
  const tail = args[8] ?? "";
  return (
    !privateInput &&
    args.length === 10 &&
    args[0] === "graph" &&
    args[1] === "native" &&
    args[2] === "logs" &&
    args[3] === "--run-id" &&
    NATIVE_RUN.test(args[4] ?? "") &&
    args[5] === "--service" &&
    NATIVE_SERVICE.test(args[6] ?? "") &&
    args[7] === "--tail" &&
    NATIVE_TAIL.test(tail) &&
    Number(tail) <= 1000 &&
    args[9] === "--json"
  );
}

function validNativeStatusDrainSelection(args: readonly string[]): boolean {
  return (
    args.length === 8 &&
    args[0] === "graph" &&
    args[1] === "native" &&
    args[2] === "control" &&
    args[3] === "--run-id" &&
    NATIVE_RUN.test(args[4] ?? "") &&
    args[5] === "--action" &&
    (args[6] === "status" || args[6] === "observe") &&
    args[7] === "--json"
  );
}

function validNativeAuthoredReadDrainSelection(
  args: readonly string[],
  privateInput: boolean
): boolean {
  return (
    !privateInput &&
    args.length === 6 &&
    args[0] === "graph" &&
    args[1] === "native" &&
    args[5] === "--json" &&
    ((["plan", "frontend-plan"].includes(args[2] ?? "") &&
      args[3] === "--source-file" &&
      isAbsolute(args[4] ?? "")) ||
      (args[2] === "inspect" &&
        args[3] === "--run-id" &&
        NATIVE_RUN.test(args[4] ?? "")))
  );
}

function validNativeAuthoredRecoveryDrainSelection(
  args: readonly string[],
  selected: "selection" | "cleanup",
  privateInput: boolean
): boolean {
  return (
    !privateInput &&
    args[0] === "graph" &&
    args[1] === "native" &&
    args[3] === "--run-id" &&
    NATIVE_RUN.test(args[4] ?? "") &&
    ((selected === "selection" &&
      args.length === 6 &&
      args[2] === "recovery-selection" &&
      args[5] === "--json") ||
      (selected === "cleanup" &&
        args.length === 10 &&
        args[2] === "recover-live-owner" &&
        args[5] === "--expect-receipt" &&
        NATIVE_HASH.test(args[6] ?? "") &&
        args[7] === "--expect-owner" &&
        NATIVE_HASH.test(args[8] ?? "") &&
        args[9] === "--json"))
  );
}

export function nativeProviderPinMessage(): string {
  const setup = currentLauncherCommand(["native", "setup"]);
  return `This native home was prepared with a different provider version than this build's pin. If ${setup} offers an in-place upgrade, use it once the pool is idle. It keeps volumes and project state. Otherwise, use the release that started its pool: stop its projects, run its doctor command, then use the pool-stop command doctor prints for this idle home. If that release predates the doctor hint, follow its native candidate guide to stop the pool. Keep this home for its data and prepare a fresh home for this build. See docs/guides/native-candidate.md.`;
}

/**
 * The whole line for an exec that brought fresh values to a service container
 * that started without them (HACK-2740). Nothing ran and nothing is uncertain,
 * so it carries no generic "inspect owned state" advice. Finite and interactive
 * exec print the same line.
 */
export const NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE =
  "Native exec refused (graph_service_exec_environment_changed): the service has env values that this run did not start with, for example after hack env set. Run hack down, then hack up, to start with them. No command was started.";

/**
 * Home-scoped stop and retry guidance when a previous debounced guest memory-return request
 * did not confirm completion on the active VM boot (`memory_return_uncertain`).
 *
 * `hack native recover` refuses a responsive running VM, so the primary recovery path is
 * the home-scoped `runtime down --json` command (with `hack native recover` only if the VM
 * already exited).
 */
export function nativeMemoryReturnUncertainMessage(runtime?: {
  readonly binary: string;
  readonly home: string;
}): string {
  const up = currentLauncherCommand(["up"]);
  const recover = currentLauncherCommand(["native", "recover"]);
  const stopHint = runtime
    ? `Stop the native VM pool with ${nativePoolStopCommand(runtime)} (or run ${recover} if the VM already exited), then retry ${up}.`
    : `Run ${currentLauncherCommand(["doctor"])} for this home's pool-stop command (or run ${recover} if the VM already exited), then retry ${up}.`;
  return `Native runtime request refused (memory_return_uncertain): a previous guest memory-return request did not confirm completion on this VM boot. ${stopHint}`;
}

/** The line a failed runtime request prints; exported for its tests. */
export function nativeFailureMessage(
  failure: NativeFailure | undefined,
  args: readonly string[] = [],
  runtime?: { readonly binary: string; readonly home: string }
): string {
  if (failure?.code === "provider_pin_changed") {
    return `Native runtime request failed (provider_pin_changed); ${nativeProviderPinMessage()}`;
  }
  if (failure?.code === "memory_return_uncertain") {
    return nativeMemoryReturnUncertainMessage(runtime);
  }
  if (failure?.code === "graph_service_exec_environment_changed") {
    return NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE;
  }
  if (failure?.code === NATIVE_ADMISSION_REJECTED) {
    // Nothing was started and nothing is retained: the reasons are the report.
    return failure.admission
      ? nativeAdmissionRefusalMessage(failure.admission)
      : nativeAdmissionUnreadMessage(currentLauncherCommand(["doctor"]));
  }
  const code = failure
    ? ` (${failure.code}${failure.causeCode ? `: ${failure.causeCode}` : ""})`
    : "";
  if (
    (failure?.code === "process_identity_unavailable" ||
      (failure?.code === "native_graph_foreground" &&
        failure.causeCode === "process_identity_unavailable")) &&
    ((args[0] === "graph" && args[1] === "status") ||
      validNativeStatusDrainSelection(args))
  ) {
    return `Native runtime request failed${code}; service status is unknown. Run ${currentLauncherCommand(["doctor"])} to inspect the pool. If the VM exited, run ${currentLauncherCommand(["native", "recover"])}.`;
  }
  const guidance = failure
    ? (nativeBridgeCapacityGuidance(failure) ??
      nativePlanChangeGuidance(failure.code, failure.planChange))
    : undefined;
  return `Native runtime request failed${code}; ${guidance ?? "inspect owned state before retrying."}${failure ? nativeFailureNote(failure) : ""}${nativeStopFailureSummary(failure?.stopFailures)}`;
}

function completionResponse(
  bytes: Uint8Array,
  code: number,
  timedOut: boolean,
  failure: NativeFailure | undefined,
  args: readonly string[],
  serviceExecResponse?: boolean,
  runtime?: { readonly binary: string; readonly home: string }
): unknown {
  if (serviceExecResponse && !timedOut && !failure) {
    return parseExecCompletion(bytes, code);
  }
  if (timedOut) {
    throw new NativeRuntimeRequestError({
      message:
        "Native runtime request timed out; inspect owned state before retrying.",
      nativeCode: "native_request_timeout",
    });
  }
  if (code !== 0 || (serviceExecResponse && failure)) {
    if (
      args[0] === "runtime" &&
      args[1] === "cache-image" &&
      code === 2 &&
      bytes.byteLength === 0 &&
      failure?.code === "registry_image" &&
      failure.causeCode === "registry_http_429"
    ) {
      throw new NativeCacheImageRateLimitError();
    }
    throw new NativeRuntimeRequestError({
      message: nativeFailureMessage(failure, args, runtime),
      nativeCode: failure?.code,
      nativeCauseCode: failure?.causeCode,
      nativeMessage: failure?.message,
      nativeService: failure?.service,
      nativeStopFailures: failure?.stopFailures,
      nativeConfigurationRefusals: failure?.configurationRefusals,
      nativeAdmission: failure?.admission,
    });
  }
  try {
    return JSON.parse(new TextDecoder().decode(bytes)) as unknown;
  } catch {
    throw new ClosedCliError(
      "Native runtime returned an invalid control response."
    );
  }
}

function validExecResponseSelection(
  args: readonly string[],
  selected?: boolean
): boolean {
  if (!selected) {
    return true;
  }
  const separator = args.indexOf("--");
  return (
    args[0] === "graph" &&
    ["exec", "run-service"].includes(args[1] ?? "") &&
    separator > 2 &&
    args.slice(2, separator).includes("--json")
  );
}

function parseExecCompletion(bytes: Uint8Array, code: number): unknown {
  let execResult: unknown;
  try {
    execResult = JSON.parse(new TextDecoder().decode(bytes));
  } catch {
    /* Refuse below without echoing output. */
  }
  if (
    isRecord(execResult) &&
    Number.isInteger(execResult.exit_code) &&
    execResult.exit_code === code &&
    code >= 0 &&
    code <= 255 &&
    typeof execResult.stdout_base64 === "string" &&
    typeof execResult.stderr_base64 === "string" &&
    typeof execResult.truncated === "boolean"
  ) {
    return execResult;
  }
  throw new ClosedCliError(
    "Native exec returned an invalid or inconsistent completion response; command effects may have occurred."
  );
}

async function readBoundedOutput(
  stream: ReadableStream<Uint8Array>,
  signal?: AbortSignal
): Promise<Uint8Array> {
  const chunks: Uint8Array[] = [];
  let total = 0;
  const reader = stream.getReader();
  const cancel = () => {
    void reader.cancel().catch(() => undefined);
  };
  signal?.addEventListener("abort", cancel, { once: true });
  if (signal?.aborted) {
    cancel();
  }
  try {
    while (true) {
      const { done, value: chunk } = await reader.read();
      if (done) {
        break;
      }
      total += chunk.byteLength;
      if (total > MAX_OUTPUT_BYTES) {
        throw new ClosedCliError(
          "Native runtime control response exceeds its output budget."
        );
      }
      chunks.push(chunk);
    }
  } finally {
    signal?.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
  const result = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    result.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return result;
}

/**
 * The runtime's cause of a HOME alias it could not create (HACK-3039): an
 * entry already at that path, an OS error number, or an I/O error kind. It
 * names an error, never a path or a value.
 */
const ALIAS_CREATION_CAUSE =
  /^(?:already_exists|os_error_[0-9]{1,5}|io_[a-z]+(?:_[a-z]+){0,5})$/;

function nativeFailureCause(input: {
  readonly code: string;
  readonly cause: unknown;
}): string | undefined {
  if (typeof input.cause !== "string" || !ERROR_CODE.test(input.cause)) {
    return undefined;
  }
  if (input.code === "socket_alias_collision") {
    return ALIAS_CREATION_CAUSE.test(input.cause) ? input.cause : undefined;
  }
  if (
    (input.code.startsWith("registry_") ||
      input.code === "image_tag_offline_missing") &&
    nativeImageRegistryReason(input.cause)
  ) {
    return input.cause;
  }
  return ["graph_one_off_failed", "graph_owner_recovery"].includes(
    input.code
  ) ||
    (input.code === "native_graph_foreground" &&
      (input.cause === NATIVE_RUNTIME_NOT_RUNNING ||
        input.cause === "graph_status_changed" ||
        input.cause === "process_identity_unavailable" ||
        // The authored owner's pre-effect wait refusals (HACK-2739, HACK-2742),
        // `NATIVE_OWNER_AUTHORED_*` in native-command-lease.ts.
        input.cause === "graph_authored_exec_lease_busy" ||
        input.cause === "graph_authored_run_lease_busy" ||
        input.cause === "graph_authored_command_not_started" ||
        // HACK-2752: a one-off of a storage-backed or live-source service.
        input.cause === "graph_authored_run_mounts_unsupported" ||
        // HACK-2944: an exec whose service's env values could not be passed.
        input.cause === "graph_authored_exec_environment_unsupported" ||
        input.cause === "graph_service_exec_environment_changed" ||
        input.cause === "graph_service_exec_launcher" ||
        // HACK-2949: a one-off whose service's env values could not be passed.
        input.cause === "graph_authored_run_environment_unsupported"))
    ? input.cause
    : undefined;
}

/** Validate a parsed stderr reply; bounded startup logs only when the caller accepts them. */
function nativeFailureFromReply(
  value: unknown,
  startupLogs: boolean
): NativeFailure | undefined {
  if (
    !(
      isRecord(value) &&
      typeof value.code === "string" &&
      ERROR_CODE.test(value.code)
    )
  ) {
    return;
  }
  const causeCode = nativeFailureCause({
    code: value.code,
    cause: value.cause_code,
  });
  const planChange = readNativePlanChange(value.plan_change);
  const admission = admissionRefusalOf(value);
  const logPhase = nativeLogPhase(value.log_phase);
  return {
    code: value.code,
    ...(logPhase ? { logPhase } : {}),
    ...(causeCode ? { causeCode } : {}),
    ...nativeFailureDetail(value),
    configurationRefusals: readNativeConfigurationRefusals(
      value.configuration_refusals
    ),
    ...(planChange ? { planChange } : {}),
    ...(admission ? { admission } : {}),
    ...(["engine_protocol", "engine_rejected", "engine_not_found"].includes(
      value.code === "graph_owner_recovery" &&
        typeof value.cause_code === "string"
        ? value.cause_code
        : value.code
    )
      ? { stopFailures: readNativeStopFailures(value.stop_failures) }
      : {}),
    ...(startupLogs && value.startup_logs !== undefined
      ? { startupLogs: readNativeStartupLogs(value.startup_logs) }
      : {}),
    ...processRefusalsOf(value.process_refusals),
  };
}
function processRefusalsOf(value: unknown): {
  readonly processRefusals?: readonly NativeProcessRefusal[];
} {
  const processRefusals =
    value === undefined ? undefined : readNativeProcessRefusals(value);
  return processRefusals ? { processRefusals } : {};
}

// Cache refresh has no progress frames. Require one UTF-8 JSON object with
// unique keys and ignore all free text, including allegedly fixed messages.
async function readCacheImageFailure(
  stream: ReadableStream<Uint8Array>
): Promise<NativeFailure | undefined> {
  const reader = stream.getReader();
  try {
    // Drain even oversized replies so the child can finish writing.
    const bytes = new Uint8Array(16 * 1024);
    let size = 0;
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      if (size + value.byteLength <= bytes.length) {
        bytes.set(value, size);
      }
      size += value.byteLength;
    }
    if (!size || size > bytes.length) {
      return;
    }
    const text = new TextDecoder("utf-8", {
      fatal: true,
      ignoreBOM: true,
    }).decode(bytes.subarray(0, size));
    const { parseImportDocument } = await import(
      "../lib/native-config-import-parser.ts"
    );
    const { value } = parseImportDocument({ text, document: "config" });
    if (
      value?.code === "registry_image" &&
      value.cause_code === "registry_http_429"
    ) {
      return { code: value.code, causeCode: value.cause_code };
    }
  } catch {
    return;
  } finally {
    reader.releaseLock();
  }
}

/** Only bounded native error codes leave this boundary, never stderr messages. */
async function readNativeFailure(
  stream: ReadableStream<Uint8Array>,
  signal?: AbortSignal,
  limit = MAX_NATIVE_FAILURE_BYTES,
  startupLogs = false,
  onImageWait?: (
    waiting: boolean,
    reference?: string,
    working?: boolean
  ) => void,
  onLeaseWait?: (holder: string) => void
): Promise<NativeFailure | undefined> {
  const reader = stream.getReader();
  const cancel = () => {
    void reader.cancel().catch(() => undefined);
  };
  signal?.addEventListener("abort", cancel, { once: true });
  if (signal?.aborted) {
    cancel();
  }
  const waiting = new Set<string | undefined>();
  let bytes = 0;
  let text = "";
  const decoder = new TextDecoder();
  try {
    while (true) {
      const result = await reader.read();
      if (result.done) {
        break;
      }
      bytes += result.value.byteLength;
      if (bytes <= limit) {
        text += decoder.decode(result.value, { stream: true });
        // Image and lease lines may interleave; consume both until neither leads.
        let scanned: string | undefined;
        while (scanned !== text) {
          scanned = text;
          if (onLeaseWait) {
            text = takeLeaseWaitLines(text, onLeaseWait);
          }
          if (!onImageWait) {
            continue;
          }
          while (text.startsWith("hack.image-wait:")) {
            const newline = text.indexOf("\n");
            if (newline === -1) {
              break;
            }
            const [state, reference] = text.slice(0, newline).split(" ", 2);
            if (
              state === "hack.image-wait:working" ||
              state === "hack.image-wait:finished"
            ) {
              onImageWait(state === "hack.image-wait:working", reference, true);
              text = text.slice(newline + 1);
              continue;
            }
            if (
              state === "hack.image-wait:begin" ||
              state === "hack.image-wait:end"
            ) {
              const active = state.endsWith(":begin");
              if (active) {
                waiting.add(reference);
              } else {
                waiting.delete(reference);
              }
              onImageWait(active, reference);
            } else {
              break;
            }
            text = text.slice(newline + 1);
          }
        }
      }
    }
    if (bytes > limit) {
      return;
    }
    return nativeFailureFromReply(
      JSON.parse(text + decoder.decode()),
      startupLogs
    );
  } catch {
    return;
  } finally {
    for (const reference of waiting) {
      onImageWait?.(false, reference);
    }
    signal?.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
}

const LEASE_WAIT_LINE = /^hack\.lease-wait:(?:begin ([a-z-]{1,32})|end)$/;

/**
 * Consume the runtime's leading lease-wait lines (`hack.lease-wait:begin
 * <holder>`, `hack.lease-wait:end`) and report each begin. A partial line waits
 * for more output; any other leading text ends the scan, so the JSON failure
 * after them still parses.
 */
export function takeLeaseWaitLines(
  text: string,
  onLeaseWait: (holder: string) => void
): string {
  let rest = text;
  while (rest.startsWith("hack.lease-wait:")) {
    const newline = rest.indexOf("\n");
    if (newline === -1) {
      break;
    }
    const line = LEASE_WAIT_LINE.exec(rest.slice(0, newline));
    if (!line) {
      break;
    }
    if (line[1] !== undefined) {
      onLeaseWait(line[1]);
    }
    rest = rest.slice(newline + 1);
  }
  return rest;
}

export async function readNativeFailureCode(
  stream: ReadableStream<Uint8Array>,
  signal?: AbortSignal
): Promise<string | undefined> {
  return (await readNativeFailure(stream, signal))?.code;
}

/**
 * Like {@link readNativeFailureCode}, plus the bounded cause code it allows and
 * the value-free detail of {@link nativeFailureNote}.
 */
export async function readNativeFailureCodes(
  stream: ReadableStream<Uint8Array>,
  signal?: AbortSignal
): Promise<
  | {
      readonly code: string;
      readonly logPhase?: NativeLogFailurePhase;
      readonly causeCode?: string;
      readonly message?: string;
      readonly service?: string;
    }
  | undefined
> {
  const failure = await readNativeFailure(stream, signal);
  return failure === undefined
    ? undefined
    : {
        code: failure.code,
        ...(failure.logPhase ? { logPhase: failure.logPhase } : {}),
        ...(failure.causeCode ? { causeCode: failure.causeCode } : {}),
        ...(failure.message ? { message: failure.message } : {}),
        ...(failure.service ? { service: failure.service } : {}),
      };
}

/**
 * Like {@link readNativeFailureCodes} for a foreground startup reply, which may
 * also carry failed services' bounded output. That output can contain managed
 * values: the caller must redact it before display and never persist it.
 */
export async function readNativeStartupFailure(
  stream: ReadableStream<Uint8Array>,
  signal?: AbortSignal
): Promise<
  | {
      readonly code: string;
      readonly causeCode?: string;
      readonly message?: string;
      readonly service?: string;
      readonly startupLogs?: readonly NativeStartupLogTail[];
      readonly processRefusals?: readonly NativeProcessRefusal[];
    }
  | undefined
> {
  const failure = await readNativeFailure(
    stream,
    signal,
    Math.max(NATIVE_STARTUP_FAILURE_REPLY_BYTES, MAX_NATIVE_FAILURE_BYTES),
    true
  );
  return failure === undefined
    ? undefined
    : {
        code: failure.code,
        ...(failure.causeCode ? { causeCode: failure.causeCode } : {}),
        ...(failure.message ? { message: failure.message } : {}),
        ...(failure.service ? { service: failure.service } : {}),
        ...(failure.startupLogs ? { startupLogs: failure.startupLogs } : {}),
        ...(failure.processRefusals
          ? { processRefusals: failure.processRefusals }
          : {}),
      };
}

/** Capture delivery failure while the caller drains and reaps the receiver, never replaying input. */
export async function writeNativePrivateInput(
  sink: Pick<Bun.FileSink, "write" | "end"> | number | null | undefined,
  input: Uint8Array | undefined
): Promise<{ error: unknown } | undefined> {
  if (!(input && sink) || typeof sink === "number") {
    return;
  }
  try {
    sink.write(input);
    await sink.end();
  } catch (error) {
    return { error };
  }
}

/** Only a confirmed receiver rejection or interruption supersedes a delivery error. */
export function rethrowNativeInputFailure(
  failure: { error: unknown } | undefined,
  result: { interrupted: boolean; code: number; nativeCode: string | undefined }
): void {
  if (
    failure &&
    !result.interrupted &&
    !(result.code !== 0 && result.nativeCode)
  ) {
    throw failure.error;
  }
}

/**
 * The authored exec's or one-off's optional fresh-value flags after any workdir
 * (HACK-2944, HACK-2948): the exact review its private stdin is bound to, then
 * `--environment-stdin`.
 * Returns the index of `--json` and whether the flags are present, or
 * undefined for a malformed pair.
 */
function authoredExecValueFlags(
  args: readonly string[],
  at: number
): { readonly json: number; readonly fresh: boolean } | undefined {
  if (args[at] !== "--expect-review") {
    return { json: at, fresh: false };
  }
  return NATIVE_REVIEW.test(args[at + 1] ?? "") &&
    args[at + 2] === "--environment-stdin"
    ? { json: at + 3, fresh: true }
    : undefined;
}

function validNativeAuthoredExecDrainSelection(
  args: readonly string[],
  privateInput: boolean,
  action: "exec" | "one-off"
): boolean {
  const workdir = args[7] === "--workdir" ? args[8] : undefined;
  const flags = authoredExecValueFlags(args, workdir === undefined ? 7 : 9);
  // Private input is exactly the fresh values of an exec or a one-off run.
  if (!flags || flags.fresh !== privateInput) {
    return false;
  }
  const json = flags.json;
  return (
    args[0] === "graph" &&
    args[1] === "native" &&
    args[2] === action &&
    args[3] === "--run-id" &&
    NATIVE_RUN.test(args[4] ?? "") &&
    args[5] === "--service" &&
    args[json] === "--json" &&
    args[json + 1] === "--" &&
    nativeAuthoredExecOptions(args[6], args.slice(json + 2), workdir)
  );
}

const NATIVE_SERVICE_CONTROL_FRAME_LIMIT = 128 * 1024;
const NATIVE_SERVICE_EXEC_RESPONSE_FRAME_LIMIT = 4 * 1024 * 1024;
const NATIVE_SERVICE_SOCKET_PATH_LIMIT = 103;
const NATIVE_SERVICE_HANDSHAKE_TIMEOUT_MS = 2000;
const NATIVE_SERVICE_ADMIT_BATCH_LIMIT = 64;
const NATIVE_SERVICE_BRIDGE_DEMAND_LIMIT = 16 * 1024;
const NATIVE_SERVICE_AUTOSTART_IDLE_SECONDS = 15;
const NATIVE_SERVICE_AUTOSTART_TIMEOUT_MS = 500;
const NATIVE_SERVICE_AUTOSTART_NOTIFY_LIMIT = 4096;
const NATIVE_SERVICE_AUTOSTART_BACKOFF_MS = 5000;
const NATIVE_SERVICE_POOL_IDLE_MS = 2000;

type NativeServiceOp =
  | "runtime.status"
  | "runtime.probe"
  | "runtime.up_warm"
  | "runtime.admit_images"
  | "image.ensure_warm"
  | "runtime.setup_inspect"
  | "runtime.check_project_share"
  | "runtime.managed_hostname_authority"
  | "graph.status"
  | "graph.status_with_owner"
  | "graph.observe"
  | "graph.owner_status"
  | "graph.inspect"
  | "graph.foreground_owner"
  | "graph.retained_preflight"
  | "graph.restore_selection"
  | "graph.refresh_dependencies"
  | "graph.run_selection"
  | "graph.logs"
  | "graph.exec"
  | "graph.source_compatibility"
  | "graph.sleep"
  | "graph.wake"
  | "graph.cleanup"
  | "graph.exec_private"
  | "project.plan"
  | "project.source_size";

interface NativeServiceRpcRequest {
  readonly op: NativeServiceOp;
  readonly args: Record<string, unknown>;
  readonly privatePayload?: Record<string, unknown>;
  readonly unwrapSingle: boolean;
}

type NativeServiceAttempt =
  | {
      readonly handled: true;
      readonly uncertain?: false;
      readonly value: unknown;
    }
  | { readonly handled: true; readonly uncertain: true }
  | { readonly handled: false };

interface VerifiedServiceSocket {
  readonly socketPath: string;
  readonly dev: number | bigint;
  readonly ino: number | bigint;
}

interface PooledServiceSession {
  readonly home: string;
  readonly binary: string;
  readonly buildId: string;
  readonly socketPath: string;
  readonly dev: number | bigint;
  readonly ino: number | bigint;
  readonly socket: Socket;
  readonly reader: ReturnType<typeof createFramedSocketReader>;
  readonly supportedOps: ReadonlySet<string>;
  readonly supportsTimings: boolean;
  nextId: number;
  idleTimer: ReturnType<typeof setTimeout> | undefined;
  closed: boolean;
}

const NATIVE_BUILD_ID_MARKER_PREFIX = Buffer.from("HACK_RUNTIME_BUILD_ID_V1=");
const NATIVE_BUILD_ID_MARKER_LENGTH =
  NATIVE_BUILD_ID_MARKER_PREFIX.byteLength + 64 + 1;
const NATIVE_BUILD_ID_SCAN_CHUNK_BYTES = 4 * 1024 * 1024;
const NATIVE_BUILD_ID_MAX_BINARY_BYTES = 256n * 1024n * 1024n;
const NATIVE_BUILD_ID_CACHE_CAPACITY = 32;
const NATIVE_BUILD_ID_CACHE_QUIESCENCE_NS = 2_000_000_000n;

interface CachedBinaryBuildId {
  readonly dev: bigint;
  readonly ino: bigint;
  readonly size: bigint;
  readonly mtimeNs: bigint;
  readonly ctimeNs: bigint;
  readonly buildId: string | undefined;
}

const binaryBuildIdCache = new Map<string, CachedBinaryBuildId>();
const idleServicePool = new Map<string, PooledServiceSession>();
const startingServices = new Map<string, Promise<void>>();
const autoStartBackoffUntil = new Map<string, number>();

function isLowerHexByte(byte: number): boolean {
  return (byte >= 0x30 && byte <= 0x39) || (byte >= 0x61 && byte <= 0x66);
}

function scanChunkForBuildId(
  buffer: Buffer,
  length: number,
  current: string | undefined
): { readonly ok: boolean; readonly buildId: string | undefined } {
  let found = current;
  let offset = 0;
  const limit = length - NATIVE_BUILD_ID_MARKER_LENGTH;
  while (offset <= limit) {
    const match = buffer.indexOf(NATIVE_BUILD_ID_MARKER_PREFIX, offset);
    if (match < 0 || match > limit) {
      break;
    }
    const hexStart = match + NATIVE_BUILD_ID_MARKER_PREFIX.byteLength;
    const hexEnd = hexStart + 64;
    if (buffer[hexEnd] === 0x0a) {
      let valid = true;
      for (let i = hexStart; i < hexEnd; i += 1) {
        if (!isLowerHexByte(buffer[i] ?? 0)) {
          valid = false;
          break;
        }
      }
      if (valid) {
        const candidate = buffer.subarray(hexStart, hexEnd).toString("ascii");
        if (found !== undefined && found !== candidate) {
          return { ok: false, buildId: undefined };
        }
        found = candidate;
      }
    }
    offset = match + 1;
  }
  return { ok: true, buildId: found };
}

/**
 * Extract the compile-time `HACK_RUNTIME_BUILD_ID` marker embedded in the selected
 * runtime executable (`RuntimeService.tla` `SameBuild`). Returns `undefined` if the
 * file is unreadable, modified during read, lacks a unique valid marker, or exceeds
 * bounds, causing the caller to fall back cleanly to the selected one-shot binary.
 */
function readSelectedBinaryBuildId(binaryPath: string): string | undefined {
  if (!isAbsolute(binaryPath)) {
    return undefined;
  }
  let resolvedPath: string;
  try {
    resolvedPath = realpathSync(binaryPath);
  } catch {
    return undefined;
  }
  let fd: number | undefined;
  try {
    const startedNs = BigInt(Date.now()) * 1_000_000n;
    fd = openSync(
      resolvedPath,
      constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK
    );
    const before = fstatSync(fd, { bigint: true });
    if (
      !before.isFile() ||
      (Number(before.mode) & 0o111) === 0 ||
      before.size <= 0n ||
      before.size > NATIVE_BUILD_ID_MAX_BINARY_BYTES
    ) {
      return undefined;
    }
    const cached = binaryBuildIdCache.get(resolvedPath);
    if (
      cached &&
      cached.dev === before.dev &&
      cached.ino === before.ino &&
      cached.size === before.size &&
      cached.mtimeNs === before.mtimeNs &&
      cached.ctimeNs === before.ctimeNs
    ) {
      return cached.buildId;
    }
    const overlap = NATIVE_BUILD_ID_MARKER_LENGTH - 1;
    const buffer = Buffer.allocUnsafe(
      overlap + NATIVE_BUILD_ID_SCAN_CHUNK_BYTES
    );
    let carry = 0;
    let found: string | undefined;
    let totalRead = 0n;
    while (true) {
      const n = readSync(
        fd,
        buffer,
        carry,
        NATIVE_BUILD_ID_SCAN_CHUNK_BYTES,
        null
      );
      if (n <= 0) {
        break;
      }
      totalRead += BigInt(n);
      if (totalRead > NATIVE_BUILD_ID_MAX_BINARY_BYTES) {
        return undefined;
      }
      const total = carry + n;
      const scanned = scanChunkForBuildId(buffer, total, found);
      if (!scanned.ok) {
        return undefined;
      }
      found = scanned.buildId;
      if (total >= overlap) {
        buffer.copy(buffer, 0, total - overlap, total);
        carry = overlap;
      } else {
        carry = total;
      }
    }
    const after = fstatSync(fd, { bigint: true });
    if (
      after.dev !== before.dev ||
      after.ino !== before.ino ||
      after.size !== before.size ||
      after.mtimeNs !== before.mtimeNs ||
      after.ctimeNs !== before.ctimeNs
    ) {
      return undefined;
    }
    if (before.ctimeNs < startedNs - NATIVE_BUILD_ID_CACHE_QUIESCENCE_NS) {
      if (binaryBuildIdCache.size >= NATIVE_BUILD_ID_CACHE_CAPACITY) {
        const oldestKey = binaryBuildIdCache.keys().next().value;
        if (oldestKey !== undefined) {
          binaryBuildIdCache.delete(oldestKey);
        }
      }
      binaryBuildIdCache.set(resolvedPath, {
        dev: before.dev,
        ino: before.ino,
        size: before.size,
        mtimeNs: before.mtimeNs,
        ctimeNs: before.ctimeNs,
        buildId: found,
      });
    }
    return found;
  } catch {
    return undefined;
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // Ignore close error on read-only descriptor.
      }
    }
  }
}

/** Close and release idle pooled native runtime service sockets (all or one home). */
export function closeNativeServicePool(home?: string): void {
  if (home !== undefined) {
    const session = idleServicePool.get(home);
    if (session) {
      idleServicePool.delete(home);
      destroyPooledSession(session);
    }
    autoStartBackoffUntil.delete(home);
    return;
  }
  for (const session of idleServicePool.values()) {
    destroyPooledSession(session);
  }
  idleServicePool.clear();
  autoStartBackoffUntil.clear();
  binaryBuildIdCache.clear();
}

function destroyPooledSession(session: PooledServiceSession): void {
  session.closed = true;
  if (session.idleTimer !== undefined) {
    clearTimeout(session.idleTimer);
    session.idleTimer = undefined;
  }
  if (!session.socket.destroyed) {
    session.socket.destroy();
  }
}

function extractUniqueSelectorFlag(
  current: string | undefined,
  value: string | undefined,
  pattern: RegExp
): string | undefined {
  if (current !== undefined || value === undefined || !pattern.test(value)) {
    return undefined;
  }
  return value;
}

function extractGraphSourceCompatibilityFlags(rest: readonly string[]):
  | {
      readonly runId: string;
      readonly expectPlan: string;
      readonly planArgs: readonly string[];
    }
  | undefined {
  let runId: string | undefined;
  let expectPlan: string | undefined;
  const planArgs: string[] = [];
  for (let index = 0; index < rest.length; ) {
    const flag = rest[index];
    if (flag === undefined) {
      return undefined;
    }
    if (flag === "--run-id") {
      runId = extractUniqueSelectorFlag(runId, rest[index + 1], NATIVE_RUN);
      if (runId === undefined) {
        return undefined;
      }
      index += 2;
      continue;
    }
    if (flag === "--expect-plan") {
      expectPlan = extractUniqueSelectorFlag(
        expectPlan,
        rest[index + 1],
        NATIVE_HASH
      );
      if (expectPlan === undefined) {
        return undefined;
      }
      index += 2;
      continue;
    }
    planArgs.push(flag);
    index += 1;
  }
  return runId && expectPlan ? { runId, expectPlan, planArgs } : undefined;
}

function selectGraphSourceCompatibilityServiceRequest(
  rest: readonly string[],
  reportLeaseWait: boolean
): NativeServiceRpcRequest | undefined {
  const extracted = extractGraphSourceCompatibilityFlags(rest);
  if (!extracted) {
    return undefined;
  }
  const planReq = selectProjectPlanServiceRequest(extracted.planArgs);
  if (
    !planReq ||
    typeof planReq.args.normalized_file !== "string" ||
    typeof planReq.args.expect_original !== "string" ||
    typeof planReq.args.expect_namespace !== "string" ||
    planReq.args.start_managed_services !== undefined
  ) {
    return undefined;
  }
  return {
    op: "graph.source_compatibility",
    args: {
      ...planReq.args,
      run_id: extracted.runId,
      expect_plan: extracted.expectPlan,
      ...(reportLeaseWait ? { report_lease_wait: true } : {}),
    },
    unwrapSingle: false,
  };
}

function selectGraphInspectServiceRequest(
  args: readonly string[],
  reportLeaseWait: boolean
): NativeServiceRpcRequest | undefined {
  const runId = args[3];
  if (args[2] !== "--run-id" || !NATIVE_RUN.test(runId ?? "")) {
    return undefined;
  }
  const plain = args.length === 5 && args[4] === "--json";
  const startupWait =
    args.length === 6 &&
    ((args[4] === "--json" && args[5] === "--startup-wait") ||
      (args[4] === "--startup-wait" && args[5] === "--json"));
  if (!(plain || startupWait)) {
    return undefined;
  }
  return {
    op: "graph.inspect",
    args: {
      run_id: runId,
      ...(startupWait ? { startup_wait: true } : {}),
      ...(reportLeaseWait ? { report_lease_wait: true } : {}),
    },
    unwrapSingle: false,
  };
}

const WAKE_EXPECTED_SERVICE = /^[A-Za-z0-9_.-]{1,128}$/;
const WAKE_EXPECTED_CONTAINER = /^[a-f0-9]{64}$/;

function parseWakeExpectedPair(
  pair: string | undefined
): readonly [string, string] | undefined {
  if (pair === undefined) {
    return undefined;
  }
  const sep = pair.indexOf("=");
  if (sep <= 0) {
    return undefined;
  }
  const service = pair.slice(0, sep);
  const id = pair.slice(sep + 1);
  return WAKE_EXPECTED_SERVICE.test(service) && WAKE_EXPECTED_CONTAINER.test(id)
    ? [service, id]
    : undefined;
}

function selectGraphWakeServiceRequest(
  args: readonly string[],
  reportLeaseWait: boolean
): NativeServiceRpcRequest | undefined {
  if (reportLeaseWait) {
    return undefined;
  }
  let runId: string | undefined;
  let jsonFlag = false;
  const expected: Record<string, string> = {};
  let expectedCount = 0;
  for (let idx = 2; idx < args.length; ) {
    const token = args[idx];
    if (token === "--run-id") {
      const value = args[idx + 1];
      if (runId !== undefined || !NATIVE_RUN.test(value ?? "")) {
        return undefined;
      }
      runId = value;
      idx += 2;
    } else if (token === "--expect-container") {
      const parsed = parseWakeExpectedPair(args[idx + 1]);
      if (
        !parsed ||
        expectedCount >= 32 ||
        Object.hasOwn(expected, parsed[0])
      ) {
        return undefined;
      }
      expected[parsed[0]] = parsed[1];
      expectedCount += 1;
      idx += 2;
    } else if (token === "--json" && !jsonFlag) {
      jsonFlag = true;
      idx += 1;
    } else {
      return undefined;
    }
  }
  if (!(runId && jsonFlag)) {
    return undefined;
  }
  return {
    op: "graph.wake",
    args: {
      run_id: runId,
      ...(expectedCount > 0 ? { expected_containers: expected } : {}),
    },
    unwrapSingle: false,
  };
}

/** Select a finite tail or run selection. Followers stream directly. */
function selectGraphSnapshotServiceRequest(
  args: readonly string[],
  reportLeaseWait: boolean
): NativeServiceRpcRequest | undefined {
  const runId = args[3];
  const service = args[5];
  if (
    reportLeaseWait ||
    args[2] !== "--run-id" ||
    !NATIVE_RUN.test(runId ?? "") ||
    args[4] !== "--service" ||
    !NATIVE_SERVICE.test(service ?? "")
  ) {
    return undefined;
  }
  if (args[1] === "run-selection") {
    if (args.length !== 7 || args[6] !== "--json") {
      return undefined;
    }
    return {
      op: "graph.run_selection",
      args: { run_id: runId, service },
      unwrapSingle: false,
    };
  }
  const tail = args[7] ?? "";
  if (
    args[1] !== "logs" ||
    args.length !== 9 ||
    args[6] !== "--tail" ||
    !NATIVE_TAIL.test(tail) ||
    Number(tail) > 1000 ||
    args[8] !== "--json"
  ) {
    return undefined;
  }
  return {
    op: "graph.logs",
    args: { run_id: runId, service, tail: Number(tail) },
    unwrapSingle: false,
  };
}

const NATIVE_SERVICE_EXEC_PRIVATE_INPUT_LIMIT = 65_536;

function parseGraphExecFlags(args: readonly string[]):
  | {
      readonly values: ReadonlyMap<string, string>;
      readonly argv: readonly string[];
      readonly environmentStdin: boolean;
    }
  | undefined {
  const values = new Map<string, string>();
  let json = false;
  let environmentStdin = false;
  let index = 2;
  let argv: readonly string[] | undefined;
  while (index < args.length) {
    const key = args[index];
    index += 1;
    if (key === "--") {
      argv = args.slice(index);
      break;
    }
    if (key === "--json") {
      if (json) {
        return undefined;
      }
      json = true;
      continue;
    }
    if (key === "--environment-stdin") {
      if (environmentStdin) {
        return undefined;
      }
      environmentStdin = true;
      continue;
    }
    if (
      key !== "--run-id" &&
      key !== "--service" &&
      key !== "--timeout-seconds" &&
      key !== "--workdir" &&
      key !== "--expect-plan" &&
      key !== "--expect-container" &&
      key !== "--expect-generation"
    ) {
      return undefined;
    }
    const value = args[index];
    index += 1;
    if (value === undefined || values.has(key)) {
      return undefined;
    }
    values.set(key, value);
  }
  if (!json || argv === undefined) {
    return undefined;
  }
  return { values, argv, environmentStdin };
}

function validGraphExecArgv(argv: readonly string[]): boolean {
  if (argv.length === 0 || argv.length > 256 || argv[0]?.length === 0) {
    return false;
  }
  let totalBytes = 0;
  for (const item of argv) {
    if (item.includes("\0")) {
      return false;
    }
    const itemBytes = Buffer.byteLength(item);
    if (itemBytes > 16_384) {
      return false;
    }
    totalBytes += itemBytes;
    if (totalBytes > 65_536) {
      return false;
    }
  }
  return true;
}

function parseGraphExecTimeout(
  timeoutRaw: string | undefined
): { readonly ok: true; readonly seconds?: number } | { readonly ok: false } {
  if (timeoutRaw === undefined) {
    return { ok: true };
  }
  if (!DIGITS_ONLY_RE.test(timeoutRaw)) {
    return { ok: false };
  }
  const seconds = Number.parseInt(timeoutRaw, 10);
  if (!Number.isSafeInteger(seconds) || seconds < 1 || seconds > 120) {
    return { ok: false };
  }
  return { ok: true, seconds };
}

function selectGraphExecServiceRequest(
  args: readonly string[],
  reportLeaseWait: boolean,
  privateInput?: Uint8Array
): NativeServiceRpcRequest | undefined {
  const parsed = parseGraphExecFlags(args);
  if (!(parsed && validGraphExecArgv(parsed.argv))) {
    return undefined;
  }
  if (parsed.environmentStdin) {
    if (
      !privateInput ||
      privateInput.byteLength === 0 ||
      privateInput.byteLength > NATIVE_SERVICE_EXEC_PRIVATE_INPUT_LIMIT
    ) {
      return undefined;
    }
  } else if (privateInput !== undefined) {
    return undefined;
  }
  const runId = parsed.values.get("--run-id");
  const service = parsed.values.get("--service");
  const expectPlan = parsed.values.get("--expect-plan");
  const expectContainer = parsed.values.get("--expect-container");
  const expectGeneration = parsed.values.get("--expect-generation");
  if (
    !(
      NATIVE_RUN.test(runId ?? "") &&
      NATIVE_SERVICE.test(service ?? "") &&
      NATIVE_HASH.test(expectPlan ?? "") &&
      NATIVE_HASH.test(expectContainer ?? "") &&
      NATIVE_HASH.test(expectGeneration ?? "")
    )
  ) {
    return undefined;
  }
  const timeout = parseGraphExecTimeout(parsed.values.get("--timeout-seconds"));
  if (!timeout.ok) {
    return undefined;
  }
  const workdir = parsed.values.get("--workdir");
  if (
    workdir !== undefined &&
    (!workdir.startsWith("/") ||
      workdir.includes("\0") ||
      Buffer.byteLength(workdir) > 4096)
  ) {
    return undefined;
  }
  const rpcArgs: Record<string, unknown> = {
    run_id: runId,
    service,
    expect_plan: expectPlan,
    expect_container: expectContainer,
    expect_generation: expectGeneration,
    argv: parsed.argv,
    ...(workdir !== undefined ? { workdir } : {}),
    ...(timeout.seconds !== undefined
      ? { timeout_seconds: timeout.seconds }
      : {}),
    ...(reportLeaseWait ? { report_lease_wait: true } : {}),
  };
  if (parsed.environmentStdin && privateInput) {
    return {
      op: "graph.exec_private",
      args: rpcArgs,
      privatePayload: {
        environment_stdin_base64: Buffer.from(privateInput).toString("base64"),
      },
      unwrapSingle: false,
    };
  }
  return {
    op: "graph.exec",
    args: rpcArgs,
    unwrapSingle: false,
  };
}

function selectGraphServiceRequest(opts: {
  readonly args: readonly string[];
  readonly reportLeaseWait: boolean;
  readonly privateInput?: Uint8Array;
  readonly includeOwnerStatus?: boolean;
}): NativeServiceRpcRequest | undefined {
  const { args, reportLeaseWait, privateInput, includeOwnerStatus } = opts;
  if (args[0] !== "graph") {
    return undefined;
  }
  if (args[1] === "exec") {
    return selectGraphExecServiceRequest(args, reportLeaseWait, privateInput);
  }
  if (privateInput !== undefined) {
    return undefined;
  }
  return selectGraphReadOrControlServiceRequest(
    args,
    reportLeaseWait,
    includeOwnerStatus
  );
}

function selectGraphReadOrControlServiceRequest(
  args: readonly string[],
  reportLeaseWait: boolean,
  includeOwnerStatus?: boolean
): NativeServiceRpcRequest | undefined {
  if (args[1] === "source-compatibility") {
    return selectGraphSourceCompatibilityServiceRequest(
      args.slice(2),
      reportLeaseWait
    );
  }
  if (args[1] === "inspect") {
    return selectGraphInspectServiceRequest(args, reportLeaseWait);
  }
  if (args[1] === "wake") {
    return selectGraphWakeServiceRequest(args, reportLeaseWait);
  }
  if (args[1] === "logs" || args[1] === "run-selection") {
    return selectGraphSnapshotServiceRequest(args, reportLeaseWait);
  }
  const runId = args[3];
  if (
    args.length !== 5 ||
    args[2] !== "--run-id" ||
    !NATIVE_RUN.test(runId ?? "") ||
    args[4] !== "--json"
  ) {
    return undefined;
  }
  const leaseOps: Readonly<Record<string, NativeServiceOp>> = {
    "retained-preflight": "graph.retained_preflight",
    "restore-selection": "graph.restore_selection",
    "refresh-dependencies": "graph.refresh_dependencies",
  };
  const leaseOp = args[1] !== undefined ? leaseOps[args[1]] : undefined;
  if (leaseOp) {
    return {
      op: leaseOp,
      args: {
        run_id: runId,
        ...(reportLeaseWait ? { report_lease_wait: true } : {}),
      },
      unwrapSingle: false,
    };
  }
  if (reportLeaseWait) {
    return undefined;
  }
  if (args[1] === "status" && includeOwnerStatus === true) {
    return {
      op: "graph.status_with_owner",
      args: { run_id: runId },
      unwrapSingle: false,
    };
  }
  const graphOps: Readonly<Record<string, NativeServiceOp>> = {
    status: "graph.status",
    observe: "graph.observe",
    "owner-status": "graph.owner_status",
    "foreground-owner": "graph.foreground_owner",
    sleep: "graph.sleep",
    wake: "graph.wake",
    cleanup: "graph.cleanup",
  };
  const op = args[1] !== undefined ? graphOps[args[1]] : undefined;
  return op ? { op, args: { run_id: runId }, unwrapSingle: false } : undefined;
}

function selectSetupInspectServiceRequest(
  args: readonly string[]
): NativeServiceRpcRequest | undefined {
  if (args[2] !== "inspect" || args[3] !== "--json") {
    return undefined;
  }
  if (args.length === 4) {
    return {
      op: "runtime.setup_inspect",
      args: { quiescence: false },
      unwrapSingle: false,
    };
  }
  if (args.length === 5 && args[4] === "--quiescence") {
    return {
      op: "runtime.setup_inspect",
      args: { quiescence: true },
      unwrapSingle: false,
    };
  }
  return undefined;
}

function selectAdmitImagesServiceRequest(opts: {
  readonly args: readonly string[];
  readonly privateInput?: Uint8Array;
}): NativeServiceRpcRequest | undefined {
  const { args, privateInput } = opts;
  if (
    !privateInput &&
    args.length >= 5 &&
    args[1] === "admit-image" &&
    args[2] === "--reference" &&
    args[4] === "--json" &&
    args[3] !== undefined
  ) {
    return {
      op: "runtime.admit_images",
      args: {
        references: [args[3]],
        policy_flags: args.slice(5),
      },
      unwrapSingle: true,
    };
  }
  if (
    privateInput &&
    args.length >= 3 &&
    args[1] === "admit-images" &&
    args[2] === "--json"
  ) {
    const references = parseAdmitBatchInput(privateInput);
    if (references) {
      return {
        op: "runtime.admit_images",
        args: {
          references,
          policy_flags: args.slice(3),
        },
        unwrapSingle: false,
      };
    }
  }
  return undefined;
}

const NATIVE_SERVICE_IMAGE_REF_LIMIT = 1024;
const NATIVE_PLATFORM_POLICIES = new Set(["native", "prefer-native", "amd64"]);
const DIGITS_ONLY_RE = /^\d+$/;

function parsePositiveU8Flag(value: string | undefined): number | undefined {
  if (value === undefined || !DIGITS_ONLY_RE.test(value)) {
    return undefined;
  }
  const parsed = Number.parseInt(value, 10);
  if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > 255) {
    return undefined;
  }
  return parsed;
}

interface RuntimeUpWarmState {
  profile: "research" | "development" | undefined;
  bridges: number | undefined;
  minimumBridges: number | undefined;
  dependencies: number | undefined;
  minimumDependencies: number | undefined;
  internet: boolean;
  readonly allowHosts: string[];
  projectShare: string | undefined;
  unfilteredSource: boolean;
  retainedRun: string | undefined;
  retainedSelection: string | undefined;
  preparedBase: "prefer" | "require" | undefined;
  preparedBaseStore: string | undefined;
  amd64Emulation: boolean;
  json: boolean;
}

function applyRuntimeUpWarmFlag(
  state: RuntimeUpWarmState,
  flag: string,
  args: readonly string[],
  index: number
): number | undefined {
  const next = args[index + 1];
  switch (flag) {
    case "--json":
      if (state.json) {
        return undefined;
      }
      state.json = true;
      return index + 1;
    case "--internet":
      if (state.internet) {
        return undefined;
      }
      state.internet = true;
      return index + 1;
    case "--unfiltered-source":
      if (state.unfilteredSource) {
        return undefined;
      }
      state.unfilteredSource = true;
      return index + 1;
    case "--amd64-emulation":
      if (state.amd64Emulation) {
        return undefined;
      }
      state.amd64Emulation = true;
      return index + 1;
    case "--profile":
      if (
        state.profile !== undefined ||
        (next !== "research" && next !== "development")
      ) {
        return undefined;
      }
      state.profile = next;
      return index + 2;
    case "--bridge-sockets": {
      const count = parsePositiveU8Flag(next);
      if (
        count === undefined ||
        state.bridges !== undefined ||
        state.minimumBridges !== undefined
      ) {
        return undefined;
      }
      state.bridges = count;
      return index + 2;
    }
    case "--minimum-bridge-sockets": {
      const count = parsePositiveU8Flag(next);
      if (
        count === undefined ||
        state.minimumBridges !== undefined ||
        state.bridges !== undefined
      ) {
        return undefined;
      }
      state.minimumBridges = count;
      return index + 2;
    }
    case "--dependency-sockets": {
      const count = parsePositiveU8Flag(next);
      if (
        count === undefined ||
        state.dependencies !== undefined ||
        state.minimumDependencies !== undefined
      ) {
        return undefined;
      }
      state.dependencies = count;
      return index + 2;
    }
    case "--minimum-dependency-sockets": {
      const count = parsePositiveU8Flag(next);
      if (
        count === undefined ||
        state.minimumDependencies !== undefined ||
        state.dependencies !== undefined
      ) {
        return undefined;
      }
      state.minimumDependencies = count;
      return index + 2;
    }
    case "--allow-host":
      if (
        typeof next !== "string" ||
        next.length === 0 ||
        !pushBounded(state.allowHosts, next)
      ) {
        return undefined;
      }
      return index + 2;
    case "--project-share":
      if (
        state.projectShare !== undefined ||
        typeof next !== "string" ||
        !isAbsolute(next)
      ) {
        return undefined;
      }
      state.projectShare = next;
      return index + 2;
    case "--expect-retained-run":
      if (
        state.retainedRun !== undefined ||
        typeof next !== "string" ||
        !NATIVE_RUN.test(next)
      ) {
        return undefined;
      }
      state.retainedRun = next;
      return index + 2;
    case "--expect-retained-selection":
      if (
        state.retainedSelection !== undefined ||
        typeof next !== "string" ||
        !NATIVE_HASH.test(next)
      ) {
        return undefined;
      }
      state.retainedSelection = next;
      return index + 2;
    case "--prepared-base":
      if (
        state.preparedBase !== undefined ||
        (next !== "prefer" && next !== "require")
      ) {
        return undefined;
      }
      state.preparedBase = next;
      return index + 2;
    case "--prepared-base-store":
      if (
        state.preparedBaseStore !== undefined ||
        typeof next !== "string" ||
        !isAbsolute(next)
      ) {
        return undefined;
      }
      state.preparedBaseStore = next;
      return index + 2;
    default:
      return undefined;
  }
}

function selectRuntimeUpWarmServiceRequest(
  args: readonly string[],
  reportLeaseWait: boolean
): NativeServiceRpcRequest | undefined {
  const state: RuntimeUpWarmState = {
    profile: undefined,
    bridges: undefined,
    minimumBridges: undefined,
    dependencies: undefined,
    minimumDependencies: undefined,
    internet: false,
    allowHosts: [],
    projectShare: undefined,
    unfilteredSource: false,
    retainedRun: undefined,
    retainedSelection: undefined,
    preparedBase: undefined,
    preparedBaseStore: undefined,
    amd64Emulation: false,
    json: false,
  };
  for (let index = 2; index < args.length; ) {
    const flag = args[index];
    if (flag === undefined) {
      return undefined;
    }
    const nextIndex = applyRuntimeUpWarmFlag(state, flag, args, index);
    if (nextIndex === undefined) {
      return undefined;
    }
    index = nextIndex;
  }
  if (!(state.json && state.profile)) {
    return undefined;
  }
  const hasRetained =
    state.retainedRun !== undefined || state.retainedSelection !== undefined;
  if (
    (state.internet && state.allowHosts.length > 0) ||
    (state.preparedBaseStore !== undefined &&
      state.preparedBase === undefined) ||
    state.unfilteredSource !== (state.projectShare !== undefined) ||
    (state.projectShare !== undefined && state.profile !== "development") ||
    (hasRetained &&
      !(
        state.retainedRun !== undefined &&
        state.retainedSelection !== undefined &&
        state.projectShare !== undefined &&
        state.profile === "development"
      ))
  ) {
    return undefined;
  }
  return {
    op: "runtime.up_warm",
    args: {
      profile: state.profile,
      ...(state.bridges !== undefined ? { bridges: state.bridges } : {}),
      ...(state.minimumBridges !== undefined
        ? { minimum_bridges: state.minimumBridges }
        : {}),
      ...(state.dependencies !== undefined
        ? { dependencies: state.dependencies }
        : {}),
      ...(state.minimumDependencies !== undefined
        ? { minimum_dependencies: state.minimumDependencies }
        : {}),
      ...(state.internet ? { internet: true } : {}),
      ...(state.allowHosts.length > 0 ? { allow_hosts: state.allowHosts } : {}),
      ...(state.projectShare !== undefined
        ? { project_share: state.projectShare, unfiltered_source: true }
        : {}),
      ...(state.retainedRun !== undefined &&
      state.retainedSelection !== undefined
        ? {
            retained_run: state.retainedRun,
            retained_selection: state.retainedSelection,
          }
        : {}),
      ...(state.preparedBase !== undefined
        ? { prepared_base: state.preparedBase }
        : {}),
      ...(state.preparedBaseStore !== undefined
        ? { prepared_base_store: state.preparedBaseStore }
        : {}),
      ...(state.amd64Emulation ? { amd64_emulation: true } : {}),
      ...(reportLeaseWait ? { report_lease_wait: true } : {}),
    },
    unwrapSingle: false,
  };
}

function parseEnsureBatchInput(
  input: Uint8Array
): readonly (readonly [string, string])[] | undefined {
  if (input.byteLength > 65_536) {
    return undefined;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder().decode(input));
  } catch {
    return undefined;
  }
  if (
    !Array.isArray(parsed) ||
    parsed.length > NATIVE_SERVICE_ADMIT_BATCH_LIMIT
  ) {
    return undefined;
  }
  const jobs: [string, string][] = [];
  for (const entry of parsed) {
    if (
      !Array.isArray(entry) ||
      entry.length !== 2 ||
      typeof entry[0] !== "string" ||
      typeof entry[1] !== "string" ||
      entry[0].length === 0 ||
      entry[0].length > NATIVE_SERVICE_IMAGE_REF_LIMIT ||
      !NATIVE_PLATFORM_POLICIES.has(entry[1])
    ) {
      return undefined;
    }
    jobs.push([entry[0], entry[1]]);
  }
  return jobs;
}

function hasRefreshImagePolicyFlag(policyFlags: readonly string[]): boolean {
  for (let index = 0; index + 1 < policyFlags.length; index += 1) {
    if (
      policyFlags[index] === "--image-tag-mode" &&
      policyFlags[index + 1] === "refresh"
    ) {
      return true;
    }
  }
  return false;
}

function selectImageEnsureWarmServiceRequest(opts: {
  readonly args: readonly string[];
  readonly privateInput?: Uint8Array;
}): NativeServiceRpcRequest | undefined {
  const { args, privateInput } = opts;
  if (
    privateInput &&
    args.length >= 3 &&
    args[1] === "ensure-images" &&
    args[2] === "--json"
  ) {
    const policyFlags = args.slice(3);
    if (
      policyFlags.length > NATIVE_SERVICE_ADMIT_BATCH_LIMIT ||
      hasRefreshImagePolicyFlag(policyFlags)
    ) {
      return undefined;
    }
    const jobs = parseEnsureBatchInput(privateInput);
    if (!jobs) {
      return undefined;
    }
    return {
      op: "image.ensure_warm",
      args: {
        jobs,
        policy_flags: policyFlags,
      },
      unwrapSingle: false,
    };
  }
  if (
    !privateInput &&
    args[1] === "ensure-image" &&
    args[2] === "--reference"
  ) {
    const ref = args[3];
    if (
      typeof ref !== "string" ||
      ref.length === 0 ||
      ref.length > NATIVE_SERVICE_IMAGE_REF_LIMIT
    ) {
      return undefined;
    }
    if (args.length >= 5 && args[4] === "--json") {
      const policyFlags = stripLeadingReportDownloadFlag(args.slice(5));
      if (
        policyFlags.length > NATIVE_SERVICE_ADMIT_BATCH_LIMIT ||
        hasRefreshImagePolicyFlag(policyFlags)
      ) {
        return undefined;
      }
      return {
        op: "image.ensure_warm",
        args: {
          jobs: [[ref, "native"]],
          policy_flags: policyFlags,
          single: true,
        },
        unwrapSingle: false,
      };
    }
    if (
      args.length >= 7 &&
      args[4] === "--emulation" &&
      typeof args[5] === "string" &&
      NATIVE_PLATFORM_POLICIES.has(args[5]) &&
      args[6] === "--json"
    ) {
      const policyFlags = stripLeadingReportDownloadFlag(args.slice(7));
      if (
        policyFlags.length > NATIVE_SERVICE_ADMIT_BATCH_LIMIT ||
        hasRefreshImagePolicyFlag(policyFlags)
      ) {
        return undefined;
      }
      return {
        op: "image.ensure_warm",
        args: {
          jobs: [[ref, args[5]]],
          policy_flags: policyFlags,
          single: true,
        },
        unwrapSingle: false,
      };
    }
  }
  return undefined;
}

/**
 * Mirrors runtime-core `image_report_download`: only `ensure-image` accepts a
 * single leading `--report-download` right after `--json`. Warm guest hits
 * never download an archive, so `image.ensure_warm` strips that single flag and
 * cold misses fall back to the full subprocess with the original argv intact.
 */
function stripLeadingReportDownloadFlag(
  flags: readonly string[]
): readonly string[] {
  return flags[0] === "--report-download" ? flags.slice(1) : flags;
}

function selectRuntimeServiceRequest(opts: {
  readonly args: readonly string[];
  readonly privateInput?: Uint8Array;
  readonly reportLeaseWait: boolean;
  readonly hasImageWait: boolean;
  readonly hasRuntimeUpEnv: boolean;
}): NativeServiceRpcRequest | undefined {
  const { args, privateInput, reportLeaseWait, hasImageWait, hasRuntimeUpEnv } =
    opts;
  if (args[0] !== "runtime") {
    return undefined;
  }
  if (args[1] === "ensure-image" || args[1] === "ensure-images") {
    return reportLeaseWait
      ? undefined
      : selectImageEnsureWarmServiceRequest({ args, privateInput });
  }
  if (hasImageWait) {
    return undefined;
  }
  if (args[1] === "up") {
    return privateInput || hasRuntimeUpEnv
      ? undefined
      : selectRuntimeUpWarmServiceRequest(args, reportLeaseWait);
  }
  if (reportLeaseWait) {
    return undefined;
  }
  if (args[1] === "admit-image" || args[1] === "admit-images") {
    return selectAdmitImagesServiceRequest(opts);
  }
  if (privateInput) {
    return undefined;
  }
  if (args.length === 3 && args[2] === "--json") {
    if (args[1] === "status") {
      return { op: "runtime.status", args: {}, unwrapSingle: false };
    }
    if (args[1] === "probe") {
      return { op: "runtime.probe", args: {}, unwrapSingle: false };
    }
    if (args[1] === "managed-hostname-authority") {
      return {
        op: "runtime.managed_hostname_authority",
        args: {},
        unwrapSingle: false,
      };
    }
  }
  if (
    args.length === 5 &&
    args[1] === "probe" &&
    args[2] === "--profile" &&
    (args[3] === "research" || args[3] === "development") &&
    args[4] === "--json"
  ) {
    return {
      op: "runtime.probe",
      args: { profile: args[3] },
      unwrapSingle: false,
    };
  }
  if (args[1] === "setup") {
    return selectSetupInspectServiceRequest(args);
  }
  if (args[1] === "check-project-share") {
    return selectCheckProjectShareServiceRequest(args);
  }
  return undefined;
}

function selectCheckProjectShareServiceRequest(
  args: readonly string[]
): NativeServiceRpcRequest | undefined {
  if (
    args[2] !== "--project-share" ||
    typeof args[3] !== "string" ||
    !isAbsolute(args[3]) ||
    args[4] !== "--unfiltered-source" ||
    args.at(-1) !== "--json"
  ) {
    return undefined;
  }
  if (args.length === 6) {
    return {
      op: "runtime.check_project_share",
      args: { project_share: args[3], unfiltered_source: true },
      unwrapSingle: false,
    };
  }
  if (
    args.length === 8 &&
    args[5] === "--bridge-demand" &&
    typeof args[6] === "string" &&
    new TextEncoder().encode(args[6]).byteLength <=
      NATIVE_SERVICE_BRIDGE_DEMAND_LIMIT
  ) {
    try {
      const bridgeDemand: unknown = JSON.parse(args[6]);
      return {
        op: "runtime.check_project_share",
        args: {
          project_share: args[3],
          unfiltered_source: true,
          bridge_demand: bridgeDemand,
        },
        unwrapSingle: false,
      };
    } catch {
      return undefined;
    }
  }
  return undefined;
}

function selectProjectServiceRequest(
  args: readonly string[]
): NativeServiceRpcRequest | undefined {
  if (args[0] !== "project") {
    return undefined;
  }
  if (
    args.length === 5 &&
    args[1] === "source-size" &&
    args[2] === "--project" &&
    typeof args[3] === "string" &&
    isAbsolute(args[3]) &&
    args[4] === "--json"
  ) {
    return {
      op: "project.source_size",
      args: { project: args[3] },
      unwrapSingle: false,
    };
  }
  if (args[1] === "plan") {
    return selectProjectPlanServiceRequest(args.slice(2));
  }
  return undefined;
}

interface ProjectPlanFlagState {
  project: string | undefined;
  file: string | undefined;
  branch: string | undefined;
  normalizedFile: string | undefined;
  expectOriginal: string | undefined;
  expectNamespace: string | undefined;
  readonly profiles: string[];
  readonly startManagedServices: string[];
}

function setUniqueProjectPlanField(
  state: ProjectPlanFlagState,
  key:
    | "project"
    | "file"
    | "branch"
    | "normalizedFile"
    | "expectOriginal"
    | "expectNamespace",
  value: string,
  valid = true
): boolean {
  if (!valid || state[key] !== undefined) {
    return false;
  }
  state[key] = value;
  return true;
}

function pushBounded(target: string[], value: string): boolean {
  if (target.length >= NATIVE_SERVICE_ADMIT_BATCH_LIMIT) {
    return false;
  }
  target.push(value);
  return true;
}

function applyProjectPlanFlag(
  state: ProjectPlanFlagState,
  flag: string | undefined,
  value: string
): boolean {
  switch (flag) {
    case "--project":
      return setUniqueProjectPlanField(
        state,
        "project",
        value,
        isAbsolute(value)
      );
    case "--file":
      return setUniqueProjectPlanField(state, "file", value);
    case "--branch":
      return setUniqueProjectPlanField(state, "branch", value);
    case "--profile":
      return pushBounded(state.profiles, value);
    case "--start-managed-service":
      return pushBounded(state.startManagedServices, value);
    case "--normalized-file":
      return setUniqueProjectPlanField(
        state,
        "normalizedFile",
        value,
        isAbsolute(value)
      );
    case "--expect-original":
      return setUniqueProjectPlanField(
        state,
        "expectOriginal",
        value,
        NATIVE_HASH.test(value)
      );
    case "--expect-namespace":
      return setUniqueProjectPlanField(
        state,
        "expectNamespace",
        value,
        NATIVE_HASH.test(value)
      );
    default:
      return false;
  }
}

function selectProjectPlanServiceRequest(
  rest: readonly string[]
): NativeServiceRpcRequest | undefined {
  const state: ProjectPlanFlagState = {
    project: undefined,
    file: undefined,
    branch: undefined,
    normalizedFile: undefined,
    expectOriginal: undefined,
    expectNamespace: undefined,
    profiles: [],
    startManagedServices: [],
  };
  let json = false;

  for (let index = 0; index < rest.length; ) {
    const flag = rest[index];
    index += 1;
    if (flag === "--json" && !json) {
      json = true;
      continue;
    }
    const value = rest[index];
    if (typeof value !== "string" || value.length === 0) {
      return undefined;
    }
    index += 1;
    if (!applyProjectPlanFlag(state, flag, value)) {
      return undefined;
    }
  }
  if (!(json && state.project && state.file)) {
    return undefined;
  }
  const hasAnyNormalized =
    state.normalizedFile !== undefined ||
    state.expectOriginal !== undefined ||
    state.expectNamespace !== undefined;
  if (
    hasAnyNormalized &&
    !(state.normalizedFile && state.expectOriginal && state.expectNamespace)
  ) {
    return undefined;
  }
  return {
    op: "project.plan",
    args: {
      project: state.project,
      file: state.file,
      ...(state.branch !== undefined ? { branch: state.branch } : {}),
      ...(state.profiles.length > 0 ? { profiles: state.profiles } : {}),
      ...(state.startManagedServices.length > 0
        ? { start_managed_services: state.startManagedServices }
        : {}),
      ...(hasAnyNormalized
        ? {
            normalized_file: state.normalizedFile,
            expect_original: state.expectOriginal,
            expect_namespace: state.expectNamespace,
          }
        : {}),
    },
    unwrapSingle: false,
  };
}

function selectNativeServiceRequest(opts: {
  readonly args: readonly string[];
  readonly privateInput?: Uint8Array;
  readonly includeOwnerStatus?: boolean;
  readonly reportLeaseWait?: boolean;
  readonly hasImageWait?: boolean;
  readonly hasRuntimeUpEnv?: boolean;
}): NativeServiceRpcRequest | undefined {
  const reportLeaseWait = opts.reportLeaseWait === true;
  const hasImageWait = opts.hasImageWait === true;
  const hasRuntimeUpEnv = opts.hasRuntimeUpEnv === true;
  if (opts.args[0] === "runtime") {
    return selectRuntimeServiceRequest({
      args: opts.args,
      privateInput: opts.privateInput,
      reportLeaseWait,
      hasImageWait,
      hasRuntimeUpEnv,
    });
  }
  if (hasImageWait) {
    return undefined;
  }
  if (opts.args[0] === "graph") {
    return selectGraphServiceRequest({
      args: opts.args,
      reportLeaseWait,
      privateInput: opts.privateInput,
      includeOwnerStatus: opts.includeOwnerStatus,
    });
  }
  if (opts.privateInput) {
    return undefined;
  }
  if (opts.args[0] === "project") {
    return reportLeaseWait ? undefined : selectProjectServiceRequest(opts.args);
  }
  return undefined;
}

function parseAdmitBatchInput(
  input: Uint8Array
): readonly string[] | undefined {
  if (input.byteLength > 65_536) {
    return undefined;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder().decode(input));
  } catch {
    return undefined;
  }
  if (
    !Array.isArray(parsed) ||
    parsed.length > NATIVE_SERVICE_ADMIT_BATCH_LIMIT ||
    !parsed.every((entry): entry is string => typeof entry === "string")
  ) {
    return undefined;
  }
  return parsed;
}

function resolveVerifiedServiceSocket(
  home: string
): VerifiedServiceSocket | undefined {
  if (!isAbsolute(home)) {
    return undefined;
  }
  const euid =
    typeof process.geteuid === "function" ? process.geteuid() : undefined;
  const stateRoot = join(home, ".hack-local");
  const runDir = join(stateRoot, "run");
  const serviceDir = join(runDir, "service");
  const socketPath = join(serviceDir, "hack-runtime.sock");
  if (
    new TextEncoder().encode(socketPath).byteLength >
    NATIVE_SERVICE_SOCKET_PATH_LIMIT
  ) {
    return undefined;
  }
  try {
    if (!lstatSync(stateRoot).isDirectory()) {
      return undefined;
    }
    if (!lstatSync(runDir).isDirectory()) {
      return undefined;
    }
    const dirStat = lstatSync(serviceDir);
    if (
      !dirStat.isDirectory() ||
      (dirStat.mode & 0o077) !== 0 ||
      (euid !== undefined && dirStat.uid !== euid)
    ) {
      return undefined;
    }
    const sockStat = lstatSync(socketPath);
    if (
      !sockStat.isSocket() ||
      (sockStat.mode & 0o077) !== 0 ||
      (euid !== undefined && sockStat.uid !== euid)
    ) {
      return undefined;
    }
    return { socketPath, dev: sockStat.dev, ino: sockStat.ino };
  } catch {
    return undefined;
  }
}

function isTestProcess(): boolean {
  if (
    process.env.NODE_ENV === "test" ||
    process.env.BUN_ENV === "test" ||
    process.env.HACK_TEST === "1"
  ) {
    return true;
  }
  const entry = process.argv[1];
  return (
    typeof entry === "string" &&
    (entry.endsWith(".test.ts") ||
      entry.endsWith(".test.tsx") ||
      entry.endsWith(".spec.ts"))
  );
}

function isOwnedDirectory(path: string, euid: number | undefined): boolean {
  try {
    const stat = lstatSync(path);
    return stat.isDirectory() && (euid === undefined || stat.uid === euid);
  } catch {
    return false;
  }
}

export function hasInitializedNativePool(runDir: string): boolean {
  // Preserve `setup_only` homes (`run/` contains only `smolvm/` before pool
  // initialization): only auto-start once the pool has been initialized
  // (`run/smolvm/owner.json`) or `run/service` already exists.
  try {
    if (lstatSync(join(runDir, "smolvm", "owner.json")).isFile()) {
      return true;
    }
  } catch {
    // Fall through to check whether `run/service` already exists.
  }
  try {
    return lstatSync(join(runDir, "service")).isDirectory();
  } catch {
    return false;
  }
}

function canAutoStartNativeService(runtime: NativeRuntimeSelection): boolean {
  const mode = process.env.HACK_NATIVE_RUNTIME_SERVICE;
  if (mode === "0" || process.env.HACK_NATIVE_SERVICE_DISABLE === "1") {
    return false;
  }
  const explicitEnable = mode === "1";
  if (!explicitEnable && isTestProcess()) {
    return false;
  }
  const backoff = autoStartBackoffUntil.get(runtime.home);
  if (backoff !== undefined && Date.now() < backoff) {
    return false;
  }
  if (!(isAbsolute(runtime.home) && isAbsolute(runtime.binary))) {
    return false;
  }
  const socketPath = join(
    runtime.home,
    ".hack-local",
    "run",
    "service",
    "hack-runtime.sock"
  );
  if (
    new TextEncoder().encode(socketPath).byteLength >
    NATIVE_SERVICE_SOCKET_PATH_LIMIT
  ) {
    return false;
  }
  try {
    accessSync(runtime.binary, constants.X_OK);
  } catch {
    return false;
  }
  const euid =
    typeof process.geteuid === "function" ? process.geteuid() : undefined;
  const stateRoot = join(runtime.home, ".hack-local");
  const runDir = join(stateRoot, "run");
  if (!(isOwnedDirectory(stateRoot, euid) && isOwnedDirectory(runDir, euid))) {
    return false;
  }
  return explicitEnable || hasInitializedNativePool(runDir);
}

async function ensureNativeServiceStarted(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly env: Readonly<Record<string, string>>;
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
}): Promise<void> {
  const { home } = opts.runtime;
  const existing = startingServices.get(home);
  if (existing) {
    await existing;
    return;
  }
  const promise = (async () => {
    const started = await startNativeServiceOnce(opts);
    if (!started) {
      autoStartBackoffUntil.set(
        home,
        Date.now() + NATIVE_SERVICE_AUTOSTART_BACKOFF_MS
      );
    }
  })();
  startingServices.set(home, promise);
  try {
    await promise;
  } finally {
    if (startingServices.get(home) === promise) {
      startingServices.delete(home);
    }
  }
}

function parseAutoStartNotifyLine(line: string): boolean {
  try {
    const parsed: unknown = JSON.parse(line);
    return (
      isRecord(parsed) && (isRecord(parsed.listening) || parsed.lost === true)
    );
  } catch {
    return false;
  }
}

function startNativeServiceOnce(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly env: Readonly<Record<string, string>>;
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
}): Promise<boolean> {
  if (opts.signal?.aborted) {
    return Promise.resolve(false);
  }
  return new Promise((resolve) => {
    let child: ReturnType<typeof spawnNodeChild>;
    try {
      child = spawnNodeChild(
        opts.runtime.binary,
        [
          "--candidate-root",
          opts.runtime.home,
          "service",
          "serve",
          "--idle-seconds",
          String(NATIVE_SERVICE_AUTOSTART_IDLE_SECONDS),
          "--notify-fd",
          "3",
        ],
        {
          cwd: opts.runtime.home,
          env: childEnvironment(opts.env),
          detached: true,
          stdio: ["ignore", "ignore", "ignore", "pipe"],
        }
      );
    } catch {
      resolve(false);
      return;
    }
    const notifyPipe = child.stdio[3];
    if (!notifyPipe || typeof notifyPipe.on !== "function") {
      child.unref();
      resolve(false);
      return;
    }

    let settled = false;
    let buffered = "";
    const finish = (ready: boolean) => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timer);
      opts.signal?.removeEventListener("abort", onAbort);
      notifyPipe.removeListener("data", onData);
      notifyPipe.removeListener("end", onEnd);
      notifyPipe.removeListener("close", onEnd);
      notifyPipe.removeListener("error", onEnd);
      child.removeListener("error", onEnd);
      child.removeListener("exit", onEnd);
      notifyPipe.destroy();
      child.unref();
      resolve(ready);
    };

    const onEnd = () => finish(false);
    const onAbort = () => finish(false);
    const onData = (chunk: Buffer | string) => {
      buffered += typeof chunk === "string" ? chunk : chunk.toString("utf8");
      const newline = buffered.indexOf("\n");
      if (newline >= 0) {
        finish(parseAutoStartNotifyLine(buffered.slice(0, newline)));
        return;
      }
      if (buffered.length > NATIVE_SERVICE_AUTOSTART_NOTIFY_LIMIT) {
        finish(false);
      }
    };

    const waitMs = Math.min(
      opts.timeoutMs,
      NATIVE_SERVICE_AUTOSTART_TIMEOUT_MS
    );
    const timer = setTimeout(() => finish(false), waitMs);
    if (typeof timer.unref === "function") {
      timer.unref();
    }
    opts.signal?.addEventListener("abort", onAbort, { once: true });
    notifyPipe.on("data", onData);
    notifyPipe.once("end", onEnd);
    notifyPipe.once("close", onEnd);
    notifyPipe.once("error", onEnd);
    child.once("error", onEnd);
    child.once("exit", onEnd);
  });
}

function encodeServiceFrame(
  payload: Record<string, unknown>
): Uint8Array | undefined {
  const body = new TextEncoder().encode(JSON.stringify(payload));
  const wipe = "private" in payload;
  if (
    body.byteLength === 0 ||
    body.byteLength > NATIVE_SERVICE_CONTROL_FRAME_LIMIT
  ) {
    if (wipe) {
      body.fill(0);
    }
    return undefined;
  }
  const frame = new Uint8Array(4 + body.byteLength);
  new DataView(frame.buffer).setUint32(0, body.byteLength, false);
  frame.set(body, 4);
  if (wipe) {
    body.fill(0);
  }
  return frame;
}

interface ParsedServiceHello {
  readonly supportedOps: ReadonlySet<string>;
  readonly buildId: string;
  readonly supportsTimings: boolean;
}

function parseServiceHello(reply: unknown): ParsedServiceHello | undefined {
  if (!isRecord(reply) || reply.ok !== true || reply.id !== "1") {
    return undefined;
  }
  if (
    !(
      isRecord(reply.result) &&
      Array.isArray(reply.result.ops) &&
      isRecord(reply.result.service) &&
      typeof reply.result.service.build_id === "string" &&
      NATIVE_HASH.test(reply.result.service.build_id)
    )
  ) {
    return undefined;
  }
  const supportedOps = new Set<string>();
  for (const entry of reply.result.ops) {
    if (
      isRecord(entry) &&
      typeof entry.name === "string" &&
      Array.isArray(entry.versions) &&
      entry.versions.includes(1)
    ) {
      supportedOps.add(entry.name);
    }
  }
  return {
    supportedOps,
    buildId: reply.result.service.build_id,
    supportsTimings: reply.result.timings === true,
  };
}

function isGraphMutationServiceOp(op: NativeServiceOp): boolean {
  return op === "graph.sleep" || op === "graph.wake" || op === "graph.cleanup";
}

function isUncertainOnPostWriteDisconnect(op: NativeServiceOp): boolean {
  return (
    op === "runtime.up_warm" ||
    op === "image.ensure_warm" ||
    // A second selection after a lost snapshot could read a replacement.
    op === "graph.logs" ||
    op === "graph.exec" ||
    op === "graph.exec_private" ||
    op === "graph.refresh_dependencies" ||
    isGraphMutationServiceOp(op)
  );
}

async function inspectUncertainGraphRunPhase(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly cwd: string;
  readonly runId: string;
  readonly signal?: AbortSignal;
}): Promise<string | undefined> {
  try {
    const status = await invokeNativeRuntime({
      runtime: opts.runtime,
      cwd: opts.cwd,
      args: ["graph", "status", "--run-id", opts.runId, "--json"],
      timeoutMs: 5000,
      signal: opts.signal,
    });
    if (
      isRecord(status) &&
      isRecord(status.receipt) &&
      typeof status.receipt.phase === "string"
    ) {
      return status.receipt.phase;
    }
    if (isRecord(status) && typeof status.phase === "string") {
      return status.phase;
    }
  } catch {
    // Best-effort read-only observation; still fail closed as uncertain.
  }
  return undefined;
}

function serviceReplyUncertainError(opts?: {
  readonly op?: NativeServiceOp;
  readonly runId?: string;
  readonly observedPhase?: string;
}): NativeRuntimeRequestError {
  if (opts?.op && opts.runId) {
    const phaseNote = opts.observedPhase
      ? ` (observed phase: ${opts.observedPhase})`
      : "";
    return new NativeRuntimeRequestError({
      message: `Native runtime service connection closed before confirming ${opts.op} for run ${opts.runId}${phaseNote}; its outcome is uncertain. No request was replayed.`,
      nativeCode: "service_reply_uncertain",
    });
  }
  return new NativeRuntimeRequestError({
    message:
      "Native runtime service connection closed before a reply was confirmed; its outcome may be uncertain. No request was replayed.",
    nativeCode: "service_reply_uncertain",
  });
}

type FrameReadOutcome =
  | { readonly kind: "frame"; readonly value: unknown }
  | { readonly kind: "fallback" }
  | { readonly kind: "canceled" }
  | { readonly kind: "timeout" };

function createFramedSocketReader(socket: Socket) {
  let buffered: Uint8Array = new Uint8Array(0);
  let closed = false;
  let failed = false;
  let waiter: (() => void) | undefined;
  let activeMaxFrameBytes = NATIVE_SERVICE_CONTROL_FRAME_LIMIT;

  const notify = () => {
    const wake = waiter;
    waiter = undefined;
    wake?.();
  };

  socket.on("data", (chunk: Buffer | string) => {
    const bytes =
      typeof chunk === "string"
        ? new TextEncoder().encode(chunk)
        : new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    if (buffered.byteLength + bytes.byteLength > activeMaxFrameBytes + 4) {
      failed = true;
      socket.destroy();
      notify();
      return;
    }
    const merged = new Uint8Array(buffered.byteLength + bytes.byteLength);
    merged.set(buffered, 0);
    merged.set(bytes, buffered.byteLength);
    buffered = merged;
    notify();
  });
  socket.on("error", () => {
    failed = true;
    notify();
  });
  socket.on("close", () => {
    closed = true;
    notify();
  });

  const tryExtract = ():
    | { readonly status: "ready"; readonly value: unknown }
    | { readonly status: "need_more" }
    | { readonly status: "error" } => {
    if (buffered.byteLength < 4) {
      return { status: "need_more" };
    }
    const length = new DataView(
      buffered.buffer,
      buffered.byteOffset,
      buffered.byteLength
    ).getUint32(0, false);
    if (length === 0 || length > activeMaxFrameBytes) {
      return { status: "error" };
    }
    if (buffered.byteLength < 4 + length) {
      return { status: "need_more" };
    }
    const body = buffered.slice(4, 4 + length);
    buffered = buffered.slice(4 + length);
    try {
      return {
        status: "ready",
        value: JSON.parse(new TextDecoder().decode(body)) as unknown,
      };
    } catch {
      return { status: "error" };
    }
  };

  return {
    isDead(): boolean {
      return closed || failed;
    },
    readFrame(opts: {
      readonly timeoutMs: number;
      readonly signal?: AbortSignal;
      readonly fallbackOnTimeout: boolean;
      readonly maxFrameBytes?: number;
    }): Promise<FrameReadOutcome> {
      activeMaxFrameBytes =
        opts.maxFrameBytes ?? NATIVE_SERVICE_CONTROL_FRAME_LIMIT;
      return new Promise((resolve) => {
        let settled = false;
        let timer: ReturnType<typeof setTimeout> | undefined;

        const finish = (outcome: FrameReadOutcome) => {
          if (settled) {
            return;
          }
          settled = true;
          waiter = undefined;
          activeMaxFrameBytes = NATIVE_SERVICE_CONTROL_FRAME_LIMIT;
          clearTimeout(timer);
          opts.signal?.removeEventListener("abort", onAbort);
          resolve(outcome);
        };

        const onAbort = () => {
          socket.destroy();
          finish({ kind: "canceled" });
        };

        const check = () => {
          if (settled) {
            return;
          }
          if (opts.signal?.aborted) {
            onAbort();
            return;
          }
          const extracted = tryExtract();
          if (extracted.status === "ready") {
            finish({ kind: "frame", value: extracted.value });
            return;
          }
          if (extracted.status === "error" || failed || closed) {
            finish({ kind: "fallback" });
            return;
          }
          waiter = check;
        };

        opts.signal?.addEventListener("abort", onAbort, { once: true });
        timer = setTimeout(() => {
          socket.destroy();
          finish(
            opts.fallbackOnTimeout ? { kind: "fallback" } : { kind: "timeout" }
          );
        }, opts.timeoutMs);
        check();
      });
    },
  };
}

function connectServiceSocket(opts: {
  readonly socketPath: string;
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
}): Promise<
  | { readonly kind: "connected"; readonly socket: Socket }
  | { readonly kind: "fallback" }
  | { readonly kind: "canceled" }
> {
  return new Promise((resolve) => {
    if (opts.signal?.aborted) {
      resolve({ kind: "canceled" });
      return;
    }
    const socket = createConnection(opts.socketPath);
    let settled = false;
    const finish = (
      result:
        | { readonly kind: "connected"; readonly socket: Socket }
        | { readonly kind: "fallback" }
        | { readonly kind: "canceled" }
    ) => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timer);
      opts.signal?.removeEventListener("abort", onAbort);
      socket.removeListener("connect", onConnect);
      socket.removeListener("error", onError);
      resolve(result);
    };
    const onConnect = () => finish({ kind: "connected", socket });
    const onError = () => {
      socket.destroy();
      finish({ kind: "fallback" });
    };
    const onAbort = () => {
      socket.destroy();
      finish({ kind: "canceled" });
    };
    const timer = setTimeout(() => {
      socket.destroy();
      finish({ kind: "fallback" });
    }, opts.timeoutMs);
    opts.signal?.addEventListener("abort", onAbort, { once: true });
    socket.once("connect", onConnect);
    socket.once("error", onError);
  });
}

function checkoutPooledSession(
  home: string,
  verified: VerifiedServiceSocket,
  binary: string,
  expectedBuildId: string
): PooledServiceSession | undefined {
  const session = idleServicePool.get(home);
  if (!session) {
    return undefined;
  }
  idleServicePool.delete(home);
  if (session.idleTimer !== undefined) {
    clearTimeout(session.idleTimer);
    session.idleTimer = undefined;
  }
  if (
    session.closed ||
    session.socket.destroyed ||
    session.reader.isDead() ||
    session.binary !== binary ||
    session.buildId !== expectedBuildId ||
    session.socketPath !== verified.socketPath ||
    session.dev !== verified.dev ||
    session.ino !== verified.ino
  ) {
    destroyPooledSession(session);
    return undefined;
  }
  session.socket.ref();
  return session;
}

function checkinPooledSession(session: PooledServiceSession): void {
  if (
    session.closed ||
    session.socket.destroyed ||
    session.reader.isDead() ||
    idleServicePool.has(session.home)
  ) {
    destroyPooledSession(session);
    return;
  }
  session.socket.unref();
  const timer = setTimeout(() => {
    if (idleServicePool.get(session.home) === session) {
      idleServicePool.delete(session.home);
    }
    destroyPooledSession(session);
  }, NATIVE_SERVICE_POOL_IDLE_MS);
  if (typeof timer.unref === "function") {
    timer.unref();
  }
  session.idleTimer = timer;
  idleServicePool.set(session.home, session);
}

async function openServiceSession(opts: {
  readonly home: string;
  readonly binary: string;
  readonly expectedBuildId: string;
  readonly verified: VerifiedServiceSocket;
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
}): Promise<
  | { readonly kind: "session"; readonly session: PooledServiceSession }
  | { readonly kind: "fallback" }
  | { readonly kind: "canceled" }
> {
  const helloFrame = encodeServiceFrame({
    v: 1,
    id: "1",
    op: "hello",
    args: { client: { kind: "cli" } },
  });
  if (!helloFrame) {
    return { kind: "fallback" };
  }
  const handshakeMs = Math.min(
    opts.timeoutMs,
    NATIVE_SERVICE_HANDSHAKE_TIMEOUT_MS
  );
  const connection = await connectServiceSocket({
    socketPath: opts.verified.socketPath,
    timeoutMs: handshakeMs,
    signal: opts.signal,
  });
  if (connection.kind !== "connected") {
    return connection;
  }
  const { socket } = connection;
  const reader = createFramedSocketReader(socket);
  try {
    socket.write(helloFrame);
  } catch {
    socket.destroy();
    return { kind: "fallback" };
  }
  const greeting = await reader.readFrame({
    timeoutMs: handshakeMs,
    signal: opts.signal,
    fallbackOnTimeout: true,
  });
  if (greeting.kind === "canceled") {
    socket.destroy();
    return { kind: "canceled" };
  }
  if (greeting.kind !== "frame") {
    socket.destroy();
    return { kind: "fallback" };
  }
  const hello = parseServiceHello(greeting.value);
  if (!hello || hello.buildId !== opts.expectedBuildId) {
    socket.destroy();
    return { kind: "fallback" };
  }
  const session: PooledServiceSession = {
    home: opts.home,
    binary: opts.binary,
    buildId: hello.buildId,
    socketPath: opts.verified.socketPath,
    dev: opts.verified.dev,
    ino: opts.verified.ino,
    socket,
    reader,
    supportedOps: hello.supportedOps,
    supportsTimings: hello.supportsTimings,
    nextId: 2,
    idleTimer: undefined,
    closed: false,
  };
  const onSocketEnd = () => {
    session.closed = true;
    if (session.idleTimer !== undefined) {
      clearTimeout(session.idleTimer);
      session.idleTimer = undefined;
    }
    if (idleServicePool.get(session.home) === session) {
      idleServicePool.delete(session.home);
    }
  };
  socket.once("close", onSocketEnd);
  socket.once("error", onSocketEnd);
  return { kind: "session", session };
}

type SessionCallResult =
  | { readonly kind: "ok"; readonly value: unknown; readonly keepSession: true }
  | {
      readonly kind: "native_error";
      readonly error: NativeRuntimeRequestError;
      readonly keepSession: true;
    }
  | { readonly kind: "transport_fallback"; readonly keepSession: false }
  | { readonly kind: "protocol_fallback"; readonly keepSession: boolean }
  | { readonly kind: "uncertain_disconnect"; readonly keepSession: false };

async function sendSessionRequest(opts: {
  readonly session: PooledServiceSession;
  readonly request: NativeServiceRpcRequest;
  readonly args: readonly string[];
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
}): Promise<SessionCallResult> {
  const { session, request } = opts;
  const requestId = String(session.nextId);
  session.nextId += 1;
  let timing = session.supportsTimings
    ? beginServiceTimingRequest()
    : undefined;
  const basePayload = {
    v: 1,
    id: requestId,
    op: request.op,
    args: request.args,
    ...(request.privatePayload ? { private: request.privatePayload } : {}),
  };
  let requestFrame = encodeServiceFrame({
    ...basePayload,
    ...(timing
      ? { timings: { trace: timing.trace, parent: timing.parent } }
      : {}),
  });
  if (!requestFrame && timing) {
    // Diagnostic timings must never push a near-limit request over the frame cap.
    timing.finish("error");
    timing = undefined;
    requestFrame = encodeServiceFrame(basePayload);
  }
  if (!requestFrame) {
    timing?.finish("error");
    return { kind: "protocol_fallback", keepSession: false };
  }
  const hasPrivatePayload = request.privatePayload !== undefined;
  if (
    session.closed ||
    session.socket.destroyed ||
    !session.socket.writable ||
    session.reader.isDead()
  ) {
    if (hasPrivatePayload) {
      requestFrame.fill(0);
    }
    timing?.finish("error");
    return { kind: "transport_fallback", keepSession: false };
  }
  const uncertainOnDisconnect = isUncertainOnPostWriteDisconnect(request.op);
  try {
    if (hasPrivatePayload) {
      session.socket.write(requestFrame, () => {
        requestFrame.fill(0);
      });
    } else {
      session.socket.write(requestFrame);
    }
  } catch {
    if (hasPrivatePayload) {
      requestFrame.fill(0);
    }
    timing?.finish("error");
    return uncertainOnDisconnect
      ? { kind: "uncertain_disconnect", keepSession: false }
      : { kind: "transport_fallback", keepSession: false };
  }
  const reply = await session.reader.readFrame({
    timeoutMs: opts.timeoutMs,
    signal: opts.signal,
    fallbackOnTimeout: false,
    maxFrameBytes:
      request.op === "graph.exec" || request.op === "graph.exec_private"
        ? NATIVE_SERVICE_EXEC_RESPONSE_FRAME_LIMIT
        : undefined,
  });
  if (reply.kind === "canceled") {
    timing?.finish("error");
    throw new NativeRuntimeRequestError({
      message:
        "Native runtime request was canceled; its outcome may be uncertain. No request was replayed.",
    });
  }
  if (reply.kind === "timeout") {
    timing?.finish("error");
    throw new NativeRuntimeRequestError({
      message:
        "Native runtime request timed out; inspect owned state before retrying.",
      nativeCode: "native_request_timeout",
    });
  }
  if (reply.kind !== "frame") {
    timing?.finish("error");
    return uncertainOnDisconnect
      ? { kind: "uncertain_disconnect", keepSession: false }
      : { kind: "transport_fallback", keepSession: false };
  }
  if (
    timing &&
    isRecord(reply.value) &&
    reply.value.id === requestId &&
    Array.isArray(reply.value.timings)
  ) {
    timing.receive(reply.value.timings);
  }
  const result = interpretServiceReply(
    reply.value,
    requestId,
    request,
    opts.args,
    {
      binary: opts.session.binary,
      home: opts.session.home,
    }
  );
  timing?.finish(result.kind === "ok" ? "ok" : "error");
  return result;
}

async function runOnSession(opts: {
  readonly session: PooledServiceSession;
  readonly request: NativeServiceRpcRequest;
  readonly args: readonly string[];
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
}): Promise<SessionCallResult> {
  let result: SessionCallResult;
  try {
    result = await sendSessionRequest(opts);
  } catch (error) {
    destroyPooledSession(opts.session);
    throw error;
  }
  if (result.keepSession) {
    checkinPooledSession(opts.session);
  } else {
    destroyPooledSession(opts.session);
  }
  return result;
}

async function tryInvokeNativeService(opts: {
  readonly home: string;
  readonly binary: string;
  readonly expectedBuildId: string;
  readonly verified: VerifiedServiceSocket;
  readonly request: NativeServiceRpcRequest;
  readonly args: readonly string[];
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
}): Promise<NativeServiceAttempt> {
  let verified: VerifiedServiceSocket | undefined = opts.verified;
  const pooled = checkoutPooledSession(
    opts.home,
    verified,
    opts.binary,
    opts.expectedBuildId
  );
  if (pooled) {
    if (!pooled.supportedOps.has(opts.request.op)) {
      checkinPooledSession(pooled);
      return { handled: false };
    }
    const result = await runOnSession({
      session: pooled,
      request: opts.request,
      args: opts.args,
      timeoutMs: opts.timeoutMs,
      signal: opts.signal,
    });
    if (result.kind === "ok") {
      return { handled: true, value: result.value };
    }
    if (result.kind === "native_error") {
      throw result.error;
    }
    if (result.kind === "uncertain_disconnect") {
      return { handled: true, uncertain: true };
    }
    if (result.kind === "protocol_fallback") {
      return { handled: false };
    }
    // Reused idle socket closed/errored before dispatch (or on a read-only op):
    // re-verify the socket once before attempting a fresh connection.
    verified = resolveVerifiedServiceSocket(opts.home);
    if (!verified) {
      return { handled: false };
    }
  }

  const opened = await openServiceSession({
    home: opts.home,
    binary: opts.binary,
    expectedBuildId: opts.expectedBuildId,
    verified,
    timeoutMs: opts.timeoutMs,
    signal: opts.signal,
  });
  if (opened.kind === "canceled") {
    throw new NativeRuntimeRequestError({
      message:
        "Native runtime request was canceled before admission; no request was started.",
    });
  }
  if (opened.kind !== "session") {
    return { handled: false };
  }
  if (!opened.session.supportedOps.has(opts.request.op)) {
    destroyPooledSession(opened.session);
    return { handled: false };
  }
  const result = await runOnSession({
    session: opened.session,
    request: opts.request,
    args: opts.args,
    timeoutMs: opts.timeoutMs,
    signal: opts.signal,
  });
  if (result.kind === "ok") {
    return { handled: true, value: result.value };
  }
  if (result.kind === "native_error") {
    throw result.error;
  }
  if (result.kind === "uncertain_disconnect") {
    return { handled: true, uncertain: true };
  }
  return { handled: false };
}

function isValidServiceExecReplyValue(value: unknown): boolean {
  return (
    isRecord(value) &&
    Number.isInteger(value.exit_code) &&
    typeof value.exit_code === "number" &&
    value.exit_code >= 0 &&
    value.exit_code <= 255 &&
    typeof value.stdout_base64 === "string" &&
    typeof value.stderr_base64 === "string" &&
    typeof value.truncated === "boolean"
  );
}

function interpretServiceReply(
  reply: unknown,
  expectedId: string,
  request: NativeServiceRpcRequest,
  args: readonly string[],
  runtime?: { readonly binary: string; readonly home: string }
): SessionCallResult {
  const uncertainOnInvalid = isUncertainOnPostWriteDisconnect(request.op);
  if (!isRecord(reply) || reply.id !== expectedId || reply.ok !== true) {
    const replyError =
      isRecord(reply) &&
      reply.id === expectedId &&
      reply.ok === false &&
      isRecord(reply.error) &&
      reply.error.admitted === false
        ? reply.error
        : null;
    if (!replyError) {
      return uncertainOnInvalid
        ? { kind: "uncertain_disconnect", keepSession: false }
        : { kind: "protocol_fallback", keepSession: false };
    }
    const keepSession =
      replyError.code === "E_LEASE_WAIT_FALLBACK" ||
      replyError.code === "E_NEEDS_FULL_UP" ||
      replyError.code === "E_NEEDS_FULL_IMAGE_ENSURE";
    // Proven pre-effect refusal (admitted: false) may safely fall back to CLI.
    return { kind: "protocol_fallback", keepSession };
  }
  if (!isRecord(reply.result) || typeof reply.result.ok !== "boolean") {
    return uncertainOnInvalid
      ? { kind: "uncertain_disconnect", keepSession: false }
      : { kind: "protocol_fallback", keepSession: false };
  }
  if (reply.result.ok) {
    if (
      (request.op === "graph.exec" || request.op === "graph.exec_private") &&
      !isValidServiceExecReplyValue(reply.result.value)
    ) {
      return { kind: "uncertain_disconnect", keepSession: false };
    }
    if (request.unwrapSingle) {
      if (
        !Array.isArray(reply.result.value) ||
        reply.result.value.length !== 1
      ) {
        return uncertainOnInvalid
          ? { kind: "uncertain_disconnect", keepSession: false }
          : { kind: "protocol_fallback", keepSession: false };
      }
      return { kind: "ok", value: reply.result.value[0], keepSession: true };
    }
    return { kind: "ok", value: reply.result.value, keepSession: true };
  }
  const failure = nativeFailureFromReply(reply.result.error, false);
  if (!failure) {
    return uncertainOnInvalid
      ? { kind: "uncertain_disconnect", keepSession: false }
      : { kind: "protocol_fallback", keepSession: false };
  }
  return {
    kind: "native_error",
    keepSession: true,
    error: new NativeRuntimeRequestError({
      message: nativeFailureMessage(failure, args, runtime),
      nativeCode: failure.code,
      nativeCauseCode: failure.causeCode,
      nativeMessage: failure.message,
      nativeService: failure.service,
      nativeStopFailures: failure.stopFailures,
      nativeConfigurationRefusals: failure.configurationRefusals,
    }),
  };
}
