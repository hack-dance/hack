import { afterEach, expect, test } from "bun:test";
import { createServer, type Server, type Socket } from "node:net";
import {
  publishedPortForwards,
  waitPublishedPortsForward,
} from "../src/backends/native-published-port-ready.ts";

/**
 * A stand-in for the native publisher chain: it always accepts on loopback.
 * While `forwarding` is false it closes each connection at once without a
 * byte, as the host publisher and guest relay do when the service inside the
 * container does not listen yet. Once true, it keeps the connection open (a
 * service waiting for its client) or greets (a service that speaks first).
 */
async function publisher(
  opts: { greet?: boolean; closeAfterMs?: number } = {}
) {
  const state = { forwarding: false, connections: 0 };
  const sockets = new Set<Socket>();
  const server: Server = createServer((socket) => {
    state.connections += 1;
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
    socket.on("error", () => undefined);
    if (!state.forwarding) {
      // A slow guest handshake: silence first, then the refused upstream closes.
      if (opts.closeAfterMs) {
        setTimeout(() => socket.end(), opts.closeAfterMs);
      } else {
        socket.end();
      }
      return;
    }
    if (opts.greet) {
      socket.write("hello\n");
    }
  });
  await new Promise<void>((resolve) =>
    server.listen(0, "127.0.0.1", () => resolve())
  );
  const address = server.address();
  if (!address || typeof address === "string") {
    throw new Error("no port");
  }
  const close = async () => {
    for (const socket of sockets) {
      socket.destroy();
    }
    await new Promise<void>((resolve) => server.close(() => resolve()));
  };
  servers.push(close);
  return { port: address.port, state };
}

const servers: (() => Promise<void>)[] = [];
afterEach(async () => {
  for (const close of servers.splice(0)) {
    await close();
  }
});

test("a publisher that accepts and closes does not count as reaching the service", async () => {
  const { port, state } = await publisher();
  expect(await publishedPortForwards(port, { quietMs: 50 })).toBe(false);
  state.forwarding = true;
  expect(await publishedPortForwards(port, { quietMs: 50 })).toBe(true);
});

test("a service that speaks first is reached without waiting the quiet window", async () => {
  const { port, state } = await publisher({ greet: true });
  state.forwarding = true;
  const started = performance.now();
  expect(await publishedPortForwards(port, { quietMs: 5000 })).toBe(true);
  expect(performance.now() - started).toBeLessThan(2000);
});

test("a refused port does not count as reaching the service", async () => {
  const { port } = await publisher();
  await servers.pop()?.();
  expect(await publishedPortForwards(port, { quietMs: 50 })).toBe(false);
});

test("readiness waits until the published port forwards, not until it accepts", async () => {
  const { port, state } = await publisher();
  setTimeout(() => {
    state.forwarding = true;
  }, 150);
  const started = performance.now();
  expect(
    await waitPublishedPortsForward({
      ports: [port],
      stopped: () => false,
      deadlineMs: 5000,
      retryMs: 10,
      probe: (p) => publishedPortForwards(p, { quietMs: 30 }),
    })
  ).toBe(true);
  expect(performance.now() - started).toBeGreaterThanOrEqual(140);
  // Several accepted-then-closed attempts came first.
  expect(state.connections).toBeGreaterThan(1);
});

test("a port that never forwards fails at the deadline and names the port", async () => {
  const { port } = await publisher();
  await expect(
    waitPublishedPortsForward({
      ports: [port],
      stopped: () => false,
      deadlineMs: 120,
      retryMs: 10,
      probe: (p) => publishedPortForwards(p, { quietMs: 30 }),
    })
  ).rejects.toThrow(`127.0.0.1:${port} accepted connections but did not reach`);
});

test("a stop ends the wait without a verdict", async () => {
  const { port } = await publisher();
  let stop = false;
  setTimeout(() => {
    stop = true;
  }, 50);
  expect(
    await waitPublishedPortsForward({
      ports: [port],
      stopped: () => stop,
      deadlineMs: 5000,
      retryMs: 10,
      probe: (p) => publishedPortForwards(p, { quietMs: 30 }),
    })
  ).toBe(false);
});

test("no published ports is ready at once", async () => {
  expect(
    await waitPublishedPortsForward({ ports: [], stopped: () => false })
  ).toBe(true);
});

test("a refusal that comes back late, inside the quiet window, is not reached", async () => {
  const { port } = await publisher({ closeAfterMs: 120 });
  expect(await publishedPortForwards(port, { quietMs: 400 })).toBe(false);
});

test("the default quiet window outlasts a slow refusal round trip", async () => {
  const { port } = await publisher({ closeAfterMs: 150 });
  expect(await publishedPortForwards(port)).toBe(false);
});

test("a stop that arrives during the last successful probe is not reported ready", async () => {
  let stop = false;
  expect(
    await waitPublishedPortsForward({
      ports: [1],
      stopped: () => stop,
      probe: async () => {
        stop = true;
        return true;
      },
    })
  ).toBe(false);
});

test("aborting closes the in-flight probe connection at once", async () => {
  const { port, state } = await publisher();
  state.forwarding = true;
  const controller = new AbortController();
  const started = performance.now();
  const wait = waitPublishedPortsForward({
    ports: [port],
    stopped: () => false,
    signal: controller.signal,
    probe: (p, signal) => publishedPortForwards(p, { quietMs: 5000, signal }),
  });
  setTimeout(() => controller.abort(), 50);
  expect(await wait).toBe(false);
  expect(performance.now() - started).toBeLessThan(2000);
});
