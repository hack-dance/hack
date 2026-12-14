import { isAbsolute } from "node:path";
import {
  type NativeAuthoredProjectRunScope,
  nativeAuthoredLeaseRecordsPending,
  nativeAuthoredProjectNothingToRecover,
  stopNativeAuthoredProject,
} from "./native-authored-project-run.ts";
import {
  NativeAuthoredProjectStartError,
  serveNativeAuthoredProject,
} from "./native-authored-project-start.ts";
import { NativeAuthoredStopUnavailableError } from "./native-authored-stop-errors.ts";
import { publishLogRestart } from "./native-log-restart.ts";
import type { NativeRuntimeSelection } from "./native-runtime-client.ts";

const RUN = /^[a-f0-9]{32}$/;
const MAX_STARTUP_TIMEOUT_MS = 300_000;
type ServeOptions = Parameters<typeof serveNativeAuthoredProject>[0];

export type NativeAuthoredProjectRestartPhase = "stop" | "start";

/**
 * Fixed diagnostics only. The stop owner's refusal text and arbitrary startup
 * errors never escape; a startup owner's own closed diagnostic is retained as is.
 */
export class NativeAuthoredProjectRestartError extends Error {
  /** `stop`: nothing was restarted and the selected generation is retained. */
  readonly phase: NativeAuthoredProjectRestartPhase;
  readonly canceled: boolean;
  /** Closed startup diagnostic when the fresh owner refused after the proven stop. */
  readonly startup: NativeAuthoredProjectStartError | undefined;

  constructor(opts: {
    readonly phase: NativeAuthoredProjectRestartPhase;
    readonly canceled: boolean;
    readonly startup?: NativeAuthoredProjectStartError;
  }) {
    const startup =
      opts.phase === "start" &&
      opts.startup instanceof NativeAuthoredProjectStartError
        ? opts.startup
        : undefined;
    let message: string;
    if (opts.phase === "stop") {
      message =
        "Native authored restart could not prove the current generation stopped; nothing was restarted and selected state is retained. Values omitted.";
    } else if (startup) {
      message = startup.message;
    } else if (opts.canceled) {
      message =
        "Native authored restart was canceled after the proven stop; nothing was restarted and persistent data is retained. Values omitted.";
    } else {
      message =
        "Native authored restart startup is unconfirmed after the proven stop; inspect native state before retrying. Values omitted.";
    }
    super(message);
    this.phase = opts.phase;
    this.canceled = opts.canceled;
    this.startup = startup;
  }
}

type Dependencies = {
  readonly stop: typeof stopNativeAuthoredProject;
  readonly serve: typeof serveNativeAuthoredProject;
  /** True only when the selection retains nothing a stop or recovery could act on. */
  readonly nothingRetained: typeof nativeAuthoredProjectNothingToRecover;
  readonly leaseRecordsPending: typeof nativeAuthoredLeaseRecordsPending;
};

export type NativeAuthoredProjectRestartOptions = {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeAuthoredProjectRunScope;
  /** Fresh run tag for the generation started after the proven stop. */
  readonly run: string;
  readonly profiles?: readonly string[];
  readonly overlay?: string | null;
  /** Native HTTPS port for the start half's generated runtime metadata URLs. */
  readonly httpsPort?: ServeOptions["httpsPort"];
  /** The native HTTPS frontend the start half serves a routed project through (HACK-2908). */
  readonly https?: ServeOptions["https"];
  /** Use the same VM settings, image policy and launcher progress as up. */
  readonly pool?: ServeOptions["pool"];
  readonly images?: ServeOptions["images"];
  /** How the start half ends when its graph owner is lost under a ready run. */
  readonly exitOnOwnerLost?: ServeOptions["exitOnOwnerLost"];
  /** How the start half ends when its pool boot ends under a ready run. */
  readonly exitOnPoolEnd?: ServeOptions["exitOnPoolEnd"];
  /** Budget of each half; the stop half does not lend time to the start half. */
  readonly startupTimeoutMs: number;
  /**
   * The stop half's budget when it differs: the host budget, not a project's
   * start deadline (HACK-2854). Defaults to `startupTimeoutMs`.
   */
  readonly stopTimeoutMs?: number;
  readonly expectedStartTimeoutSeconds?: ServeOptions["expectedStartTimeoutSeconds"];
  readonly signal?: AbortSignal;
  readonly forceSignal?: AbortSignal;
  /** Observation between the proven stop and the fresh start; grants no authority. */
  readonly onStopped?: () => undefined;
  /**
   * Observation before the start when there was no generation to stop
   * (HACK-3004); `onStopped` is not called then. Grants no authority.
   */
  readonly onNothingRunning?: () => undefined;
  readonly onReady?: ServeOptions["onReady"];
  readonly onExitDiagnostic?: ServeOptions["onExitDiagnostic"];
  readonly onHookDiagnostic?: ServeOptions["onHookDiagnostic"];
  readonly onEnvironmentSelected?: ServeOptions["onEnvironmentSelected"];
  /** Execution seam for sequencing controls; the CLI always uses the real owners. */
  readonly dependencies?: Partial<Dependencies>;
};

