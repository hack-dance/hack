import { timedPhase } from "../lib/command-timings.ts";
import { isRecord } from "../lib/guards.ts";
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
  lock: withNativeRestartLock,
  load: loadNativeProjectRun,
  pending: loadNativeRestartIntent,
};

export async function tryNativeInPlaceRestart(opts: {
  readonly scope: NativeProjectRunScope;
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
  /** Start with `inPlaceRestart: run`; call `onDispatch` just before sending. */
  readonly start: (selected: {
    readonly run: NativeProjectRun;
    readonly onDispatch: () => void;
  }) => Promise<number>;
  readonly dependencies?: Partial<typeof DEFAULTS>;
}): Promise<number | undefined> {
  const deps = { ...DEFAULTS, ...opts.dependencies };
  return await deps.lock(opts.scope, async () => {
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
    try {
      return await timedPhase("cli.restart.inplace", () =>
        opts.start({
          run,
          onDispatch: () => {
            dispatched = true;
          },
        })
      );
    } catch (error) {
      if (error instanceof NativeInPlaceRestartIneligibleError) {
        return undefined;
      }
      const stopRequested =
        error instanceof NativeStartupCanceledError ||
        (error instanceof NativeRuntimeRequestError &&
          error.stopSignal !== undefined);
      if (!(dispatched || stopRequested)) {
        return undefined;
      }
      throw error;
    }
  });
}
