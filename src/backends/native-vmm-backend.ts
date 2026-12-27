import { HackCliError } from "../lib/cli-result.ts";

/**
 * The VM backend selector the runtime reads (`hack-vmm`, the sole native VMM
 * backend). Any other non-empty value is refused explicitly instead of silently
 * falling back.
 */
export const NATIVE_VMM_BACKEND_SETTING = "HACK_NATIVE_VMM";

/** Optional absolute path override for the `hack-vmm` executable. */
export const NATIVE_VMM_BINARY_SETTING = "HACK_VMM_BINARY";

/** Optional absolute path override for `libkrun` (`libkrun.dylib` / `libkrun.so`). */
export const NATIVE_VMM_LIBKRUN_SETTING = "HACK_VMM_LIBKRUN";

/** Optional absolute path override for the static Linux `hack-vm-agent` binary. */
export const NATIVE_VMM_AGENT_SETTING = "HACK_VM_AGENT_BINARY";

/** Optional absolute path override for the `hack-image-store` CLI binary. */
export const NATIVE_VMM_IMAGE_STORE_SETTING = "HACK_IMAGE_STORE_BINARY";

/**
 * Caller override for returning a Direct VM's freed memory to the host. `hack-vmm`
 * owns the default (on) and the accepted values. Pools use their recorded policy.
 */
export const DIRECT_BALLOON_RECLAIM_SETTING = "SMOLVM_BALLOON_RECLAIM";

const REFUSAL =
  "HACK_NATIVE_VMM must be 'hack-vmm' (or unset); 'smolvm' has been removed.";

/**
 * The environment addition for one runtime request. Runtime subprocesses get a
 * closed system environment, so the VM backend selector and `hack-vmm` path
 * overrides are forwarded to runtime, graph and `direct-vmm` commands. An
 * invalid `HACK_NATIVE_VMM` value throws before any subprocess starts.
 */
export function nativeVmmBackendEnvironment(
  args: readonly string[],
  env: Readonly<Record<string, string | undefined>> = process.env
): Record<string, string> {
  if (
    !(args[0] === "runtime" || args[0] === "graph" || args[0] === "direct-vmm")
  ) {
    return {};
  }
  const raw = env[NATIVE_VMM_BACKEND_SETTING];
  const backend = raw === undefined || raw === "" ? "hack-vmm" : raw;
  if (backend !== "hack-vmm") {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: REFUSAL,
    });
  }
  const forwarded: Record<string, string> = {};
  if (raw !== undefined && raw !== "") {
    forwarded[NATIVE_VMM_BACKEND_SETTING] = backend;
  }
  for (const key of [
    NATIVE_VMM_BINARY_SETTING,
    NATIVE_VMM_LIBKRUN_SETTING,
    NATIVE_VMM_AGENT_SETTING,
    NATIVE_VMM_IMAGE_STORE_SETTING,
    ...(args[0] === "direct-vmm" ? [DIRECT_BALLOON_RECLAIM_SETTING] : []),
  ]) {
    const value = env[key];
    if (value !== undefined) {
      forwarded[key] = value;
    }
  }
  return forwarded;
}
