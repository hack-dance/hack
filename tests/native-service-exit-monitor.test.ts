import { expect, test } from "bun:test";
import {
  monitorNativeServiceExits,
  type NativeServiceExit,
} from "../src/backends/native-service-exit-monitor.ts";

const run = "a".repeat(32);
const runtime = { binary: "/not-invoked", home: "/not-invoked" };

function replies(sequence: unknown[]) {
  const calls: string[] = [];
  let index = 0;
  const invoke = async (request: { args: readonly string[] }) => {
    calls.push(request.args.join(" "));
    const reply = sequence[Math.min(index++, sequence.length - 1)];
    if (reply instanceof Error) {
      throw reply;
    }
    return reply;
  };
  return { calls, invoke };
}
function observed(services: Record<string, unknown>, phase = "ready-observed") {
  return { run, phase, services };
}

test("reports each stop once, like Compose, and ends when every service stopped", async () => {
  const { calls, invoke } = replies([
    observed({ init: { state: "exited", code: 0 }, web: { state: "running" } }),
    new Error("transient observation failure"),
    observed({ init: { state: "exited", code: 0 }, web: { state: "running" } }),
    observed({
      init: { state: "exited", code: 0 },
      web: { state: "exited", code: 3 },
    }),
  ]);
  const exits: NativeServiceExit[] = [];
  let stopped = 0;
  const controller = new AbortController();
  await monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: controller.signal,
    intervalMs: 1,
    invoke,
    onExit: (exit) => exits.push(exit),
    onAllStopped: () => stopped++,
  });
  expect(exits).toEqual([
    { service: "init", state: "exited", code: 0 },
    { service: "web", state: "exited", code: 3 },
  ]);
  expect(stopped).toBe(1);
  // Only the lock-free observation is read; nothing is stopped or repaired.
  expect(new Set(calls)).toEqual(
    new Set([`graph observe --run-id ${run} --json`])
  );
});

test("a restarted service that stops again is reported again; others keep up running", async () => {
  const { invoke } = replies([
    observed({ web: { state: "exited", code: 1 }, db: { state: "running" } }),
    observed({ web: { state: "running" }, db: { state: "running" } }),
    observed({ web: { state: "dead" }, db: { state: "running" } }),
    observed({ web: { state: "dead" }, db: { state: "running" } }),
  ]);
  const exits: NativeServiceExit[] = [];
  const controller = new AbortController();
  let polls = 0;
  await monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: controller.signal,
    intervalMs: 1,
    invoke: async (request) => {
      if (++polls >= 6) {
        controller.abort();
      }
      return await invoke(request);
    },
    onExit: (exit) => exits.push(exit),
    onAllStopped: () => {
      throw new Error("db is still running");
    },
  });
  expect(exits).toEqual([
    { service: "web", state: "exited", code: 1 },
    { service: "web", state: "dead" },
  ]);
});

test("foreign, non-ready or malformed observations are ignored and abort stops promptly", async () => {
  const { invoke } = replies([
    {
      run: "b".repeat(32),
      phase: "ready-observed",
      services: { web: { state: "exited", code: 1 } },
    },
    observed({ web: { state: "exited", code: 1 } }, "cleanup-intent"),
    observed({ "../web": { state: "exited", code: 1 } }),
    observed({ web: "exited" }),
  ]);
  const controller = new AbortController();
  const exits: NativeServiceExit[] = [];
  let polls = 0;
  await monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: controller.signal,
    intervalMs: 1,
    invoke: async (request) => {
      if (++polls === 4) {
        controller.abort();
      }
      return await invoke(request);
    },
    onExit: (exit) => exits.push(exit),
    onAllStopped: () => undefined,
  });
  expect(exits).toEqual([]);
  const idle = new AbortController();
  const started = performance.now();
  const pending = monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: idle.signal,
    intervalMs: 60_000,
    invoke,
    onExit: () => undefined,
    onAllStopped: () => undefined,
  });
  idle.abort();
  await pending;
  expect(performance.now() - started).toBeLessThan(5000);
});

