import { createHash } from "node:crypto";
import { isAbsolute } from "node:path";
import {
  type ComposeEnvFingerprintRecord,
  withComposeServiceEnvFingerprints,
} from "../lib/compose-env-fingerprint.ts";
import { deepFreeze } from "../lib/guards.ts";
import {
  NativeAuthoredImageError,
  type NativeAuthoredImagePins,
  type NativeAuthoredImageRefusal,
  nativeAuthoredImagePinsHash,
  nativeAuthoredImageReferences,
} from "../lib/native-authored-image-references.ts";
import {
  type NativeStartRefusal,
  nativeAuthoredOpenHostname,
  nativeAuthoredRoute,
  nativeStartRefusals,
} from "../lib/native-authored-start-admission.ts";
import { assertCompiledNativeStartTimeout } from "../lib/native-authored-start-timeout.ts";
import { NativeComposeHostHookError } from "../lib/native-compose-host-contract.ts";
import {
  NATIVE_CONFIG_COMPILER_MAX_TIMEOUT_MS,
  NativeConfigCompilerError,
  nativeConfigCompilerTimeoutWithin,
} from "../lib/native-config-compiler.ts";
import { renderNativeEnvironmentNameError } from "../lib/native-environment-name-error.ts";
import { acquireNativeExecutionInputs } from "../lib/native-execution-inputs.ts";
import {
  assertNativeFiniteHookBindings,
  type NativeFiniteHooks,
  type NativeHookPhase,
  type NativeHookResult,
  selectNativeFiniteHooks,
} from "../lib/native-host-hook-runner.ts";
import {
  assertNativeHostLifecycleBindings,
  type NativeHostLifecycle,
  selectNativeHostLifecycle,
} from "../lib/native-host-lifecycle-contract.ts";
import {
  isNativeAdmissionRefusal,
  type NativeAdmissionRefusal,
} from "./native-admission-refusal.ts";
import {
  type NativeAuthoredReceipt,
  type NativeAuthoredReview,
  parseNativeAuthoredReview,
  parseNativeAuthoredSnapshot,
} from "./native-authored-graph-protocol.ts";
import type { NativeAuthoredHookOwner } from "./native-authored-hook-journal.ts";
import {
  hookPhaseRunner,
  hookSelection,
  type NativeAuthoredStartupAttempt,
  type NativeHookDiagnostic,
  publishAuthoredReady,
  requireHookSuccess,
} from "./native-authored-hook-lifecycle.ts";
import {
  createNativeAuthoredHostProcesses,
  type NativeAuthoredHostProcesses,
} from "./native-authored-host-processes.ts";
import {
  admitNativeAuthoredImages,
  nativeAuthoredPullingImageLine,
  nativeAuthoredResolvedImageLine,
  nativeAuthoredResolvingImagesLine,
  resolveNativeAuthoredImages,
} from "./native-authored-images.ts";
import type { NativeAuthoredLiveStop } from "./native-authored-live-stop.ts";
import {
  type NativeAuthoredPoolSettings,
  nativeAuthoredPlanMountsSource,
  nativeAuthoredPoolStartReport,
  startNativePoolForAuthoredStart,
} from "./native-authored-pool-start.ts";
import {
  captureNativeAuthoredProcessIncarnation,
  type NativeAuthoredProcessIncarnation,
} from "./native-authored-process-incarnation.ts";
import {
  loadNativeAuthoredProjectRun,
  type NativeAuthoredProjectAdmission,
  type NativeAuthoredProjectRunScope,
  type NativeAuthoredProjectRunSelection,
  type NativeAuthoredProjectSource,
  withNativeAuthoredProjectAdmission,
} from "./native-authored-project-run.ts";
import {
  boundedLeaseWait,
  createNativeAuthoredRouteHttps,
  type NativeAuthoredHttpsSelection,
  type NativeAuthoredRouteHttps,
  type NativeAuthoredRouteUnanswered,
  nativeAuthoredRouteUnanswered,
  nativeAuthoredRouteUnansweredText,
} from "./native-authored-route-https.ts";
import {
  type NativeAuthoredOwnerFailure,
  type NativeAuthoredStartCause,
  nativeAuthoredStartCause,
  nativeAuthoredStartCauseOf,
} from "./native-authored-start-cause.ts";
import {
  type NativeAuthoredStorageTool,
  nativeAuthoredStorageToolRequired,
  resolveNativeAuthoredStorageTool,
} from "./native-authored-storage-tool.ts";
import {
  type NativeConfigurationRefusal,
  readNativeConfigurationRefusals,
} from "./native-configuration-refusals.ts";
import { recoverNativeHttpsLease } from "./native-https-owner.ts";
import {
  NATIVE_GRAPH_OWNER_STOP_ALLOWANCE_MS,
  type NativeExitDiagnostic,
  serveNativeAuthoredProjectGraph,
} from "./native-project-process.ts";
import { recordNativeResourceOwner } from "./native-resource-runs.ts";
import {
  invokeNativeRuntime,
  isNativeRuntimeStopError,
  NATIVE_GRAPH_UNRESERVED,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
  nativeCodesReportRuntimeNotRunning,
} from "./native-runtime-client.ts";
import { refuseStoppedNativeRuntime } from "./native-runtime-preflight.ts";

const RUN = /^[a-f0-9]{32}$/;
const CODE = /^[a-z][a-z0-9_]{0,63}$/;
const PRIVATE_LIMIT = 256 * 1024;
/** Upper bound of the read-only runtime check before the startup intent. */
const RUNTIME_STATUS_TIMEOUT_MS = 5000;
type Inputs = Awaited<ReturnType<typeof acquireNativeExecutionInputs>>;
/**
 * `unreserved`: the native consumer settled after refusing before it reserved
 * any runtime journal or published a receipt, and the exact startup intent and
 * source were retired. Nothing is retained.
 */
type Outcome = "not-started" | "removed" | "retained" | "unreserved";
/** The compiled plan and the references a start resolved, for a named image. */
type StartImages = {
  readonly plan: unknown;
  readonly pins: NativeAuthoredImagePins | undefined;
};
const STAGES = [
  "selection",
  "admission",
  "retained-state",
  "route-lease",
  "inputs",
  "storage-tool",
  "source",
  "native-plan",
  "review",
  "runtime-start",
  "images",
  "source-freshness",
  "reservation",
  "runtime",
  "hook-up-before",
  "hook-up-after",
  "hook-down-before",
  "hook-down-after",
] as const;
type Stage = (typeof STAGES)[number];
const COMPILER_CODES = new Set([
  "E_COMPILER_BUDGET",
  "E_COMPILER_CANCELLED",
  "E_COMPILER_MISSING",
  "E_COMPILER_PATH",
  "E_COMPILER_RESPONSE",
  "E_COMPILER_TIMEOUT",
  "E_COMPILER_VERSION",
  "E_CONFIG_INPUT",
  "E_CONFIG_INVALID",
  "E_CONFIG_METADATA",
  "E_NATIVE_PROJECT_UNSUPPORTED",
]);

/** A budget of `ms` from now; it throws once it has run out. */
function budgetOf(ms: number): () => number {
  const deadline = performance.now() + ms;
  return () => {
    const left = Math.ceil(deadline - performance.now());
    if (left < 1) {
      throw new Error("Native settlement budget expired; values omitted.");
    }
    return left;
  };
}
function compilerDiagnostic(error: unknown): string | undefined {
  return error instanceof NativeConfigCompilerError ? error.code : undefined;
}

/**
 * The causes of a subset refusal as this error keeps them (HACK-2963): only
 * with `native_graph_subset`, and only the two fixed members of each entry.
 */
function subsetRefusalsOf(
  nativeCode: string | undefined,
  refusals: readonly NativeStartRefusal[] | undefined
): readonly NativeStartRefusal[] | undefined {
  if (
    nativeCode !== "native_graph_subset" ||
    refusals === undefined ||
    refusals.length === 0
  ) {
    return;
  }
  return refusals.map(({ setting, reason }) => ({ setting, reason }));
}

/** The extra line of a subset refusal that names what to change (HACK-2963). */
function subsetReasonText(
  refusals: readonly NativeStartRefusal[] | undefined
): string {
  if (refusals === undefined) {
    return "";
  }
  return `\nThis project will not start on the native engine yet: ${refusals.map((refusal) => refusal.reason).join("; and ")}. Run hack config validate to check it before hack up.`;
}

/**
 * The checked route of a start that waited for its answer in vain
 * (HACK-2946). A canceled start waited only until the cancel, so it blames no
 * route; anything that is not the closed shape is dropped.
 */
function routeUnansweredOf(
  canceled: boolean,
  value: unknown
): NativeAuthoredRouteUnanswered | undefined {
  return canceled ? undefined : nativeAuthoredRouteUnanswered(value);
}

/**
 * The cause the graph owner named for a failed start (HACK-3012), checked. A
 * canceled start was ended by its user, and a start whose route did not
 * answer is reported by this frontend, so neither repeats the owner.
 */
function ownerCauseOf(opts: {
  readonly canceled: boolean;
  readonly routeUnanswered: NativeAuthoredRouteUnanswered | undefined;
  readonly value: unknown;
}): NativeAuthoredStartCause | undefined {
  return opts.canceled || opts.routeUnanswered
    ? undefined
    : nativeAuthoredStartCauseOf(opts.value);
}

/** The extra line that names the route that did not answer and its port. */
function routeUnansweredLine(
  route: NativeAuthoredRouteUnanswered | undefined
): string {
  return route ? `\n${nativeAuthoredRouteUnansweredText(route)}` : "";
}

/**
 * The report of a native VM that could not be started (HACK-3007): kept only
 * for a start that started nothing at stage `runtime-start`, with the runtime's
 * admission refusal (HACK-3001) when it is a checked one.
 */
function runtimeStartReport(opts: {
  readonly stage: Stage;
  readonly outcome: Outcome;
  readonly runtimeStart?: string;
  readonly admission?: unknown;
}):
  | { readonly text: string; readonly admission?: NativeAdmissionRefusal }
  | undefined {
  if (
    opts.stage !== "runtime-start" ||
    opts.outcome !== "not-started" ||
    opts.runtimeStart === undefined
  ) {
    return;
  }
  return {
    text: opts.runtimeStart,
    ...(isNativeAdmissionRefusal(opts.admission)
      ? { admission: opts.admission }
      : {}),
  };
}

/**
 * The report of a start refused for an image reference (HACK-3008): kept only
 * for a genuine image refusal of a start that reserved nothing. It names each
 * service, its reference and the cause, then says what was left.
 */
function imageRefusalReport(opts: {
  readonly outcome: Outcome;
  readonly images?: unknown;
}):
  | {
      readonly text: string;
      readonly refusals: readonly NativeAuthoredImageRefusal[];
      readonly unsupported: boolean;
    }
  | undefined {
  const images = opts.images;
  if (
    !(images instanceof NativeAuthoredImageError) ||
    opts.outcome !== "not-started"
  ) {
    return;
  }
  return {
    text: `${images.message}\n${
      images.unsupported
        ? "Nothing was started. Correct the project's configuration; hack config validate checks it before hack up."
        : "No service of this project was started and nothing is retained."
    }`,
    refusals: images.refusals,
    unsupported: images.unsupported,
  };
}

