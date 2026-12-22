import { randomBytes } from "node:crypto";
import { realpath } from "node:fs/promises";
import { basename, join } from "node:path";
import { nativeAuthoredExecOptions } from "../backends/native-authored-exec-options.ts";
import {
  type NativeAuthoredReceipt,
  type NativeAuthoredRoute,
  nativeAuthoredRouteAddress,
} from "../backends/native-authored-graph-protocol.ts";
import { nativeAuthoredStopTakeover } from "../backends/native-authored-hook-takeover.ts";
import type { NativeAuthoredPoolSettings } from "../backends/native-authored-pool-start.ts";
import { nativeAuthoredProjectExec } from "../backends/native-authored-project-exec.ts";
import {
  followNativeAuthoredProjectLogs,
  nativeAuthoredLogsOptions,
  nativeAuthoredProjectLogs,
} from "../backends/native-authored-project-logs.ts";
import {
  type NativeAuthoredProjectStatus,
  nativeAuthoredProjectPs,
} from "../backends/native-authored-project-observe.ts";
import { nativeAuthoredProjectRun } from "../backends/native-authored-project-oneoff.ts";
import {
  type NativeAuthoredStopTakeover,
  nativeAuthoredFrontendLost,
  nativeAuthoredRecoveryPending,
  recoverNativeAuthoredProject,
} from "../backends/native-authored-project-recovery.ts";
import {
  NativeAuthoredProjectRestartError,
  restartNativeAuthoredProject,
} from "../backends/native-authored-project-restart.ts";
import {
  loadNativeAuthoredProjectRun,
  type NativeAuthoredProjectRunScope,
  nativeAuthoredHomeAbsentNothingRetained,
  nativeAuthoredLeaseRecordsPending,
  nativeAuthoredProjectNothingToRecover,
  nativeAuthoredSelectedRun,
  stopNativeAuthoredProject,
  withNativeAuthoredProjectAdmission,
} from "../backends/native-authored-project-run.ts";
import {
  exitNativeAuthoredOwnerLost,
  exitNativeAuthoredPoolEnded,
  NativeAuthoredEndedAfterReadyError,
  NativeAuthoredHttpsOwnerEndedError,
  NativeAuthoredProjectStartError,
  releasePendingRouteLeases,
  serveNativeAuthoredProject,
} from "../backends/native-authored-project-start.ts";
import {
  type NativeAuthoredHttpsSelection,
  nativeAuthoredReceiptRoute,
} from "../backends/native-authored-route-https.ts";
import { NativeAuthoredProjectNotStartedError } from "../backends/native-authored-runtime-binary.ts";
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
} from "../backends/native-authored-stop-errors.ts";
import {
  isNativeAuthoredEndedBootRefusal,
  NATIVE_GRAPH_ENDED_BOOT_UNSUPPORTED,
  type NativeAuthoredStoppedPoolRun,
  nativeAuthoredEndedBootRefusal,
  nativeAuthoredEndedBootRefusalError,
  nativeAuthoredStoppedPoolRun,
  startNativeRuntimeForAuthoredRecovery,
  startStoppedPoolForAuthoredRecovery,
} from "../backends/native-authored-stopped-pool.ts";
import {
  nativeAuthoredUnreservedStartSelected,
  retireNativeAuthoredUnreservedStart,
} from "../backends/native-authored-unreserved-start.ts";
import { nativeRuntimeUnavailableMessage } from "../backends/native-beta.ts";
import { isNativeCommandNotRun } from "../backends/native-command-lease.ts";
import {
  NativeAuthoredExecSelectionUnknownError,
  resolveNativeAuthoredExecStaleEnvWarning,
} from "../backends/native-exec-stale-env.ts";
import { recoverNativeHttpsLease } from "../backends/native-https-owner.ts";
import { nativeRecoveryRuntimeStartedNote } from "../backends/native-project-runtime-up.ts";
import {
  resolveNativeHttpsSelection,
  resolveNativePoolStartSettings,
} from "../backends/native-project-settings.ts";
import { parseNativeHttpsSelection } from "../backends/native-project-start.ts";
import {
  isNativeRuntimeNotRunning,
  NATIVE_RUNTIME_NOT_RUNNING,
  NativeRuntimeRequestError,
  nativeCodesReportRuntimeNotRunning,
  resolveNativeRuntimeSelection,
} from "../backends/native-runtime-client.ts";
import { requireNativeSetup } from "../backends/native-runtime-setup.ts";
import { CliUsageError } from "../cli/command.ts";
import { selectedRegistration } from "../cli/selected-checkout.ts";
import { display } from "../ui/display.ts";
import {
  writeLifecycleKillTimeouts,
  writeLifecycleStopped,
} from "../ui/lifecycle-closing.ts";
import { logger, setLoggerBackendOverride } from "../ui/logger.ts";
import { psServiceState, renderPs } from "../ui/ps-output.ts";
import { currentLauncherCommand } from "./candidate-launcher.ts";
import { emitCliResult, HackCliError, okResult } from "./cli-result.ts";
import { resolveComposeStartupTimeoutMs } from "./compose-startup-budget.ts";
import { readNativeAuthoredKillTimeouts } from "./down-kill-timeouts.ts";
import { isRecord } from "./guards.ts";
import {
  NATIVE_AUTHORED_DOWN_NOTES,
  type NativeAuthoredDownOutcome,
  nativeAuthoredDownData,
  nativeAuthoredRunningServices,
} from "./native-authored-down-result.ts";
import { nativeAuthoredFormRefusalMessage } from "./native-authored-form-refusal.ts";
import { nativeAuthoredImageRefusalDetail } from "./native-authored-image-references.ts";
import {
  nativeAuthoredOpenTarget,
  observeNativeAuthoredRoutes,
} from "./native-authored-open.ts";
import {
  nativeAuthoredOpenHostname,
  nativeAuthoredRoute,
  nativeStartRefusalDetail,
} from "./native-authored-start-admission.ts";
import {
  assertNativeAuthoredStartTimeoutWithinCap,
  nativeStartTimeoutEnvWins,
  readNativeStartTimeoutSeconds,
  resolveNativeAuthoredStartupTimeoutMs,
} from "./native-authored-start-timeout.ts";
import { nativeCommandTruncatedMessage } from "./native-command-output.ts";
import type { NativeComposeCommandOptions } from "./native-compose-command.ts";
import type { NativeComposeSelection } from "./native-compose-selection.ts";
import { readNativeConfigInput } from "./native-config-compiler.ts";
import { retireNativeOwnerStderr } from "./native-detached-stderr.ts";
import {
  isNativeDetachedOwnerProcess,
  nativeDetachedOwnerArgs,
  nativeDetachedUnitFinished,
  nativeDetachedUpKeepsHookOutput,
  nativeDetachedUpPrestart,
  nativeDetachedUpProgress,
  nativeDetachedUpReady,
  reportNativeImageDownloadWait,
  reportNativeImageNotice,
  reportNativeStartLeaseWait,
  startNativeDetachedUp,
} from "./native-detached-up.ts";
import {
  createNativeEnvFingerprintEntry,
  createNativeEnvFingerprintSession,
  type NativeEnvFingerprintSession,
} from "./native-env-fingerprint-state.ts";
import { validateNativeProject } from "./native-project-validation.ts";
import {
  NATIVE_AUTHORED_ATTEMPT_LIMIT,
  NativeAuthoredAttemptLimitError,
  nativeForegroundDetachRefusal,
} from "./native-up-refusals.ts";
import { scopedHackCommand } from "./printed-shell-command.ts";
import { inspectProjectInputsAtRoot } from "./project-input-selection.ts";
import {
  formatRouteStatusLines,
  inspectRoutesStatus,
  type RouteCandidate,
  type RouteServingState,
  type RouteStatus,
} from "./route-status.ts";
import { activeRuntimeEngine } from "./runtime-engine.ts";
import { runtimeHostMetadataComposeProject } from "./runtime-host-metadata.ts";

function unsupported(): never {
  throw nativeAuthoredUnsupportedError();
}

/**
 * The refusal of a form the checks below do not pass (HACK-3003): it names
 * the flag or form that is not supported. Raised before any input, runtime or
 * project-root work.
 */
function refuseForm(
  options: NativeComposeCommandOptions,
  platform: NodeJS.Platform
): never {
  throw new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message: nativeAuthoredFormRefusalMessage(options, platform),
  });
}

/** The closed refusal for a command form authored projects do not support yet. */
export function nativeAuthoredUnsupportedError(): HackCliError {
  return new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message:
      "Native authored execution requires whole-project foreground up or restart, owner-mediated down, ps, single-service logs, single-service exec or noninteractive run, or explicit stored-generation down --recover on macOS. This request ran no input or runtime operation.",
  });
}

function assertLogsOptions(
  options: NativeComposeCommandOptions,
  platform: NodeJS.Platform
): void {
  if (
    platform !== "darwin" ||
    options.operation !== "logs" ||
    !nativeAuthoredLogsOptions(
      options.service,
      options.tail ?? 200,
      options.follow !== false
    ) ||
    options.recover ||
    options.detach ||
    options.unsupportedOptions ||
    options.services !== undefined ||
    options.command !== undefined ||
    options.workdir !== undefined ||
    options.profiles !== undefined ||
    options.overlay !== undefined ||
    (options.logFormat !== undefined &&
      options.logFormat !== (options.json ? "json" : "plain"))
  ) {
    refuseForm(options, platform);
  }
}

async function runAuthoredLogs(input: {
  readonly options: NativeComposeCommandOptions;
  readonly projectRoot: string;
  readonly runtime: NonNullable<
    ReturnType<typeof resolveNativeRuntimeSelection>
  >;
  readonly logs: typeof nativeAuthoredProjectLogs;
}): Promise<number> {
  const { options, runtime, logs } = input;
  const service = options.service;
  if (typeof service !== "string") {
    return unsupported();
  }
  if (options.follow !== false) {
    const root = await realpath(input.projectRoot);
    return await followNativeAuthoredProjectLogs({
      runtime,
      scope: {
        projectRoot: root,
        projectDir: join(root, ".hack"),
        nativeHome: runtime.home,
        branch: options.instance ?? null,
      },
      service,
      tail: options.tail,
      since: options.since,
      timestamps: options.timestamps,
      json: options.json,
      project: options.project,
    });
  }
  if (options.timestamps) {
    throw new CliUsageError("Native --timestamps currently requires --follow.");
  }
  if (options.since !== undefined) {
    throw new CliUsageError("Native --since currently requires --follow.");
  }
  const controller = new AbortController();
  const cancel = () => controller.abort();
  process.on("SIGINT", cancel);
  process.on("SIGTERM", cancel);
  try {
    const root = await realpath(input.projectRoot);
    const result = await logs({
      runtime,
      scope: {
        projectRoot: root,
        projectDir: join(root, ".hack"),
        nativeHome: runtime.home,
        branch: options.instance ?? null,
      },
      service,
      tail: options.tail,
      signal: controller.signal,
    });
    if (controller.signal.aborted) {
      return 130;
    }
    if (options.json) {
      process.stdout.write(`${JSON.stringify(result)}\n`);
    } else {
      process.stdout.write(result.stdout);
      process.stderr.write(result.stderr);
    }
    return 0;
  } catch (error: unknown) {
    if (controller.signal.aborted) {
      return 130;
    }
    if (isNativeRuntimeNotRunning(error)) {
      throw new HackCliError({
        code: "E_DOCKER_UNAVAILABLE",
        message:
          "Native runtime is not running; no service logs are available. Start the native runtime and retry.",
      });
    }
    throw new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native authored logs are unavailable or their owner/selection changed; values omitted.",
    });
  } finally {
    process.off("SIGINT", cancel);
    process.off("SIGTERM", cancel);
  }
}

