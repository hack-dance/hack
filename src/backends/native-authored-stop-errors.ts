/** No stop request was dispatched. This is a routing hint, never recovery proof. */
export class NativeAuthoredStopUnavailableError extends Error {
  constructor() {
    super(
      "Native stop owner is unavailable; values omitted. No stop request was dispatched."
    );
    this.name = "NativeAuthoredStopUnavailableError";
  }
}

/**
 * A stop request was dispatched, the owner's cleanup did not remove the run (its
 * pool stopped under it, for example), and the owner process then exited
 * (HACK-2715 review round 2). The run is retained for the dead-owner recovery;
 * this is a routing hint, never recovery proof.
 */
export class NativeAuthoredStopOwnerExitedError extends Error {
  constructor() {
    super(
      "Native stop owner exited without removing its run; the run is retained for recovery. Values omitted."
    );
    this.name = "NativeAuthoredStopOwnerExitedError";
  }
}

/**
 * The run's foreground `hack up` is gone and its graph owner was still running
 * when the bounded wait for its own retaining stop ended (HACK-2775). Nothing
 * was changed; once the owner exits, the same command finishes the stop. This
 * is a routing hint, never recovery proof.
 */
export class NativeAuthoredStopOwnerStillStoppingError extends Error {
  constructor() {
    super(
      "Native graph owner is still stopping after its foreground was lost; nothing was changed. Values omitted."
    );
    this.name = "NativeAuthoredStopOwnerStillStoppingError";
  }
}

/** Inspection or a settled selection found a journal; cleanup still needs its own proof. */
export class NativeAuthoredReservedStartError extends Error {
  constructor() {
    super(
      "Native startup has reserved runtime state; stored-generation recovery is required. Values omitted."
    );
    this.name = "NativeAuthoredReservedStartError";
  }
}

/**
 * A `hack down` that took over a lost frontend's stop ran the project's
 * `down.before`, and it failed (HACK-2780). As for the frontend's own stop, a
 * failed `down.before` vetoes the stop: nothing was stopped and the project
 * still runs. The phase is journaled and never runs again; the next `hack
 * down` stops the project without its down hooks, as a second Ctrl-C does.
 */
export class NativeAuthoredDownBeforeFailedError extends Error {
  constructor() {
    super("Native down.before failed; nothing was stopped. Values omitted.");
    this.name = "NativeAuthoredDownBeforeFailedError";
  }
}

/**
 * A lost frontend's graph owner still runs the project, and this command
 * may not take over its stop (`hack down --recover`, HACK-2780): plain `hack
 * down` does. Nothing was changed.
 */
export class NativeAuthoredTakeoverRequiredError extends Error {
  constructor() {
    super(
      "Native graph owner still runs after its foreground was lost; plain down stops it. Values omitted."
    );
    this.name = "NativeAuthoredTakeoverRequiredError";
  }
}

/**
 * The run's hook selection or authored identity changed since it started
 * (HACK-2780): a takeover never runs the edited hooks in place of the ones the
 * run started with. The phase is journaled as not run, so, as after a failed
 * `down.before`, the next `hack down` stops without down hooks.
 */
export class NativeAuthoredHookChangedError extends Error {
  constructor() {
    super(
      "Native hook selection changed since the run started; values omitted. No hook was run."
    );
    this.name = "NativeAuthoredHookChangedError";
  }
}

/**
 * A down hook of a lost frontend's stop has an intent and no known
 * completion: an earlier `hack down` was interrupted while it ran (HACK-2780).
 * No hook is replayed and no completion is inferred; the project keeps
 * running and its evidence is retained.
 */
export class NativeAuthoredHookUnknownError extends Error {
  constructor() {
    super(
      "Native down hook completion is unknown; nothing was replayed. Values omitted."
    );
    this.name = "NativeAuthoredHookUnknownError";
  }
}

/**
 * The run's inputs cannot be acquired for a takeover's down hook (HACK-2780):
 * its project file or environment selection cannot be read now. Nothing was
 * journaled or stopped; the same command works once they can be read again.
 */
export class NativeAuthoredHookInputsUnavailableError extends Error {
  constructor() {
    super(
      "Native hook inputs are unavailable; nothing was run. Values omitted."
    );
    this.name = "NativeAuthoredHookInputsUnavailableError";
  }
}
