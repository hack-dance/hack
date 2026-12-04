import { lstat, readdir, realpath } from "node:fs/promises";
import { join, relative } from "node:path";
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
 * A first run: the native home does not exist, the project scope is plain
 * (`.hack` or `.dev` is a real directory directly under the project root, not
 * a symlink), and the project holds no native state (`.hack/.internal` is
 * absent, or a real directory with no `native*` entry). Saved run, startup or
 * generation state under a missing home (for example after HACK_NATIVE_HOME
 * moved), an unusual scope, or anything inconclusive is not a first run: its
 * readers keep their own refusals.
 */
export async function nativeRuntimeFirstRun(opts: {
  readonly home: string;
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<boolean> {
  if (await nativeRuntimeIsSetUp(opts.home)) {
    return false;
  }
  try {
    const dir = await lstat(opts.projectDir);
    if (!dir.isDirectory() || dir.isSymbolicLink()) {
      return false;
    }
    const child = relative(
      await realpath(opts.projectRoot),
      await realpath(opts.projectDir)
    );
    if (child !== ".hack" && child !== ".dev") {
      return false;
    }
  } catch {
    return false;
  }
  const internal = join(opts.projectDir, ".internal");
  try {
    const info = await lstat(internal);
    if (!info.isDirectory() || info.isSymbolicLink()) {
      return false;
    }
    const entries = await readdir(internal);
    // Case-insensitive: on a case-insensitive file system (APFS default) the
    // readers' lowercase paths also resolve a mixed-case entry.
    return !entries.some((name) => name.toLowerCase().startsWith("native"));
  } catch (error: unknown) {
    return missing(error);
  }
}

/** The closed, stack-free refusal for a command that needs a set-up native runtime. */
export function nativeRuntimeNotSetUpError(): ClosedCliError {
  return new ClosedCliError(NATIVE_RUNTIME_NOT_SET_UP_MESSAGE);
}