function restartDependencies(
  overrides: Partial<Dependencies> | undefined
): Dependencies {
  return {
    stop: overrides?.stop ?? stopNativeAuthoredProject,
    serve: overrides?.serve ?? serveNativeAuthoredProject,
    nothingRetained:
      overrides?.nothingRetained ?? nativeAuthoredProjectNothingToRecover,
    leaseRecordsPending:
      overrides?.leaseRecordsPending ?? nativeAuthoredLeaseRecordsPending,
  };
}

function captureOptions(
  input: NativeAuthoredProjectRestartOptions
): NativeAuthoredProjectRestartOptions {
  return {
    ...input,
    runtime: { binary: input.runtime.binary, home: input.runtime.home },
    scope: {
      projectRoot: input.scope.projectRoot,
      projectDir: input.scope.projectDir,
      nativeHome: input.scope.nativeHome,
      branch: input.scope.branch,
    },
    profiles: input.profiles === undefined ? undefined : [...input.profiles],
    dependencies: undefined,
  };
}

function validSelection(opts: NativeAuthoredProjectRestartOptions): boolean {
  return (
    (process.platform === "darwin" || process.platform === "linux") &&
    isAbsolute(opts.runtime.binary) &&
    opts.runtime.home === opts.scope.nativeHome &&
    RUN.test(opts.run) &&
    Number.isSafeInteger(opts.startupTimeoutMs) &&
    opts.startupTimeoutMs >= 1 &&
    opts.startupTimeoutMs <= MAX_STARTUP_TIMEOUT_MS &&
    (opts.stopTimeoutMs === undefined ||
      (Number.isSafeInteger(opts.stopTimeoutMs) &&
        opts.stopTimeoutMs >= 1 &&
        opts.stopTimeoutMs <= MAX_STARTUP_TIMEOUT_MS)) &&
    opts.signal?.aborted !== true &&
    opts.forceSignal?.aborted !== true
  );
}

/**
 * True when a refused stop found no generation at all (HACK-3004): no stop
 * request was dispatched, the command was not canceled, and the selection
 * retains nothing. The stop owner's hint alone is never that proof, and a
 * failing check counts as retained state.
 */
async function nothingToStop(
  error: unknown,
  opts: NativeAuthoredProjectRestartOptions,
  deps: Dependencies
): Promise<boolean> {
  const canceled = () =>
    opts.signal?.aborted === true || opts.forceSignal?.aborted === true;
  if (!(error instanceof NativeAuthoredStopUnavailableError) || canceled()) {
    return false;
  }
  try {
    // A failed HTTPS release can outlive the run. Only down should
    // settle it when the previous owner did not confirm the stop.
    if (!(await deps.nothingRetained(opts.scope)) || canceled()) {
      return false;
    }
    return !((await deps.leaseRecordsPending(opts.scope)) || canceled());
  } catch {
    return false;
  }
}

/**
 * The stop half of a restart. Resolves true when the owner stopped the
 * generation, and false when there was none to stop (HACK-3004). Every other
 * outcome is a restart error of phase `stop`: the generation is kept.
 */
