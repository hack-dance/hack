import { expect, test } from "bun:test";
import {
  type ForegroundSignalExit,
  type NativeComposeForegroundUpSteps,
  runNativeComposeForegroundUp,
} from "../src/lib/native-compose-foreground-up.ts";

type Harness = {
  readonly events: string[];
  readonly steps: NativeComposeForegroundUpSteps;
  readonly signal: (exit: ForegroundSignalExit) => void;
  readonly subscribed: () => boolean;
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

/** Steps that record their order; each override replaces one step. */
function harness(
  overrides: Partial<NativeComposeForegroundUpSteps> = {}
): Harness {
  const events: string[] = [];
  let handler: ((exit: ForegroundSignalExit) => void) | null = null;
  let clock = 0;
  const steps: NativeComposeForegroundUpSteps = {
    start: () => {
      events.push("start");
      return Promise.resolve(0);
    },
    started: () => {
      events.push("started");
      return Promise.resolve();
    },
    follow: () => {
      events.push("follow");
      return Promise.resolve(0);
    },
    stop: () => {
      events.push("stop");
      return Promise.resolve(0);
    },
    stopped: () => {
      events.push("stopped");
      return Promise.resolve();
    },
    onSignal: (next) => {
      handler = next;
      return () => {
        handler = null;
      };
    },
    now: () => {
      clock += 1000;
      return clock;
    },
    ...overrides,
  };
  return {
    events,
    steps,
    signal: (exit) => handler?.(exit),
    subscribed: () => handler !== null,
  };
}

test("a failed start returns its code and neither follows nor stops", async () => {
  const run = harness({ start: () => Promise.resolve(1) });
  expect(await runNativeComposeForegroundUp(run.steps)).toBe(1);
  expect(run.events).toEqual([]);
  expect(run.subscribed()).toBe(false);
});

test("a signal during startup cancels the start and runs no stop", async () => {
  const run = harness();
  const aborted = deferred<boolean>();
  const code = runNativeComposeForegroundUp({
    ...run.steps,
    start: (signal) =>
      new Promise((resolve) => {
        signal.addEventListener("abort", () => {
          aborted.resolve(true);
          resolve(130);
        });
        queueMicrotask(() => run.signal(130));
      }),
  });
  expect(await aborted.promise).toBe(true);
  expect(await code).toBe(130);
  expect(run.events).toEqual([]);
});

test("logs that end without a signal leave the project running", async () => {
  const run = harness({
    follow: () => Promise.resolve(3),
  });
  expect(await runNativeComposeForegroundUp(run.steps)).toBe(3);
  expect(run.events).toEqual(["start", "started"]);
});

test("Ctrl-C while following stops the project and exits 130", async () => {
  const run = harness();
  const durations: number[] = [];
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    started: (durationMs) => {
      durations.push(durationMs);
      return run.steps.started(durationMs);
    },
    follow: () => {
      run.events.push("follow");
      run.signal(130);
      // The forwarded signal ends the follower with its own code.
      return Promise.resolve(130);
    },
    stopped: (durationMs) => {
      durations.push(durationMs);
      return run.steps.stopped(durationMs);
    },
  });
  expect(code).toBe(130);
  expect(run.events).toEqual(["start", "started", "follow", "stop", "stopped"]);
  expect(durations).toEqual([1000, 1000]);
  expect(run.subscribed()).toBe(false);
});

test("SIGTERM while following stops the project and exits 143", async () => {
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: () => {
      run.signal(143);
      return Promise.resolve(143);
    },
  });
  expect(code).toBe(143);
  expect(run.events).toEqual(["start", "started", "stop", "stopped"]);
});

test("the first signal decides the exit code", async () => {
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: () => {
      run.signal(143);
      run.signal(130);
      return Promise.resolve(143);
    },
  });
  expect(code).toBe(143);
});