function assertStatusOptions(
  options: NativeComposeCommandOptions,
  platform: NodeJS.Platform
): void {
  if (
    platform !== "darwin" ||
    options.operation !== "ps" ||
    options.detach ||
    options.recover ||
    options.unsupportedOptions ||
    options.services !== undefined ||
    options.service !== undefined ||
    options.command !== undefined ||
    options.workdir !== undefined ||
    options.follow !== undefined ||
    options.tail !== undefined ||
    options.logFormat !== undefined ||
    options.profiles !== undefined ||
    options.overlay !== undefined
  ) {
    refuseForm(options, platform);
  }
}

function assertRecoveryOptions(
  options: NativeComposeCommandOptions,
  platform: NodeJS.Platform
): void {
  if (
    platform !== "darwin" ||
    options.operation !== "down" ||
    !options.recover ||
    options.detach ||
    options.unsupportedOptions ||
    options.services !== undefined ||
    options.service !== undefined ||
    options.command !== undefined ||
    options.workdir !== undefined ||
    options.follow !== undefined ||
    options.tail !== undefined ||
    options.logFormat !== undefined ||
    options.profiles !== undefined ||
    options.overlay !== undefined
  ) {
    refuseForm(options, platform);
  }
}

function assertForegroundOptions(
  options: NativeComposeCommandOptions,
  platform: NodeJS.Platform
): void {
  // Where authored foreground up/restart is supported, a detached start gets
  // the same one-line refusal as an image project, not the generic one.
  if (
    platform === "darwin" &&
    options.detach &&
    (options.operation === "up" || options.operation === "restart")
  ) {
    throw nativeForegroundDetachRefusal({
      restart: options.operation === "restart",
    });
  }
  if (
    platform !== "darwin" ||
    !["up", "down", "restart"].includes(options.operation) ||
    options.detach ||
    // `restart --json` is a detached restart through the launcher (HACK-2927)
    // and `down --json` prints its result as one value (HACK-3003). `up --json`
    // reaches the owner through the launcher, without the flag.
    (options.json && options.operation === "up") ||
    options.recover ||
    options.unsupportedOptions ||
    options.services?.length ||
    options.service !== undefined ||
    options.command !== undefined ||
    options.workdir !== undefined ||
    options.follow !== undefined ||
    options.tail !== undefined ||
    options.logFormat !== undefined ||
    (options.operation === "down" &&
      (options.profiles !== undefined ||
        options.overlay !== undefined ||
        options.services !== undefined))
  ) {
    refuseForm(options, platform);
  }
}

/**
 * What a canceled start left behind, for outcomes that retain nothing. A
 * canceled start that retained evidence still fails, so the operator inspects it.
 */
const CANCELED_STARTUP_NOTES: Readonly<
  Partial<Record<NativeAuthoredProjectStartError["outcome"], string>>
> = {
  "not-started":
    "Native project start was canceled; nothing was started and no startup intent was reserved.",
  removed:
    "Native project start was canceled; its native cleanup was confirmed.",
  unreserved:
    "Native project start was canceled; no runtime state was reserved and its startup intent was retired.",
};

/**
 * HACK-2972: the exit of a foreground `up` or `restart` whose run was stopped
 * because the shared HTTPS owner ended under it, or undefined for any other
 * failure. The run had started, so this is not a startup refusal: one line on
 * stderr says what ended and what to do, as for a lost graph owner, and the
 * command exits 1. No coded error is thrown, so nothing else is printed (no
 * second copy, and no stack with `HACK_DEBUG=1`).
 */
export function nativeAuthoredHttpsOwnerEndedExit(
  error: unknown,
  write: (line: string) => unknown = (line) => process.stderr.write(line)
): number | undefined {
  if (!(error instanceof NativeAuthoredHttpsOwnerEndedError)) {
    return;
  }
  write(`${error.message}\n`);
  return 1;
}

/**
 * HACK-2978: the exit of a foreground `up` or `restart` whose run failed after
 * the project was reported ready, or undefined for any other failure. The
 * project had started, so this is not a startup refusal: one line on stderr
 * says what happened to the run and what to do, and the command exits 1. No
 * coded error is thrown, so nothing else is printed.
 */
export function nativeAuthoredEndedAfterReadyExit(
  error: unknown,
  write: (line: string) => unknown = (line) => process.stderr.write(line)
): number | undefined {
  if (!(error instanceof NativeAuthoredEndedAfterReadyError)) {
    return;
  }
  write(`${error.message}\n`);
  return 1;
}

/**
 * The exit of a failed native-format start, or the closed error it throws.
 *
 * A detached owner of `up` sends that closed error to its launcher for every
 * outcome (HACK-3012), so `up -d` and `up --json` print what the foreground
 * prints: the code, what the start left behind (nothing, a confirmed cleanup,
 * or retained evidence) and the cause the graph owner named. Before, only a
 * start that reserved nothing (HACK-2909) and an unanswered route after a
 * confirmed cleanup (HACK-2946) were sent, and every failure after the pool
 * was ready read "startup was not confirmed". The phase that lets the error
 * cross is opened for `up` in `tryNativeAuthoredCommand` and is left open
 * here. Restart opens it only for the start owner's closed error.
 */
export function nativeAuthoredStartFailureExit(error: unknown): number {
  // HACK-2972: a ready run stopped for a lost HTTPS owner is not a refusal.
  return nativeAuthoredHttpsOwnerEndedExit(error) ?? startupRefusal(error);
}

/**
 * The note of a canceled start that retained nothing. A cancel while the
 * native VM was starting says so: that start may have gone on (HACK-3007).
 */
function canceledStartupNote(
  error: NativeAuthoredProjectStartError
): string | undefined {
  if (!error.canceled) {
    return;
  }
  if (error.stage === "images" && error.outcome === "not-started") {
    return NATIVE_AUTHORED_CANCELED_IMAGES_NOTE;
  }
  return error.stage === "runtime-start" && error.outcome === "not-started"
    ? nativeAuthoredCanceledRuntimeStartNote()
    : CANCELED_STARTUP_NOTES[error.outcome];
}

/**
 * What a start canceled while it was resolving its images says (HACK-3008):
 * the native VM may have been started for it, and a finished download stays.
 */
export const NATIVE_AUTHORED_CANCELED_IMAGES_NOTE =
  "Native project start was canceled while its images were being resolved; no project service was started and no startup intent was reserved. The native runtime stays as it is, and an image that finished downloading is kept.";

/** What a start canceled while it was starting the native VM says (HACK-3007). */
export function nativeAuthoredCanceledRuntimeStartNote(): string {
  return `Native project start was canceled while the native runtime was starting; no project service was started and no startup intent was reserved. The native runtime may be running: run ${currentLauncherCommand(["doctor"])} for its state.`;
}

function startupRefusal(error: unknown): number {
  if (error instanceof NativeAuthoredProjectStartError) {
    const canceledNote = canceledStartupNote(error);
    if (canceledNote) {
      logger.info({ message: canceledNote });
      return 130;
    }
    // A native VM this start could not boot has its own report (HACK-3007);
    // "run this command again" would only repeat it.
    if (
      error.runtimeStart === undefined &&
      nativeCodesReportRuntimeNotRunning(error)
    ) {
      throw stoppedRuntimeStartup(error);
    }
    if (error.nativeCode === NATIVE_AUTHORED_ATTEMPT_LIMIT) {
      throw new NativeAuthoredAttemptLimitError();
    }
    // Last, in place of the generic refusal only: a canceled note (a Ctrl-C
    // that stopped a ready run keeps its 130) and every more specific report
    // above come first.
    const endedAfterReady = nativeAuthoredEndedAfterReadyExit(error);
    if (endedAfterReady !== undefined) {
      return endedAfterReady;
    }
    throw nativeAuthoredStartRefusal(error);
  }
  throw new HackCliError({
    code: "E_CONFIG_INVALID",
    message: "Native authored startup selection is invalid; values omitted.",
  });
}

/**
 * The closed CLI error of a failed start that no more specific report covers.
 * Its `detail` is what `hack up --json` prints as `error.detail`. For a subset
 * refusal whose cause this frontend could name (HACK-2963) it also carries
 * `unsupported`, the list `hack config validate --json` gives in
 * `native_start.unsupported`, and `reasons`, one fixed sentence per cause;
 * both are absent when no cause is known. For a published route that did not
 * answer before ready (HACK-2946) it carries `route`: the hostname, the
 * service's port, what the last request showed and how long the wait lasted.
 * For a native VM that could not be started (HACK-3007) the message is the
 * start's own report: the runtime's code and sentence and the next command.
 * When the runtime refused to boot it for disk, memory or host state
 * (HACK-3001) the message is that refusal with its numbers, and `admission`
 * carries the reasons as for a Compose-format start.
 * For an image reference that was refused or could not be resolved
 * (HACK-3008) the message names each service, its reference and the cause,
 * and `images` carries the same as `{ workloads, reference, code, reason }`
 * entries; a refused reference form is `E_NATIVE_PROJECT_UNSUPPORTED`.
 * For a start its graph owner ended with a named cause (HACK-3012) the message
 * ends with that cause's line and `cause` carries it as `{ code, service,
 * image, reason }`: an image that is not loaded in the native VM, a pool
 * without capacity for a route, or the runtime's own fixed sentence.
 * Pure.
 */
export function nativeAuthoredStartRefusal(
  error: NativeAuthoredProjectStartError
): HackCliError {
  let code: HackCliError["code"] = "E_STARTUP_INCOMPLETE";
  if (
    error.nativeCode === "native_graph_subset" ||
    error.imageUnsupported === true
  ) {
    code = "E_NATIVE_PROJECT_UNSUPPORTED";
  } else if (error.environmentName) {
    code = error.environmentName.code;
  }
  return new HackCliError({
    code,
    message: error.runtimeStart ?? error.imageReport ?? error.message,
    detail: {
      outcome: error.outcome,
      canceled: error.canceled,
      stage: error.stage,
      ...(error.compilerCode ? { compilerCode: error.compilerCode } : {}),
      ...(error.nativeCode ? { nativeCode: error.nativeCode } : {}),
      ...nativeStartRefusalDetail(error.subsetRefusals),
      ...(error.routeUnanswered ? { route: error.routeUnanswered } : {}),
      ...(error.admission ? { admission: error.admission } : {}),
      ...nativeAuthoredImageRefusalDetail(error.imageRefusals),
      ...(error.ownerCause ? { cause: error.ownerCause } : {}),
    },
  });
}

/**
 * A start refused because the candidate runtime is stopped reports that cause
 * directly, as logs does, with the next action. A start boots a runtime that
 * is not running itself (HACK-3007), so this is one that stopped while the
 * start was under way or whose state could not be read at first, and running
 * the command again starts it. When nothing was reserved (`not-started`),
 * `ps` keeps reporting `not_started`. A start that reserved its intent before
 * the runtime stopped keeps that evidence, so `ps` reports `pending` until the
 * retained attempt is inspected. A start whose consumer never reserved runtime
 * state (`unreserved`) had its intent retired, so `ps` reports `not_started`.
 */
function stoppedRuntimeStartup(
  error: NativeAuthoredProjectStartError
): HackCliError {
  const message = {
    "not-started":
      "Native runtime is not running; nothing was started. Run this command again: it starts the native runtime.",
    removed:
      "Native runtime is not running; this start did not stay up and its native cleanup was confirmed. Run this command again: it starts the native runtime.",
    unreserved:
      "Native runtime is not running; this start never reserved runtime state and its startup intent was retired, so `hack ps` reports not_started. Run this command again: it starts the native runtime.",
    retained:
      "Native runtime is not running; this start did not reach Ready and its startup evidence is retained, so `hack ps` reports it as pending. Start the native runtime and inspect owned state before retrying.",
  }[error.outcome];
  return new HackCliError({
    code: "E_DOCKER_UNAVAILABLE",
    message,
    startBlocker: {
      thing: "native runtime",
      problem: "not running",
      which:
        error.outcome === "retained" ? "startup evidence retained" : undefined,
      needs: "this start needs a working native runtime",
      command: "hack doctor",
    },
    detail: {
      outcome: error.outcome,
      canceled: error.canceled,
      stage: error.stage,
      nativeCode: NATIVE_RUNTIME_NOT_RUNNING,
    },
  });
}

