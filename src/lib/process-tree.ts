import { childEnvironment } from "./child-environment.ts";
export type ProcessIdentityRow = {
  readonly pid: number;
  readonly parentPid: number;
  readonly birth: string;
  /** Kernel process group from the same observation as birth and zombie state. */
  readonly processGroupId?: number;
  /**
   * The process has exited but its parent has not reaped it yet (`ps` state
   * `Z`). A zombie runs no code and holds no listener; its PID cannot be
   * reused until it is reaped.
   */
  readonly zombie: boolean;
};
/** The default {@link readProcessIdentities} hang guard. */
export const PROCESS_CENSUS_DEFAULT_TIMEOUT_MS = 2000;

const IDENTITY_ROW = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(.+?)\s*$/;

/**
 * Capture only process identity and lineage; never command arguments or environment.
 *
 * `birth` is the `lstart` start time rendered in UTC with the C locale. `ps`
 * prints `lstart` in local time, so without a fixed zone two clients with
 * different `TZ` values, or one host whose zone changes, would see different
 * births for the same live process. Births may be persisted and compared across
 * processes, so the zone is pinned here (POSIX `UTC0` needs no zoneinfo).
 *
 * Zombie rows are kept and flagged, not dropped: each caller decides whether
 * an exited, unreaped process still counts for its purpose.
 *
 * `timeoutMs` is a hang guard: `ps` is killed after it and the read returns
 * `[]`. Callers whose budgets are documented in terms of the default keep it.
 */
export async function readProcessIdentities(
  opts: { readonly timeoutMs?: number } = {}
): Promise<ProcessIdentityRow[]> {
  try {
    const proc = Bun.spawn(
      ["ps", "-A", "-o", "pid=,ppid=,pgid=,stat=,lstart="],
      {
        env: childEnvironment({ ...process.env, LC_ALL: "C", TZ: "UTC0" }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "ignore",
        timeout: opts.timeoutMs ?? PROCESS_CENSUS_DEFAULT_TIMEOUT_MS,
      }
    );
    const output = await new Response(proc.stdout).text();
    if ((await proc.exited) !== 0) {
      return [];
    }
    return output.split("\n").flatMap((line) => {
      const match = IDENTITY_ROW.exec(line);
      return match
        ? [
            {
              pid: Number(match[1]),
              parentPid: Number(match[2]),
              processGroupId: Number(match[3]),
              birth: (match[5] ?? "").replace(/\s+/g, " "),
              zombie: (match[4] ?? "").startsWith("Z"),
            },
          ]
        : [];
    });
  } catch {
    return [];
  }
}

export function selectProcessTree(
  rows: readonly ProcessIdentityRow[],
  rootPid: number
): ProcessIdentityRow[] {
  const children = new Map<number, ProcessIdentityRow[]>();
  for (const row of rows) {
    const entries = children.get(row.parentPid) ?? [];
    entries.push(row);
    children.set(row.parentPid, entries);
  }
  const root = rows.find((row) => row.pid === rootPid);
  const tree = root ? [root] : [];
  const seen = new Set([rootPid]);
  for (const parent of tree) {
    for (const child of children.get(parent.pid) ?? []) {
      if (!seen.has(child.pid)) {
        seen.add(child.pid);
        tree.push(child);
      }
    }
  }
  return tree;
}

/**
 * Revalidate start times before signalling a captured tree, including
 * reparented descendants. A failed census signals nothing.
 */
export async function signalVerifiedProcessTree(
  tree: readonly ProcessIdentityRow[],
  signal: NodeJS.Signals,
  opts: { readonly censusTimeoutMs?: number } = {}
): Promise<void> {
  if (!tree.length) {
    return;
  }
  const live = new Map(
    (await readProcessIdentities({ timeoutMs: opts.censusTimeoutMs })).map(
      (row) => [row.pid, row.birth]
    )
  );
  for (const row of [...tree].reverse()) {
    if (live.get(row.pid) !== row.birth) {
      continue;
    }
    try {
      process.kill(row.pid, signal);
    } catch {
      /* Process already exited. */
    }
  }
}
