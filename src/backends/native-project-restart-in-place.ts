import { beginUpTiming } from "../lib/command-timings.ts";
import { isRecord } from "../lib/guards.ts";
import { readLifecycleState } from "../lib/lifecycle-runtime.ts";
import { NativeInPlaceRestartFailedError } from "../lib/native-in-place-restart-failure.ts";
import { listSharedHelpersHeld } from "../lib/project-shared-helpers.ts";
import { nativeRestartStopSignals } from "./native-project-restart.ts";
import { nativeRestartSelection } from "./native-project-restart-preflight.ts";
import {
  loadNativeProjectRun,
  loadNativeRestartIntent,
  type NativeProjectRun,
  type NativeProjectRunScope,
  withNativeRestartLock,
} from "./native-project-run.ts";
import {
  NativeInPlaceRestartIneligibleError,
  NativeStartupCanceledError,
} from "./native-project-start.ts";
import { NativeRuntimeRequestError } from "./native-runtime-client.ts";

/**
 * Experimental in-place native restart (HACK-3478), off by default.
 *
 * A detached run's live graph owner stops every owned container without
 * removing it and starts the same containers again in graph order. The old
 * run, its frontend, HTTPS lease, publications, volumes and staged private
 * input stay; no new owner starts. The owner refuses before any effect unless
 * the reviewed input, private values (compared by a keyed digest inside the
 * owner), images, source binding and service set are exactly those it runs.
 *
 * Fallback contract: `undefined` means nothing was changed and the caller runs
 * the full restart. That happens only when the run is not eligible here, when
 * selection failed before the request was sent, or when the owner refused it
 * with its pre-effect code. A stop request, an ambiguous reply or any failure
 * after the request was sent is thrown and never falls back.
 */
export const NATIVE_IN_PLACE_RESTART_ENV = "HACK_NATIVE_IN_PLACE_RESTART";

export function nativeInPlaceRestartRequested(
  env: Readonly<Record<string, string | undefined>> = process.env
): boolean {
  return env[NATIVE_IN_PLACE_RESTART_ENV] === "1";
}

/**
 * Lifecycle hooks, processes and shared helpers run around today's stop and
 * start; a project that declares any keeps the full restart.
 */
export function nativeInPlaceRestartLifecycleEligible(
  lifecycle: unknown
): boolean {
  const empty = (value: unknown): boolean => {
    if (value === undefined || value === null) {
      return true;
    }
    if (Array.isArray(value)) {
      return value.length === 0;
    }
    if (isRecord(value)) {
      return Object.values(value).every(empty);
    }
    return false;
  };
  return empty(lifecycle);
}

/**
 * Confirm neither the current config nor the running owner holds lifecycle
 * processes or shared helpers (including declarations removed from
 * `hack.config.json` after startup). Unreadable lifecycle state fails closed
 * and falls back to the full restart.
 */
export async function nativeInPlaceRestartOwnerLifecycleEligible(opts: {
  readonly lifecycle: unknown;
  readonly projectDir: string;
  readonly composeProject: string;
  readonly readLifecycle?: typeof readLifecycleState;
  readonly listHelpers?: typeof listSharedHelpersHeld;
}): Promise<boolean> {
  if (!nativeInPlaceRestartLifecycleEligible(opts.lifecycle)) {
    return false;
  }
  const readLifecycle = opts.readLifecycle ?? readLifecycleState;
  const listHelpers = opts.listHelpers ?? listSharedHelpersHeld;
  try {
    const [entries, heldHelpers] = await Promise.all([
      readLifecycle({ projectDir: opts.projectDir, readOnly: true }),
      listHelpers({ helpers: undefined, composeProject: opts.composeProject }),
    ]);
    if (entries.some((entry) => entry.composeProject === opts.composeProject)) {
      return false;
    }
    if (heldHelpers.length > 0) {
      return false;
    }
    return true;
  } catch {
    return false;
  }
}

/**
 * Stop requests of an in-place attempt. Before hand-off a request aborts the
 * attempt's signal. From hand-off the start's own handling owns requests; the
 * listeners stay installed (so no request ends the process with the restart
 * lock held while the start's handlers are already gone) but only record it,
 * and a recorded request forbids any fallback.
 */
export function nativeInPlaceStopSignals() {
  const restart = nativeRestartStopSignals();
  let handedOff = false;
  let requestedAfterHandOff = false;
  const controller = new AbortController();
  restart.signal.addEventListener(
    "abort",
    () => {
      if (handedOff) {
        requestedAfterHandOff = true;
      } else {
        controller.abort();
      }
    },
    { once: true }
  );
  return {
    signal: controller.signal,
    interruptedExit: restart.interruptedExit,
    handOff: () => {
      handedOff = true;
    },
    stopRequested: () => controller.signal.aborted || requestedAfterHandOff,
    dispose: restart.dispose,
  };
}

const DEFAULTS = {
  signals: nativeInPlaceStopSignals,
  lock: withNativeRestartLock,
  load: loadNativeProjectRun,
  pending: loadNativeRestartIntent,
};