/** The fixed clause that says what a failed start left behind. */
function startOutcomeDetail(opts: {
  readonly stage: Stage;
  readonly outcome: Outcome;
  /** The start tried to boot the native VM and could not (HACK-3007). */
  readonly runtimeStart: boolean;
  /** An image reference was refused or could not be resolved (HACK-3008). */
  readonly images: boolean;
}): string {
  // HACK-2715 review round 4: a start refused because an earlier run is still
  // retained (for example after its pool stopped under it and its owner ended
  // as a crash would) names the command that clears it.
  if (opts.stage === "retained-state" && opts.outcome === "retained") {
    return "an earlier run of this project is retained; run hack down in this project first, then start again";
  }
  // HACK-2908: an earlier run's HTTPS lease is still recorded and its
  // release was refused again; nothing of this start exists yet.
  if (opts.stage === "route-lease") {
    return "the native HTTPS lease of an earlier run of this project could not be released, so nothing was started; make sure the native runtime is running, then start again";
  }
  if (opts.runtimeStart) {
    return "the native runtime could not be started, so no native consumer was started";
  }
  if (opts.images) {
    return "an image of the project could not be resolved, so no native consumer was started";
  }
  return {
    "not-started": "no native consumer was started",
    removed: "exact native cleanup was confirmed",
    unreserved:
      "native runtime state was never reserved; the startup intent was retired and nothing is retained",
    retained:
      "startup evidence is retained; inspect owned state before retrying",
  }[opts.outcome];
}

/** Fixed diagnostics only; neither values nor arbitrary child/callback errors escape. */
export class NativeAuthoredProjectStartError extends Error {
  readonly outcome: Outcome;
  readonly canceled: boolean;
  readonly nativeCode?: string;
  /**
   * Bounded cause allowed with `nativeCode`, for example `runtime_not_running`
   * wrapped by authored foreground control in `native_graph_foreground`.
   */
  readonly nativeCauseCode?: string;
  readonly stage: Stage;
  readonly compilerCode?: string;
  readonly nativeConfigurationRefusals?: readonly NativeConfigurationRefusal[];
  /** Set when the project configuration set a non-portable variable name (HACK-2219). */
  readonly environmentName?: {
    readonly code: "E_CONFIG_INVALID";
    readonly reason: "environment_name_not_portable";
  };
  /**
   * Why the native engine refuses this project (HACK-2963), when this
   * frontend could name it. Set only with `native_graph_subset` and never
   * empty; `hack up --json` reports it in `error.detail`.
   */
  readonly subsetRefusals?: readonly NativeStartRefusal[];
  /**
   * The published route that did not answer before the project could be
   * reported ready (HACK-2946): the route, the service's port and what the
   * last request showed. Absent for a start the user canceled. `hack up
   * --json` reports it as `error.detail.route`.
   */
  readonly routeUnanswered?: NativeAuthoredRouteUnanswered;
  /**
   * What to tell the user when the native VM could not be started for this
   * start (HACK-3007): a closed sentence with the runtime's own code and the
   * next command. Set only for stage `runtime-start` of a start that started
   * nothing; `hack up` prints it in place of the generic message.
   */
  readonly runtimeStart?: string;
  /**
   * Why the runtime refused to boot the VM for this start (HACK-3001), as
   * closed kinds and numbers; only beside {@link runtimeStart}. `hack up
   * --json` carries it as `error.detail.admission`.
   */
  readonly admission?: NativeAdmissionRefusal;
  /**
   * What to tell the user when an image reference of the project was refused
   * or could not be resolved (HACK-3008): one line per reference with its
   * services and the cause, then what was left. Set only for a start that
   * reserved nothing; `hack up` prints it in place of the generic message.
   */
  readonly imageReport?: string;
  /** The refused references behind {@link imageReport}; `error.detail.images`. */
  readonly imageRefusals?: readonly NativeAuthoredImageRefusal[];
  /** The reference form is refused, so the configuration must change. */
  readonly imageUnsupported?: boolean;
  /**
   * What the run's graph owner said when it ended the start (HACK-3012): its
   * code, the service it named and one line with the cause and, when this
   * frontend knows one, what to do. Absent when the owner named no cause, for
   * a canceled start and beside {@link routeUnanswered}, which is the
   * frontend's own account of the same failure. `hack up` prints the line
   * after the outcome and `hack up --json` reports it as `error.detail.cause`.
   */
  readonly ownerCause?: NativeAuthoredStartCause;

  constructor(opts: {
    readonly outcome: Outcome;
    readonly canceled: boolean;
    readonly nativeCode?: string;
    readonly nativeCauseCode?: string;
    readonly stage?: Stage;
    readonly compilerCode?: string;
    readonly configurationRefusals?: unknown;
    /** Only a genuine NativeEnvironmentNameError is used, by its construction-time sentence. */
    readonly environmentName?: unknown;
    /**
     * Why the native engine refuses this project (HACK-2963), as this
     * frontend worked it out from the plan before asking the runtime. Fixed
     * sentences only; used with `native_graph_subset` and nothing else.
     */
    readonly subsetRefusals?: readonly NativeStartRefusal[];
    /**
     * The route whose answer the start waited for in vain (HACK-2946), as the
     * lease module reported it. Checked again here; anything else is ignored.
     */
    readonly routeUnanswered?: unknown;
    /** The closed report of a native VM that could not be started (HACK-3007). */
    readonly runtimeStart?: string;
    /** Only a checked admission refusal is kept, and only with `runtimeStart`. */
    readonly admission?: unknown;
    /** Only a genuine image refusal is used, by its own closed sentences. */
    readonly images?: unknown;
    /**
     * The cause the graph owner named (HACK-3012), as
     * `nativeAuthoredStartCause` rendered it. Checked again here; anything
     * that is not the closed shape is ignored.
     */
    readonly ownerCause?: unknown;
  }) {
    const environmentName = renderNativeEnvironmentNameError(
      opts.environmentName
    );
    let nativeCode: string | undefined = environmentName
      ? "environment_name_not_portable"
      : undefined;
    if (
      nativeCode === undefined &&
      opts.nativeCode !== undefined &&
      CODE.test(opts.nativeCode)
    ) {
      nativeCode = opts.nativeCode;
    }
    const stage = STAGES.includes(opts.stage ?? "selection")
      ? (opts.stage ?? "selection")
      : "selection";
    const compilerCode =
      opts.compilerCode && COMPILER_CODES.has(opts.compilerCode)
        ? opts.compilerCode
        : undefined;
    // HACK-3007: the start tried to boot the native VM and could not.
    const vmStart = runtimeStartReport({ ...opts, stage });
    // HACK-3008: an image reference was refused or could not be resolved.
    const images = imageRefusalReport(opts);
    const detail = startOutcomeDetail({
      stage,
      outcome: opts.outcome,
      runtimeStart: vmStart !== undefined,
      images: images !== undefined,
    });
    const configuration = readNativeConfigurationRefusals(
      opts.configurationRefusals
    );
    const findings = configuration
      ?.map(
        (item) =>
          `${item.service ? `Service ${item.service}, ` : ""}${item.field}: ${item.message} ${item.fix}`
      )
      .join("\n");
    const subsetRefusals = subsetRefusalsOf(nativeCode, opts.subsetRefusals);
    const reasons = subsetReasonText(subsetRefusals);
    const routeUnanswered = routeUnansweredOf(
      opts.canceled,
      opts.routeUnanswered
    );
    const route = routeUnansweredLine(routeUnanswered);
    const ownerCause = ownerCauseOf({
      canceled: opts.canceled,
      routeUnanswered,
      value: opts.ownerCause,
    });
    super(
      `Native authored startup failed${nativeCode ? ` (${nativeCode})` : ""}; stage ${stage}${compilerCode ? ` (${compilerCode})` : ""}; ${detail}. Values omitted.${reasons}${route}${ownerCause ? `\n${ownerCause.reason}` : ""}${findings ? `\n${findings}` : ""}${environmentName ? `\n${environmentName}` : ""}`
    );
    if (ownerCause) {
      this.ownerCause = ownerCause;
    }
    this.routeUnanswered = routeUnanswered;
    this.runtimeStart = vmStart?.text;
    this.admission = vmStart?.admission;
    if (images) {
      this.imageReport = images.text;
      this.imageRefusals = images.refusals;
      this.imageUnsupported = images.unsupported;
    }
    if (environmentName) {
      this.environmentName = {
        code: "E_CONFIG_INVALID",
        reason: "environment_name_not_portable",
      };
    }
    this.outcome = opts.outcome;
    this.canceled = opts.canceled;
    this.nativeCode = nativeCode;
    this.nativeCauseCode =
      nativeCode && opts.nativeCauseCode && CODE.test(opts.nativeCauseCode)
        ? opts.nativeCauseCode
        : undefined;
    this.stage = stage;
    this.compilerCode = compilerCode;
    this.nativeConfigurationRefusals = configuration;
    if (subsetRefusals) {
      this.subsetRefusals = subsetRefusals;
    }
  }
}

/**
 * The line `hack up` writes when the shared HTTPS owner ended under its ready
 * run and the run was stopped for it (HACK-2972). The run is removed, so the
 * next `hack up` starts it again, with a new shared owner.
 */
export const NATIVE_AUTHORED_HTTPS_OWNER_ENDED =
  "The shared HTTPS owner of this native run ended (it was killed or it crashed), so the project's address stopped answering; the project was stopped and its data is retained. Run hack up to start it again.";

/**
 * A ready run this frontend stopped because the shared HTTPS owner ended under
 * it, with the run's removal confirmed (HACK-2972). It is not a failed startup:
 * its message is the one line the command line prints,
 * {@link NATIVE_AUTHORED_HTTPS_OWNER_ENDED}, and it carries no native code.
 */
export class NativeAuthoredHttpsOwnerEndedError extends NativeAuthoredProjectStartError {
  constructor() {
    super({ outcome: "removed", canceled: false, stage: "runtime" });
    this.message = NATIVE_AUTHORED_HTTPS_OWNER_ENDED;
  }
}

/**
 * How an ended start reports the loss of the shared HTTPS owner (HACK-2972).
 * Only a run that had reported ready and is confirmed removed gets the
 * one-line report: "the project was stopped" must be proven. Before ready it
 * is still a startup that did not complete, and a run whose removal is not
 * confirmed keeps the ordinary report, which says what is retained. A start
 * the user canceled keeps the canceled report.
 */
export function nativeAuthoredHttpsOwnerEndedReport(opts: {
  /** The shared owner exited under the run and this frontend stopped the run for it. */
  readonly httpsOwnerExited: boolean;
  /** The run had reported ready. */
  readonly ready: boolean;
  readonly outcome: Outcome;
  readonly canceled: boolean;
}): NativeAuthoredHttpsOwnerEndedError | undefined {
  return opts.httpsOwnerExited &&
    opts.ready &&
    opts.outcome === "removed" &&
    !opts.canceled
    ? new NativeAuthoredHttpsOwnerEndedError()
    : undefined;
}

/** The shared HTTPS owner exited under the run, and this frontend stopped the run. */
class HttpsOwnerExited extends Error {
  constructor() {
    super(
      "Native HTTPS owner exited under the run; the project was stopped. Values omitted."
    );
  }
}

/**
 * The failure of a run whose shared HTTPS owner exited under it (HACK-2972).
 * The abort in `onLost` forces the graph owner down, so what the serve
 * reported on its way out is this frontend's own stop and the cause is the
 * lost HTTPS owner. A pool boot that ended takes the shared owner with it;
 * a failure reported for that keeps its own report.
 */
function httpsOwnerExitedFailure(
  failure: unknown,
  poolEnded: boolean
): unknown {
  return failure !== undefined && poolEnded ? failure : new HttpsOwnerExited();
}

