import { getString, isRecord } from "./guards.ts";
import type { ServiceMemberEvidence } from "./project-state.ts";

/** Docker's inspect State is current evidence; never parse prose from ps Status. */
export function readContainerState(
  value: unknown
): ServiceMemberEvidence | null {
  if (!isRecord(value)) {
    return null;
  }
  const state = getString(value, "Status") ?? null;
  if (state === null) {
    return null;
  }
  const status = isRecord(value.Health) ? value.Health.Status : undefined;
  const health =
    status === "healthy" || status === "starting" || status === "unhealthy"
      ? status
      : null;
  // A missing health check is valid. A check with an invalid result cannot
  // establish that a running member is ready, even on its first inspection.
  if (state === "running" && value.Health != null && health === null) {
    return null;
  }
  const exited = state === "exited" || state === "dead";
  const code = value.ExitCode;
  const started = getString(value, "StartedAt") ?? null;
  return {
    state,
    health,
    exitCode:
      exited && typeof code === "number" && Number.isSafeInteger(code)
        ? code
        : null,
    startedAt:
      started !== null &&
      !started.startsWith("0001-") &&
      Number.isFinite(Date.parse(started))
        ? started
        : null,
  };
}
