import {
  describeNativeSourceSize,
  type NativeSourceSize,
  nativeSourceSizeRemedy,
  readNativeSourceSize,
} from "../backends/native-project-source-size.ts";
import type {
  invokeNativeRuntime,
  NativeRuntimeSelection,
} from "../backends/native-runtime-client.ts";
import { nativeRuntimeIsSetUp } from "../backends/native-runtime-setup-state.ts";
import { HackCliError } from "./cli-result.ts";

/** Doctor check id for the native source content limit. */
export const NATIVE_SOURCE_CHECK = "native source size";

/**
 * JSON payload: sizes and project-relative paths of the selected source, measured by
 * the runtime from metadata only (no file contents).
 */
export type NativeSourceReport = NativeSourceSize;

/**
 * Predict the native up source limit refusal (HACK-1965). Over the limit is a
 * warning that names the largest directories and files and both remedies; a failed
 * measurement is a warning too, because native up runs the same measurement first.
 * Doctor does not review the Compose graph, so it reports the size for every native
 * project; up and restart apply the limit only to graphs that capture source.
 */
export async function checkNativeSourceSize(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly invoke?: typeof invokeNativeRuntime;
}): Promise<{
  readonly name: typeof NATIVE_SOURCE_CHECK;
  readonly status: "ok" | "warn";
  readonly message: string;
  readonly nativeSource?: NativeSourceReport;
}> {
  if (!(await nativeRuntimeIsSetUp(opts.runtime.home))) {
    return {
      name: NATIVE_SOURCE_CHECK,
      status: "warn",
      message:
        "The native runtime is not set up yet, so native source size was not measured. Run hack native setup, then hack doctor again.",
    };
  }
  let size: NativeSourceSize;
  try {
    size = await readNativeSourceSize(opts);
  } catch (error: unknown) {
    let detail = "Values omitted.";
    if (error instanceof HackCliError) {
      detail = `${error.code}: ${error.message}`;
    } else if (error instanceof Error) {
      detail = error.message;
    }
    return {
      name: NATIVE_SOURCE_CHECK,
      status: "warn",
      message: `Native source size could not be measured, so native up refuses before startup when a service bind-mounts project source or declares a dependency cache. ${detail}`,
    };
  }
  if (size.withinLimit) {
    return {
      name: NATIVE_SOURCE_CHECK,
      status: "ok",
      message: describeNativeSourceSize(size),
      nativeSource: size,
    };
  }
  return {
    name: NATIVE_SOURCE_CHECK,
    status: "warn",
    message: `${describeNativeSourceSize(size)} Native up and restart refuse source over the limit when a service bind-mounts project source or declares a dependency cache; image-only projects are not limited.${nativeSourceSizeRemedy(size)}`,
    nativeSource: size,
  };
}
