import { lstat, readdir } from "node:fs/promises";
import { join } from "node:path";
import { ClosedCliError } from "../lib/cli-result.ts";

/**
 * Whether the native runtime has been set up for this Hack home (HACK-2883).
 * `hack native setup` creates the native home; before it runs, nothing can
 * have started, and commands that read native state say so and point to the
 * setup command instead of treating the missing home as unsafe state.
 */
export const NATIVE_RUNTIME_NOT_SET_UP_MESSAGE =
  "The native runtime is not set up yet. Run hack native setup, then try again.";

function missing(error: unknown): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    "code" in error &&
    error.code === "ENOENT"
  );
}

/** False only when the native home does not exist; any other state is left to its reader. */
export async function nativeRuntimeIsSetUp(home: string): Promise<boolean> {
  try {
    await lstat(home);
    return true;
  } catch (error: unknown) {
    return !missing(error);
  }
}

/**
 * A first run: the native home does not exist and the project holds no
 * native state (`.hack/.internal/native-*`). Saved run, startup or generation
 * state under a missing home (for example after HACK_NATIVE_HOME moved) is not
 * a first run: its readers keep their own refusals. Anything inconclusive is
 * not a first run either.
 */
export async function nativeRuntimeFirstRun(opts: {
  readonly home: string;
  readonly projectDir: string;
}): Promise<boolean> {
  if (await nativeRuntimeIsSetUp(opts.home)) {
    return false;
  }
  try {
    const entries = await readdir(join(opts.projectDir, ".internal"));
    return !entries.some((name) => name.startsWith("native"));
  } catch (error: unknown) {
    return missing(error);
  }
}

/** The closed, stack-free refusal for a command that needs a set-up native runtime. */
export function nativeRuntimeNotSetUpError(): ClosedCliError {
  return new ClosedCliError(NATIVE_RUNTIME_NOT_SET_UP_MESSAGE);
}
