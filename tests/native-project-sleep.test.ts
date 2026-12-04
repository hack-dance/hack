import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { nativeProjectDown } from "../src/backends/native-project-down.ts";
import { beginNativeProjectFinalization } from "../src/backends/native-project-finalization.ts";
import {
  type NativeProjectRun,
  type NativeProjectRunScope,
  saveNativeProjectRun,
} from "../src/backends/native-project-run.ts";
import {
  isNativeSleepOptInEnabled,
  isSleepableReceiptPhase,
  isWakeableReceiptPhase,
  sleepNativeProjectRun,
  wakeNativeProjectRun,
} from "../src/backends/native-project-sleep.ts";
import type { NativeRuntimeSelection } from "../src/backends/native-runtime-client.ts";
import { expectClosedRefusal } from "./helpers/closed-refusal.ts";
import { restoreEnv } from "./helpers/env.ts";

const roots: string[] = [];
const savedSleepEnv = process.env.HACK_NATIVE_SLEEP;

afterEach(async () => {
  restoreEnv("HACK_NATIVE_SLEEP", savedSleepEnv);
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

const run: NativeProjectRun = {
  run: "a".repeat(32),
  owner: "b".repeat(32),
  namespace: "c".repeat(64),
  planId: "d".repeat(64),
};

const containerId = "e".repeat(64);

async function makeScope(): Promise<{
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
}> {
  const projectRoot = await realpath(
    await mkdtemp(join(tmpdir(), "hack-sleep-ts-"))
  );
  roots.push(projectRoot);
  const projectDir = join(projectRoot, ".hack");
  const nativeHome = join(projectRoot, "candidate");
  await mkdir(projectDir);
  await mkdir(nativeHome, { mode: 0o700 });
  const scope: NativeProjectRunScope = {
    projectRoot,
    projectDir,
    nativeHome,
    branch: null,
  };
  await saveNativeProjectRun({ ...scope, run });
  const finalization = await beginNativeProjectFinalization({ scope, run });
  await finalization.complete();
  const runtime: NativeRuntimeSelection = {
    binary: "/bin/echo",
    home: nativeHome,
  };
  return { runtime, scope };
}

function makeSnapshot(phase: string, state = "running") {
  return {
    receipt: {
      ...run,
      plan_id: run.planId,
      phase,
      resources: {
        "container:web": {
          kind: "container",
          key: "web",
          id: containerId,
          phase: "started",
        },
      },
    },
    journal_incomplete: false,
    observations: {
      "container:web": {
        state,
      },
    },
  };
}

test("isNativeSleepOptInEnabled requires explicit HACK_NATIVE_SLEEP=1", () => {
  expect(isNativeSleepOptInEnabled({})).toBe(false);
  expect(isNativeSleepOptInEnabled({ HACK_NATIVE_SLEEP: "" })).toBe(false);
  expect(isNativeSleepOptInEnabled({ HACK_NATIVE_SLEEP: "0" })).toBe(false);
  expect(isNativeSleepOptInEnabled({ HACK_NATIVE_SLEEP: "true" })).toBe(false);
  expect(isNativeSleepOptInEnabled({ HACK_NATIVE_SLEEP: "1" })).toBe(true);
  expect(isNativeSleepOptInEnabled({ HACK_NATIVE_SLEEP: " 1 " })).toBe(true);
});

test("receipt phase predicates match closed sleep and wake phases", () => {
  for (const phase of ["ready-observed", "sleep-intent", "sleeping"]) {
    expect(isSleepableReceiptPhase(phase)).toBe(true);
  }
  for (const phase of [
    "wake-intent",
    "cleanup-intent",
    "stopped-data-retained",
    "preparing",
    undefined,
  ]) {
    expect(isSleepableReceiptPhase(phase)).toBe(false);
  }
  for (const phase of [
    "sleeping",
    "sleep-intent",
    "wake-intent",
    "ready-observed",
  ]) {
    expect(isWakeableReceiptPhase(phase)).toBe(true);
  }
  for (const phase of ["cleanup-intent", "stopped-data-retained", "removed"]) {
    expect(isWakeableReceiptPhase(phase)).toBe(false);
  }
});

test("sleepNativeProjectRun and wakeNativeProjectRun invoke expected graph commands and validate replies", async () => {
  const { runtime, scope } = await makeScope();
  const seen: string[][] = [];
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    seen.push([...opts.args]);
    if (opts.args[1] === "sleep") {
      return {
        run: run.run,
        phase: "sleeping",
        containers_paused: 2,
        already_sleeping: false,
        elapsed_ms: 14,
      };
    }
    if (opts.args[1] === "wake") {
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 2,
        already_awake: false,
        elapsed_ms: 9,
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const slept = await sleepNativeProjectRun({
    runtime,
    projectRoot: scope.projectRoot,
    run: run.run,
    invoke,
  });
  expect(slept).toEqual({
    run: run.run,
    phase: "sleeping",
    containersPaused: 2,
    alreadySleeping: false,
    elapsedMs: 14,
  });

  const woke = await wakeNativeProjectRun({
    runtime,
    projectRoot: scope.projectRoot,
    run: run.run,
    invoke,
  });
  expect(woke).toEqual({
    run: run.run,
    phase: "ready-observed",
    containersUnpaused: 2,
    alreadyAwake: false,
    elapsedMs: 9,
  });

  expect(seen).toEqual([
    ["graph", "sleep", "--run-id", run.run, "--json"],
    ["graph", "wake", "--run-id", run.run, "--json"],
  ]);
});

test("sleepNativeProjectRun and wakeNativeProjectRun fail closed on malformed replies", async () => {
  const { runtime, scope } = await makeScope();
  const badInvoke = (async () => ({
    run: run.run,
    phase: "sleep-intent",
  })) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expectClosedRefusal(
    sleepNativeProjectRun({
      runtime,
      projectRoot: scope.projectRoot,
      run: run.run,
      invoke: badInvoke,
    }),
    "Native project sleep returned an unconfirmed response"
  );
  await expectClosedRefusal(
    wakeNativeProjectRun({
      runtime,
      projectRoot: scope.projectRoot,
      run: run.run,
      invoke: badInvoke,
    }),
    "Native project wake returned an unconfirmed response"
  );
});

test("nativeProjectDown keeps default stop/remove semantics unless sleep opt-in is enabled", async () => {
  restoreEnv("HACK_NATIVE_SLEEP", undefined);
  const { runtime, scope } = await makeScope();
  const calls: string[][] = [];
  let stopped = false;
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    calls.push([...opts.args]);
    if (opts.args[1] === "inspect") {
      return makeSnapshot(
        stopped ? "stopped-data-retained" : "ready-observed",
        stopped ? "absent" : "running"
      );
    }
    if (opts.args[1] === "cleanup") {
      stopped = true;
      return { phase: "stopped-data-retained" };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const result = await nativeProjectDown({ runtime, scope, invoke });
  expect(result).toEqual({
    backend: "native",
    status: "stopped",
    run: run.run,
    dataPreserved: true,
  });
  expect(calls.some((args) => args[1] === "cleanup")).toBe(true);
  expect(calls.some((args) => args[1] === "sleep")).toBe(false);
});

test("nativeProjectDown routes to graph sleep when HACK_NATIVE_SLEEP=1 or sleep: true is set", async () => {
  restoreEnv("HACK_NATIVE_SLEEP", "1");
  const { runtime, scope } = await makeScope();
  const calls: string[][] = [];
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    calls.push([...opts.args]);
    if (opts.args[1] === "inspect") {
      return makeSnapshot("ready-observed", "running");
    }
    if (opts.args[1] === "sleep") {
      return {
        run: run.run,
        phase: "sleeping",
        containers_paused: 1,
        already_sleeping: false,
        elapsed_ms: 12,
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const result = await nativeProjectDown({ runtime, scope, invoke });
  expect(result).toEqual({
    backend: "native",
    status: "stopped (sleeping)",
    run: run.run,
    dataPreserved: true,
    sleeping: true,
    containersPaused: 1,
    elapsedMs: 12,
  });
  expect(calls).toEqual([
    ["graph", "inspect", "--run-id", run.run, "--json"],
    ["graph", "sleep", "--run-id", run.run, "--json"],
  ]);

  // Explicit sleep: false overrides HACK_NATIVE_SLEEP=1 and performs a full stop.
  let stopped = false;
  const overrideCalls: string[][] = [];
  const stopInvoke = (async (opts: { readonly args: readonly string[] }) => {
    overrideCalls.push([...opts.args]);
    if (opts.args[1] === "inspect") {
      return makeSnapshot(
        stopped ? "stopped-data-retained" : "sleeping",
        stopped ? "absent" : "paused"
      );
    }
    if (opts.args[1] === "cleanup") {
      stopped = true;
      return { phase: "stopped-data-retained" };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const fullStop = await nativeProjectDown({
    runtime,
    scope,
    sleep: false,
    invoke: stopInvoke,
  });
  expect(fullStop).toEqual({
    backend: "native",
    status: "stopped",
    run: run.run,
    dataPreserved: true,
  });
  expect(overrideCalls.some((args) => args[1] === "cleanup")).toBe(true);
  expect(overrideCalls.some((args) => args[1] === "sleep")).toBe(false);
});
