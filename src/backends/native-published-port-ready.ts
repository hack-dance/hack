import { connect } from "node:net";
import { ClosedCliError } from "../lib/cli-result.ts";

/**
 * Readiness of native published loopback ports, proven by one real connection.
 *
 * A native `ports` publication is a chain: the host publisher listening on
 * 127.0.0.1:<port>, the VM bridge socket, the guest relay, and the service's
 * own listener inside its container. The runtime's publication observation
 * proves the host publisher is bound, and a `started` readiness goal proves
 * the container started; neither proves the service accepts yet. Each relay in
 * the chain accepts first and connects upstream per connection, so while the
 * service is not listening the host port still accepts and then closes the
 * connection without a byte (an empty reply to an HTTP client).
 *
 * This module is the protocol-neutral check the ready line and `--wait` use:
 * connect through the published port, send nothing, and accept the port when
 * the far end either sends data or keeps the connection open for a short quiet
 * window. A refused, reset or closed connection inside that window means the
 * chain did not reach a listener; it is retried until the deadline.
 *
 * Point-in-time only: a later restart can still close the port.
 */

/** How long a connection must stay open, without data, to count as reached. */
export const PUBLISHED_PORT_QUIET_MS = 100;
/** Pause between attempts on one port. */
export const PUBLISHED_PORT_RETRY_MS = 25;
/** Bound on waiting for every published port to reach its service. */
export const PUBLISHED_PORT_READY_MS = 60_000;

/**
 * One connection through 127.0.0.1:port. Resolves true when the far end sends
 * data or holds the connection open for `quietMs`; false when it refuses,
 * resets, or closes first. Never writes to the service.
 */
export function publishedPortForwards(
  port: number,
  opts: { readonly quietMs?: number; readonly connectTimeoutMs?: number } = {}
): Promise<boolean> {
  const quietMs = opts.quietMs ?? PUBLISHED_PORT_QUIET_MS;
  const connectTimeoutMs = opts.connectTimeoutMs ?? 1000;
  return new Promise((resolve) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const socket = connect({ host: "127.0.0.1", port });
    const finish = (reached: boolean) => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timer);
      socket.removeAllListeners();
      socket.on("error", () => undefined);
      socket.destroy();
      resolve(reached);
    };
    timer = setTimeout(() => finish(false), connectTimeoutMs);
    socket.once("connect", () => {
      clearTimeout(timer);
      timer = setTimeout(() => finish(true), quietMs);
    });
    // Any byte from the far end comes from past the relays: the service answered.
    socket.once("data", () => finish(true));
    socket.once("end", () => finish(false));
    socket.once("close", () => finish(false));
    socket.once("error", () => finish(false));
  });
}

export function publishedPortsNotAnswering(
  ports: readonly number[]
): ClosedCliError {
  const list = ports.map((port) => `127.0.0.1:${port}`).join(", ");
  return new ClosedCliError(
    `Published ${ports.length === 1 ? "port" : "ports"} ${list} accepted connections but did not reach the service before the readiness deadline. Check hack logs for the service and that it listens on the published container port.`
  );
}

/**
 * Wait until every published port reaches its service. Ports are checked in
 * parallel. Resolves `true` once all answered, `false` when `stopped()` turned
 * true first (the run is going down; report nothing). Rejects with
 * {@link publishedPortsNotAnswering} at the deadline.
 */
export async function waitPublishedPortsForward(opts: {
  readonly ports: readonly number[];
  readonly stopped: () => boolean;
  readonly probe?: (port: number) => Promise<boolean>;
  readonly deadlineMs?: number;
  readonly retryMs?: number;
}): Promise<boolean> {
  const probe = opts.probe ?? ((port: number) => publishedPortForwards(port));
  const deadline = Date.now() + (opts.deadlineMs ?? PUBLISHED_PORT_READY_MS);
  const retryMs = opts.retryMs ?? PUBLISHED_PORT_RETRY_MS;
  let stopped = false;
  const pending = new Set<number>();
  await Promise.all(
    opts.ports.map(async (port) => {
      for (;;) {
        if (stopped || opts.stopped()) {
          stopped = true;
          return;
        }
        if (await probe(port)) {
          return;
        }
        if (Date.now() >= deadline) {
          pending.add(port);
          return;
        }
        await Bun.sleep(retryMs);
      }
    })
  );
  if (stopped) {
    return false;
  }
  if (pending.size > 0) {
    throw publishedPortsNotAnswering([...pending].sort((a, b) => a - b));
  }
  return true;
}