/**
 * The line `hack up` writes when its run failed after the project was
 * reported ready and the run's removal is confirmed (HACK-2978). A native code
 * the runtime reported follows it as "Reported cause: <code>."
 */
export const NATIVE_AUTHORED_ENDED_AFTER_READY =
  "This native project had started and was ready, then its run ended with a failure; the project was stopped and its data is retained. Run hack up to start it again.";

/**
 * The same report when the run's removal is not confirmed (HACK-2978): the
 * run's records stay for `hack down`, as after a lost graph owner.
 */
export const NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT =
  "This native project had started and was ready, then its run ended with a failure and its removal could not be confirmed; this owner exits and keeps the run and its data for hack down in this project.";

/**
 * A run that failed after this frontend reported the project ready
 * (HACK-2978). It is not a failed startup, so its message is the one line the
 * command line prints: what happened to the run, then the native code the
 * runtime reported, when it reported one. The code passed the base class's
 * closed-code check; no other text is added.
 */
export class NativeAuthoredEndedAfterReadyError extends NativeAuthoredProjectStartError {
  constructor(opts: {
    readonly outcome: "removed" | "retained";
    readonly canceled: boolean;
    readonly nativeCode?: string;
    readonly nativeCauseCode?: string;
  }) {
    super({ ...opts, stage: "runtime" });
    const line =
      opts.outcome === "removed"
        ? NATIVE_AUTHORED_ENDED_AFTER_READY
        : NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT;
    const cause = this.nativeCauseCode ? ` (${this.nativeCauseCode})` : "";
    this.message = this.nativeCode
      ? `${line} Reported cause: ${this.nativeCode}${cause}.`
      : line;
  }
}

/**
 * How a start that ended after its project was reported ready is reported
 * (HACK-2978), or undefined to keep `report`, the ordinary report of the
 * failure. `ready` means the caller was told the project is ready, not only
 * that the ready record exists: until then a detached launcher still waits for
 * a startup failure. The one line replaces only the generic report: stage
 * `runtime`, an outcome the line can describe (the run is confirmed removed,
 * or it is retained) and nothing more specific to say. A failure in a hook
 * stage keeps its stage, so the report still names the hook phase that failed;
 * a `down.before` or `down.after` hook runs after ready by definition. A
 * report that carries a compiler code, an environment name, configuration
 * findings or subset reasons keeps them, and a stopped runtime keeps the
 * command line's own report. A canceled start keeps its flag, so the command
 * line still prints its canceled note when it has one.
 */
export function nativeAuthoredEndedAfterReadyReport(opts: {
  /** The caller was told the project is ready. */
  readonly ready: boolean;
  /** The ordinary report of the failure. */
  readonly report: NativeAuthoredProjectStartError;
}): NativeAuthoredEndedAfterReadyError | undefined {
  const { report } = opts;
  const { outcome } = report;
  if (
    !opts.ready ||
    report.stage !== "runtime" ||
    (outcome !== "removed" && outcome !== "retained") ||
    report.compilerCode !== undefined ||
    report.environmentName !== undefined ||
    report.nativeConfigurationRefusals !== undefined ||
    report.subsetRefusals !== undefined ||
    nativeCodesReportRuntimeNotRunning(report)
  ) {
    return;
  }
  return new NativeAuthoredEndedAfterReadyError({
    outcome,
    canceled: report.canceled,
    nativeCode: report.nativeCode,
    nativeCauseCode: report.nativeCauseCode,
  });
}

type Options = {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeAuthoredProjectRunScope;
  readonly run: string;
  readonly profiles?: readonly string[];
  readonly overlay?: string | null;
  /**
   * Selected native HTTPS frontend port for the generated runtime host metadata
   * URLs; omitted, null or 443 keeps them portless, as for native image projects.
   */
  readonly httpsPort?: number | null;
  readonly startupTimeoutMs: number;
  /**
   * The project `native.startTimeoutSeconds` the budget was chosen from (null
   * when unset); the compiled input must carry the same value. Undefined when
   * the host variable chose the budget (HACK-2854).
   */
  readonly expectedStartTimeoutSeconds?: number | null;
  readonly signal?: AbortSignal;
  readonly forceSignal?: AbortSignal;
  /** Observation after publication; the immutable selection grants no runtime authority. */
  readonly onReady?: (
    selection: NativeAuthoredProjectRunSelection,
    identity: {
      readonly projectName: string;
      /**
       * The host `hack open` gives for the project's served route (HACK-3048):
       * the OAuth alias host when `oauth.enabled` derives one, the project
       * host otherwise. Absent when the project has no served route.
       */
      readonly openHostname?: string;
    }
  ) => undefined;
  readonly onExitDiagnostic?: (diagnostic: NativeExitDiagnostic) => void;
  readonly onHookDiagnostic?: (event: NativeHookDiagnostic) => void;
  /**
   * Advisory stale-env bookkeeping (HACK-1140): value-free digests of the
   * managed selection delivered to every selected workload, observed
   * synchronously before the graph starts. Grants no authority; a failing
   * observer never fails startup.
   */
  readonly onEnvironmentSelected?: (
    fingerprint: ComposeEnvFingerprintRecord
  ) => undefined;
  /**
   * How a live-stop owner ends once its pool boot ended under its ready run
   * (HACK-2715 review round 2): as a crash would, keeping its admission lock
   * and every record for the dead-owner recovery. The CLI passes
   * {@link exitNativeAuthoredPoolEnded}; tests observe it. It never returns
   * normally. Without it the start goes on to its retirement, which refuses
   * with "retained": nothing in this module ends the process on its own
   * account, so a caller that forgets the hook is refused, not ended.
   */
  readonly exitOnPoolEnd?: () => Promise<never>;
  /**
   * How a live-stop owner, or a hook owner (HACK-2947), ends once its ready
   * run's graph owner ended without stopping the run (killed or crashed; seen
   * on a real VM for HACK-2908): as a crash would, for the same reason as
   * `exitOnPoolEnd`. Returning would release the admission lock and leave the
   * ready and start records, and the live-stop record or the hook journal,
   * where the dead-owner recovery cannot select them, with the run still up.
   * The CLI passes {@link exitNativeAuthoredOwnerLost}; tests observe it. It
   * never returns normally. Without it the start refuses with "retained" as it
   * did before: nothing in this module ends the process on its own account
   * here.
   *
   * It applies when the owner's process has settled and a fresh, authenticated
   * inspection answered that the run is not removed. An inspection that
   * refuses (no journal, a foreign receipt) proves nothing about the run and
   * keeps the "retained" refusal.
   */
  readonly exitOnOwnerLost?: () => Promise<never>;
  /**
   * The native HTTPS frontend this machine selected (HACK-2908). With it, a
   * project whose one route has the served shape asks the runtime's owner to
   * publish that route, and this frontend takes the shared HTTPS lease for
   * it. Without it, a routed project is refused by the runtime as before.
   */
  readonly https?: NativeAuthoredHttpsSelection;
  /**
   * How this start boots the native VM when it is not running (HACK-3007):
   * the machine's choices for a VM created for it, and where its progress
   * goes. Without `settings` the start creates no VM: a home that has none
   * refuses at stage `runtime-start`, so a VM never gets unrestricted
   * outbound access because the machine's choices were not looked up. An
   * existing VM is started as its record describes either way.
   */
  readonly pool?: {
    readonly settings?: NativeAuthoredPoolSettings;
    /** Called before the first request that can change the runtime. */
    readonly starting?: (created: boolean) => void;
    readonly started?: () => void;
    /** Where the one-line notice goes; stderr by default. */
    readonly notice?: (line: string) => void;
    readonly onLeaseWait?: (holder: string) => void;
    /** Test seam for the runtime requests; production passes none. */
    readonly invoke?: typeof invokeNativeRuntime;
  };
  /**
   * Where the progress of resolving the project's image references goes
   * (HACK-3008). A project whose images are all content IDs resolves nothing.
   */
  readonly images?: {
    /** Called before the first request that can download an image. */
    readonly starting?: () => void;
    /** Called once every reference is resolved. */
    readonly resolved?: () => void;
    /** One line per resolved reference; stderr by default. */
    readonly notice?: (line: string) => void;
    /** A wait on another start's download of the same image began or ended. */
    readonly onWait?: (reference: string | null) => void;
    /** Source of image policy settings; the process environment by default. */
    readonly env?: Readonly<Record<string, string | undefined>>;
    /** `up --refresh-images` or `up --offline`; neither by default. */
    readonly tagMode?: "refresh" | "offline";
    /** Test seam for the runtime requests; production passes none. */
    readonly invoke?: typeof invokeNativeRuntime;
  };
  /** Test seams for the shared HTTPS owner; production passes none. */
  readonly routeHttps?: Pick<
    Parameters<typeof createNativeAuthoredRouteHttps>[0],
    "acquireLease" | "recoverLease" | "sleep" | "now"
  >;
};

/**
 * What the graph source says about the project's route: the owner publishes
 * it only when the machine selected native HTTPS, the project has no host
 * processes or host bindings (their source cannot carry it yet), and the
 * route has the served shape. A project with lifecycle hooks only publishes
 * its route like one without (HACK-2947): its preflight source and its
 * execution source both carry these fields, so both review the same plan.
 * The machine's routing domain travels with it, so the runtime's own review
 * resolves the hostname this frontend resolved.
 */
function routeSource(
  inputs: Inputs,
  options: Options,
  hostProcesses: boolean
): { readonly publishRoute?: true; readonly globalDomain?: string } {
  if (
    hostProcesses ||
    options.https === undefined ||
    nativeAuthoredRoute({
      plan: inputs.result.plan,
      resolution: inputs.result.routing_resolution,
      instance: options.scope.branch,
    }) === undefined
  ) {
    return {};
  }
  return {
    publishRoute: true,
    ...(inputs.globalDomain === undefined
      ? {}
      : { globalDomain: inputs.globalDomain }),
  };
}

/**
 * HACK-3007: boots the native VM for this start when it is not running, once
 * the static review has passed and before any hook, host process or startup
 * intent. The VM's start has its own bound (the runtime request's), so it
 * does not count against the project's start deadline: `pause` stops that
 * clock before the first request that can change the runtime, and `resume`
 * restarts it once the VM is up. A failed start leaves the clock stopped; the
 * start then fails in the stage `pause` set.
 *
 * Returns whether the runtime is proven running at this moment (this check
 * read it running, or started it). A cancel or an expired deadline during the
 * check ends the start here, before any hook or host process.
 */
async function startPoolForStart(ctx: {
  readonly options: Options;
  readonly inputs: Inputs;
  readonly hostProcesses: boolean;
  readonly signal: AbortSignal;
  readonly remaining: () => number;
  readonly pause: () => void;
  readonly resume: () => void;
}): Promise<boolean> {
  const pool = ctx.options.pool;
  const state = await startNativePoolForAuthoredStart({
    runtime: ctx.options.runtime,
    projectRoot: ctx.options.scope.projectRoot,
    needs: {
      source: nativeAuthoredPlanMountsSource(ctx.inputs.result.plan),
      route:
        routeSource(ctx.inputs, ctx.options, ctx.hostProcesses).publishRoute ===
        true,
    },
    settings: pool?.settings,
    signal: ctx.signal,
    statusTimeoutMs: ctx.remaining(),
    starting: (created) => {
      ctx.pause();
      pool?.starting?.(created);
    },
    started: pool?.started,
    notice: pool?.notice,
    onLeaseWait: pool?.onLeaseWait,
    invoke: pool?.invoke,
  });
  if (state === "started") {
    ctx.resume();
  }
  ctx.remaining();
  return state !== "unknown";
}

