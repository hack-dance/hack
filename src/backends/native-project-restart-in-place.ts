import { beginUpTiming } from "../lib/command-timings.ts";
import { isRecord } from "../lib/guards.ts";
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

const DEFAULTS = {
  signals: nativeRestartStopSignals,
  lock: withNativeRestartLock,
  load: loadNativeProjectRun,
  pending: loadNativeRestartIntent,
};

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
  /**
   * Start with `inPlaceRestart: run` and `signal`; call `onDispatch` just
   * before sending and `onApplied` once the owner confirmed the restart.
   */
  readonly start: (selected: {
    readonly run: NativeProjectRun;
    readonly signal: AbortSignal;
    readonly onDispatch: () => void;
    readonly onApplied: () => void;
  }) => Promise<number>;
  readonly dependencies?: Partial<typeof DEFAULTS>;
}): Promise<number | undefined> {
  const deps = { ...DEFAULTS, ...opts.dependencies };
  const stop = deps.signals();
  try {
    return await deps.lock(opts.scope, async () => {
      if (stop.signal.aborted) {
        return stop.interruptedExit();
      }
      // A pending restart is resumed by the full path, as before.
      if (await deps.pending(opts.scope)) {
        return undefined;
      }
      const run = await deps.load(opts.scope);
      if (!run || run.detached !== true) {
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
        });
      } catch (error) {
        const stopRequested =
          stop.signal.aborted ||
          error instanceof NativeStartupCanceledError ||
          (error instanceof NativeRuntimeRequestError &&
            error.stopSignal !== undefined);
        if (stopRequested) {
          if (!dispatched && stop.signal.aborted) {
            // Nothing was sent: the graph is unchanged and still running.
            return stop.interruptedExit();
          }
          throw error;
        }
        if (error instanceof NativeInPlaceRestartIneligibleError) {
          return undefined;
        }
        if (!dispatched) {
          return undefined;
        }
        throw error;
      }
    });
  } finally {
    stop.dispose();
  }
}
