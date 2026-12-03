import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import type {
  invokeNativeRuntime,
  NativeRuntimeSelection,
} from "./native-runtime-client.ts";

/**
 * Readiness of native published loopback ports, from a positive signal only.
 *
 * A native `ports` publication is a chain: the host publisher listening on
 * 127.0.0.1:<port>, the VM bridge socket, the guarded guest relay, and the
 * service's own listener inside its container. The publication observation
 * proves the host publisher is bound, and a `started` readiness goal proves
 * the container started; neither proves the service accepts yet. Each relay
 * accepts first and connects upstream per connection, so before the service
 * listens the host port still accepts and then closes with no bytes (an empty
 * reply to an HTTP client, HACK-2860).
 *
 * The positive signal is the guest relay's one-byte reservation
 * acknowledgement: the relay sends it only after its connect to the service
 * succeeded, and closes without it when the connect is refused. The runtime
 * runs that handshake against the slot's bridge
 * (`hack-local runtime publication-port-reach`); only `service-reached` counts.
 * No elapsed time ever counts as reached: a refusal, a stalled handshake or a
 * changed publication is retried until the deadline. Nothing is written to
 * the service. Point in time only: a later restart can still close the port.
 */

/** Pause between attempts on one port. */
export const PUBLISHED_PORT_RETRY_MS = 25;

/** Ask the runtime whether a connection through `port` reaches its service now. */
export async function nativePublishedPortReached(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly invoke: typeof invokeNativeRuntime;
  readonly run: string;
  readonly port: number;
  readonly signal?: AbortSignal;
}): Promise<boolean> {
  try {
    const value = await opts.invoke({
      runtime: opts.runtime,
      cwd: opts.runtime.home,
      args: [
        "runtime",
        "publication-port-reach",
        "--run-id",
        opts.run,
        "--port",
        String(opts.port),
        "--json",
      ],
      // Above the runtime's own 6 s handshake wait; a stalled call is retried.
      timeoutMs: 10_000,
      signal: opts.signal,
    });
    return (
      isRecord(value) &&
      value.state === "service-reached" &&
      value.port === opts.port &&
      value.run === opts.run
    );
  } catch {
    // A publication still settling or a busy runtime proves nothing: retry.
    return false;
  }
}

export function publishedPortsNotAnswering(
  ports: readonly number[]
): ClosedCliError {
  const list = ports.map((port) => `127.0.0.1:${port}`).join(", ");
  return new ClosedCliError(
    `Published ${ports.length === 1 ? "port" : "ports"} ${list} did not reach the service before the readiness deadline: the service did not accept a connection. Check hack logs for the service and that it listens on the published container port.`
  );
}

/**
 * Wait until every published port reaches its service. Ports are checked in
 * parallel. Resolves `true` once all reached and the run is still up; `false`
 * when `stopped()` or `signal` ended the wait (the run is going down; report
 * nothing), checked again after every probe and before returning. Rejects
 * with {@link publishedPortsNotAnswering} once `deadlineMs` has passed: the
 * deadline aborts in-flight probes, and a success that lands after it does not
 * count.
 */
export async function waitPublishedPortsForward(opts: {
  readonly ports: readonly number[];
  readonly stopped: () => boolean;
  readonly probe: (port: number, signal: AbortSignal) => Promise<boolean>;
  readonly deadlineMs: number;
  readonly signal?: AbortSignal;
  readonly retryMs?: number;
}): Promise<boolean> {
  const deadline = Date.now() + opts.deadlineMs;
  const retryMs = opts.retryMs ?? PUBLISHED_PORT_RETRY_MS;
  // Ends every in-flight probe once the run stops, not only the next attempt.
  const local = new AbortController();
  const forward = () => local.abort();
  opts.signal?.addEventListener("abort", forward, { once: true });
  const ended = () => {
    if (!local.signal.aborted && (opts.signal?.aborted || opts.stopped())) {
      local.abort();
    }
    return local.signal.aborted;
  };
  const pending = new Set<number>();
  // The deadline also ends in-flight probes; an answer after it never counts.
  const expiry = new AbortController();
  const timer = setTimeout(
    () => expiry.abort(),
    Math.max(0, deadline - Date.now())
  );
  const probeSignal = AbortSignal.any([local.signal, expiry.signal]);
  const expired = () => expiry.signal.aborted || Date.now() >= deadline;
  try {
    await Promise.all(
      opts.ports.map(async (port) => {
        while (!ended()) {
          if (expired()) {
            pending.add(port);
            return;
          }
          const reached = await opts.probe(port, probeSignal);
          if (reached && !expired()) {
            return;
          }
          if (expired()) {
            pending.add(port);
            return;
          }
          await Bun.sleep(retryMs);
        }
      })
    );
  } finally {
    clearTimeout(timer);
    opts.signal?.removeEventListener("abort", forward);
  }
  if (ended()) {
    return false;
  }
  if (pending.size > 0) {
    throw publishedPortsNotAnswering([...pending].sort((a, b) => a - b));
  }
  return true;
}