/** Stop refusals keep the generation; start refusals keep the foreground up contract. */
function restartFailure(error: unknown): number {
  if (
    error instanceof NativeAuthoredProjectRestartError &&
    error.phase === "start"
  ) {
    if (error.startup) {
      // Only the start owner's typed refusal may reach the launcher. Keep
      // stop uncertainty, cancellation and unreported exits distinct.
      nativeDetachedUpPrestart(true);
      return nativeAuthoredStartFailureExit(error.startup);
    }
    if (error.canceled) {
      logger.info({
        message:
          "Native project restart was canceled after its proven stop; nothing was restarted and persistent data is retained.",
      });
      return 130;
    }
    return nativeAuthoredStartFailureExit(error);
  }
  throw new HackCliError({
    code: "E_LIFECYCLE_FAILED",
    message:
      "Native project restart could not prove the current generation stopped or its ownership changed; nothing was restarted and selected state is retained. Values omitted.",
  });
}

type Mode =
  | "exec"
  | "run"
  | "status"
  | "recovery"
  | "stop"
  | "start"
  | "restart"
  | "logs";
const FOREGROUND_MODES: Readonly<
  Partial<Record<NativeComposeCommandOptions["operation"], Mode>>
> = {
  up: "start",
  down: "stop",
  restart: "restart",
};
/**
 * The form checks: which runner a request reaches, or the closed refusal it
 * gets before any input, runtime or project-root work. Pure; `platform` is
 * `process.platform` at dispatch. Off macOS every form refuses as unsupported.
 */
function commandMode(
  options: NativeComposeCommandOptions,
  platform: NodeJS.Platform
): Mode {
  if (options.operation === "exec" || options.operation === "run") {
    assertCommandOptions(options, options.operation, platform);
    return options.operation;
  }
  if (options.operation === "logs") {
    assertLogsOptions(options, platform);
    return "logs";
  }
  if (options.operation === "ps") {
    assertStatusOptions(options, platform);
    return "status";
  }
  if (options.operation === "down" && options.recover === true) {
    assertRecoveryOptions(options, platform);
    return "recovery";
  }
  assertForegroundOptions(options, platform);
  return FOREGROUND_MODES[options.operation] ?? unsupported();
}

/**
 * HACK-2950: the refusal authored dispatch's form checks give `options` on
 * `platform`, or null when the form passes them there and dispatch goes on to
 * runtime selection and its runner. Off macOS every native-engine form is
 * refused here with `E_NATIVE_PROJECT_UNSUPPORTED`, so a host-only test cannot
 * tell a form that macOS refuses from one it supports; tests state the macOS
 * outcome through this (tests/helpers/native-authored-platform.ts).
 */
export function nativeAuthoredFormRefusal(
  options: NativeComposeCommandOptions,
  platform: NodeJS.Platform
): HackCliError | null {
  try {
    commandMode(options, platform);
    return null;
  } catch (error: unknown) {
    if (error instanceof HackCliError) {
      return error;
    }
    throw error;
  }
}

const STATUS_NOTES: Readonly<
  Record<Exclude<NativeAuthoredProjectStatus["status"], "observed">, string>
> = {
  not_started: "Native project has not been started.",
  runtime_not_set_up:
    "The native runtime is not set up yet. Run hack native setup, then hack up.",
  pending:
    "Native project startup is pending: a start reserved its intent but has not reached Ready (it is still starting, or it failed and its startup evidence is retained). No current service status is confirmed. Stop a live foreground start there; after it exits, `hack down` attempts exact-proof recovery of settled runtime state or retirement of an unreserved attempt.",
  runtime_not_running:
    "Native runtime is not running; no services are running.",
  runtime_degraded:
    "The direct VM is running, but one or more services are not ready. Check hack ps and hack logs.",
  runtime_busy:
    "Native project changed during status observation; retry `hack ps` for a current snapshot.",
};

/** Shown by `ps` when the foreground `hack up` is gone (HACK-2780). */
export const NATIVE_AUTHORED_FRONTEND_LOST_NOTE =
  "The foreground hack up of this project is gone; run hack down to stop it.";

function noteLostFrontend(result: NativeAuthoredProjectStatus): void {
  if (result.frontend === "lost") {
    logger.info({ message: NATIVE_AUTHORED_FRONTEND_LOST_NOTE });
  }
}

async function showStatus(options: {
  readonly selection: Pick<
    NativeComposeCommandOptions,
    "path" | "project" | "instance"
  >;
  readonly result: NativeAuthoredProjectStatus;
  readonly json?: boolean;
  readonly psWide?: boolean;
  readonly statusMetadata?: NativeComposeCommandOptions["statusMetadata"];
  readonly routes?: readonly RouteStatus[];
}): Promise<void> {
  const { result } = options;
  if (options.json) {
    emitCliResult({
      result: okResult({
        data: {
          ...result,
          ...(await options.statusMetadata?.()),
          ...(options.routes?.length ? { routes: options.routes } : {}),
        },
      }),
    });
    return;
  }
  if (result.status !== "observed") {
    let message = STATUS_NOTES[result.status];
    if (result.recovery_pending) {
      const { path, project, instance: branch } = options.selection;
      const resume = scopedHackCommand("down", { path, project, branch }, [
        "--recover",
      ]);
      message += ` This project has a pending recovery. Run ${resume} to resume it.`;
    }
    logger.info({ message });
  }
  if (options.psWide !== undefined) {
    renderPs({
      wide: options.psWide,
      hintWhenEmpty: result.status === "not_started",
      rows: result.items.map((item) => ({
        ...item,
        address: item.address ?? null,
        state: psServiceState(item),
      })),
    });
    noteLostFrontend(result);
    return;
  }
  await display.table({
    columns: ["NATIVE SERVICE", "CONTAINER", "STATE", "HEALTH"],
    rows: result.items.map((item) => [
      item.service,
      item.container,
      item.state,
      item.health ?? "",
    ]),
  });
  noteLostFrontend(result);
  for (const line of formatRouteStatusLines(options.routes ?? [])) {
    process.stdout.write(`${line}\n`);
  }
  const policy = (await options.statusMetadata?.())?.autostart;
  if (policy?.enabled) {
    await display.kv({
      entries: [
        ["Autostart", policy.paused ? "paused" : "always-on"],
        ["Last autostart", policy.last_result?.status ?? "not attempted"],
        ["Autostart reason", policy.last_result?.reason ?? ""],
      ],
    });
  }
}

/**
 * The exit of a command its user interrupted: 143 for SIGTERM, 129 for a
 * closed terminal (SIGHUP, as Compose `hack up`), otherwise 130.
 */
function interruptedExit(signal: AbortSignal): number {
  return signal.reason === 143 || signal.reason === 129 ? signal.reason : 130;
}

/**
 * The refusals of a stop whose foreground `hack up` was lost (HACK-2775,
 * HACK-2780), each naming the command that then works where one exists.
 */
function lostFrontendRefusal(
  error: unknown,
  mode: "stop" | "recovery"
): HackCliError | undefined {
  if (error instanceof NativeAuthoredStopOwnerStillStoppingError) {
    // HACK-2775: the foreground `hack up` is gone and its owner is still
    // running its own retaining stop. The same command works once it exits.
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        mode === "stop"
          ? "Native project stop is not finished: its foreground hack up was lost, and its graph owner is still stopping the project with data retained. Nothing was changed. Wait for that owner to exit, then run hack down again."
          : // HACK-2780: an owner that never stops by itself (one started by
            // an earlier release) is stopped by plain `hack down`.
            "Native project recovery is not finished: its foreground hack up was lost, and its graph owner still runs. Nothing was changed. Run hack down, which stops it with data retained.",
    });
  }
  if (error instanceof NativeAuthoredTakeoverRequiredError) {
    // HACK-2780: `down --recover` never takes over a live owner's stop.
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native project recovery refused: its foreground hack up was lost and its graph owner still runs the project. Nothing was changed. Run hack down (without --recover): it runs the project's down hooks and stops it with data retained.",
    });
  }
  if (error instanceof NativeAuthoredHookChangedError) {
    // HACK-2780: the edited hooks never stand in for the run's own.
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native project down.before was not run, so nothing was stopped: the project's hooks or project file changed since it started, and the project is still running. Its foreground hack up was lost earlier. Run hack down again to stop it without its down hooks.",
    });
  }
  if (error instanceof NativeAuthoredHookInputsUnavailableError) {
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native project down hook could not be prepared, so nothing was stopped: the project file or its environment selection cannot be read now, and the project is still running. Its foreground hack up was lost earlier. Fix the project file or environment, then run hack down again.",
    });
  }
  if (error instanceof NativeAuthoredHookUnknownError) {
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native project stop is blocked: an earlier hack down was interrupted while a down hook of this project ran, so that hook's outcome is unknown. Nothing was replayed or changed, and its evidence is kept. Hack does not run a hook twice or guess its outcome; inspect what the hook does before you remove anything.",
    });
  }
  if (error instanceof NativeAuthoredDownBeforeFailedError) {
    // HACK-2780: as in the foreground's own stop, a failed `down.before`
    // vetoes the stop; the journaled phase never runs again.
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native project down.before failed, so nothing was stopped: the project is still running and its data is unchanged. Its foreground hack up was lost earlier. Run hack down again to stop it without its down hooks; the failed down.before is not run again.",
    });
  }
  return undefined;
}

/**
 * The catch-all refusal of a stop or a recovery. HACK-2823: a `hack down` cut off
 * mid-recovery (a closed terminal, a kill) leaves its recovery intent, and the
 * next plain `down` may refuse once; the message then names `down --recover`,
 * which resumes it, with the launcher the user actually has.
 */
export function stopOrRecoveryRefusal(
  mode: "stop" | "recovery",
  recoveryPending = false
): string {
  const ps = currentLauncherCommand(["ps"]);
  const recover = currentLauncherCommand(["down", "--recover"]);
  if (mode === "recovery") {
    return `Native project recovery is incomplete or its ownership changed; selected state is retained. Run ${ps} to inspect it. Values omitted.`;
  }
  if (recoveryPending) {
    return `Native project stop refused: an earlier ${currentLauncherCommand(["down"])} was cut off while it recovered this project, and its recovery is retained with the project's data. Run ${recover} to finish it. Values omitted. No request was replayed.`;
  }
  return `Native project stop is unconfirmed or its ownership changed; selected state is retained. Run ${ps} to inspect it. Values omitted. No request was replayed. If its owner was still exiting, run ${currentLauncherCommand(["down"])} again; if a recovery of this project was cut off, run ${recover}.`;
}