async function stopGeneration(
  opts: NativeAuthoredProjectRestartOptions,
  deps: Dependencies,
  onStopping: (remainingMs: number) => Promise<void>
): Promise<boolean> {
  try {
    await deps.stop({
      scope: opts.scope,
      timeoutMs: opts.stopTimeoutMs ?? opts.startupTimeoutMs,
      signal: opts.signal,
      onStopping: ({ remainingMs }) => onStopping(remainingMs),
    });
    return true;
  } catch (error: unknown) {
    if (await nothingToStop(error, opts, deps)) {
      return false;
    }
    throw new NativeAuthoredProjectRestartError({
      phase: "stop",
      canceled:
        opts.signal?.aborted === true || opts.forceSignal?.aborted === true,
    });
  }
}

/**
 * Whole-project restart as owner-mediated stop followed by a fresh foreground up.
 * The stop half is the same authenticated `down` owner: it resolves only after
 * exact Removed and retirement, so nothing starts on refusal, uncertainty or
 * cancellation. The start half reuses the foreground `up` owner with the given
 * selection, so hooks and host processes run again as on `up`. Persistent data is
 * retained across the cycle; no volume or data identity changes.
 *
 * A project with nothing running and nothing retained has no generation to
 * stop (HACK-3004): the stop owner sent no request, and the read-only check
 * `down` uses finds no saved run, startup intent or owner record. The restart
 * is then the start half alone, as `restart` of a stopped project is on the
 * Compose engine. Every other stop refusal keeps the generation and starts
 * nothing.
 */
export async function restartNativeAuthoredProject(
  input: NativeAuthoredProjectRestartOptions
): Promise<number> {
  const deps = restartDependencies(input.dependencies);
  const opts = captureOptions(input);
  if (!validSelection(opts)) {
    throw new NativeAuthoredProjectRestartError({
      phase: "stop",
      canceled: opts.signal?.aborted === true,
    });
  }
  let retireNotice: (() => Promise<void>) | undefined;
  let retired: Promise<void> | undefined;
  try {
    const stopped = await stopGeneration(opts, deps, async (remainingMs) => {
      retireNotice = await publishLogRestart(opts.scope, remainingMs + 30_000);
    });
    // Only a settled stop proves authenticated Removed; a cancellation here starts nothing.
    if (opts.signal?.aborted || opts.forceSignal?.aborted) {
      throw new NativeAuthoredProjectRestartError({
        phase: stopped ? "start" : "stop",
        canceled: true,
      });
    }
    if (stopped) {
      opts.onStopped?.();
    } else {
      opts.onNothingRunning?.();
    }
    try {
      return await deps.serve({
        runtime: opts.runtime,
        scope: opts.scope,
        run: opts.run,
        profiles: opts.profiles,
        overlay: opts.overlay,
        httpsPort: opts.httpsPort,
        pool: opts.pool,
        images: opts.images,
        ...(opts.https === undefined ? {} : { https: opts.https }),
        ...(opts.exitOnOwnerLost === undefined
          ? {}
          : { exitOnOwnerLost: opts.exitOnOwnerLost }),
        ...(opts.exitOnPoolEnd === undefined
          ? {}
          : { exitOnPoolEnd: opts.exitOnPoolEnd }),
        startupTimeoutMs: opts.startupTimeoutMs,
        ...(opts.expectedStartTimeoutSeconds === undefined
          ? {}
          : { expectedStartTimeoutSeconds: opts.expectedStartTimeoutSeconds }),
        signal: opts.signal,
        forceSignal: opts.forceSignal,
        onReady: (selection, identity) => {
          retired = retireNotice?.();
          void retired?.catch(() => undefined);
          return opts.onReady?.(selection, identity);
        },
        onExitDiagnostic: opts.onExitDiagnostic,
        onHookDiagnostic: opts.onHookDiagnostic,
        onEnvironmentSelected: opts.onEnvironmentSelected,
      });
    } catch (error: unknown) {
      const startup =
        error instanceof NativeAuthoredProjectStartError ? error : undefined;
      throw new NativeAuthoredProjectRestartError({
        phase: "start",
        canceled: startup ? startup.canceled : opts.signal?.aborted === true,
        startup,
      });
    }
  } finally {
    await (retired ?? retireNotice?.());
  }
}