/**
 * The read-only check right before the startup intent is reserved: a stopped
 * runtime refuses here, so the failed start retains nothing and `ps` stays
 * `not_started`. Skipped when the runtime was proven running moments ago and
 * nothing of the project ran since (HACK-3007): the same request would only
 * repeat that answer.
 */
async function refuseStoppedRuntimeUnlessProven(
  proven: boolean,
  check: Parameters<typeof refuseStoppedNativeRuntime>[0]
): Promise<void> {
  if (!proven) {
    await refuseStoppedNativeRuntime(check);
  }
}

/**
 * HACK-3008: resolves the project's authored image references (a tag, a
 * registry host or a repository digest) to the content IDs the native consumer
 * runs, before the graph source is written and the runtime plans it.
 *
 * In order: the references are collected from the compiled plan; the runtime
 * checks each one's form (no VM, registry or credential access); the native VM
 * is started when it is not running, because it holds the images (HACK-3007's
 * start, moved ahead of the plan for such a project); each reference is then
 * resolved, pulling what the VM does not have. A reference that is refused or
 * cannot be resolved ends the start here, with nothing of the project started
 * and no startup intent.
 *
 * Nothing is resolved for a project the static review already refuses
 * (`refused`): the plan request that follows returns that refusal, and no VM
 * is started and no image pulled for it. A project whose images are all
 * content IDs returns nothing, and its start is what it was.
 *
 * The pulls have their own bound (the runtime request's), so, like the VM's
 * start, they do not count against the project's start deadline.
 *
 * Returns the pins for the graph source, and whether the runtime is proven
 * running (see {@link startPoolForStart}).
 */
async function resolveImagesForStart(ctx: {
  readonly options: Options;
  readonly inputs: Inputs;
  readonly hostProcesses: boolean;
  readonly refused: boolean;
  readonly signal: AbortSignal;
  readonly remaining: () => number;
  readonly stage: (stage: Stage) => void;
  readonly pauseClock: () => void;
  readonly resumeClock: () => void;
}): Promise<{
  readonly pins?: NativeAuthoredImagePins;
  readonly runtimeProven?: boolean;
}> {
  const found = nativeAuthoredImageReferences(ctx.inputs.result.plan);
  if (
    ctx.refused ||
    (found.references.size === 0 && found.refused.length === 0)
  ) {
    return {};
  }
  ctx.stage("images");
  if (found.refused.length > 0) {
    throw new NativeAuthoredImageError(found.refused, true);
  }
  const seams = ctx.options.images;
  const requests = {
    runtime: ctx.options.runtime,
    projectRoot: ctx.options.scope.projectRoot,
    references: found.references,
    signal: ctx.signal,
    env: seams?.env,
    tagMode: seams?.tagMode,
    invoke: seams?.invoke,
  };
  const canonical = await admitNativeAuthoredImages(requests);
  ctx.remaining();
  const runtimeProven = await startPoolForStart({
    options: ctx.options,
    inputs: ctx.inputs,
    hostProcesses: ctx.hostProcesses,
    signal: ctx.signal,
    remaining: ctx.remaining,
    pause: () => {
      ctx.stage("runtime-start");
      ctx.pauseClock();
    },
    resume: () => {
      ctx.stage("images");
      ctx.resumeClock();
    },
  });
  ctx.stage("images");
  ctx.pauseClock();
  seams?.starting?.();
  const notice =
    seams?.notice ?? ((line: string) => process.stderr.write(`${line}\n`));
  notice(nativeAuthoredResolvingImagesLine(found.references.size));
  const pins = await resolveNativeAuthoredImages({
    ...requests,
    canonical,
    onWait: seams?.onWait,
    onPulling: (reference) => notice(nativeAuthoredPullingImageLine(reference)),
    onResolved: (image) => notice(nativeAuthoredResolvedImageLine(image)),
  });
  seams?.resolved?.();
  ctx.resumeClock();
  ctx.remaining();
  return { pins, runtimeProven };
}

/** The line a start writes when it drops a recorded lease whose run left no journal. */
export const NATIVE_AUTHORED_LEASE_UNPROVABLE =
  "An earlier run of this project left a native HTTPS lease record that can no longer be settled: the runtime keeps no journal of that run any more, which it does only when no shared HTTPS lease for the run is outstanding. The record is dropped. Starting.";

/**
 * Whether the runtime keeps no journal of this run and no owner of it is
 * published (`native_graph_unreserved`, answered before any guest access).
 * Any other answer, a receipt included, is not this proof.
 */
async function runtimeForgotRun(
  runtime: NativeRuntimeSelection,
  run: string
): Promise<boolean> {
  try {
    await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["graph", "native", "inspect", "--run-id", run, "--json"],
      timeoutMs: 30_000,
    });
    return false;
  } catch (refusal) {
    return (
      refusal instanceof NativeRuntimeRequestError &&
      refusal.nativeCode === NATIVE_GRAPH_UNRESERVED
    );
  }
}

/**
 * HACK-2908: release every HTTPS lease an earlier owner of this project
 * instance left recorded (its release was refused, or it never finished). The
 * shared owner proves each run removed before it releases, and may archive the
 * shared owner of an earlier pool boot, as a recovery does. A lease that still
 * cannot be released refuses this start before anything of it exists; its
 * record stays, so the release is tried again.
 *
 * The runtime keeps the removed run's journal, the proof a release needs, for
 * as long as a shared HTTPS lease naming the run is unsettled
 * (`https_lease_hold` in the native history). So a journal the runtime no
 * longer keeps means no such lease is outstanding: the record is one whose
 * request the shared owner never admitted, or whose settlement was already
 * recorded. Nothing is left to release; the start says so, drops the record
 * and continues, rather than refuse for ever.
 */
export async function releasePendingRouteLeases(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly admission: Pick<NativeAuthoredProjectAdmission, "httpsLease">;
  readonly recover: typeof recoverNativeHttpsLease;
  /** Milliseconds left of the start's own budget; throws once it is spent. */
  readonly remaining: () => number;
  /** The start's own stop. */
  readonly signal?: AbortSignal;
  /** Test seam; production asks the runtime. */
  readonly forgotten?: (run: string) => Promise<boolean>;
}): Promise<void> {
  const forgotten =
    opts.forgotten ?? ((run: string) => runtimeForgotRun(opts.runtime, run));
  // Neither wait outlasts the start's budget or its stop; a spent budget
  // refuses the start at this stage with every record kept.
  // The budget is read before the work starts (HACK-2965): a spent budget
  // throws here, and must not leave started work whose failure nobody handles.
  const bounded = <T>(work: () => Promise<T>) => {
    const ms = opts.remaining();
    return boundedLeaseWait({ work: work(), ms, signal: opts.signal });
  };
  for (const { run, identity } of await opts.admission.httpsLease.pending()) {
    try {
      await bounded(() =>
        opts.recover({
          runtime: opts.runtime,
          identity,
          archivePreviousBoot: true,
          releasedIsFinal: true,
        })
      );
    } catch (refusal) {
      if (opts.signal?.aborted || !(await bounded(() => forgotten(run)))) {
        throw refusal;
      }
      process.stderr.write(`${NATIVE_AUTHORED_LEASE_UNPROVABLE}\n`);
    }
    await opts.admission.httpsLease.clear(run);
  }
}

/** The graph owner's exit codes that mean its pool boot ended under the run. */
const POOL_ENDED_CODES = new Set([
  "native_graph_pool_ended",
  "runtime_not_running",
  "native_graph_ended_boot_unsupported",
]);

/** The line a live-stop owner writes before it exits as a crash would. */
export const NATIVE_AUTHORED_POOL_ENDED_EXIT =
  "The native pool boot of this run ended under it (runtime down --force or a crash); its owner exits and keeps the run and its data for hack down in this project.";

/** The line an owner writes when it could not release its run's HTTPS lease. */
export const NATIVE_AUTHORED_LEASE_KEPT =
  "The native HTTPS lease of this run could not be released after the run was removed. The run is stopped and its lease is recorded; hack down in this project releases it, and so does the next hack up before it starts.";

/** The line a live-stop or hook owner writes when its graph owner ended without stopping the run. */
export const NATIVE_AUTHORED_OWNER_LOST_EXIT =
  "The graph owner of this native run ended without stopping it (it was killed or it crashed); this owner exits and keeps the run and its data for hack down in this project.";

/**
 * The command line's `exitOnOwnerLost`: say why, then end the process with no
 * unwinding. Never the library's default: a caller that does not ask for it
 * (every test that forgets to) gets the "retained" refusal instead of having
 * its own process ended.
 */
export function exitNativeAuthoredOwnerLost(): Promise<never> {
  process.stderr.write(`${NATIVE_AUTHORED_OWNER_LOST_EXIT}\n`);
  // No unwinding, as for an ended pool boot: the dead-owner recovery selects
  // the run by this owner's interrupted admission lock.
  return process.exit(1);
}

/**
 * The command line's `exitOnPoolEnd`: say why, then end the process with no
 * unwinding. Never the library's default (see `exitOnPoolEnd`).
 */
export function exitNativeAuthoredPoolEnded(): Promise<never> {
  process.stderr.write(`${NATIVE_AUTHORED_POOL_ENDED_EXIT}\n`);
  // No unwinding: the admission lock, the live-stop record and its settlement
  // proof stay exactly as the dead-owner recovery selects them after a crash.
  return process.exit(1);
}

type SelectedEnvironment = Readonly<
  Record<string, Readonly<Record<string, string>>>
>;

function observeSelectedEnvironment(
  opts: Options,
  selected: SelectedEnvironment
): void {
  if (!opts.onEnvironmentSelected) {
    return;
  }
  try {
    opts.onEnvironmentSelected(
      withComposeServiceEnvFingerprints({
        existing: undefined,
        services: Object.keys(selected),
        envByService: selected,
      })
    );
  } catch {
    // Advisory only; startup proceeds without a stale-env record.
  }
}

function observedReady(
  opts: Options,
  ready: NativeAuthoredProjectRunSelection,
  result: Inputs["result"]
): void {
  const projectName: unknown = result.plan.name;
  if (typeof projectName !== "string" || projectName.length === 0) {
    throw new Error(
      "Native admitted project name is unavailable; values omitted."
    );
  }
  const route = nativeAuthoredRoute({
    plan: result.plan,
    resolution: result.routing_resolution,
    instance: opts.scope.branch,
  });
  const openHostname =
    route === undefined ? undefined : nativeAuthoredOpenHostname(route, "auto");
  const observed: unknown = opts.onReady?.(ready, {
    projectName,
    ...(openHostname === undefined ? {} : { openHostname }),
  });
  if (observed !== undefined) {
    void Promise.resolve(observed).catch(() => undefined);
    throw new Error(
      "Native ready observation must be synchronous; values omitted."
    );
  }
}

/** Match Candidate::plan_with_branch after storage has admitted the canonical scope. */
function projectNamespace(scope: NativeAuthoredProjectRunScope): string {
  const digest = createHash("sha256");
  if (scope.branch !== null) {
    digest.update("hack-native-branch-namespace-v1\0");
  }
  digest.update(scope.projectRoot);
  if (scope.branch !== null) {
    digest.update("\0").update(scope.branch);
  }
  return digest.digest("hex");
}