function commandFailure(options: {
  readonly error: unknown;
  readonly mode: Mode;
  readonly signal: AbortSignal;
  /** A stop refused while this project holds an interrupted recovery (HACK-2823). */
  readonly recoveryPending?: boolean;
}): number {
  if (options.mode === "status") {
    if (options.signal.aborted) {
      return 130;
    }
    throw new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message:
        "Native project status is unconfirmed or its ownership changed; values omitted. No request was replayed.",
    });
  }
  if (options.mode === "recovery" || options.mode === "stop") {
    if (options.signal.aborted) {
      if (options.error instanceof NativeAuthoredDownBeforeFailedError) {
        // HACK-2780: a Ctrl-C during the takeover's down.before cancels it.
        logger.info({ message: NATIVE_AUTHORED_DOWN_BEFORE_INTERRUPTED });
      }
      return interruptedExit(options.signal);
    }
    const lost = lostFrontendRefusal(options.error, options.mode);
    if (lost) {
      throw lost;
    }
    if (
      options.error instanceof NativeAuthoredLeaseReleaseRefusedError ||
      options.error instanceof NativeAuthoredTakeoverDownAfterFailedError
    ) {
      throw new HackCliError({
        code: "E_LIFECYCLE_FAILED",
        message: options.error.message,
      });
    }
    if (isNativeAuthoredEndedBootRefusal(options.error)) {
      // HACK-2715 review round 2 (M1): plain `hack down` sends a still-running
      // owner its stop before it reports this refusal; the stop needs no pool.
      const owner =
        options.mode === "stop"
          ? " Its owner, if it still ran, was asked to stop first (that needs no running pool); it exits without removing anything and leaves its owner record as evidence."
          : "";
      throw new HackCliError({
        code: "E_LIFECYCLE_FAILED",
        message: `Native project recovery is not supported for this run: its pool stopped under it (runtime down --force, a crash or a host reboot), and it keeps persistent data, a live source, a custom network or a managed environment, which recovery from an ended pool boot does not support.${owner} Its containers, data and evidence are kept; nothing was removed.`,
        detail: { nativeCode: NATIVE_GRAPH_ENDED_BOOT_UNSUPPORTED },
      });
    }
    throw new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message: stopOrRecoveryRefusal(options.mode, options.recoveryPending),
    });
  }
  // A closed terminal (SIGHUP) asks for the same retaining stop as Ctrl-C and
  // then exits 129, as Compose `hack up` does (HACK-2775).
  const hangup = (code: number) =>
    code === 130 && options.signal.reason === 129 ? 129 : code;
  if (options.mode === "restart") {
    return hangup(restartFailure(options.error));
  }
  return hangup(nativeAuthoredStartFailureExit(options.error));
}

function captureCommandOptions(
  options: NativeComposeCommandOptions
): NativeComposeCommandOptions {
  return {
    ...options,
    profiles:
      options.profiles === undefined ? undefined : [...options.profiles],
    services:
      options.services === undefined ? undefined : [...options.services],
    command: options.command === undefined ? undefined : [...options.command],
  };
}

type Seams = {
  /** Execution seam for command-selection controls; the CLI always uses the real owner. */
  readonly serve?: typeof serveNativeAuthoredProject;
  readonly setup?: typeof requireNativeSetup;
  readonly recover?: typeof recoverNativeAuthoredProject;
  /** Pending-start selection and unreserved retirement seams (HACK-1272). */
  readonly unreservedSelected?: typeof nativeAuthoredUnreservedStartSelected;
  readonly retireUnreserved?: typeof retireNativeAuthoredUnreservedStart;
  /** Read-only empty-selection seam for repeated recovery (HACK-1312). */
  readonly nothingToRecover?: typeof nativeAuthoredProjectNothingToRecover;
  /** Read-only check for a native home that does not exist yet (HACK-3034). */
  readonly homeAbsent?: typeof nativeAuthoredHomeAbsentNothingRetained;
  /** Leftover HTTPS lease seams for `hack down` (HACK-2959). */
  readonly leaseRecordsPending?: typeof nativeAuthoredLeaseRecordsPending;
  readonly releaseLeaseRecords?: (input: LifecycleInput) => Promise<void>;
  /** Starts a stopped pool before a stop or recovery of an ended boot's run (HACK-2715). */
  readonly startStoppedPool?: typeof startStoppedPoolForAuthoredRecovery;
  /** Names a boot-bound ended-boot run after a failed stop (HACK-2715 review round 2). */
  readonly endedBootRefusal?: typeof nativeAuthoredEndedBootRefusal;
  /** The read-only stopped-pool check of plain `hack down` (HACK-2715 review round 2). */
  readonly stoppedPoolRun?: typeof nativeAuthoredStoppedPoolRun;
  /** Starts the stopped pool once that check found a recoverable run. */
  readonly startPool?: typeof startNativeRuntimeForAuthoredRecovery;
  readonly observe?: typeof nativeAuthoredProjectPs;
  /** The machine's native HTTPS selection as `ps` reads it (HACK-3013). */
  readonly httpsSelection?: typeof authoredHttpsSelection;
  /** The host `hack open` gives, as `ps` reads it (HACK-3048). */
  readonly openHostname?: typeof authoredOpenHostname;
  /** Read-only lost-frontend probe of `ps` (HACK-2780). */
  readonly frontendLost?: typeof nativeAuthoredFrontendLost;
  readonly logs?: typeof nativeAuthoredProjectLogs;
  readonly stop?: typeof stopNativeAuthoredProject;
  /** The saved ready run `down --json` names its stopped services from (HACK-3003). */
  readonly savedRun?: typeof loadNativeAuthoredProjectRun;
  readonly exec?: typeof nativeAuthoredProjectExec;
  readonly run?: typeof nativeAuthoredProjectRun;
  /** Advisory stale-env seam; the CLI always uses the real resolver. */
  readonly staleEnv?: typeof resolveNativeAuthoredExecStaleEnvWarning;
  /** Test seam for the advisory bound; the CLI always uses the default. */
  readonly staleEnvTimeoutMs?: number;
};
type Runtime = NonNullable<ReturnType<typeof resolveNativeRuntimeSelection>>;
type RunnerInput = {
  readonly options: NativeComposeCommandOptions;
  readonly projectRoot: string;
  readonly runtime: Runtime;
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly seams: Seams;
};
type LifecycleInput = RunnerInput & {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly startupTimeoutMs: number;
  /** Restart's stop half: always the host budget, never the project's start deadline. */
  readonly stopTimeoutMs: number;
  /** See `expectedStartTimeoutSeconds` on the authored start. */
  readonly expectedStartTimeoutSeconds: number | null | undefined;
  readonly signal: AbortSignal;
  readonly forceSignal: AbortSignal;
};

/**
 * What `ps` writes a published route with.
 *
 * `httpsPort` (HACK-3013) is the machine's selection, read as a start reads
 * it. A selection that cannot be read gives no port, so `ps` still reports
 * the services and shows no address.
 *
 * `preferredHostname` (HACK-3048) is the host `hack open` gives. A route has
 * more than one host only when the project asks for an OAuth alias, so only
 * such a project pays the configuration read; any other project, and one
 * whose configuration cannot be read, shows the route's first host.
 */
async function statusAddressing(input: LifecycleInput): Promise<{
  readonly httpsPort: number | undefined;
  readonly preferredHostname?: string;
}> {
  const document = await authoredDocument(input);
  let httpsPort: number | undefined;
  try {
    httpsPort = (
      await (input.seams.httpsSelection ?? authoredHttpsSelection)(
        input,
        documentName(document)
      )
    )?.httpsPort;
  } catch {
    return { httpsPort: undefined };
  }
  if (
    httpsPort === undefined ||
    !(isRecord(document?.oauth) && document.oauth.enabled === true)
  ) {
    return { httpsPort };
  }
  const preferredHostname = await (
    input.seams.openHostname ?? authoredOpenHostname
  )(input).catch(() => undefined);
  return {
    httpsPort,
    ...(preferredHostname === undefined ? {} : { preferredHostname }),
  };
}

async function inspectNativeAuthoredStatusRoutes(opts: {
  readonly input: LifecycleInput;
  readonly result: NativeAuthoredProjectStatus;
  readonly direct: boolean;
}): Promise<readonly RouteStatus[]> {
  const candidates: RouteCandidate[] = [];
  const seen = new Set<string>();
  if (opts.result.status === "observed") {
    for (const item of opts.result.items) {
      if (!item.address || seen.has(item.address)) {
        continue;
      }
      seen.add(item.address);
      candidates.push({
        url: item.address,
        service: item.service,
        serving: item.state === "running",
        devHost: URL.parse(item.address)?.hostname ?? undefined,
      });
    }
  }
  if (!opts.direct && candidates.length === 0) {
    const target = await nativeAuthoredOpenTarget({
      projectRoot: opts.input.scope.projectRoot,
      ...(opts.input.scope.branch ? { instance: opts.input.scope.branch } : {}),
      env: opts.input.env,
    }).catch(() => null);
    if (target) {
      let serving: RouteServingState = "unknown";
      if (opts.result.status === "observed") {
        serving = opts.result.items.some(
          (item) => item.service === target.service && item.state === "running"
        );
      } else if (
        opts.result.status === "not_started" ||
        opts.result.status === "runtime_not_set_up" ||
        opts.result.status === "runtime_not_running"
      ) {
        serving = false;
      }
      candidates.push({
        url: target.url,
        service: target.service,
        serving,
        devHost: target.devHost,
      });
    }
  }
  if (candidates.length === 0) {
    return [];
  }
  return await inspectRoutesStatus({
    routes: candidates,
    backend: "native",
  });
}

async function runStatus(input: LifecycleInput): Promise<number> {
  const { result: observed, direct } = await observeNativeAuthoredRoutes(
    {
      runtime: input.runtime,
      scope: input.scope,
      signal: input.signal,
      ...(await statusAddressing(input)),
    },
    {
      ps: input.seams.observe ?? nativeAuthoredProjectPs,
      env: input.env,
    }
  );
  if (input.signal.aborted) {
    return 130;
  }
  // HACK-2780: services still observed with their foreground `hack up` gone.
  const result =
    !direct &&
    observed.status === "observed" &&
    (await (input.seams.frontendLost ?? nativeAuthoredFrontendLost)(
      input.scope,
      input.startupTimeoutMs
    ))
      ? { ...observed, frontend: "lost" as const }
      : observed;
  const routes = input.options.statusMetadata
    ? await inspectNativeAuthoredStatusRoutes({ input, result, direct })
    : [];
  await showStatus({
    selection: input.options,
    result,
    json: input.options.json,
    psWide: input.options.psWide,
    statusMetadata: input.options.statusMetadata,
    routes,
  });
  return 0;
}

/**
 * Start a stopped pool for a run whose pool boot ended under it, only when its
 * cleanup can then proceed (HACK-2715): see {@link startStoppedPoolForAuthoredRecovery}.
 */
async function startPoolForEndedBoot(input: LifecycleInput): Promise<boolean> {
  return await (
    input.seams.startStoppedPool ?? startStoppedPoolForAuthoredRecovery
  )({
    runtime: input.runtime,
    projectRoot: input.scope.projectRoot,
    run: () => nativeAuthoredSelectedRun(input.scope),
    signal: input.signal,
    // HACK-2823: a recovery that was cut off keeps needing the pool.
    recoveryPending: () => nativeAuthoredRecoveryPending(input.scope),
  });
}

/**
 * The pool check `runStop` already made, passed to its recovery fallback (L4):
 * nothing the stop did can change it, so the recovery acts on it instead of
 * checking again.
 */
type PoolChecked = { readonly found: NativeAuthoredStoppedPoolRun };

/** Start the stopped pool for a recoverable run the check already found. */
async function startPoolFor(
  input: LifecycleInput,
  checked: PoolChecked
): Promise<boolean> {
  if (checked.found === "bound") {
    throw nativeAuthoredEndedBootRefusalError();
  }
  if (checked.found === "none") {
    return false;
  }
  await (input.seams.startPool ?? startNativeRuntimeForAuthoredRecovery)({
    runtime: input.runtime,
    projectRoot: input.scope.projectRoot,
    signal: input.signal,
  });
  return true;
}