/** The detached run an in-place restart may select, or none (full restart). */
async function selectInPlaceRun(opts: {
  readonly scope: NativeProjectRunScope;
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
  readonly ownerLifecycleEligible?: () => Promise<boolean>;
  readonly deps: typeof DEFAULTS;
}): Promise<NativeProjectRun | undefined> {
  // A pending restart is resumed by the full path, as before.
  if (await opts.deps.pending(opts.scope)) {
    return undefined;
  }
  const run = await opts.deps.load(opts.scope);
  if (!run || run.detached !== true) {
    return undefined;
  }
  if (
    opts.ownerLifecycleEligible &&
    !(await opts.ownerLifecycleEligible().catch(() => false))
  ) {
    return undefined;
  }
  try {
    nativeRestartSelection({
      run,
      envName: opts.envName,
      profiles: opts.profiles,
    });
  } catch {
    // The full restart reports a changed selection itself.
    return undefined;
  }
  return run;
}

/** The report of a settled rollback once the run's ordinary stop finished. */
async function settledRollback(
  settle: (run: NativeProjectRun) => Promise<boolean>,
  run: NativeProjectRun
): Promise<NativeInPlaceRestartFailedError> {
  const settled = await settle(run).catch(() => false);
  return new NativeInPlaceRestartFailedError(
    settled ? "rolled_back" : "incomplete"
  );
}

/**
 * What a failed attempt means: `fallback` only when nothing was sent (and no
 * stop was requested) or the owner refused before any effect; `exit` for a
 * stop request that came before dispatch; otherwise the error stands.
 */
function classifyInPlaceFailure(opts: {
  readonly error: unknown;
  readonly dispatched: boolean;
  readonly aborted: boolean;
}): "fallback" | "exit" | "throw" {
  const { error, dispatched, aborted } = opts;
  const stopRequested =
    aborted ||
    error instanceof NativeStartupCanceledError ||
    (error instanceof NativeRuntimeRequestError &&
      error.stopSignal !== undefined);
  if (stopRequested) {
    // Nothing was sent: the graph is unchanged and still running.
    return !dispatched && aborted ? "exit" : "throw";
  }
  if (error instanceof NativeInPlaceRestartIneligibleError || !dispatched) {
    return "fallback";
  }
  return "throw";
}

/**
 * Stop handling is installed before the restart lock is taken: the lock is a
 * directory, so a default-terminated process would leave it held. A stop
 * request before dispatch ends the attempt with its interrupted exit and
 * never falls back; after dispatch the start's own handling owns it.
 */
export async function tryNativeInPlaceRestart(opts: {
  readonly scope: NativeProjectRunScope;
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
  readonly ownerLifecycleEligible?: () => Promise<boolean>;
  /**
   * Start with `inPlaceRestart: run` and `signal`; call `onDispatch` just
   * before sending and `onApplied` once the owner confirmed the restart.
   */
  readonly start: (selected: {
    readonly run: NativeProjectRun;
    readonly signal: AbortSignal;
    readonly onDispatch: () => void;
    readonly onApplied: () => void;
    /** The start installed its own stop handling. */
    readonly onHandOff: () => void;
  }) => Promise<number>;
  /**
   * After the owner's settled rollback (services stopped again): stop the run
   * the ordinary way and wait for its frontend's finalization, so the report
   * that names `hack up` is made only once nothing else is still stopping it.
   * Resolves `true` when that stop was confirmed.
   */
  readonly settleRolledBack: (run: NativeProjectRun) => Promise<boolean>;
  readonly dependencies?: Partial<typeof DEFAULTS>;
}): Promise<number | undefined> {
  const deps = { ...DEFAULTS, ...opts.dependencies };
  const stop = deps.signals();
  try {
    const outcome = await deps.lock(opts.scope, async () => {
      if (stop.stopRequested()) {
        return stop.interruptedExit();
      }
      const run = await selectInPlaceRun({ ...opts, deps });
      // Selection awaited: a stop request that arrived meanwhile wins.
      if (stop.stopRequested()) {
        return stop.interruptedExit();
      }
      if (!run) {
        return undefined;
      }
      let dispatched = false;
      // Ended at the owner's confirmation, before ready closes a detached
      // owner's timing relay: present only when the restart applied in place.
      const endTiming = beginUpTiming("cli.restart.inplace");
      try {
        return await opts.start({
          run,
          signal: stop.signal,
          onDispatch: () => {
            dispatched = true;
          },
          onApplied: () => endTiming?.(),
          onHandOff: stop.handOff,
        });
      } catch (error) {
        if (
          error instanceof NativeInPlaceRestartFailedError &&
          error.outcome === "rolled_back"
        ) {
          throw await settledRollback(opts.settleRolledBack, run);
        }
        const outcome = classifyInPlaceFailure({
          error,
          dispatched,
          aborted: stop.stopRequested(),
        });
        if (outcome === "exit") {
          return stop.interruptedExit();
        }
        if (outcome === "fallback") {
          return undefined;
        }
        throw error;
      }
    });
    // A stop request during the lock's release still forbids the fallback.
    if (outcome === undefined && stop.stopRequested()) {
      return stop.interruptedExit();
    }
    return outcome;
  } finally {
    stop.dispose();
  }
}