function matchingReview(
  value: unknown,
  inputs: Inputs,
  run: string,
  scope: NativeAuthoredProjectRunScope,
  /** HACK-3008: the review must bind exactly the pins this start sent. */
  pins: NativeAuthoredImagePins | undefined
) {
  const review = parseNativeAuthoredReview(value);
  if (
    review.provenance.input.image_pins_hash !==
      (pins === undefined ? undefined : nativeAuthoredImagePinsHash(pins)) ||
    review.provenance.run !== run ||
    review.provenance.namespace !== projectNamespace(scope) ||
    review.provenance.input.semantic_hash !== inputs.result.semantic_hash ||
    review.provenance.input.local_resolution_hash !==
      inputs.result.local_resolution.resolution_hash ||
    JSON.stringify(review.provenance.input.selected_profiles) !==
      JSON.stringify(inputs.result.plan.selected_profiles)
  ) {
    throw new Error("Native authored input identity changed; values omitted.");
  }
  return review;
}

type EnvironmentPlan = Inputs["result"]["environment_plan"];

/** Compiler-selected managed source keys per workload; Rust owns destination remapping. */
function managedSourceKeys(
  environmentPlan: EnvironmentPlan
): readonly { readonly name: string; readonly keys: readonly string[] }[] {
  return Object.entries(environmentPlan.workloads).map(([name, bindings]) => ({
    name,
    keys: [
      ...new Set(
        Object.values(bindings).flatMap((binding) =>
          binding.kind === "managed" ? [binding.key] : []
        )
      ),
    ],
  }));
}

/**
 * The managed values startup delivers, per selected workload: only
 * compiler-selected source keys. Workloads without managed keys select an
 * empty set. Values stay in memory; callers digest or deliver them privately.
 */
export function selectNativeAuthoredManagedEnvironment(opts: {
  readonly environmentPlan: EnvironmentPlan;
  readonly values: Readonly<
    Record<string, Readonly<Record<string, string>> | undefined>
  >;
}): Readonly<Record<string, Readonly<Record<string, string>>>> {
  return Object.fromEntries(
    managedSourceKeys(opts.environmentPlan).map(({ name, keys }) => {
      const selected = opts.values[name];
      return [
        name,
        Object.fromEntries(
          keys.map((key) => {
            if (
              !(selected && Object.hasOwn(selected, key)) ||
              typeof selected[key] !== "string"
            ) {
              throw new Error(
                "Native managed selection changed; values omitted."
              );
            }
            return [key, selected[key]];
          })
        ),
      ];
    })
  );
}

/** Private delivery of the selected managed values, or none when nothing is selected. */
async function privateDelivery(
  inputs: Inputs,
  review: NativeAuthoredReview,
  lifetimeMs: () => number,
  observe: (environment: SelectedEnvironment) => void
): Promise<Buffer | undefined> {
  const environmentPlan = inputs.result.environment_plan;
  const managed = managedSourceKeys(environmentPlan).some(
    ({ keys }) => keys.length > 0
  );
  const selected = selectNativeAuthoredManagedEnvironment({
    environmentPlan,
    values: managed ? await inputs.resolveManagedValues() : {},
  });
  observe(selected);
  if (!managed) {
    return undefined;
  }
  const services = Object.fromEntries(
    Object.entries(selected).filter(
      ([, values]) => Object.keys(values).length > 0
    )
  );
  const lifetime = Math.floor(lifetimeMs() / 1000);
  if (lifetime < 1 || lifetime > 300) {
    throw new Error("Native managed lifetime expired; values omitted.");
  }
  const payload = Buffer.from(
    JSON.stringify({
      version: 2,
      kind: "native-graph-environment",
      review: review.review_id,
      run: review.provenance.run,
      lifetime_seconds: lifetime,
      services,
    })
  );
  if (payload.byteLength > PRIVATE_LIMIT) {
    payload.fill(0);
    throw new Error(
      "Native managed delivery exceeds its budget; values omitted."
    );
  }
  return payload;
}

type Attempt = NativeAuthoredStartupAttempt;
async function removeUnstartedSource(
  source: NativeAuthoredProjectSource | undefined,
  attempt: Attempt | undefined,
  outcome: Outcome
): Promise<Outcome> {
  if (attempt || !source) {
    return outcome;
  }
  try {
    await source.remove();
    return outcome;
  } catch {
    return "retained";
  }
}

async function confirmRemoved(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeAuthoredProjectRunScope;
  readonly admission: NativeAuthoredProjectAdmission;
  readonly attempt: Attempt;
}): Promise<NativeAuthoredReceipt> {
  const { attempt } = opts;
  // A canceled ingress must not prevent read-only authentication of completed
  // shutdown. This request has its own bounded drain; it never sends cleanup.
  const snapshot = parseNativeAuthoredSnapshot({
    value: await invokeNativeRuntime({
      runtime: opts.runtime,
      cwd: opts.scope.projectRoot,
      args: [
        "graph",
        "native",
        "inspect",
        "--run-id",
        attempt.start.record.review.provenance.run,
        "--json",
      ],
      timeoutMs: 45_000,
      boundNativeAuthoredReadDrain: true,
    }),
    expectedReview: attempt.start.record.review,
    admitted: attempt.observed,
  });
  if (
    snapshot.receipt.phase !== "removed" ||
    Object.values(snapshot.receipt.resources).some(
      (resource) => resource.phase !== "removed"
    ) ||
    Object.values(snapshot.observations).some(
      (observation) => observation !== null
    )
  ) {
    throw new NativeAuthoredRunNotRemovedError();
  }
  return snapshot.receipt;
}

/**
 * A fresh, authenticated inspection answered and the run is not removed: its
 * graph owner ended without stopping it. Distinct from an inspection that
 * could not be read, which says nothing about the run.
 */
class NativeAuthoredRunNotRemovedError extends Error {
  constructor() {
    super("Native cleanup is unconfirmed; values omitted.");
  }
}

async function retireAttempt(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeAuthoredProjectRunScope;
  readonly admission: NativeAuthoredProjectAdmission;
  readonly attempt: Attempt;
  readonly beforeRetire?: (cleaned: NativeAuthoredReceipt) => Promise<void>;
}): Promise<void> {
  const cleaned = await confirmRemoved(opts);
  await opts.beforeRetire?.(cleaned);
  const { attempt } = opts;
  await opts.admission.retire({
    expectedStart: attempt.start,
    expectedRun: attempt.ready,
    cleaned,
  });
  await attempt.source.remove();
}

/**
 * HACK-1272: a consumer that refused before journal reservation (for example
 * a `native_graph_canceled` cancel, a project source or review that changed
 * after planning, or an unreachable engine) leaves no receipt, so Removed
 * retirement can never succeed. A non-content-ID image is no longer such an
 * example: plan refuses it first, before any start intent exists (HACK-1300). Retire the exact start intent and
 * source only when the settled consumer's failure was never observed as a
 * receipt and fresh inspection names the run `native_graph_unreserved` (an
 * absent journal and no published foreground owner). Every other inspection
 * refusal keeps all evidence.
 */
async function retireUnreservedAttempt(opts: {
  readonly admission: NativeAuthoredProjectAdmission;
  readonly attempt: Attempt;
  readonly failure: unknown;
  readonly refusal: unknown;
}): Promise<boolean> {
  if (
    opts.failure === undefined ||
    opts.attempt.observed !== undefined ||
    opts.attempt.ready !== undefined ||
    !(
      opts.refusal instanceof NativeRuntimeRequestError &&
      opts.refusal.nativeCode === NATIVE_GRAPH_UNRESERVED
    )
  ) {
    return false;
  }
  // The exact source this attempt wrote is still unchanged; retirement removes
  // it before the start intent so an interruption keeps the intent blocking.
  await opts.attempt.source.assertFresh();
  await opts.admission.retireUnreserved({
    expectedStart: opts.attempt.start,
    refusal: opts.refusal,
  });
  return true;
}

const HOOK_STAGES: Record<NativeHookPhase, Stage> = {
  "up.before": "hook-up-before",
  "up.after": "hook-up-after",
  "down.before": "hook-down-before",
  "down.after": "hook-down-after",
};
function observeHook(opts: Options, event: NativeHookDiagnostic): void {
  try {
    void Promise.resolve(opts.onHookDiagnostic?.(event)).catch(() => undefined);
  } catch {
    /* observation only */
  }
}

type HostSelection = {
  readonly hooks?: NativeFiniteHooks;
  readonly lifecycle?: NativeHostLifecycle;
  readonly persistent: boolean;
  readonly owner?: NativeAuthoredHookOwner;
  readonly processes?: NativeAuthoredHostProcesses;
};
function assertHostBindings(selected: HostSelection, inputs: Inputs): void {
  if (selected.persistent && selected.lifecycle) {
    assertNativeHostLifecycleBindings(
      selected.lifecycle,
      inputs.result.environment_plan
    );
  } else if (selected.hooks) {
    assertNativeFiniteHookBindings({
      hooks: selected.hooks,
      report: inputs.result.environment_plan,
    });
  }
}
async function prepareHostSelection(opts: {
  readonly inputs: () => Inputs;
  readonly options: Options;
  readonly admission: NativeAuthoredProjectAdmission;
  readonly identity: string;
  readonly signal: AbortSignal;
  readonly remaining: () => number;
}): Promise<HostSelection> {
  const inputs = opts.inputs();
  if (inputs.result.plan.host === undefined) {
    return { persistent: false };
  }
  const lifecycle = selectNativeHostLifecycle(inputs.result.plan);
  const persistent =
    lifecycle.processes.length !== 0 ||
    inputs.result.plan.host_bindings !== undefined;
  const hooks = persistent
    ? lifecycle.hooks
    : selectNativeFiniteHooks(inputs.result.plan);
  assertHostBindings({ hooks, lifecycle, persistent }, inputs);
  const owner = await opts.admission.createHooks({
    run: opts.options.run,
    selectionHash: createHash("sha256").update(opts.identity).digest("hex"),
  });
  if (!persistent) {
    return { hooks, lifecycle, persistent, owner };
  }
  const name = inputs.result.plan.name;
  if (typeof name !== "string") {
    throw new NativeComposeHostHookError();
  }
  const processes = await createNativeAuthoredHostProcesses({
    scope: opts.options.scope,
    run: opts.options.run,
    semanticHash: inputs.result.semantic_hash,
    projectName: name,
    lifecycle,
    report: () => opts.inputs().result.environment_plan,
    resolveValues: (name) => opts.inputs().resolveHostValues(name),
    signal: opts.signal,
    remaining: opts.remaining,
    assertFresh: async () => {
      await opts.inputs().assertFresh();
      await opts.admission.assertHeld();
      await owner.assertFresh();
    },
    // A failed launch owns its mux token before startup inputs can be canceled.
    // Abort must retain admission and hook ownership, independently of those
    // inputs; normal starts and stops still use the full freshness check above.
    assertCleanupFresh: async () => {
      await opts.admission.assertHeld();
      await owner.assertFresh();
    },
  });
  return { hooks, lifecycle, persistent, owner, processes };
}

/** A canceled startup input cannot authorize teardown after a pre-Ready failure. */
async function refreshPreReadyHostInputs(opts: {
  readonly hostProcesses: NativeAuthoredHostProcesses | undefined;
  readonly ready: Attempt["ready"];
  readonly processSettled: boolean;
  readonly refresh: () => Promise<void>;
}): Promise<void> {
  if (!opts.hostProcesses || opts.ready !== undefined) {
    return;
  }
  // No down.before phase refreshed these inputs. Do not acquire teardown
  // authority until the original producer and its readers have settled.
  // The caller still authenticates Removed immediately before host stop.
  if (!opts.processSettled) {
    throw new Error(
      "Native foreground settlement is unconfirmed; values omitted."
    );
  }
  await opts.refresh();
}