/**
 * After a failed owner's stop on a pool this command did not start: the named
 * refusal of a boot-bound run of an ended boot, if the read-only check shows
 * one (HACK-2715 review round 2), so a running pool and a stopped one report
 * the same outcome. An unreadable check names nothing.
 */
async function endedBootRefusalAfterStop(
  input: LifecycleInput
): Promise<unknown> {
  return await (input.seams.endedBootRefusal ?? nativeAuthoredEndedBootRefusal)(
    {
      runtime: input.runtime,
      projectRoot: input.scope.projectRoot,
      run: () => nativeAuthoredSelectedRun(input.scope),
      signal: input.signal,
    }
  ).catch(() => undefined);
}

/**
 * Run a stop or recovery that may follow a pool this command started. If it
 * fails, the pool is left running and the note says so (HACK-2715 review M3),
 * as the Compose recovery does (HACK-2456). It is not stopped again: other
 * projects may already use it, and stopping a pool under them is what plain
 * `runtime down` refuses.
 */
async function noteStartedPoolOnFailure<T>(
  started: boolean,
  action: () => Promise<T>
): Promise<T> {
  try {
    return await action();
  } catch (error) {
    if (started) {
      logger.info({ message: nativeRecoveryRuntimeStartedNote() });
    }
    throw error;
  }
}

/** Shown when a Ctrl-C canceled a takeover's `down.before` (HACK-2780). */
export const NATIVE_AUTHORED_DOWN_BEFORE_INTERRUPTED =
  "down.before was interrupted, so nothing was stopped and the project is still running. The next hack down stops it without its down hooks.";

/** What plain `hack down` says when it takes over a lost frontend's stop (HACK-2780). */
export const NATIVE_AUTHORED_TAKEOVER_NOTES = {
  hooks:
    "The foreground hack up of this project is gone; running its down.before hook, then stopping the project with data retained.",
  stop: "The foreground hack up of this project is gone and its graph owner still runs; stopping the project with data retained.",
  forced:
    "The foreground hack up of this project is gone and its down.before failed earlier; stopping the project without its down hooks, data retained.",
} as const;

/** Shown while a recovery waits for an owner stopping on its own (HACK-2775). */
export const NATIVE_AUTHORED_LOST_FRONTEND_OWNER_WAIT =
  "The foreground hack up of this project is gone; its graph owner is stopping the project with data retained. Waiting for it to exit.";

/** What `down` reports besides the outcome; read before anything is stopped. */
type DownContext = {
  readonly startedAt: number;
  /** The services of the saved ready run; empty for a text `down`. */
  readonly running: readonly string[];
  /** The saved run id (when available) so post-stop kill timeouts can be read. */
  readonly run: string | null;
};

async function downContext(input: LifecycleInput): Promise<DownContext> {
  const startedAt = performance.now();
  if (!input.options.json) {
    const run = await nativeAuthoredSelectedRun(input.scope).catch(() => null);
    return { startedAt, running: [], run };
  }
  // A saved run that cannot be read names no services; the stop or recovery
  // then reports that run itself.
  const saved = await (input.seams.savedRun ?? loadNativeAuthoredProjectRun)(
    input.scope
  ).catch(() => null);
  const run =
    saved?.record?.receipt?.review?.provenance?.run ??
    (await nativeAuthoredSelectedRun(input.scope).catch(() => null));
  return {
    startedAt,
    running: saved
      ? nativeAuthoredRunningServices(saved.record.receipt.readiness)
      : [],
    run,
  };
}

/**
 * Close a finished stop or recovery. Text: the outcome's line, as before.
 * `--json` (HACK-3003): that line goes to stderr with the other notes, and
 * stdout carries one result in the shape the Compose engine prints for a stop.
 * The project's name is read from its configuration; a stop does not need
 * it, so a configuration that cannot be read gives the folder's name.
 */
async function reportDown(
  input: LifecycleInput,
  context: DownContext,
  outcome: NativeAuthoredDownOutcome
): Promise<number> {
  if (outcome !== "stopped") {
    logger.info({ message: NATIVE_AUTHORED_DOWN_NOTES[outcome] });
  }
  const ended = outcome === "stopped" || outcome === "recovered";
  const killTimeouts =
    ended && context.run
      ? await readNativeAuthoredKillTimeouts({
          nativeHome: input.scope.nativeHome,
          run: context.run,
        })
      : [];
  const durationMs = performance.now() - context.startedAt;
  if (!input.options.json) {
    if (outcome === "stopped") {
      writeLifecycleStopped(durationMs, { retained: true, killTimeouts });
    } else if (killTimeouts.length > 0) {
      writeLifecycleKillTimeouts(killTimeouts);
    }
    return 0;
  }
  emitCliResult({
    result: okResult({
      data: nativeAuthoredDownData({
        projectName:
          (await authoredProjectName(input)) ??
          basename(input.scope.projectRoot),
        branch: input.scope.branch,
        outcome,
        running: context.running,
        killTimeouts,
        durationMs,
      }),
    }),
  });
  return 0;
}

async function runRecovery(input: LifecycleInput): Promise<number> {
  const context = await downContext(input);
  if (await homeAbsentNothingRetained(input)) {
    return await reportDown(input, context, "nothing_retained");
  }
  return await reportDown(input, context, await recoveryOutcome(input));
}

/**
 * HACK-3034: on a machine whose native home does not exist yet (no `hack
 * native setup` for it), a project with no native run state has nothing to
 * stop or recover. `hack down` and `hack down --recover` then report nothing
 * retained, as for an existing empty home (HACK-2997), without asking the
 * runtime anything and without creating the home.
 */
async function homeAbsentNothingRetained(
  input: LifecycleInput
): Promise<boolean> {
  return await (
    input.seams.homeAbsent ?? nativeAuthoredHomeAbsentNothingRetained
  )(input.scope);
}

/** Run a recovery and say what it did; the caller reports it. */
async function recoveryOutcome(
  input: LifecycleInput,
  checked?: PoolChecked,
  takeover?: NativeAuthoredStopTakeover
): Promise<Exclude<NativeAuthoredDownOutcome, "stopped">> {
  if (
    await (
      input.seams.unreservedSelected ?? nativeAuthoredUnreservedStartSelected
    )(input.scope)
  ) {
    try {
      await (
        input.seams.retireUnreserved ?? retireNativeAuthoredUnreservedStart
      )({
        runtime: input.runtime,
        scope: input.scope,
        timeoutMs: input.startupTimeoutMs,
        signal: input.signal,
      });
      return "start_retired";
    } catch (error) {
      if (
        input.signal.aborted ||
        !(error instanceof NativeAuthoredReservedStartError)
      ) {
        throw error;
      }
      // A successful inspection found a journal. Only independent settled
      // recovery can authorize its cleanup; other refusals keep their outcome.
    }
  }
  if (
    await (
      input.seams.nothingToRecover ?? nativeAuthoredProjectNothingToRecover
    )(input.scope)
  ) {
    // HACK-2959: an earlier run may have stopped with its shared HTTPS lease
    // unreleased (the release was refused then). Only its lease record is
    // left; settle it here instead of leaving it for the next `hack up`.
    if (await releaseLeftoverLeases(input)) {
      return "lease_released";
    }
    // A repeat after a completed recovery or retirement is a no-op, not a
    // refusal: no saved generation, intent or owner evidence remains.
    return "nothing_retained";
  }
  // HACK-2715: a run whose pool stopped under it (runtime down --force, a crash
  // or a host reboot) is recovered in a new boot, so a stopped pool starts
  // first, but only when the run's receipt shows the recovery can proceed. A
  // plain `hack down` that already checked the pool does not check it again:
  // nothing it did since could change the result (L4).
  const started = checked
    ? await startPoolFor(input, checked)
    : await startPoolForEndedBoot(input);
  await noteStartedPoolOnFailure(started, () =>
    (input.seams.recover ?? recoverNativeAuthoredProject)({
      runtime: input.runtime,
      scope: input.scope,
      timeoutMs: input.startupTimeoutMs,
      signal: input.signal,
      onOwnerStopping: () =>
        logger.info({ message: NATIVE_AUTHORED_LOST_FRONTEND_OWNER_WAIT }),
      ...(takeover ? { takeover } : {}),
    })
  );
  return "recovered";
}

/**
 * Release every shared HTTPS lease this project instance still has recorded,
 * under the project's admission so no start runs beside it. False when there
 * is none. A lease that still cannot be released keeps its record and fails
 * the command with what to do next.
 */
async function releaseLeftoverLeases(input: LifecycleInput): Promise<boolean> {
  if (
    !(await (
      input.seams.leaseRecordsPending ?? nativeAuthoredLeaseRecordsPending
    )(input.scope))
  ) {
    return false;
  }
  const deadline = performance.now() + input.startupTimeoutMs;
  const remaining = () => {
    const left = Math.floor(deadline - performance.now());
    if (left < 1 || input.signal.aborted) {
      throw new Error("Native lease release budget is spent; values omitted.");
    }
    return left;
  };
  try {
    await (
      input.seams.releaseLeaseRecords ??
      ((selected: LifecycleInput) =>
        withNativeAuthoredProjectAdmission(selected.scope, (admission) =>
          releasePendingRouteLeases({
            runtime: selected.runtime,
            admission,
            recover: recoverNativeHttpsLease,
            remaining,
            signal: selected.signal,
          })
        ))
    )(input);
  } catch (error) {
    if (input.signal.aborted) {
      throw error;
    }
    throw new NativeAuthoredLeaseReleaseRefusedError();
  }
  return true;
}

const NATIVE_AUTHORED_LEASE_RELEASE_REFUSED =
  "The native HTTPS lease an earlier run of this project left recorded could not be released; its record is kept and nothing else is retained. Make sure the native runtime is running, then run hack down again.";

/**
 * `hack down` found only a recorded HTTPS lease and could not release it
 * (HACK-2959). A class of its own so the stop and recovery catch-all, which
 * replaces every other error with its generic text, reports this one as it is.
 */
class NativeAuthoredLeaseReleaseRefusedError extends Error {
  constructor() {
    super(NATIVE_AUTHORED_LEASE_RELEASE_REFUSED);
  }
}

/**
 * What `hack down` says when it took over a lost frontend's stop and the
 * run's `down.after` hook failed (HACK-2780, HACK-3035). The project is
 * stopped, so it sends the user to no recovery command.
 */
export function nativeAuthoredTakeoverDownAfterFailed(): string {
  return `The project is stopped and its data is kept, but its down.after hook failed. Nothing else is pending, so ${currentLauncherCommand(["down", "--recover"])} is not needed. Fix the down.after hook in the project file before the next stop; ${currentLauncherCommand(["up"])} starts the project again.`;
}

/**
 * A takeover stop whose `down.after` hook failed (HACK-3035). A class of its
 * own so the stop catch-all, which replaces every other error with the
 * "stop is unconfirmed" text, reports this one as it is.
 */
class NativeAuthoredTakeoverDownAfterFailedError extends Error {
  constructor() {
    super(nativeAuthoredTakeoverDownAfterFailed());
  }
}

