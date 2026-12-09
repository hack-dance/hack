import type { StopKillTimeoutEntry } from "./down-kill-timeouts.ts";
import { runtimeHostMetadataComposeProject } from "./runtime-host-metadata.ts";

/**
 * What `hack down` or `hack down --recover` did for a native-format project
 * on the native engine (HACK-3003).
 *
 * - `stopped`: the run's owner stopped the project; data is retained.
 * - `recovered`: a run whose owner or foreground was lost was ended by this
 *   command; data is retained.
 * - `start_retired`: a start that never reserved runtime state was retired.
 * - `lease_released`: only a recorded HTTPS lease of an earlier run was left,
 *   and it was released.
 * - `nothing_retained`: the project has no native state (it never started, or
 *   it is already stopped); nothing was changed.
 */
export type NativeAuthoredDownOutcome =
  | "stopped"
  | "recovered"
  | "start_retired"
  | "lease_released"
  | "nothing_retained";

/** The line a text `hack down` prints for each outcome but `stopped`. */
export const NATIVE_AUTHORED_DOWN_NOTES: Readonly<
  Record<Exclude<NativeAuthoredDownOutcome, "stopped">, string>
> = {
  recovered: "Selected native project recovered; persistent data is retained.",
  start_retired:
    "Retired an incomplete native startup that never reserved runtime state; nothing else was changed.",
  lease_released:
    "Released the native HTTPS lease an earlier run of this project left recorded; nothing else was retained.",
  nothing_retained:
    "Nothing to recover: no native project state is retained for this selection; nothing was changed.",
};

/**
 * The services a stop of a ready run ends: every service of its receipt that
 * is not a finished job, as `hack up --json` lists them under `started`.
 */
export function nativeAuthoredRunningServices(
  readiness: Readonly<Record<string, unknown>>
): string[] {
  return Object.keys(readiness)
    .filter((name) => readiness[name] !== "completed")
    .sort();
}

/**
 * The `data` of `hack down --json` for a native-format project: the fields
 * the Compose engine reports for a stop (`action`, `project`, `branch`,
 * `composeProject`, `services`, `durationMs`) and `outcome`.
 * `services.stopped` names the services of the run this command ended; it is
 * empty when no run was ended.
 */
export function nativeAuthoredDownData(opts: {
  readonly projectName: string;
  readonly branch: string | null;
  readonly outcome: NativeAuthoredDownOutcome;
  /** The services of the saved ready run, read before the stop. */
  readonly running: readonly string[];
  readonly killTimeouts?: readonly StopKillTimeoutEntry[];
  readonly durationMs: number;
}) {
  const ended = opts.outcome === "stopped" || opts.outcome === "recovered";
  return {
    action: "down" as const,
    project: opts.projectName,
    branch: opts.branch,
    composeProject: runtimeHostMetadataComposeProject(opts),
    services: {
      started: [],
      completed: [],
      stopped: ended ? [...opts.running].sort() : [],
      failed: [],
    },
    ...(ended && opts.killTimeouts && opts.killTimeouts.length > 0
      ? { killTimeouts: [...opts.killTimeouts] }
      : {}),
    outcome: opts.outcome,
    durationMs: Math.max(0, Math.round(opts.durationMs)),
  };
}