async function runPreparedLifecycle(ctx: {
  readonly options: Options;
  readonly admitted: Attempt;
  readonly review: NativeAuthoredReview;
  readonly payload: Buffer | undefined;
  readonly inputs: () => Inputs;
  readonly storageTool: NativeAuthoredStorageTool | undefined;
  readonly hookOwner: NativeAuthoredHookOwner | undefined;
  readonly hostProcesses: NativeAuthoredHostProcesses | undefined;
  readonly hostRetired: () => void;
  readonly refreshHostInputs: () => Promise<void>;
  readonly phase: (name: NativeHookPhase) => Promise<NativeHookResult>;
  readonly graph: AbortController;
  readonly hard: AbortController;
  readonly remaining: () => number;
  readonly admission: NativeAuthoredProjectAdmission;
  readonly stopped: Promise<boolean>;
  readonly completeStop: (removed: boolean) => void;
  readonly endpoint: (value: {
    readonly close: (force?: boolean) => Promise<void>;
  }) => void;
  readonly published: () => void;
  /** The caller's ready observer returned: the project was reported ready. */
  readonly readyReported: () => void;
  readonly removed: () => void;
  readonly unreserved: () => void;
  readonly hookRetired: () => void;
  readonly nativeCode: (diagnostic: NativeExitDiagnostic) => void;
  /** The shared HTTPS lease of the run's one route, when it has one. */
  readonly routeHttps: NativeAuthoredRouteHttps;
}): Promise<number> {
  const review = ctx.review;
  let downBefore = false;
  let failure: unknown;
  let code = 1;
  let liveStop: NativeAuthoredLiveStop | undefined;
  let processSettled = false;
  let original: NativeAuthoredProcessIncarnation | undefined;
  let liveStopRequested = false;
  let poolEnded = false;
  let httpsLost = false;
  try {
    code = await serveNativeAuthoredProjectGraph({
      runtime: ctx.options.runtime,
      projectRoot: ctx.options.scope.projectRoot,
      run: ctx.options.run,
      sourceFile: ctx.admitted.source.path,
      review,
      privateInput: ctx.payload,
      storageTool: ctx.storageTool,
      startupTimeoutMs: ctx.remaining(),
      signal: ctx.graph.signal,
      forceSignal: ctx.hard.signal,
      frontendHooks: ctx.hookOwner !== undefined,
      liveStopOwner:
        ctx.hookOwner === undefined
          ? { requested: () => liveStopRequested }
          : undefined,
      onSettled: async () => {
        // HACK-2797: the census proving the original group gone takes as long
        // as the host needs, within the graph owner's own stop allowance.
        await liveStop?.settled(budgetOf(NATIVE_GRAPH_OWNER_STOP_ALLOWANCE_MS));
        processSettled = true;
        return undefined;
      },
      onGroup: async (pid) => {
        original = await captureNativeAuthoredProcessIncarnation({
          pid,
          selected: ctx.options.runtime.binary,
          remaining: ctx.remaining,
        });
        // HACK-2780: a hook owner's graph child record names the exact owner,
        // so a later `hack down` can tell it from a reused PID once this
        // frontend is gone and take over its stop.
        await ctx.hookOwner?.graphChild(pid, original);
      },
      beforeStop: ctx.hookOwner
        ? async () => {
            const result = await ctx.phase("down.before");
            downBefore =
              result.outcome === "complete" &&
              result.exitCode === 0 &&
              !result.timedOut &&
              !result.canceled;
            if (!downBefore) {
              ctx.completeStop(false);
            }
            return downBefore;
          }
        : undefined,
      onStopFailure: () => {
        observeHook(ctx.options, {
          phase: "down.before",
          boundary: "stop-operation",
        });
        ctx.completeStop(false);
      },
      onExitDiagnostic: (diagnostic) => {
        poolEnded =
          POOL_ENDED_CODES.has(diagnostic.nativeCode ?? "") ||
          POOL_ENDED_CODES.has(diagnostic.nativeCauseCode ?? "");
        ctx.nativeCode(diagnostic);
        const observed: unknown = ctx.options.onExitDiagnostic?.(diagnostic);
        void Promise.resolve(observed).catch(() => undefined);
      },
      onReceipt: (receipt) => {
        deepFreeze(receipt);
        ctx.admitted.observed = receipt;
        return undefined;
      },
      onReady: async (receipt, assertRunning, refreshRunning, publishReady) => {
        // HACK-2908: the owner has published the route. Take the shared HTTPS
        // lease and see the host answer before the project is reported ready.
        // If the shared HTTPS owner later exits under the ready run, its
        // address no longer answers: stop the run and report the failure.
        await ctx.routeHttps.acquire(receipt, () => {
          httpsLost = true;
          ctx.graph.abort();
        });
        await publishAuthoredReady(
          {
            run: ctx.options.run,
            recordInventoryOwner: () =>
              recordNativeResourceOwner(
                ctx.options.scope,
                "authored",
                ctx.options.run
              ),
            observe: (event) => observeHook(ctx.options, event),
            onReady: (value) => {
              observedReady(ctx.options, value, ctx.inputs().result);
              ctx.readyReported();
            },
            payload: () => ctx.payload,
            admitted: ctx.admitted,
            hookOwner: ctx.hookOwner,
            assertHostReady: ctx.hostProcesses?.assertReady,
            phase: ctx.phase,
            inputs: ctx.inputs,
            admission: ctx.admission,
            remaining: ctx.remaining,
            published: ctx.published,
            stop: () => {
              liveStopRequested = true;
              ctx.graph.abort();
            },
            stopped: ctx.stopped,
            endpoint: ctx.endpoint,
            original,
            liveStop: (value) => {
              liveStop = value;
            },
            assertTool: ctx.storageTool?.assertFresh,
          },
          receipt,
          assertRunning,
          refreshRunning,
          publishReady
        );
      },
    });
  } catch (error) {
    failure = error;
  }
  if (httpsLost) {
    failure = httpsOwnerExitedFailure(failure, poolEnded);
  }
  if (ctx.hookOwner === undefined && !processSettled) {
    // Removed guest resources cannot prove this original host group is absent.
    // Keep every frontend binding and endpoint for unknown settlement.
    throw (
      failure ??
      new Error("Native foreground settlement is unconfirmed; values omitted.")
    );
  }
  if (
    ctx.options.exitOnPoolEnd !== undefined &&
    (ctx.hookOwner !== undefined || liveStop !== undefined) &&
    ctx.admitted.ready !== undefined &&
    poolEnded
  ) {
    // HACK-2715 review round 2 (seen on a real VM at 3c88966f): the ready run's
    // graph owner exited because its pool boot ended (it noticed, or its own
    // cleanup found no engine). No cleanup can run here. Returning would retire
    // the attempt's locks normally and leave ready, start and live-stop (or hook
    // owner) records with no interrupted admission lock, which the dead-owner
    // recovery cannot select: every later `hack down`, `up -d` and `exec` then
    // refused. End as a crash would instead; the no-host settlement proof is
    // already written. A hook project (review round 4) runs no down hook on the
    // ended pool: a requested stop already ran `down.before`, `down.after`
    // follows only a proven removal, and the recovery after Removed retires its
    // host processes and hook journal as after any crash.
    try {
      ctx.hookOwner?.graphSettled();
    } catch {
      // Review round 5: a graph group member still present (or a reused group)
      // must not unwind and release the admission lock. The recovery proves the
      // group absent itself (`recoverGraphChild` → `requireAbsentGroup`) before
      // it retires anything.
    }
    await ctx.options.exitOnPoolEnd();
  }
  ctx.hookOwner?.graphSettled();
  const retirement = {
    runtime: ctx.options.runtime,
    scope: ctx.options.scope,
    admission: ctx.admission,
    attempt: ctx.admitted,
  };
  if (ctx.hookOwner) {
    await refreshPreReadyHostInputs({
      hostProcesses: ctx.hostProcesses,
      ready: ctx.admitted.ready,
      processSettled,
      refresh: ctx.refreshHostInputs,
    });
    // Keep frontend bindings recoverable until every hook has known completion.
    try {
      await confirmRemoved(retirement);
    } catch (refusal) {
      if (
        ctx.options.exitOnOwnerLost !== undefined &&
        refusal instanceof NativeAuthoredRunNotRemovedError &&
        processSettled &&
        ctx.admitted.ready !== undefined
      ) {
        // HACK-2947: the ready run's graph owner is gone and a fresh
        // inspection says the run is still there, as for a live-stop owner
        // (HACK-2908). Unwinding would release the admission lock and leave
        // the hook journal, the ready and start records and, for a routed
        // project, its HTTPS lease record, its route claim and its publisher
        // where `hack down` cannot select them. End as a crash would instead:
        // the dead-owner recovery stops the run and its publisher, retires
        // the hook journal without running a down hook, and releases the
        // lease.
        await ctx.options.exitOnOwnerLost();
      }
      throw refusal;
    }
    if (ctx.hostProcesses) {
      await ctx.hostProcesses.stop();
      await ctx.hostProcesses.close();
      ctx.hostRetired();
    }
    await ctx.hookOwner.graphRemoved();
    if (downBefore) {
      const result = await ctx.phase("down.after");
      try {
        requireHookSuccess(result);
      } catch (error) {
        failure ??= error;
      }
    }
    await ctx.hookOwner.retire();
    ctx.hookRetired();
  }
  try {
    await retireAttempt({
      ...retirement,
      // The run is confirmed removed: release the route's HTTPS lease. The
      // shared owner verifies the removal itself, so a release needs none of
      // this frontend's records. A refused release therefore keeps only the
      // lease record: the run's other records retire as usual (leaving them
      // without the admission lock would be a state `hack down` cannot
      // select), and the next start releases the recorded lease first.
      beforeRetire: async (cleaned) => {
        try {
          await ctx.routeHttps.release();
        } catch {
          process.stderr.write(`${NATIVE_AUTHORED_LEASE_KEPT}\n`);
        }
        await liveStop?.retire(cleaned);
      },
    });
  } catch (refusal) {
    if (
      ctx.options.exitOnOwnerLost !== undefined &&
      refusal instanceof NativeAuthoredRunNotRemovedError &&
      liveStop !== undefined &&
      ctx.admitted.ready !== undefined
    ) {
      // The ready run's graph owner is gone (its process is settled) and a
      // fresh inspection says the run is still there: the owner was killed or
      // crashed before any cleanup. This frontend sends no cleanup itself.
      // Keep every record and the admission lock for `hack down`, whose
      // dead-owner recovery stops the run (and its route publisher) and
      // releases its HTTPS lease.
      await ctx.options.exitOnOwnerLost();
    }
    if (
      ctx.hookOwner !== undefined ||
      liveStop !== undefined ||
      !(await retireUnreservedAttempt({
        admission: ctx.admission,
        attempt: ctx.admitted,
        failure,
        refusal,
      }))
    ) {
      throw refusal;
    }
    ctx.unreserved();
    ctx.completeStop(false);
    throw failure;
  }
  ctx.removed();
  ctx.completeStop(failure === undefined);
  if (failure) {
    throw failure;
  }
  return code;
}

/**
 * Whether the user stopped a start that failed with `error`. Ctrl-C reaches
 * this command and the runtime request it is waiting for together, so the
 * request can end as stopped before this command's own handler has aborted
 * `signal` (HACK-3046; HACK-3042 for a Compose-format project). Both orders
 * are the same cancel. Exported for its tests.
 */