test("a signal during the stop cancels the stop, not the start", async () => {
  const run = harness();
  let startAborted = false;
  let stopAborted = false;
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    start: (signal) => {
      signal.addEventListener("abort", () => {
        startAborted = true;
      });
      return Promise.resolve(0);
    },
    follow: () => {
      run.signal(130);
      return Promise.resolve(130);
    },
    stop: (signal) =>
      new Promise((resolve) => {
        signal.addEventListener("abort", () => {
          stopAborted = true;
          resolve(1);
        });
        queueMicrotask(() => run.signal(130));
      }),
  });
  expect(code).toBe(1);
  expect(startAborted).toBe(false);
  expect(stopAborted).toBe(true);
  expect(run.events).toEqual(["started"]);
});

test("a failed stop returns its code and prints no stopped line", async () => {
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: () => {
      run.signal(130);
      return Promise.resolve(130);
    },
    stop: () => Promise.resolve(1),
  });
  expect(code).toBe(1);
  expect(run.events).toEqual(["start", "started"]);
});

test("a stop that throws still unsubscribes", async () => {
  const run = harness();
  const failure = new Error("stop failed");
  await expect(
    runNativeComposeForegroundUp({
      ...run.steps,
      follow: () => {
        run.signal(130);
        return Promise.resolve(130);
      },
      stop: () => Promise.reject(failure),
    })
  ).rejects.toBe(failure);
  expect(run.subscribed()).toBe(false);
});

test("a signal that loses the race with a finished start still stops it", async () => {
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    start: () => {
      run.events.push("start");
      run.signal(130);
      return Promise.resolve(0);
    },
  });
  expect(code).toBe(130);
  expect(run.events).toEqual(["start", "stop", "stopped"]);
});

test("a signal while following raises the follower's cancellation", async () => {
  const run = harness();
  let followAborted = false;
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: (signal) =>
      new Promise((resolve) => {
        signal.addEventListener("abort", () => {
          followAborted = true;
          resolve(143);
        });
        queueMicrotask(() => run.signal(130));
      }),
  });
  expect(followAborted).toBe(true);
  expect(code).toBe(130);
  expect(run.events).toEqual(["start", "started", "stop", "stopped"]);
});

test("a follower that fails after a signal still stops the project", async () => {
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: () => {
      run.signal(130);
      return Promise.reject(new Error("follower cut short"));
    },
  });
  expect(code).toBe(130);
  expect(run.events).toEqual(["start", "started", "stop", "stopped"]);
});

test("a follower that fails without a signal reports its failure", async () => {
  const run = harness();
  const failure = new Error("engine went away");
  await expect(
    runNativeComposeForegroundUp({
      ...run.steps,
      follow: () => Promise.reject(failure),
    })
  ).rejects.toBe(failure);
  expect(run.events).toEqual(["start", "started"]);
  expect(run.subscribed()).toBe(false);
});

test("a terminal Ctrl-C that only the follower sees still stops the project", async () => {
  // In an interactive terminal the follower is the foreground process group:
  // the interrupt reaches it and no signal handler of this process runs.
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: (_signal, cancelled) => {
      run.events.push("follow");
      cancelled(130);
      return Promise.resolve(130);
    },
  });
  expect(code).toBe(130);
  expect(run.events).toEqual(["start", "started", "follow", "stop", "stopped"]);
});

test("a terminal SIGTERM that only the follower sees stops the project and exits 143", async () => {
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: (_signal, cancelled) => {
      run.events.push("follow");
      cancelled(143);
      return Promise.resolve(143);
    },
  });
  expect(code).toBe(143);
  expect(run.events).toEqual(["start", "started", "follow", "stop", "stopped"]);
});

test("the follower's cancellation does not replace an earlier signal", async () => {
  const run = harness();
  const code = await runNativeComposeForegroundUp({
    ...run.steps,
    follow: (_signal, cancelled) => {
      run.events.push("follow");
      run.signal(130);
      // The raised cancellation ends the follower as a termination.
      cancelled(143);
      return Promise.resolve(143);
    },
  });
  expect(code).toBe(130);
  expect(run.events).toEqual(["start", "started", "follow", "stop", "stopped"]);
});

test("a follower that exits 130 without a cancellation leaves the project running", async () => {
  const run = harness({ follow: () => Promise.resolve(130) });
  expect(await runNativeComposeForegroundUp(run.steps)).toBe(130);
  expect(run.events).toEqual(["start", "started"]);
});
