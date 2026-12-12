import { HackCliError } from "../lib/cli-result.ts";

/**
 * Opt-in single-project post-start guest page-cache reclaim experiment
 * (`HACK_NATIVE_POST_START_RECLAIM=1`, default OFF).
 *
 * Runtime subprocesses receive a closed system environment, so this flag must
 * be explicitly validated and forwarded to `runtime` and `graph` commands (and
 * foreground graph owners). Any value other than unset, empty, or `"1"` is
 * refused explicitly before any subprocess starts.
 */
export const NATIVE_POST_START_RECLAIM_SETTING =
  "HACK_NATIVE_POST_START_RECLAIM";

const REFUSAL =
  "HACK_NATIVE_POST_START_RECLAIM must be '1' (or unset); refusing invalid memory reclaim setting.";

export function nativePostStartReclaimEnvironment(
  args: readonly string[],
  env: Readonly<Record<string, string | undefined>> = process.env
): Record<string, string> {
  if (!(args[0] === "runtime" || args[0] === "graph")) {
    return {};
  }
  const raw = env[NATIVE_POST_START_RECLAIM_SETTING];
  if (raw === undefined || raw === "") {
    return {};
  }
  if (raw !== "1") {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: REFUSAL,
    });
  }
  return { [NATIVE_POST_START_RECLAIM_SETTING]: "1" };
}