export function nativeAuthoredStartCanceled(opts: {
  readonly signal: AbortSignal | undefined;
  readonly error: unknown;
}): boolean {
  return opts.signal?.aborted === true || isNativeRuntimeStopError(opts.error);
}

async function failedAdmission(opts: {
  readonly error: unknown;
  readonly options: Options;
  readonly stage: Stage;
  readonly outcome: Outcome;
  readonly source: NativeAuthoredProjectSource | undefined;
  readonly attempt: Attempt | undefined;
  readonly hookOwner: NativeAuthoredHookOwner | undefined;
  readonly nativeCode: string | undefined;
  readonly nativeCauseCode: string | undefined;
  readonly subsetRefusals: readonly NativeStartRefusal[] | undefined;
  /** The published route that did not answer before ready (HACK-2946). */
  readonly routeUnanswered: NativeAuthoredRouteUnanswered | undefined;
  /** The caller was told the project is ready before this failure. */
  readonly readyReported: boolean;
  /** What the graph owner said when it ended the start (HACK-3012). */
  readonly ownerFailure: NativeAuthoredOwnerFailure | undefined;
  /** The plan and resolved references of the start, for a service's image. */
  readonly startImages: StartImages | undefined;
}): Promise<NativeAuthoredProjectStartError> {
  // HACK-3007: only a failed start of the native VM is reported in its words.
  const runtimeStart =
    opts.stage === "runtime-start"
      ? nativeAuthoredPoolStartReport(opts.error)
      : undefined;
  const { error, source, attempt, hookOwner } = opts;
  let outcome = await removeUnstartedSource(source, attempt, opts.outcome);
  let nativeCode = opts.nativeCode;
  let nativeCauseCode = opts.nativeCauseCode;
  if (hookOwner && !attempt) {
    try {
      await hookOwner.retire();
    } catch {
      outcome = "retained";
    }
  } else if (hookOwner) {
    outcome = "retained";
  }
  if (error instanceof NativeRuntimeRequestError) {
    // A follow-up retirement inspection may refuse because startup never
    // published a receipt. Preserve the already captured native startup code;
    // inspection still refuses retirement and retains every recovery binding.
    if (nativeCode === undefined) {
      nativeCode = error.nativeCode;
      nativeCauseCode = error.nativeCauseCode;
    }
  } else if (error instanceof NativeAuthoredImageError) {
    // HACK-3008: the first refused reference's closed code.
    nativeCode = error.refusals[0]?.code;
    nativeCauseCode = undefined;
  } else if (
    outcome === "not-started" &&
    source === undefined &&
    attempt === undefined &&
    ((error instanceof NativeConfigCompilerError &&
      error.code === "E_NATIVE_PROJECT_UNSUPPORTED") ||
      error instanceof NativeComposeHostHookError)
  ) {
    nativeCode = "native_graph_subset";
    nativeCauseCode = undefined;
  }
  const canceled = nativeAuthoredStartCanceled({
    signal: opts.options.signal,
    error,
  });
  const httpsOwnerEnded = nativeAuthoredHttpsOwnerEndedReport({
    httpsOwnerExited: error instanceof HttpsOwnerExited,
    ready: attempt?.ready !== undefined,
    outcome,
    canceled,
  });
  if (httpsOwnerEnded) {
    return httpsOwnerEnded;
  }
  const report = new NativeAuthoredProjectStartError({
    outcome,
    canceled,
    nativeCode,
    nativeCauseCode,
    stage: opts.stage,
    compilerCode: compilerDiagnostic(error),
    environmentName: error,
    subsetRefusals: opts.subsetRefusals,
    routeUnanswered: opts.routeUnanswered,
    runtimeStart,
    images: error,
    ownerCause: nativeAuthoredStartCause({
      failure: opts.ownerFailure,
      plan: opts.startImages?.plan,
      pins: opts.startImages?.pins,
    }),
    admission:
      error instanceof NativeRuntimeRequestError
        ? error.nativeAdmission
        : undefined,
    // These entries have already passed the runtime decoder. Restore only its
    // literal-text marker for the startup error's independently checked boundary.
    configurationRefusals:
      error instanceof NativeRuntimeRequestError &&
      error.nativeCode === nativeCode
        ? error.nativeConfigurationRefusals?.map((item) => ({
            ...item,
            text_fixed: true,
          }))
        : undefined,
  });
  return (
    nativeAuthoredEndedAfterReadyReport({
      ready: opts.readyReported,
      report,
    }) ?? report
  );
}

async function stopUnstartedHostProcesses(opts: {
  readonly processes: NativeAuthoredHostProcesses | undefined;
  readonly attempt: Attempt | undefined;
  readonly outcome: Outcome;
  /** Re-acquires teardown inputs that do not depend on the startup signal. */
  readonly refresh?: () => Promise<void>;
}): Promise<{
  readonly processes: NativeAuthoredHostProcesses | undefined;
  readonly outcome: Outcome;
}> {
  if (!opts.processes || opts.attempt) {
    return { processes: opts.processes, outcome: opts.outcome };
  }
  try {
    await opts.refresh?.();
    await opts.processes.stop();
    await opts.processes.close();
    return { processes: undefined, outcome: opts.outcome };
  } catch {
    return { processes: opts.processes, outcome: "retained" };
  }
}

async function closeAttemptOwners(opts: {
  readonly host: NativeAuthoredHostProcesses | undefined;
  readonly hookStop:
    | { readonly close: (force?: boolean) => Promise<void> }
    | undefined;
  readonly storageTool: NativeAuthoredStorageTool | undefined;
  readonly retained: boolean;
}): Promise<void> {
  try {
    await opts.hookStop?.close(opts.retained);
  } finally {
    try {
      await opts.host?.close();
    } catch {
      /* retained durable owner, no replay */
    } finally {
      await opts.storageTool?.close();
    }
  }
}

/**
 * Native-source frontend owner. Hold shared input, exact startup intent
 * and authenticated foreground ownership through durable Removed retirement.
 * No Compose normalization, auto-recovery or implicit backend switch.
 */
