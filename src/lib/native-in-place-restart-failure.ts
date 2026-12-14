import { HackCliError } from "./cli-result.ts";

/**
 * Closed outcomes of an experimental in-place restart (HACK-3478) that was
 * sent and did not succeed. Each has one fixed report, so the same code and
 * sentence reach a foreground command and a detached launcher (across IPC
 * only the outcome travels, never error text).
 * - `rolled_back`: the owner confirmed its rollback settled and the run was
 *   then stopped the ordinary way (its frontend finalized); data retained.
 * - `incomplete`: the owner could not confirm its rollback.
 * - `unconfirmed`: no confirmed owner outcome (a lost reply, or a failure
 *   without a confirmed rollback); no state is claimed.
 * - `unverified`: every service restarted, but a route or published port did
 *   not answer; the services keep running.
 */
export const NATIVE_IN_PLACE_RESTART_FAILED = "native_in_place_restart_failed";

export const NATIVE_IN_PLACE_RESTART_OUTCOMES = [
  "rolled_back",
  "incomplete",
  "unconfirmed",
  "unverified",
] as const;
export type NativeInPlaceRestartOutcome =
  (typeof NATIVE_IN_PLACE_RESTART_OUTCOMES)[number];

const REPORTS: Record<
  NativeInPlaceRestartOutcome,
  {
    readonly code: "E_STARTUP_INCOMPLETE" | "E_RECOVERY_REQUIRED";
    readonly message: string;
  }
> = {
  rolled_back: {
    code: "E_STARTUP_INCOMPLETE",
    message:
      "Native in-place restart stopped the services, but they did not all become ready within the start budget or could not be started; the project was stopped with data retained. Run hack up to start it again.",
  },
  incomplete: {
    code: "E_RECOVERY_REQUIRED",
    message:
      "Native in-place restart failed after it stopped the services and could not confirm its rollback; some services may be stopped. Data is retained. Run hack down, then hack up.",
  },
  unconfirmed: {
    code: "E_RECOVERY_REQUIRED",
    message:
      "Native in-place restart was sent, but its outcome is unconfirmed; services may be stopped. Data is retained. Check hack ps; if services are not running, run hack down, then hack up.",
  },
  unverified: {
    code: "E_STARTUP_INCOMPLETE",
    message:
      "Native in-place restart restarted every service, but readiness was not verified: a route or published port did not answer. The services keep running. Check hack ps and hack logs, or run hack down.",
  },
};

export class NativeInPlaceRestartFailedError extends HackCliError {
  readonly outcome: NativeInPlaceRestartOutcome;
  constructor(outcome: NativeInPlaceRestartOutcome) {
    super({
      ...REPORTS[outcome],
      detail: { nativeCode: NATIVE_IN_PLACE_RESTART_FAILED, outcome },
    });
    this.name = "NativeInPlaceRestartFailedError";
    this.outcome = outcome;
  }
}

export function isNativeInPlaceRestartOutcome(
  value: unknown
): value is NativeInPlaceRestartOutcome {
  return (
    typeof value === "string" &&
    (NATIVE_IN_PLACE_RESTART_OUTCOMES as readonly string[]).includes(value)
  );
}
