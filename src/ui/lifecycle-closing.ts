import {
  formatRouteStatusLines,
  type RouteStatus,
} from "../lib/route-status.ts";
import { createTextOutput, formatDuration } from "./text-output.ts";

export function selectLifecycleAddress(
  addresses: readonly string[],
  primaryHost: string | null
): string | undefined {
  const host = primaryHost?.toLowerCase();
  return (
    addresses.find((address) => URL.parse(address)?.hostname === host) ??
    addresses[0]
  );
}

export function writeLifecycleStarted(opts: {
  readonly url: string | undefined;
  readonly backend: "compose" | "native";
  readonly durationMs: number;
  readonly warming?: number;
  /** `restarted` after a restart; the default reads `up in`. */
  readonly verb?: "up" | "restarted";
  readonly routes?: readonly RouteStatus[];
}): void {
  const out = createTextOutput();
  const warming = opts.warming
    ? ` · ${opts.warming} ${opts.warming === 1 ? "route" : "routes"} warming`
    : "";
  out.line(
    `${opts.url ?? "no address"}  ${opts.verb ?? "up"} in ${formatDuration(opts.durationMs)} · ${opts.backend}${warming}`
  );
  if (opts.routes && opts.routes.length > 0) {
    for (const line of formatRouteStatusLines(opts.routes)) {
      out.line(line);
    }
  }
}

export function writeLifecycleStopped(
  durationMs: number,
  opts?: { readonly retained?: boolean; readonly unchanged?: boolean }
): void {
  const duration = formatDuration(durationMs);
  createTextOutput().stepRows([])({
    status: "ok",
    name: opts?.unchanged ? "nothing changed" : "services",
    result: opts?.unchanged
      ? duration
      : `stopped · ${opts?.retained ? "data retained · " : ""}${duration}`,
  });
}

/**
 * The line after the stopped line of `hack down --remove-data`: how many data
 * volumes it removed, or that the project had none.
 */
export function writeLifecycleDataRemoved(count: number): void {
  createTextOutput().stepRows([])({
    status: "ok",
    name: "data",
    result:
      count === 0
        ? "no data volumes"
        : `removed · ${count} ${count === 1 ? "volume" : "volumes"}`,
  });
}
