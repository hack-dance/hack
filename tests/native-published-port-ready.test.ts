import { expect, test } from "bun:test";
import {
  nativePublishedPortReached,
  waitPublishedPortsForward,
} from "../src/backends/native-published-port-ready.ts";

const RUN = "a".repeat(32);
const runtime = { binary: "/unused/hack-local", home: "/unused" };

function answering(state: unknown) {
  const calls: (readonly string[])[] = [];
  const invoke = (async (request: { args: readonly string[] }) => {
    calls.push(request.args);
    return state;
  }) as unknown as Parameters<typeof nativePublishedPortReached>[0]["invoke"];
  return { invoke, calls };
}

test("only the runtime's service-reached answer for this run and port counts", async () => {
  const reached = answering({
    state: "service-reached",
    port: 8080,
    run: RUN,
  });
  expect(
    await nativePublishedPortReached({
      runtime,
      invoke: reached.invoke,
      run: RUN,
      port: 8080,
    })
  ).toBe(true);
  expect(reached.calls).toEqual([
    [
      "runtime",
      "publication-port-reach",
      "--run-id",
      RUN,
      "--port",
      "8080",
      "--json",
    ],
  ]);
  for (const state of [
    { state: "service-refused", port: 8080, run: RUN },
    { state: "service-unconfirmed", port: 8080, run: RUN },
    { state: "publication-observed", port: 8080, run: RUN },
    { state: "service-reached", port: 8081, run: RUN },
    { state: "service-reached", port: 8080, run: "b".repeat(32) },
    {},
  ]) {
    expect(
      await nativePublishedPortReached({
        runtime,
        invoke: answering(state).invoke,
        run: RUN,
        port: 8080,
      })
    ).toBe(false);
  }
});

test("a runtime refusal is not reached and is retried, not thrown", async () => {
  const invoke = (async () => {
    throw new Error("publisher_intent");
  }) as unknown as Parameters<typeof nativePublishedPortReached>[0]["invoke"];
  expect(
    await nativePublishedPortReached({ runtime, invoke, run: RUN, port: 1 })
  ).toBe(false);
});

test("readiness waits for a reached answer on every port, retrying refusals", async () => {
  const attempts = new Map<number, number>();
  expect(
    await waitPublishedPortsForward({
      ports: [10, 20],
      stopped: () => false,
      deadlineMs: 5000,
      retryMs: 1,
      probe: async (port) => {
        const seen = (attempts.get(port) ?? 0) + 1;
        attempts.set(port, seen);
        return seen >= (port === 10 ? 3 : 1);
      },
    })
  ).toBe(true);
  expect(attempts).toEqual(
    new Map([
      [10, 3],
      [20, 1],
    ])
  );
});

test("a port that never reaches its service fails at the deadline and names the port", async () => {
  await expect(
    waitPublishedPortsForward({
      ports: [4242],
      stopped: () => false,
      deadlineMs: 50,
      retryMs: 5,
      probe: async () => false,
    })
  ).rejects.toThrow(
    "127.0.0.1:4242 did not reach the service before the readiness deadline"
  );
});

test("a stop that arrives during the last successful probe is not reported ready", async () => {
  let stop = false;
  expect(
    await waitPublishedPortsForward({
      ports: [1],
      stopped: () => stop,
      deadlineMs: 5000,
      probe: async () => {
        stop = true;
        return true;
      },
    })
  ).toBe(false);
});

test("aborting ends the in-flight probe and the wait without a verdict", async () => {
  const controller = new AbortController();
  let probeAborted = false;
  const wait = waitPublishedPortsForward({
    ports: [1],
    stopped: () => false,
    signal: controller.signal,
    deadlineMs: 60_000,
    probe: (_port, signal) =>
      new Promise<boolean>((resolve) => {
        signal.addEventListener("abort", () => {
          probeAborted = true;
          resolve(false);
        });
      }),
  });
  setTimeout(() => controller.abort(), 20);
  expect(await wait).toBe(false);
  expect(probeAborted).toBe(true);
});

test("no published ports is ready at once", async () => {
  expect(
    await waitPublishedPortsForward({
      ports: [],
      stopped: () => false,
      deadlineMs: 0,
      probe: async () => false,
    })
  ).toBe(true);
});

test("a success that lands after the deadline does not count", async () => {
  await expect(
    waitPublishedPortsForward({
      ports: [5151],
      stopped: () => false,
      deadlineMs: 10,
      probe: async () => {
        await Bun.sleep(100);
        return true;
      },
    })
  ).rejects.toThrow("127.0.0.1:5151 did not reach the service");
});

test("the deadline aborts an in-flight probe instead of waiting it out", async () => {
  let aborted = false;
  const started = performance.now();
  await expect(
    waitPublishedPortsForward({
      ports: [5252],
      stopped: () => false,
      deadlineMs: 30,
      probe: (_port, signal) =>
        new Promise<boolean>((resolve) => {
          signal.addEventListener("abort", () => {
            aborted = true;
            resolve(false);
          });
        }),
    })
  ).rejects.toThrow("127.0.0.1:5252");
  expect(aborted).toBe(true);
  expect(performance.now() - started).toBeLessThan(1000);
});