export async function serveNativeAuthoredProject(
  input: Options
): Promise<number> {
  const opts: Options = {
    ...input,
    runtime: { binary: input.runtime.binary, home: input.runtime.home },
    scope: {
      projectRoot: input.scope.projectRoot,
      projectDir: input.scope.projectDir,
      nativeHome: input.scope.nativeHome,
      branch: input.scope.branch,
    },
    profiles: input.profiles === undefined ? undefined : [...input.profiles],
  };
  if (
    (process.platform !== "darwin" && process.platform !== "linux") ||
    !isAbsolute(opts.runtime.binary) ||
    opts.runtime.home !== opts.scope.nativeHome ||
    !RUN.test(opts.run) ||
    (opts.httpsPort !== undefined &&
      opts.httpsPort !== null &&
      !(
        Number.isSafeInteger(opts.httpsPort) &&
        opts.httpsPort >= 1 &&
        opts.httpsPort <= 65_535
      )) ||
    !Number.isSafeInteger(opts.startupTimeoutMs) ||
    opts.startupTimeoutMs < 1 ||
    opts.startupTimeoutMs > 300_000 ||
    opts.signal?.aborted ||
    opts.forceSignal?.aborted
  ) {
    throw new NativeAuthoredProjectStartError({
      outcome: "not-started",
      canceled: opts.signal?.aborted === true,
    });
  }
  const controller = new AbortController();
  const graphSignal = new AbortController();
  const hardSignal = new AbortController();
  let published = false;
  // HACK-2978: set once the caller's ready observer returned.
  let readyReported = false;
  // `let`: a start of the native VM pauses the start deadline (HACK-3007).
  let deadline = performance.now() + opts.startupTimeoutMs;
  const remaining = () => {
    const time = Math.ceil(deadline - performance.now());
    if (controller.signal.aborted || time < 1) {
      throw new Error("Native startup expired or canceled; values omitted.");
    }
    return time;
  };
  // HACK-1458: compiler calls never keep the compiler's fixed 10 s default.
  // Startup calls share the startup deadline. Calls that are not part of
  // startup (down-hook acquisition, and checks after publication) have no
  // startup deadline, so each takes the transport's largest budget: a slow
  // host must not fail a graceful stop, which would retain the live owner
  // until a hard cancellation.
  const startupCompilerTimeoutMs = () =>
    published
      ? NATIVE_CONFIG_COMPILER_MAX_TIMEOUT_MS
      : nativeConfigCompilerTimeoutWithin(deadline - performance.now());
  const settlementCompilerTimeoutMs = () =>
    NATIVE_CONFIG_COMPILER_MAX_TIMEOUT_MS;
  const abort = () => {
    if (!published) {
      controller.abort();
    }
    graphSignal.abort();
  };
  const force = () => {
    hardSignal.abort();
    controller.abort();
    graphSignal.abort();
  };
  opts.forceSignal?.addEventListener("abort", force, { once: true });
  opts.signal?.addEventListener("abort", abort, { once: true });
  if (opts.signal?.aborted) {
    abort();
  }
  if (opts.forceSignal?.aborted) {
    force();
  }
  // The whole-start budget and the graph process each have a timer. Only
  // claim this frontend's signal if its timer was the first to send it.
  let deadlineSignaled = false;
  const expire = () => {
    deadlineSignaled = !(published || graphSignal.signal.aborted);
    abort();
  };
  let timer = setTimeout(expire, remaining());
  let stage: Stage = "admission";
  try {
    const result = await withNativeAuthoredProjectAdmission(
      opts.scope,
      async (admission) => {
        let source: NativeAuthoredProjectSource | undefined;
        let attempt: Attempt | undefined;
        let payload: Buffer | undefined;
        let outcome: Outcome = "not-started";
        let nativeCode: string | undefined;
        // HACK-2963: what this frontend can already say about a subset
        // refusal, so the user is told which setting to change.
        let subsetRefusals: readonly NativeStartRefusal[] | undefined;
        let nativeCauseCode: string | undefined;
        // HACK-3012: what the graph owner said, and the images it ran.
        let ownerFailure: NativeAuthoredOwnerFailure | undefined;
        let startImages: StartImages | undefined;
        let routeUnanswered: NativeAuthoredRouteUnanswered | undefined;
        let hookOwner: NativeAuthoredHookOwner | undefined;
        let hostProcesses: NativeAuthoredHostProcesses | undefined;
        let teardownInputs: (() => Promise<void>) | undefined;
        let storageTool: NativeAuthoredStorageTool | undefined;
        let hookStop:
          | { readonly close: (force?: boolean) => Promise<void> }
          | undefined;
        let stopCompleted: ((removed: boolean) => void) | undefined;
        const stopped = new Promise<boolean>((resolve) => {
          stopCompleted = resolve;
        });
        try {
          remaining();
          stage = "retained-state";
          if (
            (await admission.loadStart()) ||
            (await admission.hooksRetained()) ||
            (await admission.liveStopRetained()) ||
            (await loadNativeAuthoredProjectRun(opts.scope))
          ) {
            outcome = "retained";
            throw new Error(
              "Native startup evidence is retained; values omitted."
            );
          }
          stage = "route-lease";
          await releasePendingRouteLeases({
            runtime: opts.runtime,
            admission,
            recover: opts.routeHttps?.recoverLease ?? recoverNativeHttpsLease,
            remaining,
            signal: graphSignal.signal,
          });
          stage = "inputs";
          // Every acquisition under the startup signal (the first, the hook
          // runner's and the one after up.before) must carry the start
          // deadline's value: the semantic hash omits `native` (HACK-2854).
          // Teardown's hard-signal acquisition is not a start.
          const acquire = async (signal: AbortSignal) => {
            const acquired = await acquireInputs(signal);
            if (signal === controller.signal) {
              assertCompiledNativeStartTimeout({
                expected: opts.expectedStartTimeoutSeconds,
                compiled: acquired.startTimeoutSeconds,
              });
            }
            return acquired;
          };
          const acquireInputs = (signal: AbortSignal) =>
            acquireNativeExecutionInputs({
              projectRoot: opts.scope.projectRoot,
              profiles: opts.profiles,
              explicitOverlay: opts.overlay,
              compilerBranch: opts.scope.branch ?? undefined,
              runtimeMetadata: {
                branch: opts.scope.branch,
                httpsPort: opts.httpsPort ?? null,
              },
              signal,
              compilerTimeoutMs:
                signal === controller.signal
                  ? startupCompilerTimeoutMs
                  : settlementCompilerTimeoutMs,
            });
          let inputs = await acquire(controller.signal);
          if (nativeAuthoredStorageToolRequired(inputs.result.plan)) {
            stage = "storage-tool";
            storageTool = await resolveNativeAuthoredStorageTool(
              opts.runtime.binary
            );
            remaining();
          }
          const identity = hookSelection(inputs);
          const selectedHost = await prepareHostSelection({
            inputs: () => inputs,
            options: opts,
            admission,
            identity,
            signal: controller.signal,
            remaining,
          });
          const { hooks, persistent } = selectedHost;
          hookOwner = selectedHost.owner;
          hostProcesses = selectedHost.processes;
          // HACK-1458: inputs acquired for startup check freshness under the
          // startup signal and deadline, so after a cancel or an expired
          // deadline host process teardown could never pass its own freshness
          // check. Teardown re-acquires them under the hard signal, like the
          // down hooks, and still refuses a changed selection.
          teardownInputs = async () => {
            const current = await acquire(hardSignal.signal);
            if (
              hookSelection(current) !== identity ||
              current.result.semantic_hash !== inputs.result.semantic_hash
            ) {
              throw new Error("Native host source changed; values omitted.");
            }
            inputs = current;
          };
          const phase = hookPhaseRunner({
            owner: hookOwner,
            hooks,
            readInputs: () => inputs,
            setInputs: (value) => {
              inputs = value;
            },
            identity,
            acquire,
            admission,
            startup: controller.signal,
            hard: hardSignal.signal,
            remaining,
            projectRoot: opts.scope.projectRoot,
            hostProcesses: persistent,
            stage: (value) => {
              stage = HOOK_STAGES[value];
            },
            diagnostic: (error) => {
              const code = compilerDiagnostic(error);
              return code && COMPILER_CODES.has(code) ? code : undefined;
            },
            observe: (event) => observeHook(opts, event),
          });
          remaining();
          const staticRefusals = nativeStartRefusals(
            inputs.result.plan,
            inputs.result.routing_resolution,
            {
              https: opts.https !== undefined,
              hostProcesses: persistent,
              instance: opts.scope.branch,
            }
          );
          // HACK-3007, HACK-3008: neither the VM's start nor an image pull
          // counts against the project's start deadline.
          let pausedAt = 0;
          const pauseClock = () => {
            clearTimeout(timer);
            pausedAt = performance.now();
          };
          const resumeClock = () => {
            deadline += performance.now() - pausedAt;
            timer = setTimeout(expire, remaining());
          };
          const images = await resolveImagesForStart({
            options: opts,
            inputs,
            hostProcesses: persistent,
            refused: staticRefusals.length > 0,
            signal: controller.signal,
            remaining,
            stage: (value) => {
              stage = value;
            },
            pauseClock,
            resumeClock,
          });
          startImages = { plan: inputs.result.plan, pins: images.pins };
          stage = "source";
          source = await admission.prepareSource({
            run: opts.run,
            metadata: inputs.metadata,
            profiles: opts.profiles,
            overlay: opts.overlay,
            ...routeSource(inputs, opts, persistent),
            hookPermit: await hookOwner?.permit({
              role: "preflight",
              semanticHash: inputs.result.semantic_hash,
              processes: await hostProcesses?.proof(false),
            }),
            imagePins: images.pins,
          });
          subsetRefusals = staticRefusals;
          stage = "native-plan";
          const planned = await invokeNativeRuntime({
            runtime: opts.runtime,
            cwd: opts.scope.projectRoot,
            args: [
              "graph",
              "native",
              hookOwner ? "frontend-plan" : "plan",
              "--source-file",
              source.path,
              "--json",
            ],
            timeoutMs: remaining(),
            signal: controller.signal,
            boundNativeAuthoredReadDrain: true,
          });
          stage = "review";
          let review = matchingReview(
            planned,
            inputs,
            opts.run,
            opts.scope,
            images.pins
          );
          // A project with image references started the VM before its plan.
          let runtimeProven =
            images.runtimeProven ??
            (await startPoolForStart({
              options: opts,
              inputs,
              hostProcesses: persistent,
              signal: controller.signal,
              remaining,
              pause: () => {
                stage = "runtime-start";
                pauseClock();
              },
              resume: () => {
                // The VM is up: a cancel or an expired deadline from here on
                // is not a failed VM start.
                stage = "review";
                resumeClock();
              },
            }));
          if (hookOwner && hooks) {
            // The hook and the host processes take their own time: the
            // runtime is checked again before the startup intent.
            runtimeProven = false;
            requireHookSuccess(await phase("up.before"));
            await source.remove();
            source = undefined;
            const semanticBefore = inputs.result.semantic_hash;
            inputs = await acquire(controller.signal);
            if (
              hookSelection(inputs) !== identity ||
              inputs.result.semantic_hash !== semanticBefore
            ) {
              throw new Error("Native hook source changed; values omitted.");
            }
            assertHostBindings(selectedHost, inputs);
            await hostProcesses?.start();
            source = await admission.prepareSource({
              run: opts.run,
              metadata: inputs.metadata,
              profiles: opts.profiles,
              overlay: opts.overlay,
              // HACK-2947: the execution source names the route again, from
              // the inputs acquired after up.before, so the owner that serves
              // reviews the plan the preflight reviewed and publishes it.
              ...routeSource(inputs, opts, persistent),
              hookPermit: await hookOwner.permit({
                role: "execution",
                semanticHash: inputs.result.semantic_hash,
                processes: await hostProcesses?.proof(true),
              }),
              // The semantic hash is unchanged, so the images are the same.
              imagePins: images.pins,
            });
            review = matchingReview(
              await invokeNativeRuntime({
                runtime: opts.runtime,
                cwd: opts.scope.projectRoot,
                args: [
                  "graph",
                  "native",
                  "frontend-plan",
                  "--source-file",
                  source.path,
                  "--json",
                ],
                timeoutMs: remaining(),
                signal: controller.signal,
                boundNativeAuthoredReadDrain: true,
              }),
              inputs,
              opts.run,
              opts.scope,
              images.pins
            );
          }
          stage = "source-freshness";
          await source.assertFresh();
          remaining();
          stage = "reservation";
          // A runtime that stopped since the check above (HACK-3007 starts a
          // stopped one there) refuses here, before the startup intent exists,
          // so the failed start retains nothing and ps stays not_started.
          await refuseStoppedRuntimeUnlessProven(runtimeProven, {
            runtime: opts.runtime,
            cwd: opts.scope.projectRoot,
            timeoutMs: Math.min(RUNTIME_STATUS_TIMEOUT_MS, remaining()),
            signal: controller.signal,
          });
          // The check treats a failed request as inconclusive, including one
          // ended by cancellation; recheck so a cancel or deadline during it
          // still refuses before the startup intent is reserved.
          remaining();
          attempt = { source, start: await admission.reserve({ review }) };
          outcome = "retained";
          stage = "runtime";
          payload = await privateDelivery(
            inputs,
            review,
            remaining,
            (selected) => observeSelectedEnvironment(opts, selected)
          );
          await inputs.assertFresh();
          await storageTool?.assertFresh();
          await source.assertFresh();
          await admission.assertHeld();
          await hostProcesses?.assertReady();
          const admitted = attempt;
          await hookOwner?.graphEntered();
          const code = await runPreparedLifecycle({
            options: opts,
            admitted,
            review,
            payload,
            inputs: () => inputs,
            storageTool,
            hookOwner,
            hostProcesses,
            refreshHostInputs: teardownInputs,
            hostRetired: () => {
              hostProcesses = undefined;
            },
            phase,
            graph: graphSignal,
            hard: hardSignal,
            remaining,
            admission,
            stopped,
            completeStop: (value) => stopCompleted?.(value),
            endpoint: (value) => {
              hookStop = value;
            },
            published: () => {
              published = true;
              stage = "runtime";
              clearTimeout(timer);
            },
            readyReported: () => {
              readyReported = true;
            },
            removed: () => {
              outcome = "removed";
            },
            unreserved: () => {
              outcome = "unreserved";
            },
            hookRetired: () => {
              hookOwner = undefined;
            },
            nativeCode: (value) => {
              nativeCode = value.nativeCode;
              nativeCauseCode = value.nativeCauseCode;
              ownerFailure = {
                ...value,
                startupTimedOut:
                  value.startupInterrupt === "deadline" ||
                  (value.startupInterrupt === "signal" && deadlineSignaled),
              };
            },
            routeHttps: createNativeAuthoredRouteHttps({
              runtime: opts.runtime,
              run: opts.run,
              review,
              selection: opts.https,
              record: (identity) =>
                admission.httpsLease.record(opts.run, identity),
              clear: () => admission.httpsLease.clear(opts.run),
              remaining,
              signal: graphSignal.signal,
              // The deadline timer aborts the graph signal as a cancel does;
              // only the caller's own signals are a cancel.
              canceled: () =>
                opts.signal?.aborted === true ||
                opts.forceSignal?.aborted === true,
              ...opts.routeHttps,
              // HACK-2946: what the start reports when the route's answer
              // never came; kept here because the failure reaches this
              // start through the graph process, not as this error.
              onUnanswered: (route) => {
                routeUnanswered = route;
              },
            }),
          });
          return { ok: true as const, code };
        } catch (error) {
          const failedStage = stage;
          const host = await stopUnstartedHostProcesses({
            processes: hostProcesses,
            attempt,
            outcome,
            refresh: teardownInputs,
          });
          hostProcesses = host.processes;
          outcome = host.outcome;
          stopCompleted?.(false);
          const failure = await failedAdmission({
            error,
            options: opts,
            stage: failedStage,
            source,
            attempt,
            outcome,
            nativeCode,
            nativeCauseCode,
            hookOwner,
            subsetRefusals,
            routeUnanswered,
            readyReported,
            ownerFailure,
            startImages,
          });
          outcome = failure.outcome;
          return { ok: false as const, error: failure };
        } finally {
          payload?.fill(0);
          await closeAttemptOwners({
            host: hostProcesses,
            hookStop,
            storageTool,
            retained: outcome !== "removed" && outcome !== "unreserved",
          });
        }
      }
    );
    if (!result.ok) {
      throw result.error;
    }
    return result.code;
  } catch (error) {
    if (error instanceof NativeAuthoredProjectStartError) {
      throw error;
    }
    const report = new NativeAuthoredProjectStartError({
      outcome: "retained",
      canceled: nativeAuthoredStartCanceled({ signal: opts.signal, error }),
      stage,
    });
    throw (
      nativeAuthoredEndedAfterReadyReport({ ready: readyReported, report }) ??
      report
    );
  } finally {
    clearTimeout(timer);
    opts.signal?.removeEventListener("abort", abort);
    opts.forceSignal?.removeEventListener("abort", force);
  }
}
