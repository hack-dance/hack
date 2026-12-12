import type { LifecycleSupervisorReceipt } from "./lifecycle-supervisor.ts";

/**
 * An unknown native stop is an observation, not a completed shutdown. Retry the
 * same ownership token within one budget, including time spent in native stop
 * admission, TERM/grace/KILL and confirmation. Only proven absence releases the
 * caller's ownership; an expired budget or refused request leaves it intact.
 */
export async function confirmLifecycleSupervisorStop(opts: {
  readonly attempt: (
    remainingMs: number
  ) => Promise<LifecycleSupervisorReceipt>;
  readonly timeoutMs: number;
  readonly now?: () => number;
  readonly sleep?: (ms: number) => Promise<void>;
}): Promise<LifecycleSupervisorReceipt> {
  const now = opts.now ?? (() => performance.now());
  const sleep = opts.sleep ?? ((ms) => Bun.sleep(ms));
  const deadline = now() + opts.timeoutMs;
  let pollMs = 50;
  for (;;) {
    const remainingMs = deadline - now();
    if (remainingMs <= 0) {
      throw unconfirmed();
    }
    const receipt = await opts.attempt(remainingMs);
    if (
      receipt.outcome === "stopped" &&
      receipt.liveProcessNames.length === 0 &&
      receipt.unknownProcessNames.length === 0 &&
      now() <= deadline
    ) {
      return receipt;
    }
    // Native stop work can finish before the final receipt's fresh census
    // succeeds. A stopped outcome with unknown/live members is still pending.
    const retryableUnknown =
      receipt.outcome === "unknown" &&
      [
        "stop-incomplete",
        "stop-lock-wait-expired",
        "receipt-read-failed",
        "io-error",
      ].includes(receipt.reason ?? "");
    if (!retryableUnknown && receipt.outcome !== "stopped") {
      throw unconfirmed();
    }
    const remainingAfterAttempt = deadline - now();
    if (remainingAfterAttempt <= 0) {
      throw unconfirmed();
    }
    await sleep(Math.min(pollMs, remainingAfterAttempt));
    pollMs = Math.min(pollMs * 2, 1000);
  }
}

function unconfirmed(): Error {
  return new Error(
    "Lifecycle supervisor shutdown could not be confirmed; ownership was retained."
  );
}
