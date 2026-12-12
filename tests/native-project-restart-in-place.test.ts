import { expect, test } from "bun:test";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  nativeInPlaceRestartLifecycleEligible,
  nativeInPlaceRestartRequested,
  nativeInPlaceStopSignals,
  tryNativeInPlaceRestart,
} from "../src/backends/native-project-restart-in-place.ts";
import type {
  NativeProjectRun,
  NativeRestartIntent,
} from "../src/backends/native-project-run.ts";
import {
  NativeInPlaceRestartIneligibleError,
  NativeStartupCanceledError,
  nativeInPlaceRestartFailure,
} from "../src/backends/native-project-start.ts";
import { NativeRuntimeRequestError } from "../src/backends/native-runtime-client.ts";
import { withCommandTimings } from "../src/lib/command-timings.ts";
import { readTimingLine } from "../src/lib/timing-record.ts";
import { withOwnedProcessListeners } from "./helpers/owned-process-listeners.ts";

const run: NativeProjectRun = {
  run: "a".repeat(32),
  owner: "b".repeat(32),
  namespace: "c".repeat(64),
  planId: "d".repeat(64),
  effectiveEnvName: "qa",
  profiles: ["app"],
  aws: null,
  unmanagedEnvironment: true,
  detached: true,
};
const scope = {
  projectRoot: "/fixture",
  projectDir: "/fixture/.hack",
  nativeHome: "/candidate",
  branch: null,
};

function harness(opts: {
  readonly run?: NativeProjectRun | null;
  readonly pending?: NativeRestartIntent | null;
  readonly start?: (
    onDispatch: () => void,
    control: { readonly abort: () => void; readonly onApplied: () => void }
  ) => Promise<number>;
  readonly envName?: string | null;
}) {
  const events: string[] = [];
  let locked = false;
  const controller = new AbortController();
  const attempt = () =>
    tryNativeInPlaceRestart({
      scope,
      envName: opts.envName,
      start: async ({ run: selected, signal, onDispatch, onApplied }) => {
        expect(selected).toEqual(run);
        expect(locked).toBe(true);
        expect(signal).toBe(controller.signal);
        events.push("start");
        return await (
          opts.start ??
          (async (dispatch, control) => {
            dispatch();
            control.onApplied();
            return 0;
          })
        )(onDispatch, { abort: () => controller.abort(), onApplied });
      },
      dependencies: {
        signals: () => {
          events.push("signals");
          return {
            signal: controller.signal,
            interruptedExit: () => 143,
            handOff: () => {
              events.push("handoff");
            },
            stopRequested: () => controller.signal.aborted,
            dispose: () => {
              events.push("dispose");
            },
          };
        },
        lock: async (_scope, action) => {
          locked = true;
          try {
            return await action(async () => undefined);
          } finally {
            locked = false;
            events.push("unlock");
          }
        },
        load: async () => (opts.run === undefined ? run : opts.run),
        pending: async () => opts.pending ?? null,
      },
    });
  return { attempt, events };
}

test("in-place restart is opt-in by an exact environment value", () => {
  expect(nativeInPlaceRestartRequested({})).toBe(false);
  expect(
    nativeInPlaceRestartRequested({ HACK_NATIVE_IN_PLACE_RESTART: "true" })
  ).toBe(false);
  expect(
    nativeInPlaceRestartRequested({ HACK_NATIVE_IN_PLACE_RESTART: "1" })
  ).toBe(true);
});

test("any lifecycle hook, process or helper keeps the full restart", () => {
  expect(nativeInPlaceRestartLifecycleEligible(undefined)).toBe(true);
  expect(
    nativeInPlaceRestartLifecycleEligible({ up: { before: [] }, down: {} })
  ).toBe(true);
  expect(
    nativeInPlaceRestartLifecycleEligible({
      down: { after: [{ run: "echo" }] },
    })
  ).toBe(false);
  expect(
    nativeInPlaceRestartLifecycleEligible({ processes: [{ name: "x" }] })
  ).toBe(false);
  expect(nativeInPlaceRestartLifecycleEligible({ sharedHelpers: ["x"] })).toBe(
    false
  );
});

test("an unchanged detached run restarts in place under the restart lock", async () => {
  const h = harness({
    start: async (onDispatch) => {
      onDispatch();
      return 0;
    },
  });
  expect(await h.attempt()).toBe(0);
  // Stop handling is installed before the lock and removed after it.
  expect(h.events).toEqual(["signals", "start", "unlock", "dispose"]);
});

test("ineligible runs fall back without starting anything", async () => {
  const pending = {
    phase: "prepared",
    run,
  } as unknown as NativeRestartIntent;
  for (const opts of [
    { run: null },
    { run: { ...run, detached: undefined } },
    { pending },
    // A changed environment selection: the full restart reports it.
    { envName: "prod" },
  ]) {
    const h = harness(opts);
    expect(await h.attempt()).toBeUndefined();
    expect(h.events).toEqual(["signals", "unlock", "dispose"]);
  }
});

test("only a refusal or a failure before dispatch falls back", async () => {
  for (const error of [
    new NativeInPlaceRestartIneligibleError(),
    new Error("selection failed before the request"),
  ]) {
    const h = harness({
      start: () => Promise.reject(error),
    });
    expect(await h.attempt()).toBeUndefined();
  }
  // The owner's refusal arrives after dispatch and still falls back: it is
  // reported only as the ineligible error, which promises no effect.
  const refused = harness({
    start: (onDispatch) => {
      onDispatch();
      return Promise.reject(new NativeInPlaceRestartIneligibleError());
    },
  });
  expect(await refused.attempt()).toBeUndefined();
});

