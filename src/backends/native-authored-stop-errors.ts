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
