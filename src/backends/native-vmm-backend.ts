import { HackCliError } from "../lib/cli-result.ts";

/**
 * The VM backend selector the runtime reads at `runtime up`: `smolvm` (the
 * default) or `hack-vmm` (Stage 1 opt-in). Any other non-empty value is
 * refused explicitly instead of silently falling back to SmolVM.
 */
export const NATIVE_VMM_BACKEND_SETTING = "HACK_NATIVE_VMM";

/** Optional absolute path override for the `hack-vmm` executable. */
export const NATIVE_VMM_BINARY_SETTING = "HACK_VMM_BINARY";

/** Optional absolute path override for `libkrun` (`libkrun.dylib` / `libkrun.so`). */
export const NATIVE_VMM_LIBKRUN_SETTING = "HACK_VMM_LIBKRUN";

const REFUSAL =
  "HACK_NATIVE_VMM must be 'smolvm' or 'hack-vmm'; refusing silent fallback.";

/**
 * The environment addition for one runtime request. Runtime subprocesses get a
 * closed system environment, so the Stage 1 VM backend selector and its path
 * overrides are forwarded to `runtime up` only, and to nothing else. An
 * invalid `HACK_NATIVE_VMM` value throws before any subprocess starts.
 */
export function nativeVmmBackendEnvironment(
  args: readonly string[],
  env: Readonly<Record<string, string | undefined>> = process.env
): Record<string, string> {
  if (!(args[0] === "runtime" && args[1] === "up")) {
    return {};
  }
  const backend = env[NATIVE_VMM_BACKEND_SETTING];
  if (backend === undefined || backend === "") {
    return {};
  }
  if (!(backend === "smolvm" || backend === "hack-vmm")) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: REFUSAL,
    });
  }
  const forwarded: Record<string, string> = {
    [NATIVE_VMM_BACKEND_SETTING]: backend,
  };
  if (backend === "hack-vmm") {
    const binary = env[NATIVE_VMM_BINARY_SETTING];
    if (binary !== undefined) {
      forwarded[NATIVE_VMM_BINARY_SETTING] = binary;
    }
    const libkrun = env[NATIVE_VMM_LIBKRUN_SETTING];
    if (libkrun !== undefined) {
      forwarded[NATIVE_VMM_LIBKRUN_SETTING] = libkrun;
    }
  }
  return forwarded;
}
