import { writeSync } from "node:fs";

/** Public facts from one timed-out Docker read. Inspect targets use short IDs or matchable volume-name fingerprints. */
export type NativeComposeReadTimeout = {
  readonly read: `${"container" | "network" | "volume"} ${"ls" | "inspect"}`;
  readonly targets?: readonly string[];
  readonly target_count?: number;
  readonly duration_ms: number;
  readonly remaining_ms: number;
  readonly attempt: 0 | 1 | 2;
};

const timeouts = new WeakMap<object, NativeComposeReadTimeout>();
const DOCKER_ID = /^[a-f0-9]{64}$/;

/** Only the ownership scan issues these facts, at its actual child timeout. */
export function recordNativeComposeReadTimeout(opts: {
  readonly error: object;
  readonly args: readonly string[];
  readonly durationMs: number;
  readonly remainingMs: number;
  readonly attempt: NativeComposeReadTimeout["attempt"];
}): void {
  const [kind, action] = opts.args;
  if (
    !(
      (kind === "container" || kind === "network" || kind === "volume") &&
      (action === "ls" || action === "inspect")
    )
  ) {
    return;
  }
  // Ownership inspect argv is kind, inspect, --format, fixed template, then
  // the batch of validated IDs (volume targets are names, so fingerprint them).
  const ids = action === "inspect" ? opts.args.slice(4) : [];
  const targets = ids
    .slice(0, 8)
    .map((id) =>
      kind !== "volume" && DOCKER_ID.test(id)
        ? id.slice(0, 12)
        : new Bun.CryptoHasher("sha256").update(id).digest("hex").slice(0, 12)
    );
  timeouts.set(
    opts.error,
    Object.freeze({
      read: `${kind} ${action}`,
      ...(ids.length
        ? { targets: Object.freeze(targets), target_count: ids.length }
        : {}),
      duration_ms: Math.max(0, opts.durationMs),
      remaining_ms: Math.max(0, opts.remainingMs),
      attempt: opts.attempt,
    })
  );
}

export function nativeComposeReadTimeout(
  error: unknown
): NativeComposeReadTimeout | undefined {
  return typeof error === "object" && error !== null
    ? timeouts.get(error)
    : undefined;
}

/** Preserve only owner-issued read facts when a refusal gets a fixed public code. */
export function copyNativeComposeReadTimeout(
  source: unknown,
  target: object
): void {
  const timeout = nativeComposeReadTimeout(source);
  if (timeout) {
    timeouts.set(target, timeout);
  }
}

export const READINESS_RETRY_PREFIX = "Native Compose readiness retry: ";

/** A closed stderr must not change a successful retry or replace a refusal. */
export function reportNativeComposeReadRetry(
  timeout: NativeComposeReadTimeout
): void {
  try {
    writeSync(2, `${READINESS_RETRY_PREFIX}${JSON.stringify(timeout)}\n`);
  } catch {
    // The read outcome is authoritative even when diagnostic output is unavailable.
  }
}