test("a pending engine restart is neither an exit nor a stopped service", async () => {
  const { invoke } = replies([
    observed({
      init: { state: "exited", code: 0 },
      worker: { state: "running" },
    }),
    // An admitted restart policy: the engine waits to start a new incarnation.
    observed({
      init: { state: "exited", code: 0 },
      worker: { state: "restarting" },
    }),
    observed({
      init: { state: "exited", code: 0 },
      worker: { state: "running" },
    }),
    observed({
      init: { state: "exited", code: 0 },
      worker: { state: "restarting" },
    }),
    // The policy ran out of retries: an ordinary exit ends `up`.
    observed({
      init: { state: "exited", code: 0 },
      worker: { state: "exited", code: 1 },
    }),
  ]);
  const exits: NativeServiceExit[] = [];
  const seen: string[] = [];
  let stopped = 0;
  await monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: new AbortController().signal,
    intervalMs: 1,
    invoke: async (request) => {
      const reply = (await invoke(request)) as {
        services: Record<string, { state: string }>;
      };
      seen.push(reply.services.worker?.state ?? "");
      return reply;
    },
    onExit: (exit) => exits.push(exit),
    onAllStopped: () => stopped++,
  });
  // Every restarting observation was read without ending `up`.
  expect(seen).toEqual([
    "running",
    "restarting",
    "running",
    "restarting",
    "exited",
  ]);
  expect(exits).toEqual([
    { service: "init", state: "exited", code: 0 },
    { service: "worker", state: "exited", code: 1 },
  ]);
  expect(stopped).toBe(1);
});

test("backs off progressively while services are steady and resets immediately on transition or restart", async () => {
  const waits: number[] = [];
  const controller = new AbortController();
  const sequence = [
    // Poll 1: initial discovery -> stays fast (2s)
    observed({ web: { state: "running" }, db: { state: "running" } }),
    // Polls 2-7: steady running -> 2s, 4s, 8s, 16s, 30s, 30s
    observed({ web: { state: "running" }, db: { state: "running" } }),
    observed({ web: { state: "running" }, db: { state: "running" } }),
    observed({ web: { state: "running" }, db: { state: "running" } }),
    observed({ web: { state: "running" }, db: { state: "running" } }),
    observed({ web: { state: "running" }, db: { state: "running" } }),
    observed({ web: { state: "running" }, db: { state: "running" } }),
    // Poll 8: restarting -> resets immediately to 2s and stays fast while restarting
    observed({ web: { state: "restarting" }, db: { state: "running" } }),
    observed({ web: { state: "restarting" }, db: { state: "running" } }),
    // Poll 10: recovered -> transition resets to 2s, then steady again
    observed({ web: { state: "running" }, db: { state: "running" } }),
    observed({ web: { state: "running" }, db: { state: "running" } }),
  ];
  const { invoke } = replies(sequence);
  let polls = 0;
  await monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: controller.signal,
    intervalMs: 2000,
    wait: async (ms) => {
      waits.push(ms);
    },
    invoke: async (request) => {
      const reply = await invoke(request);
      if (++polls >= sequence.length) {
        controller.abort();
      }
      return reply;
    },
    onExit: () => {
      throw new Error("no service exited");
    },
    onAllStopped: () => {
      throw new Error("services are still running");
    },
  });
  expect(waits).toEqual([
    2000, // before poll 1 (initial)
    2000, // before poll 2 (after initial state discovery)
    2000, // before poll 3 (1st steady poll stays fast)
    4000, // before poll 4 (2nd steady poll doubles)
    8000, // before poll 5
    16_000, // before poll 6
    30_000, // before poll 7 (capped at 30s)
    30_000, // before poll 8 (remains capped until transition)
    2000, // before poll 9 (reset on restarting)
    2000, // before poll 10 (stays fast while still restarting)
    2000, // before poll 11 (reset on restarting -> running transition)
  ]);
});

test("HACK-3478: an unsettled observation (in-place restart window) is neither an exit nor all-stopped", async () => {
  const running = observed({
    db: { state: "running" },
    web: { state: "running" },
  });
  const stoppedForRestart = {
    ...observed({
      db: { state: "exited", code: 0 },
      web: { state: "exited", code: 143 },
    }),
    settled: false,
  };
  const { invoke } = replies([
    { ...running, settled: true },
    stoppedForRestart,
    stoppedForRestart,
    { ...running, settled: true },
  ]);
  const exits: NativeServiceExit[] = [];
  let stopped = 0;
  const controller = new AbortController();
  let polls = 0;
  await monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: controller.signal,
    intervalMs: 1,
    invoke: async (request) => {
      polls += 1;
      if (polls >= 6) {
        controller.abort();
      }
      return await invoke(request);
    },
    onExit: (exit) => exits.push(exit),
    onAllStopped: () => stopped++,
  });
  expect(exits).toEqual([]);
  expect(stopped).toBe(0);
  // The same stopped services, settled, are still a verdict (control).
  const settled = replies([
    { ...running, settled: true },
    { ...stoppedForRestart, settled: true },
  ]);
  let verdicts = 0;
  await monitorNativeServiceExits({
    runtime,
    projectRoot: "/fixture",
    run,
    signal: new AbortController().signal,
    intervalMs: 1,
    invoke: settled.invoke,
    onExit: () => undefined,
    onAllStopped: () => verdicts++,
  });
  expect(verdicts).toBe(1);
});