async function runStop(input: LifecycleInput): Promise<number> {
  const context = await downContext(input);
  if (await homeAbsentNothingRetained(input)) {
    return await reportDown(input, context, "nothing_retained");
  }
  // HACK-2715 review round 2: after the pool stopped under the run, its
  // detached owner may still run (seen on a real VM). On a stopped pool its stop
  // is sent first, and the pool stays stopped: the stop needs no pool, the
  // owner's cleanup refuses without an effect and the owner exits. Its run is
  // then settled in this same command, by the dead-owner recovery, which starts
  // the pool only for a run whose receipt shows the cleanup can proceed. (An
  // owner's stop sent right after this command started the pool did not
  // confirm on a real VM, and left `up -d` refused.) A boot-bound run is named
  // after its owner's stop, and no pool starts for it.
  const found = await (
    input.seams.stoppedPoolRun ?? nativeAuthoredStoppedPoolRun
  )({
    runtime: input.runtime,
    projectRoot: input.scope.projectRoot,
    run: () => nativeAuthoredSelectedRun(input.scope),
    signal: input.signal,
    // HACK-2823: a recovery that was cut off keeps needing the pool.
    recoveryPending: () => nativeAuthoredRecoveryPending(input.scope),
  });
  try {
    await (input.seams.stop ?? stopNativeAuthoredProject)({
      scope: input.scope,
      timeoutMs: input.startupTimeoutMs,
      signal: input.signal,
    });
  } catch (error) {
    if (input.signal.aborted) {
      throw error;
    }
    if (found === "bound") {
      // With the owner asked to stop, or none left to ask, the dead-owner
      // recovery would only repeat this refusal.
      throw nativeAuthoredEndedBootRefusalError();
    }
    if (
      error instanceof NativeAuthoredStopUnavailableError ||
      error instanceof NativeAuthoredStopOwnerExitedError
    ) {
      // HACK-2780: with its frontend lost and its owner still running, plain
      // `hack down` takes over the stop in the frontend's order.
      let downAfterFailed = false;
      const outcome = await recoveryOutcome(
        input,
        { found },
        nativeAuthoredStopTakeover({
          scope: input.scope,
          httpsPort: nativeHttpsPort(input.env),
          hookSignal: input.forceSignal,
          onTakeover: (kind) =>
            logger.info({ message: NATIVE_AUTHORED_TAKEOVER_NOTES[kind] }),
          onDownAfterFailed: () => {
            downAfterFailed = true;
          },
        })
      );
      if (downAfterFailed) {
        logger.info({ message: NATIVE_AUTHORED_DOWN_NOTES[outcome] });
        throw new NativeAuthoredTakeoverDownAfterFailedError();
      }
      return await reportDown(input, context, outcome);
    }
    if (found === "none") {
      // A running pool sent the stop as well: name a boot-bound run there too.
      throw (await endedBootRefusalAfterStop(input)) ?? error;
    }
    throw error;
  }
  return await reportDown(input, context, "stopped");
}

/**
 * The native HTTPS frontend port selected the same way native image projects
 * select it, so authored runtime host metadata URLs carry the same port.
 */
function nativeHttpsPort(
  env: Readonly<Record<string, string | undefined>>
): number | null {
  try {
    return parseNativeHttpsSelection(env)?.httpsPort ?? null;
  } catch {
    throw new CliUsageError(
      "Native HTTPS selection requires HACK_NATIVE_CADDY_BINARY, HACK_NATIVE_CADDY_SHA256 and HACK_NATIVE_HTTPS_PORT together; values omitted."
    );
  }
}

/** Value-free stale-env bookkeeping for one foreground lifetime (HACK-1140). */
function envFingerprintSession(
  input: LifecycleInput
): NativeEnvFingerprintSession {
  return createNativeEnvFingerprintSession({
    projectDir: input.scope.projectDir,
    owner: "authored",
    branch: input.scope.branch,
  });
}

/**
 * Value-free detached identity uses the admitted name, as runtime metadata
 * does. `address` is the published route of a routed run, which the launcher
 * prints in its closing line as it does for a Compose-format project.
 */
export function nativeAuthoredUpReadyData(opts: {
  readonly projectName: string;
  readonly branch: string | null;
  readonly readiness: NativeAuthoredReceipt["readiness"];
  /** The route the ready run published, from its receipt. */
  readonly route?: NativeAuthoredRoute;
  /** The HTTPS port native routes are served on, when the machine has one. */
  readonly httpsPort?: number | null;
  /**
   * The host `hack open` gives (HACK-3048). The closing line shows it when
   * the run serves it, and the route's first host otherwise.
   */
  readonly preferredHostname?: string;
}) {
  const address = nativeAuthoredRouteAddress({
    route: opts.route,
    httpsPort: opts.httpsPort,
    preferred: opts.preferredHostname,
  });
  return {
    project: opts.projectName,
    branch: opts.branch,
    composeProject: runtimeHostMetadataComposeProject(opts),
    ...(address === undefined ? {} : { address }),
    started: Object.keys(opts.readiness).filter(
      (name) => opts.readiness[name] !== "completed"
    ),
    completed: Object.keys(opts.readiness).filter(
      (name) => opts.readiness[name] === "completed"
    ),
  };
}

/**
 * Fresh foreground selection shared by up and the start half of restart. The
 * delivered env selection is captured as value-free digests and recorded once
 * the run is ready, so exec can warn when the env resolved later differs.
 */
/**
 * The native HTTPS frontend for this project (HACK-2908): the environment,
 * then the machine settings file kept under the project's name, then the
 * setup Caddy, as for a Compose-format project. A project whose name cannot
 * be read here keeps the environment-only selection; its start reports the
 * unreadable input itself.
 */
async function authoredHttpsSelection(
  input: LifecycleInput,
  projectName: string | undefined
): Promise<NativeAuthoredHttpsSelection | undefined> {
  if (projectName === undefined) {
    return parseNativeHttpsSelection(input.env);
  }
  return await resolveNativeHttpsSelection({
    env: input.env,
    projectName,
    projectRoot: input.scope.projectRoot,
  });
}

/** The project's configuration document as written, or undefined when unreadable. */
function authoredDocument(
  input: LifecycleInput
): Promise<Record<string, unknown> | undefined> {
  return (async () => {
    const selected = await inspectProjectInputsAtRoot({
      projectRoot: input.scope.projectRoot,
    });
    if (selected?.kind !== "native") {
      return;
    }
    const document: unknown = JSON.parse(
      new TextDecoder().decode(
        await readNativeConfigInput({ path: selected.nativeFile })
      )
    );
    return isRecord(document) ? document : undefined;
  })().catch(() => undefined);
}

function documentName(
  document: Record<string, unknown> | undefined
): string | undefined {
  return typeof document?.name === "string" ? document.name : undefined;
}

/** The project's name as its configuration states it, or undefined when unreadable. */
async function authoredProjectName(
  input: LifecycleInput
): Promise<string | undefined> {
  return documentName(await authoredDocument(input));
}

/**
 * The host `hack open` gives for this project's served route (HACK-3048),
 * resolved through the compiler as `hack open` and a start resolve it.
 * Undefined when the project has no served route. Reads the configuration
 * only: no runtime request, and nothing is written.
 */
async function authoredOpenHostname(
  input: LifecycleInput
): Promise<string | undefined> {
  const result = await validateNativeProject({
    startDir: input.scope.projectRoot,
    ...(input.scope.branch === null
      ? {}
      : { compilerBranch: input.scope.branch }),
  });
  if (!result.ok) {
    return;
  }
  const route = nativeAuthoredRoute({
    plan: result.plan,
    resolution: result.routing_resolution,
    instance: input.scope.branch,
  });
  return route === undefined
    ? undefined
    : nativeAuthoredOpenHostname(route, "auto");
}

/**
 * What the machine selected for this start (HACK-2908, HACK-3007): the native
 * HTTPS frontend, and the choices for a native VM this start creates. Both
 * come from the environment, then the machine settings file kept under the
 * project's name, as for a Compose-format project.
 *
 * `pool` is undefined when the project's name cannot be read: the machine
 * file is kept under that name, so its approved hosts are unknown, and the
 * start then creates no VM (it refuses in a home that has none) instead of
 * creating one with unrestricted outbound access.
 */
async function authoredMachineSelection(input: LifecycleInput): Promise<{
  readonly https: NativeAuthoredHttpsSelection | undefined;
  readonly pool: NativeAuthoredPoolSettings | undefined;
}> {
  const projectName = await authoredProjectName(input);
  return {
    https: await authoredHttpsSelection(input, projectName),
    pool:
      projectName === undefined
        ? undefined
        : await resolveNativePoolStartSettings({
            env: input.env,
            projectName,
            projectRoot: input.scope.projectRoot,
          }),
  };
}

/** One-line notices of a start: a detached owner hands them to its launcher. */
function writeStartNotice(line: string): void {
  if (!reportNativeImageNotice(line)) {
    process.stderr.write(`${line}\n`);
  }
}

function startupSelection(
  input: LifecycleInput,
  envFingerprints: NativeEnvFingerprintSession,
  machine: Awaited<ReturnType<typeof authoredMachineSelection>>
): Parameters<typeof serveNativeAuthoredProject>[0] {
  const run = randomBytes(16).toString("hex");
  const { https } = machine;
  return {
    runtime: input.runtime,
    scope: input.scope,
    run,
    profiles: input.options.profiles,
    overlay: input.options.overlay,
    onEnvironmentSelected: (fingerprint) => {
      envFingerprints.capture(
        createNativeEnvFingerprintEntry({
          owner: "authored",
          run,
          fingerprint,
          selection: {
            ...(input.options.overlay === undefined
              ? {}
              : { overlay: input.options.overlay }),
            ...(input.options.profiles === undefined
              ? {}
              : { profiles: input.options.profiles }),
          },
        })
      );
      return undefined;
    },
    httpsPort: https?.httpsPort ?? null,
    ...(https ? { https } : {}),
    // HACK-3007: a start boots the native VM when it is not running. A
    // detached owner reports the phase and its end to its launcher, as a
    // Compose-format start does; its closed refusal still reaches the
    // launcher, because nothing of the project exists while the VM starts.
    pool: {
      settings: machine.pool,
      starting: () => nativeDetachedUpProgress("runtime"),
      started: () => {
        nativeDetachedUnitFinished({ kind: "pool-ready" });
        // The rest of the start is the project's: a launcher that runs out
        // of time later must not say the runtime was still starting.
        nativeDetachedUpProgress("services");
      },
      notice: writeStartNotice,
      onLeaseWait: reportNativeStartLeaseWait,
    },
    // HACK-3008: image references are resolved before the plan. Downloads
    // have their own bound, so a detached owner reports the phase to its
    // launcher as a Compose-format start does, and each resolved reference
    // as a notice with the content ID it resolved to.
    images: {
      starting: () => nativeDetachedUpProgress("images"),
      resolved: () => nativeDetachedUpProgress("services"),
      notice: writeStartNotice,
      onWait: reportNativeImageDownloadWait,
      env: input.env,
      tagMode: input.options.imageTagMode,
    },
    // HACK-2962: a graph owner killed under a ready run ends this command as
    // a crash would, so `hack down` can recover the run.
    exitOnOwnerLost: exitNativeAuthoredOwnerLost,
    // HACK-2715: likewise when the pool boot ends under a ready run.
    exitOnPoolEnd: exitNativeAuthoredPoolEnded,
    startupTimeoutMs: input.startupTimeoutMs,
    ...(input.expectedStartTimeoutSeconds === undefined
      ? {}
      : { expectedStartTimeoutSeconds: input.expectedStartTimeoutSeconds }),
    signal: input.signal,
    forceSignal: input.forceSignal,
    onHookDiagnostic: (event) => {
      if (event.boundary === "failed" || event.boundary === "stop-operation") {
        logger.error({
          message:
            "Native lifecycle hook stop is incomplete; the foreground owner and selected state are retained. Values omitted.",
        });
      }
    },
    onReady: (selection, identity) => {
      envFingerprints.commit();
      const receipt = selection.record.receipt;
      nativeDetachedUpReady(
        nativeAuthoredUpReadyData({
          projectName: identity.projectName,
          branch: input.scope.branch,
          readiness: receipt.readiness,
          route: nativeAuthoredReceiptRoute(receipt),
          httpsPort: https?.httpsPort,
          preferredHostname: identity.openHostname,
        })
      );
      logger.info({ message: "Project is ready. Press Ctrl-C to stop." });
      return undefined;
    },
  };
}

