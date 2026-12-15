import {
  formatRouteStatusLines,
  type RouteStatus,
} from "../lib/route-status.ts";
import { createTextOutput, formatDuration } from "./text-output.ts";

type StopKillTimeoutEntry =
  import("../lib/down-kill-timeouts.ts").StopKillTimeoutEntry;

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

/**
 * Formats and writes a warning summary for services that did not exit on
 * SIGTERM and waited out the stop grace period before SIGKILL (HACK-3251).
 */
export function writeLifecycleKillTimeouts(
  killTimeouts: readonly StopKillTimeoutEntry[],
  opts?: { readonly write?: (text: string) => void }
): void {
  if (killTimeouts.length === 0) {
    return;
  }
  const out = createTextOutput(opts?.write ? { write: opts.write } : {});
  const summary = killTimeouts
    .map((entry) => `${entry.service} (${formatDuration(entry.waitMs)})`)
    .join(", ");
  out.stepRows([])({
    status: "warn",
    name: "kill timeout",
    result: `${summary} did not exit on its stop signal`,
  });
  out.line(
    "Handle SIGTERM / stop_signal (or use init: true / exec form) or set a shorter stop_grace_period / shutdown.grace.",
    "dim"
  );
}

export function writeLifecycleStopped(
  durationMs: number,
  opts?: {
    readonly retained?: boolean;
    readonly unchanged?: boolean;
    readonly killTimeouts?: readonly StopKillTimeoutEntry[];
  }
): void {
  const duration = formatDuration(durationMs);
  createTextOutput().stepRows([])({
    status: "ok",
    name: opts?.unchanged ? "nothing changed" : "services",
    result: opts?.unchanged
      ? duration
      : `stopped · ${opts?.retained ? "data retained · " : ""}${duration}`,
  });
  if (opts?.killTimeouts && opts.killTimeouts.length > 0) {
    writeLifecycleKillTimeouts(opts.killTimeouts);
  }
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
