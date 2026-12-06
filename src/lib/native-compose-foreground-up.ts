/**
 * Foreground `hack up` for a native-format project on the Compose backend.
 *
 * It composes three existing commands in one process and adds no saved state:
 * the start `hack up --detach` runs, then `hack logs --follow`, then, once a
 * signal ends the log follower, the owned stop `hack down` runs.
 *
 * Signals by phase:
 * - starting: the signal cancels the start, exactly as it cancels
 *   `hack up --detach`. No stop runs; the start reports its own outcome.
 * - following: the signal ends the log follower (it is forwarded to the
 *   follower, and the follower's cancellation is raised for a signal that
 *   arrives before the follower runs). The project is then stopped. In an
 *   interactive terminal the follower is the terminal's foreground process
 *   group, so Ctrl-C reaches the follower and never this process. The
 *   follower reports that cancellation, and it counts as the signal.
 * - stopping: a further signal cancels the stop, exactly as it cancels
 *   `hack down`.
 *
 * A log follower that ends without a signal (every container exited, or the
 * engine went away) leaves the project as it is and returns its exit code.
 */

/** 130 after SIGINT, 143 after SIGTERM. */
export type ForegroundSignalExit = 130 | 143;

export type NativeComposeForegroundUpSteps = {
  /** Start the whole project as `hack up --detach` does. */
  readonly start: (signal: AbortSignal) => Promise<number>;
  /** Print the started summary. */
  readonly started: (durationMs: number) => Promise<void>;
  /**
   * Follow logs until they end. The cancellation ends them after a signal.
   * `cancelled` is called when a signal ended the follower itself, which is
   * the only notice of a terminal Ctrl-C (see "following" above).
   */
  readonly follow: (
    signal: AbortSignal,
    cancelled: (exit: ForegroundSignalExit) => void
  ) => Promise<number>;
  /** Stop the project as `hack down` does. */
  readonly stop: (signal: AbortSignal) => Promise<number>;
  /** Print the stopped summary. */
  readonly stopped: (durationMs: number) => Promise<void>;
  /** Subscribe to SIGINT and SIGTERM; the result unsubscribes. */
  readonly onSignal: (
    handler: (exit: ForegroundSignalExit) => void
  ) => () => void;
  readonly now?: () => number;
};

export async function runNativeComposeForegroundUp(
  steps: NativeComposeForegroundUpSteps
): Promise<number> {
  const now = steps.now ?? (() => performance.now());
  const startCancel = new AbortController();
  const followCancel = new AbortController();
  const stopCancel = new AbortController();
  let phase: "starting" | "following" | "stopping" = "starting";
  let signalExit: ForegroundSignalExit | undefined;
  const unsubscribe = steps.onSignal((exit) => {
    signalExit ??= exit;
    if (phase === "starting") {
      startCancel.abort();
    } else if (phase === "following") {
      followCancel.abort();
    } else {
      stopCancel.abort();
    }
  });
  const interrupted = (): ForegroundSignalExit | undefined => signalExit;
  try {
    const startedAt = now();
    const startCode = await steps.start(startCancel.signal);
    if (startCode !== 0) {
      return startCode;
    }
    phase = "following";
    if (interrupted() === undefined) {
      await steps.started(now() - startedAt);
    }
    // A signal that lost the race with a finished start still stops it.
    let followCode = 0;
    if (interrupted() === undefined) {
      try {
        followCode = await steps.follow(followCancel.signal, (exit) => {
          signalExit ??= exit;
        });
      } catch (error: unknown) {
        // A follower the signal cut short may fail; the stop still runs.
        if (interrupted() === undefined) {
          throw error;
        }
      }
    }
    const exit = interrupted();
    if (exit === undefined) {
      return followCode;
    }
    phase = "stopping";
    const stoppingAt = now();
    const stopCode = await steps.stop(stopCancel.signal);
    if (stopCode !== 0) {
      return stopCode;
    }
    await steps.stopped(now() - stoppingAt);
    return exit;
  } finally {
    unsubscribe();
  }
}