async function runStart(input: LifecycleInput): Promise<number> {
  const envFingerprints = envFingerprintSession(input);
  try {
    const code = await (input.seams.serve ?? serveNativeAuthoredProject)(
      startupSelection(
        input,
        envFingerprints,
        await authoredMachineSelection(input)
      )
    );
    // A hook project's stop after a closed terminal completes normally; it
    // exits 129 as Compose `hack up` and the no-hook path do (HACK-2780).
    return input.signal.aborted && input.signal.reason === 129 ? 129 : code;
  } finally {
    await envFingerprints.release();
  }
}

/** Shown when `hack restart` finds nothing to stop and starts the project (HACK-3004). */
export const NATIVE_AUTHORED_RESTART_NOTHING_RUNNING =
  "Nothing is running for this project, so there is nothing to stop. Starting it.";

async function runRestart(input: LifecycleInput): Promise<number> {
  const envFingerprints = envFingerprintSession(input);
  try {
    return await restartNativeAuthoredProject({
      ...startupSelection(
        input,
        envFingerprints,
        await authoredMachineSelection(input)
      ),
      stopTimeoutMs: input.stopTimeoutMs,
      onStopped: () => {
        // The stopped run's record is stale; a failed start leaves none.
        envFingerprints.drop();
        logger.info({
          message:
            "Selected native project stopped; persistent data is retained. Starting a fresh foreground generation.",
        });
        return undefined;
      },
      onNothingRunning: () => {
        logger.info({ message: NATIVE_AUTHORED_RESTART_NOTHING_RUNNING });
        return undefined;
      },
      dependencies: {
        stop: input.seams.stop,
        serve: input.seams.serve,
        nothingRetained: input.seams.nothingToRecover,
        leaseRecordsPending: input.seams.leaseRecordsPending,
      },
    });
  } finally {
    await envFingerprints.release();
  }
}

/**
 * The lifecycle budget. Start and restart honour the project's
 * `native.startTimeoutSeconds` as their whole-start deadline when
 * `HACK_COMPOSE_STARTUP_TIMEOUT_MS` is not set (HACK-2854); stop and recovery
 * keep the host budget, and status its fixed read bound.
 */
async function authoredBudgets(
  input: RunnerInput,
  mode: Exclude<Mode, "exec" | "run" | "logs">
): Promise<{
  readonly startupTimeoutMs: number;
  readonly stopTimeoutMs: number;
  readonly expectedStartTimeoutSeconds: number | null | undefined;
}> {
  if (mode === "status") {
    return {
      startupTimeoutMs: 15_000,
      stopTimeoutMs: 15_000,
      expectedStartTimeoutSeconds: undefined,
    };
  }
  const host = resolveComposeStartupTimeoutMs({ env: input.env });
  if (
    (mode !== "start" && mode !== "restart") ||
    nativeStartTimeoutEnvWins(input.env)
  ) {
    return {
      startupTimeoutMs: host,
      stopTimeoutMs: host,
      expectedStartTimeoutSeconds: undefined,
    };
  }
  const projectSeconds = await readNativeStartTimeoutSeconds(input.projectRoot);
  return {
    startupTimeoutMs: resolveNativeAuthoredStartupTimeoutMs({
      env: input.env,
      projectSeconds,
    }),
    stopTimeoutMs: host,
    expectedStartTimeoutSeconds: projectSeconds ?? null,
  };
}

/** Two-stage cancellation and the bounded startup budget shared by the lifecycle modes. */
async function runAuthoredLifecycle(
  input: RunnerInput,
  mode: Exclude<Mode, "exec" | "run" | "logs">,
  action: (lifecycle: LifecycleInput) => Promise<number>
): Promise<number> {
  // In a detached owner, a budget refusal (the 300 s cap) crosses to the
  // launcher as the foreground would print it; the phase stays open on a
  // refusal so the owner's failure handler can send it (HACK-2854).
  const prestartWasOpen = nativeDetachedUpKeepsHookOutput();
  nativeDetachedUpPrestart(true);
  const budgets = await authoredBudgets(input, mode);
  nativeDetachedUpPrestart(prestartWasOpen);
  const startupTimeoutMs = budgets.startupTimeoutMs;
  if (startupTimeoutMs > 300_000) {
    throw new CliUsageError(
      "Native authored startup supports at most 300000 milliseconds (HACK_COMPOSE_STARTUP_TIMEOUT_MS)."
    );
  }
  const controller = new AbortController();
  const forceController = new AbortController();
  const cancel = (code: number) =>
    (controller.signal.aborted ? forceController : controller).abort(code);
  const interrupt = () => cancel(130);
  const terminate = () => cancel(143);
  // HACK-2775: a closed terminal sends SIGHUP to the foreground group. Without
  // a handler it killed this frontend and left its graph owner running. Like
  // Compose `hack up`, it now requests the same retaining stop as Ctrl-C.
  const hangup = () => cancel(129);
  process.on("SIGINT", interrupt);
  process.on("SIGTERM", terminate);
  process.on("SIGHUP", hangup);
  let selected: NativeAuthoredProjectRunScope | undefined;
  try {
    const root = await realpath(input.projectRoot);
    const scope = {
      projectRoot: root,
      projectDir: join(root, ".hack"),
      nativeHome: input.runtime.home,
      branch: input.options.instance ?? null,
    };
    selected = scope;
    if (mode !== "status" && !isNativeDetachedOwnerProcess()) {
      await retireNativeOwnerStderr({ ...scope, authored: true });
    }
    return await action({
      ...input,
      scope,
      ...budgets,
      signal: controller.signal,
      forceSignal: forceController.signal,
    });
  } catch (error: unknown) {
    // HACK-2823: a stop that refuses over an interrupted recovery names the
    // command that resumes it.
    const recoveryPending =
      mode === "stop" &&
      selected !== undefined &&
      !controller.signal.aborted &&
      (await nativeAuthoredRecoveryPending(selected));
    return commandFailure({
      error,
      mode,
      signal: controller.signal,
      recoveryPending,
    });
  } finally {
    process.off("SIGINT", interrupt);
    process.off("SIGTERM", terminate);
    process.off("SIGHUP", hangup);
  }
}

const RUNNERS: Readonly<Record<Mode, (input: RunnerInput) => Promise<number>>> =
  {
    exec: (input) =>
      runAuthoredCommand({
        options: input.options,
        projectRoot: input.projectRoot,
        runtime: input.runtime,
        perform: input.seams.exec ?? nativeAuthoredProjectExec,
        operation: "exec",
        beforeOutput: (signal) => warnStaleAuthoredEnv(input, signal),
      }),
    run: (input) =>
      runAuthoredCommand({
        options: input.options,
        projectRoot: input.projectRoot,
        runtime: input.runtime,
        perform: input.seams.run ?? nativeAuthoredProjectRun,
        operation: "run",
      }),
    logs: (input) =>
      runAuthoredLogs({
        options: input.options,
        projectRoot: input.projectRoot,
        runtime: input.runtime,
        logs: input.seams.logs ?? nativeAuthoredProjectLogs,
      }),
    status: (input) => runAuthoredLifecycle(input, "status", runStatus),
    recovery: (input) => runAuthoredLifecycle(input, "recovery", runRecovery),
    stop: (input) => runAuthoredLifecycle(input, "stop", runStop),
    start: (input) => runAuthoredLifecycle(input, "start", runStart),
    restart: (input) => runAuthoredLifecycle(input, "restart", runRestart),
  };

/**
 * Upper bound on the advisory stale-env resolution of one authored exec. Past
 * it, or on cancellation, the exec output is written without a warning.
 */
export const NATIVE_AUTHORED_EXEC_STALE_ENV_TIMEOUT_MS = 5000;

/**
 * Advisory stale-env check for an admitted authored exec (HACK-1140). It reads
 * the value-free record of the current run and, only when one exists, resolves
 * the same env selection again. The resolution receives the exec's cancellation
 * signal bounded by {@link NATIVE_AUTHORED_EXEC_STALE_ENV_TIMEOUT_MS}, and the
 * check settles as soon as that signal aborts even if the resolution has not.
 * The closed warning goes to stderr ahead of the captured output; stdout stays
 * the command's output. It never changes the exec or its exit code.
 */
async function warnStaleAuthoredEnv(
  input: RunnerInput,
  signal: AbortSignal
): Promise<void> {
  const bounded = AbortSignal.any([
    signal,
    AbortSignal.timeout(
      input.seams.staleEnvTimeoutMs ?? NATIVE_AUTHORED_EXEC_STALE_ENV_TIMEOUT_MS
    ),
  ]);
  let root: string;
  try {
    root = await realpath(input.projectRoot);
  } catch {
    return;
  }
  const warning = await settleBeforeAbort(
    (input.seams.staleEnv ?? resolveNativeAuthoredExecStaleEnvWarning)({
      scope: {
        projectRoot: root,
        projectDir: join(root, ".hack"),
        nativeHome: input.runtime.home,
        branch: input.options.instance ?? null,
      },
      service: input.options.service ?? "",
      signal: bounded,
    }),
    bounded
  );
  if (warning) {
    process.stderr.write(`WARNING: ${warning}\n`);
  }
}

/**
 * The advisory value, or null once `signal` aborts or the work fails. The
 * abandoned work keeps its own signal and settles on its own; nothing waits
 * for it.
 */
function settleBeforeAbort(
  work: Promise<string | null>,
  signal: AbortSignal
): Promise<string | null> {
  if (signal.aborted) {
    work.catch(() => undefined);
    return Promise.resolve(null);
  }
  return new Promise((resolve) => {
    const onAbort = () => resolve(null);
    signal.addEventListener("abort", onAbort, { once: true });
    work.then(
      (value) => {
        signal.removeEventListener("abort", onAbort);
        resolve(value);
      },
      () => {
        signal.removeEventListener("abort", onAbort);
        resolve(null);
      }
    );
  });
}

/**
 * The variables a native-format command reads besides the engine selection.
 * Everything the machine settings lookup reads is listed: a variable left out
 * here is unset for it, and the lookup then answers from another place than a
 * Compose-format start does (`tests/native-authored-command.test.ts` checks
 * every variable the lookup reads against this list).
 */
export const NATIVE_AUTHORED_COMMAND_ENV_KEYS = [
  "HACK_NATIVE_BINARY",
  "HACK_NATIVE_HOME",
  "HACK_HOME",
  "HACK_ASSETS_DIR",
  "HOME",
  // Where the machine settings file is kept: `$XDG_CONFIG_HOME` when it is
  // absolute, else `$HOME/.config` (HACK-3007 review). Without it a machine
  // that keeps its settings elsewhere would have its HTTPS selection, its
  // source-sharing grant and its approved outbound hosts ignored.
  "XDG_CONFIG_HOME",
  "HACK_COMPOSE_STARTUP_TIMEOUT_MS",
  "HACK_NATIVE_CADDY_BINARY",
  "HACK_NATIVE_CADDY_SHA256",
  "HACK_NATIVE_HTTPS_PORT",
  // HACK-3007: the machine's choices for a native VM a start creates.
  "HACK_NATIVE_SHARED_SOURCE",
  "HACK_NATIVE_ALLOW_HOSTS",
  "HACK_NATIVE_PREPARED_BASE",
  "HACK_NATIVE_PREPARED_BASE_STORE",
  // Stage 1 opt-in VM backend selector and explicit binary/libkrun overrides.
  "HACK_NATIVE_VMM",
  "HACK_VMM_BINARY",
  "HACK_VMM_LIBKRUN",
] as const;

type NativeAuthoredCommandEnvKey =
  (typeof NATIVE_AUTHORED_COMMAND_ENV_KEYS)[number];

