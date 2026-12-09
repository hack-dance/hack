import { isRecord } from "../../src/lib/guards.ts";
import {
  PROCESS_CENSUS_DEFAULT_TIMEOUT_MS,
  type ProcessIdentityRow,
  readProcessIdentities,
} from "../../src/lib/process-tree.ts";
import { selectLiveLifecycleGroups } from "../../src/lib/project-lifecycle-processes.ts";
import { type CliResult, expect } from "./harness.ts";

const RETIREMENT_TIMEOUT_MS = 5000;
const RETIREMENT_POLL_MS = 50;

/** Confirm that the group has no live members, even if its parent has yet to reap it. */
export async function expectLifecycleGroupRetired(opts: {
  readonly processGroupId: number;
  readonly message: string;
  readonly result: CliResult;
}): Promise<void> {
  const started = performance.now();
  const deadline = started + RETIREMENT_TIMEOUT_MS;
  let lastCensus: readonly ProcessIdentityRow[] = [];
  for (;;) {
    try {
      process.kill(-opts.processGroupId, 0);
    } catch (error) {
      if (isRecord(error) && error.code === "ESRCH") {
        return;
      }
      // An EPERM probe still needs a census, including for zombie groups on macOS.
      if (!(isRecord(error) && error.code === "EPERM")) {
        throw error;
      }
    }
    const identities = await readProcessIdentities({
      timeoutMs: Math.min(
        PROCESS_CENSUS_DEFAULT_TIMEOUT_MS,
        Math.max(1, Math.ceil(deadline - performance.now()))
      ),
    });
    if (identities.length > 0) {
      const liveGroups = selectLiveLifecycleGroups({
        groups: [opts.processGroupId],
        identities,
      });
      if (liveGroups.length === 0) {
        return;
      }
      lastCensus = identities;
    }
    const remaining = deadline - performance.now();
    if (remaining <= 0) {
      break;
    }
    await Bun.sleep(Math.min(RETIREMENT_POLL_MS, remaining));
  }

  const lastState = lastCensus
    .filter((row) => row.processGroupId === opts.processGroupId)
    .map((row) => `pid=${row.pid} stat=${row.zombie ? "Z" : "non-Z"}`)
    .join(", ");
  expect({
    that: false,
    message: `${opts.message} (pgid=${opts.processGroupId}, waited ${Math.round(performance.now() - started)}ms, last census: ${lastState || "unavailable"})`,
    result: opts.result,
  });
}
