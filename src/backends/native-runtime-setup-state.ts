import { lstat } from "node:fs/promises";
import { ClosedCliError } from "../lib/cli-result.ts";

/**
 * Whether the native runtime has been set up for this Hack home (HACK-2883).
 * `hack native setup` creates the native home; before it runs, nothing can
 * have started, and commands that read native state say so and point to the
 * setup command instead of treating the missing home as unsafe state.
 */
export const NATIVE_RUNTIME_NOT_SET_UP_MESSAGE =
  "The native runtime is not set up yet. Run hack native setup, then try again.";

/** False only when the native home does not exist yet; any other state is left to its reader. */
export async function nativeRuntimeIsSetUp(home: string): Promise<boolean> {
  try {
    await lstat(home);
    return true;
  } catch (error: unknown) {
    return !(
      typeof error === "object" &&
      error !== null &&
      "code" in error &&
      error.code === "ENOENT"
    );
  }
}

/** The closed, stack-free refusal for a command that needs a set-up native runtime. */
export function nativeRuntimeNotSetUpError(): ClosedCliError {
  return new ClosedCliError(NATIVE_RUNTIME_NOT_SET_UP_MESSAGE);
}