/**
 * The closed environment of a native-format command: the engine selection
 * (the given environment's own, or the process's resolved one) and
 * {@link NATIVE_AUTHORED_COMMAND_ENV_KEYS} of the source environment.
 */
export function nativeAuthoredCommandEnvironment(
  explicit?: Readonly<Record<string, string | undefined>>
): Readonly<
  Record<
    NativeAuthoredCommandEnvKey | "HACK_RUNTIME_BACKEND",
    string | undefined
  >
> {
  const source = explicit ?? process.env;
  const selected = Object.fromEntries(
    NATIVE_AUTHORED_COMMAND_ENV_KEYS.map((key) => [key, source[key]])
  ) as Record<NativeAuthoredCommandEnvKey, string | undefined>;
  return {
    ...selected,
    HACK_RUNTIME_BACKEND: explicit
      ? source.HACK_RUNTIME_BACKEND
      : activeRuntimeEngine().engine,
  };
}

/**
 * Explicit native dispatch after exact authored-family and adoption selection.
 * Compose and omitted selections retain their existing owner. Foreground up delegates
 * to the tagged lifetime owner; ordinary down uses its authenticated stop. Foreground
 * restart sequences that same stop before a fresh foreground up with the given
 * selection. Ps and finite service logs observe its saved run; finite exec and
 * one-off run send one command through its live owner (a completed exec may
 * resolve its run's recorded env selection again, for an advisory value-free
 * stale-env warning only);
 * explicit down --recover uses the stored cleanup owner without input acquisition.
 * Unsupported requests never start input acquisition or runtime work.
 */
export async function tryNativeAuthoredCommand(
  opts: Seams & {
    readonly options: NativeComposeCommandOptions;
    readonly selected: NativeComposeSelection;
    readonly env?: Readonly<Record<string, string | undefined>>;
  }
): Promise<number | null> {
  const env = nativeAuthoredCommandEnvironment(opts.env);
  if (env.HACK_RUNTIME_BACKEND !== "native") {
    return null;
  }
  const options = captureCommandOptions(opts.options);
  if (options.operation === "up") {
    // HACK-2909, HACK-3012: from here on, a detached owner's closed refusal
    // is what the foreground prints, whatever the failed start left behind
    // (see `nativeAuthoredStartFailureExit`). Restart waits for a typed
    // failure from the new start before enabling the same report.
    nativeDetachedUpPrestart(true);
  }
  const mode = commandMode(options, process.platform);
  if (options.json && (mode === "stop" || mode === "recovery")) {
    // Stdout carries one JSON value: the notes of a stop go to stderr.
    setLoggerBackendOverride({ backend: "console" });
  }
  if (mode === "start" || mode === "restart") {
    // Refuse a partial HTTPS selection before any input or runtime work.
    nativeHttpsPort(env);
  }
  let runtime: ReturnType<typeof resolveNativeRuntimeSelection>;
  try {
    runtime = resolveNativeRuntimeSelection(env);
  } catch {
    throw new CliUsageError(nativeRuntimeUnavailableMessage());
  }
  if (!runtime) {
    return unsupported();
  }
  if (mode === "restart" && !isNativeDetachedOwnerProcess()) {
    const projectRoot = await realpath(opts.selected.projectRoot);
    const scope = {
      projectRoot,
      projectDir: join(projectRoot, ".hack"),
      nativeHome: runtime.home,
      branch: options.instance ?? null,
      authored: true,
    };
    // The launcher owns setup consent, including when there is no home yet.
    // Check before stopping a running project or spawning an owner that
    // cannot prompt. The owner still needs fresh admission to start.
    const setup = await (opts.setup ?? requireNativeSetup)({
      action: "restart",
      runtime,
      cwd: options.cwd,
      json: options.json === true,
    });
    if (setup !== 0) {
      return setup;
    }
    // `--json` restarts detached, as for an image project: the launcher
    // reports the result as one JSON value (HACK-2927).
    if (
      options.json ||
      (await loadNativeAuthoredProjectRun(scope))?.record.detached
    ) {
      // The detached owner's output is not shown: refuse the cap here.
      await assertNativeAuthoredStartTimeoutWithinCap({ projectRoot, env });
      return await startNativeDetachedUp({
        action: "restart",
        cwd: options.cwd,
        args: nativeDetachedOwnerArgs({
          action: "restart",
          options: {
            ...(selectedRegistration.getStore() && options.project !== undefined
              ? { project: options.project }
              : { path: projectRoot }),
            branch: options.instance,
            profile: options.profiles?.join(","),
            env: options.overlay,
          },
        }),
        json: options.json === true,
        diagnosticScope: scope,
      });
    }
  }
  return await RUNNERS[mode]({
    options,
    projectRoot: opts.selected.projectRoot,
    runtime,
    env,
    seams: opts,
  });
}

/**
 * Exec and one-off run share the closed argument domain: one
 * service, a literal argv, an optional absolute workdir, no
 * profile/env/service-list/JSON/detach/log options.
 */
function assertCommandOptions(
  options: NativeComposeCommandOptions,
  operation: "exec" | "run",
  platform: NodeJS.Platform
): void {
  if (
    platform !== "darwin" ||
    options.operation !== operation ||
    !nativeAuthoredExecOptions(
      options.service,
      options.command,
      options.workdir
    ) ||
    options.json ||
    options.follow !== undefined ||
    options.tail !== undefined ||
    options.logFormat !== undefined ||
    options.recover ||
    options.detach ||
    options.unsupportedOptions ||
    options.services !== undefined ||
    options.profiles !== undefined ||
    options.overlay !== undefined
  ) {
    refuseForm(options, platform);
  }
}
type CommandContract = {
  readonly unconfirmed: string;
  /** Closed refusals when no Ready generation is saved; nothing was sent. */
  readonly notStarted: string;
  readonly pending: string;
};
const COMMAND_CONTRACTS: Readonly<Record<"exec" | "run", CommandContract>> = {
  exec: {
    unconfirmed:
      "Native authored exec completion is unconfirmed; command effects may have occurred. Values omitted. No request was replayed.",
    notStarted:
      "Native project has not been started; nothing was executed. Start it with `hack up`, then run this command again.",
    pending:
      "Native project startup is pending and has not reached Ready; nothing was executed. Check `hack ps` before retrying.",
  },
  run: {
    unconfirmed:
      "Native authored run completion is unconfirmed; command effects may have occurred and its one-off container may remain until down. Values omitted. No request was replayed.",
    notStarted:
      "Native project has not been started; nothing was run. Start it with `hack up`, then run this command again.",
    pending:
      "Native project startup is pending and has not reached Ready; nothing was run. Check `hack ps` before retrying.",
  },
};
/**
 * The closed CLI refusal for a failed exec or one-off run. A selection with no
 * saved Ready generation never sent a request, so it reports not started (or a
 * pending startup) instead of an unknown command outcome (HACK-1312). An exec
 * whose lease wait expired before anything ran says so, names the holder and
 * gives a retry step (HACK-2739). Every other failure keeps the
 * unconfirmed-completion contract.
 */
export function nativeAuthoredCommandFailure(input: {
  readonly error: unknown;
  readonly operation: "exec" | "run";
}): HackCliError {
  const contract = COMMAND_CONTRACTS[input.operation];
  if (input.error instanceof NativeAuthoredProjectNotStartedError) {
    const pending = input.error.pending;
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message: pending ? contract.pending : contract.notStarted,
      detail: { status: pending ? "pending" : "not_started" },
    });
  }
  if (input.error instanceof NativeAuthoredExecSelectionUnknownError) {
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message: input.error.message,
      detail: { status: "not_run" },
    });
  }
  if (
    isNativeCommandNotRun(input.error) &&
    input.error instanceof NativeRuntimeRequestError
  ) {
    // The wire code and cause as they arrived: the requester's raw
    // `provider_busy`, or `native_graph_foreground` caused by the owner's
    // `graph_authored_exec_lease_busy`.
    return new HackCliError({
      code: "E_LIFECYCLE_FAILED",
      message: input.error.message,
      detail: {
        status: "not_run",
        nativeCode: input.error.nativeCode,
        ...(input.error.nativeCauseCode
          ? { nativeCauseCode: input.error.nativeCauseCode }
          : {}),
      },
    });
  }
  return new HackCliError({
    code: "E_LIFECYCLE_FAILED",
    message: contract.unconfirmed,
  });
}
/**
 * Write one captured stream of an authored exec or one-off run to this
 * process's stdout or stderr (HACK-2744). `Bun.write` with an empty payload
 * truncates a regular-file destination to zero bytes, even one opened for
 * append: with `>> log 2>&1`, a command with no stderr erased the whole file,
 * its earlier content and the command's stdout included, and with `>> log`
 * a command with no stdout erased the log. An empty stream therefore writes
 * nothing; a non-empty one is written at the stream's current position, so
 * append and truncate redirects behave as they do for any other command.
 */
export async function writeNativeCommandStream(
  destination: typeof Bun.stdout,
  bytes: Uint8Array
): Promise<void> {
  if (bytes.byteLength === 0) {
    return;
  }
  await Bun.write(destination, bytes);
}
type CommandCompletion = {
  readonly exitCode: number;
  readonly stdout: Uint8Array;
  readonly stderr: Uint8Array;
  readonly truncated: boolean;
  /** Bytes of each stream past the 1 MiB cap; absent from an owner that predates them. */
  readonly dropped?: { readonly stdout: number; readonly stderr: number };
};
/** One owner-mediated command whose validated completion is written in order; cancellation stops further writes. */
async function runAuthoredCommand(input: {
  readonly options: NativeComposeCommandOptions;
  readonly projectRoot: string;
  readonly runtime: NonNullable<
    ReturnType<typeof resolveNativeRuntimeSelection>
  >;
  readonly perform: (request: {
    readonly runtime: Runtime;
    readonly scope: NativeAuthoredProjectRunScope;
    readonly service: string;
    readonly command: readonly string[];
    readonly workdir?: string;
    readonly signal: AbortSignal;
  }) => Promise<CommandCompletion>;
  readonly operation: "exec" | "run";
  /**
   * Advisory step after a validated completion and before any output. It
   * receives the command's cancellation signal and must settle promptly once
   * that signal aborts.
   */
  readonly beforeOutput?: (signal: AbortSignal) => Promise<void>;
}): Promise<number> {
  const controller = new AbortController();
  const cancel = () => controller.abort();
  process.on("SIGINT", cancel);
  process.on("SIGTERM", cancel);
  try {
    const root = await realpath(input.projectRoot);
    const result = await input.perform({
      runtime: input.runtime,
      scope: {
        projectRoot: root,
        projectDir: join(root, ".hack"),
        nativeHome: input.runtime.home,
        branch: input.options.instance ?? null,
      },
      service: input.options.service ?? "",
      command: input.options.command ?? [],
      workdir: input.options.workdir,
      signal: controller.signal,
    });
    if (controller.signal.aborted) {
      return 130;
    }
    await input.beforeOutput?.(controller.signal).catch(() => undefined);
    if (controller.signal.aborted) {
      return 130;
    }
    await writeNativeCommandStream(Bun.stdout, result.stdout);
    if (controller.signal.aborted) {
      return 130;
    }
    await writeNativeCommandStream(Bun.stderr, result.stderr);
    if (controller.signal.aborted) {
      return 130;
    }
    if (result.truncated) {
      process.stderr.write(
        nativeCommandTruncatedMessage({
          operation: input.operation,
          dropped: result.dropped,
        })
      );
    }
    return controller.signal.aborted ? 130 : result.exitCode;
  } catch (error: unknown) {
    if (controller.signal.aborted) {
      return 130;
    }
    throw nativeAuthoredCommandFailure({
      error,
      operation: input.operation,
    });
  } finally {
    process.off("SIGINT", cancel);
    process.off("SIGTERM", cancel);
  }
}