test("a failure after dispatch or a stop request never falls back", async () => {
  const afterDispatch = new NativeRuntimeRequestError({
    message: "Native runtime reply was lost.",
  });
  const lost = harness({
    start: (onDispatch) => {
      onDispatch();
      return Promise.reject(afterDispatch);
    },
  });
  await expect(lost.attempt()).rejects.toBe(afterDispatch);

  const canceled = new NativeStartupCanceledError(130, true);
  const stopped = harness({ start: () => Promise.reject(canceled) });
  await expect(stopped.attempt()).rejects.toBe(canceled);

  const interrupted = new NativeRuntimeRequestError({
    message: "Interrupted.",
    stopSignal: "SIGINT",
  });
  const signaled = harness({ start: () => Promise.reject(interrupted) });
  await expect(signaled.attempt()).rejects.toBe(interrupted);
});

test("a stop request before dispatch ends with its exit, after it rethrows; neither falls back", async () => {
  const before = harness({
    start: (_dispatch, control) => {
      control.abort();
      return Promise.reject(new Error("canceled during selection"));
    },
  });
  expect(await before.attempt()).toBe(143);
  expect(before.events).toEqual(["signals", "start", "unlock", "dispose"]);
  const failure = new Error("owner reply after cancel");
  const after = harness({
    start: (dispatch, control) => {
      dispatch();
      control.abort();
      return Promise.reject(failure);
    },
  });
  await expect(after.attempt()).rejects.toBe(failure);
  // Even the refusal error does not fall back once a stop was requested.
  const refusedAfterStop = harness({
    start: (_dispatch, control) => {
      control.abort();
      return Promise.reject(new NativeInPlaceRestartIneligibleError());
    },
  });
  expect(await refusedAfterStop.attempt()).toBe(143);
});

test("a restart applied in place records cli.restart.inplace; a fallback does not", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-inplace-timings-"));
  try {
    const steps = async (file: string) =>
      (await readFile(file, "utf8"))
        .trim()
        .split("\n")
        .map((line) => readTimingLine(line)?.step);
    const hit = join(root, "hit.jsonl");
    await withCommandTimings(hit, async () => {
      await harness({}).attempt();
      return 0;
    });
    expect(await steps(hit)).toContain("cli.restart.inplace");
    const miss = join(root, "miss.jsonl");
    await withCommandTimings(miss, async () => {
      await harness({
        start: () => Promise.reject(new NativeInPlaceRestartIneligibleError()),
      }).attempt();
      return 0;
    });
    expect(await steps(miss)).not.toContain("cli.restart.inplace");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("a stop before hand-off aborts the attempt; after it, it is only recorded", async () => {
  await withOwnedProcessListeners("SIGTERM", () => {
    const before = nativeInPlaceStopSignals();
    try {
      process.emit("SIGTERM");
      expect(before.signal.aborted).toBe(true);
      expect(before.stopRequested()).toBe(true);
      expect(before.interruptedExit()).toBe(143);
    } finally {
      before.dispose();
    }
    const after = nativeInPlaceStopSignals();
    try {
      after.handOff();
      process.emit("SIGTERM");
      // The start's own handling owns this request: no second cancellation,
      // but the attempt can no longer fall back.
      expect(after.signal.aborted).toBe(false);
      expect(after.stopRequested()).toBe(true);
    } finally {
      after.dispose();
    }
    // Disposed handlers are gone: no listener of this attempt remains.
    expect(process.listenerCount("SIGTERM")).toBe(0);
  });
});

test("a stop request during the lock's release still forbids the fallback", async () => {
  const controller = new AbortController();
  const result = await tryNativeInPlaceRestart({
    scope,
    start: () => Promise.reject(new NativeInPlaceRestartIneligibleError()),
    dependencies: {
      signals: () => ({
        signal: controller.signal,
        interruptedExit: () => 130,
        handOff: () => undefined,
        stopRequested: () => controller.signal.aborted,
        dispose: () => undefined,
      }),
      lock: async (_scope, action) => {
        try {
          return await action(async () => undefined);
        } finally {
          // The request arrives while the lock directory is being removed.
          controller.abort();
        }
      },
      load: async () => run,
      pending: async () => null,
    },
  });
  expect(result).toBe(130);
});

test("a sent in-place restart that failed is reported for its outcome, never as success", () => {
  const owner = (cause: string) =>
    new NativeRuntimeRequestError({
      message: "Native runtime request failed.",
      nativeCode: "graph_foreground_refused",
      nativeCauseCode: cause,
    });
  // Uncertain rollback: the journal is kept; down is the way back.
  const uncertain = nativeInPlaceRestartFailure(
    owner("graph_extend_incomplete")
  );
  expect(uncertain.code).toBe("E_RECOVERY_REQUIRED");
  expect(uncertain.message).toContain("could not confirm its rollback");
  expect(uncertain.message).toContain("hack down, then hack up");
  // Slow health or a failed resume: stopped again, data retained, named cause.
  for (const cause of ["graph_deadline", "engine_rejected"]) {
    const failed = nativeInPlaceRestartFailure(owner(cause));
    expect(failed.code).toBe("E_STARTUP_INCOMPLETE");
    expect(failed.message).toContain(`(${cause})`);
    expect(failed.message).toContain("stopped again with data retained");
  }
  // Lost reply: no owner code, so the outcome is unknown, not a failure claim.
  for (const lost of [
    new NativeRuntimeRequestError({
      message: "Native runtime reply was lost.",
    }),
    new Error("socket closed"),
    owner("Not A Code"),
  ]) {
    const unknown = nativeInPlaceRestartFailure(lost);
    expect(unknown.code).toBe("E_RECOVERY_REQUIRED");
    expect(unknown.message).toContain("outcome is unconfirmed");
  }
});
