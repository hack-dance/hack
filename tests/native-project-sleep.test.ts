import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { nativeProjectDown } from "../src/backends/native-project-down.ts";
import { nativeProjectExec } from "../src/backends/native-project-exec.ts";
import { beginNativeProjectFinalization } from "../src/backends/native-project-finalization.ts";
import { nativeProjectPs } from "../src/backends/native-project-observe.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
  type NativeProjectRunScope,
  removeNativeProjectRun,
  saveNativeProjectRun,
} from "../src/backends/native-project-run.ts";
import {
  isNativeSleepOptInEnabled,
  isSleepableReceiptPhase,
  isSleepingReceiptPhase,
  isWakeableReceiptPhase,
  sleepNativeProjectRun,
  waitForWokenReadiness,
  wakeNativeProjectRun,
} from "../src/backends/native-project-sleep.ts";
import { startNativeProject } from "../src/backends/native-project-start.ts";
import {
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
} from "../src/backends/native-runtime-client.ts";
import {
  answerNativeAlreadyRunning,
  classifyNativeAlreadyRunning,
  classifyPostWake,
} from "../src/commands/native-up-already-running.ts";
import type { ProjectContext } from "../src/lib/project.ts";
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

async function makeScope(savedRun: NativeProjectRun = run): Promise<{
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
  await saveNativeProjectRun({ ...scope, run: savedRun });
  const finalization = await beginNativeProjectFinalization({
    scope,
    run: savedRun,
  });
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
  expect(calls).toEqual([["graph", "sleep", "--run-id", run.run, "--json"]]);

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

test("isSleepingReceiptPhase and classifyNativeAlreadyRunning recognize sleeping phases", () => {
  for (const phase of ["sleeping", "sleep-intent", "wake-intent"]) {
    expect(isSleepingReceiptPhase(phase)).toBe(true);
    expect(
      classifyNativeAlreadyRunning({
        backend: "native",
        status: "observed",
        run: run.run,
        phase,
        items: [
          {
            service: "web",
            container: containerId,
            phase: "started",
            state: "paused",
            health: null,
            exitCode: null,
            readiness: "started",
          },
        ],
      })
    ).toEqual({ kind: "sleeping" });
  }
  expect(isSleepingReceiptPhase("ready-observed")).toBe(false);
  expect(isSleepingReceiptPhase("stopped-data-retained")).toBe(false);
  expect(isSleepingReceiptPhase(undefined)).toBe(false);
});

test("answerNativeAlreadyRunning auto-wakes a sleeping run and refuses mismatched selection without waking", async () => {
  const { runtime, scope } = await makeScope();
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  const configFile = join(scope.projectDir, "hack.config.json");
  await writeFile(
    composeFile,
    "services:\n  web:\n    image: alpine:3.20\n",
    "utf8"
  );
  await writeFile(
    configFile,
    JSON.stringify({ name: "sleep-demo", dev_host: "sleep-demo.hack" }),
    "utf8"
  );
  const project: ProjectContext = {
    projectRoot: scope.projectRoot,
    projectDirName: ".hack",
    projectDir: scope.projectDir,
    composeFile,
    envFile: join(scope.projectDir, ".env"),
    configFile,
  };
  const savedRun: NativeProjectRun = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
  };

  let wakeCalls = 0;
  let psCalls = 0;
  let stdout = "";
  const originalWrite = process.stdout.write.bind(process.stdout);
  process.stdout.write = ((chunk: string | Uint8Array) => {
    stdout +=
      typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    return true;
  }) as typeof process.stdout.write;

  try {
    const code = await answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => {
        psCalls += 1;
        return psCalls === 1
          ? {
              backend: "native",
              status: "observed",
              run: run.run,
              phase: "sleeping",
              items: [
                {
                  service: "web",
                  container: containerId,
                  phase: "started",
                  state: "paused",
                  health: null,
                  exitCode: null,
                  readiness: "started",
                },
              ],
            }
          : {
              backend: "native",
              status: "observed",
              run: run.run,
              phase: "ready-observed",
              items: [
                {
                  service: "web",
                  container: containerId,
                  phase: "started",
                  state: "running",
                  health: null,
                  exitCode: null,
                  readiness: "started",
                },
              ],
            };
      },
      wake: async (wakeOpts) => {
        wakeCalls += 1;
        expect(wakeOpts.run).toBe(run.run);
        return {
          run: run.run,
          phase: "ready-observed",
          containersUnpaused: 1,
          alreadyAwake: false,
          elapsedMs: 18,
        };
      },
    });
    expect(code).toBe(0);
    expect(wakeCalls).toBe(1);
    expect(psCalls).toBe(2);
    const parsed = JSON.parse(stdout) as {
      ok: boolean;
      data: {
        action: string;
        woken: boolean;
        alreadyRunning: boolean;
        wakeElapsedMs: number;
        containersUnpaused: number;
        services: { started: string[] };
      };
    };
    expect(parsed.ok).toBe(true);
    expect(parsed.data.action).toBe("up");
    expect(parsed.data.woken).toBe(true);
    expect(parsed.data.alreadyRunning).toBe(false);
    expect(parsed.data.wakeElapsedMs).toBe(18);
    expect(parsed.data.containersUnpaused).toBe(1);
    expect(parsed.data.services.started).toEqual(["web"]);
  } finally {
    process.stdout.write = originalWrite;
  }

  // Mismatched --env selection must fail before waking.
  let mismatchedWakeCalls = 0;
  await expect(
    answerNativeAlreadyRunning({
      native: runtime,
      json: false,
      selection: { env: "staging" },
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => ({
        backend: "native",
        status: "observed",
        run: run.run,
        phase: "sleeping",
        items: [
          {
            service: "web",
            container: containerId,
            phase: "started",
            state: "paused",
            health: null,
            exitCode: null,
            readiness: "started",
          },
        ],
      }),
      wake: async () => {
        mismatchedWakeCalls += 1;
        return {
          run: run.run,
          phase: "ready-observed",
          containersUnpaused: 1,
          alreadyAwake: false,
          elapsedMs: 10,
        };
      },
    })
  ).rejects.toThrow("different or unknown environment/profile selection");
  expect(mismatchedWakeCalls).toBe(0);
});

test("startNativeProject foreground path wakes a sleeping run when retained preflight sees live owner", async () => {
  const { runtime, scope } = await makeScope({
    ...run,
    effectiveEnvName: null,
    profiles: [],
    aws: null,
  });
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  await writeFile(
    composeFile,
    "services:\n  web:\n    image: alpine:3.20\n",
    "utf8"
  );
  const calls: string[][] = [];
  const progressPhases: string[] = [];
  const generation = "f".repeat(64);
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    calls.push([...opts.args]);
    if (opts.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        message: "owner running",
        nativeCode: "graph_foreground_owner_running",
      });
    }
    if (opts.args[1] === "inspect") {
      return makeSnapshot("sleeping", "paused");
    }
    if (opts.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation,
        foreground_alive: true,
        runtime_verified: true,
      };
    }
    if (opts.args[1] === "wake") {
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 1,
        already_awake: false,
        elapsed_ms: 11,
        services: [
          {
            service: "web",
            container: containerId,
            state: "running",
            health: "none",
            readiness: "started",
            exit_code: null,
          },
        ],
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const code = await startNativeProject({
    runtime,
    scope,
    composeFile,
    sharedSource: true,
    watchPool: false,
    before: async () => ({
      cleanup: async () => {},
    }),
    onProgress: (event) => {
      progressPhases.push(event.phase);
    },
    dependencies: {
      invoke,
    },
  });
  expect(code).toBe(0);
  expect(progressPhases).toEqual(["ready"]);
  expect(calls).toEqual([
    ["graph", "retained-preflight", "--run-id", run.run, "--json"],
    ["graph", "inspect", "--run-id", run.run, "--json"],
    ["graph", "owner-status", "--run-id", run.run, "--json"],
    [
      "graph",
      "wake",
      "--run-id",
      run.run,
      "--expect-container",
      `web=${containerId}`,
      "--json",
    ],
  ]);
});

test("classifyPostWake treats running services with stale pause-window healthchecks as warming and fails genuinely stopped/paused services", () => {
  const afterStaleHealth = classifyPostWake({
    backend: "native",
    status: "observed",
    run: run.run,
    phase: "ready-observed",
    items: [
      {
        service: "web",
        container: containerId,
        phase: "started",
        state: "running",
        health: "healthy",
        exitCode: null,
        readiness: "started",
      },
      {
        service: "db",
        container: "1".repeat(64),
        phase: "started",
        state: "running",
        health: "unhealthy",
        exitCode: null,
        readiness: "healthy",
      },
      {
        service: "cache",
        container: "2".repeat(64),
        phase: "started",
        state: "running",
        health: "starting",
        exitCode: null,
        readiness: "healthy",
      },
      {
        service: "migrate",
        container: "3".repeat(64),
        phase: "started",
        state: "exited",
        health: null,
        exitCode: 0,
        readiness: "completed",
      },
    ],
  });
  expect(afterStaleHealth).toEqual({
    kind: "running",
    started: ["web"],
    completed: ["migrate"],
    warming: ["cache", "db"],
    readiness: "warming",
  });

  const stillPaused = classifyPostWake({
    backend: "native",
    status: "observed",
    run: run.run,
    phase: "ready-observed",
    items: [
      {
        service: "web",
        container: containerId,
        phase: "started",
        state: "running",
        health: null,
        exitCode: null,
        readiness: "started",
      },
      {
        service: "db",
        container: "1".repeat(64),
        phase: "started",
        state: "paused",
        health: "unhealthy",
        exitCode: null,
        readiness: "healthy",
      },
    ],
  });
  expect(stillPaused).toEqual({
    kind: "partial",
    down: ["db"],
    resumable: false,
  });
});

test("wakeNativeProjectRun parses optional services summary and fails closed on malformed services", async () => {
  const { runtime, scope } = await makeScope();
  const validInvoke = (async () => ({
    run: run.run,
    phase: "ready-observed",
    containers_unpaused: 2,
    already_awake: false,
    elapsed_ms: 7,
    services: [
      {
        service: "web",
        container: containerId,
        state: "running",
        health: "healthy",
        readiness: "started",
        exit_code: null,
      },
      {
        service: "migrate",
        container: "1".repeat(64),
        state: "exited",
        health: null,
        readiness: "completed",
        exit_code: 0,
      },
    ],
  })) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const woke = await wakeNativeProjectRun({
    runtime,
    projectRoot: scope.projectRoot,
    run: run.run,
    invoke: validInvoke,
  });
  expect(woke).toEqual({
    run: run.run,
    phase: "ready-observed",
    containersUnpaused: 2,
    alreadyAwake: false,
    elapsedMs: 7,
    services: [
      {
        service: "web",
        container: containerId,
        state: "running",
        health: "healthy",
        readiness: "started",
        exitCode: null,
      },
      {
        service: "migrate",
        container: "1".repeat(64),
        state: "exited",
        health: null,
        readiness: "completed",
        exitCode: 0,
      },
    ],
  });

  const malformedServicesInvoke = (async () => ({
    run: run.run,
    phase: "ready-observed",
    containers_unpaused: 1,
    already_awake: false,
    elapsed_ms: 5,
    services: [
      {
        service: "web",
        container: "not-a-container-id",
        state: "running",
        health: null,
        readiness: "started",
        exit_code: null,
      },
    ],
  })) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expectClosedRefusal(
    wakeNativeProjectRun({
      runtime,
      projectRoot: scope.projectRoot,
      run: run.run,
      invoke: malformedServicesInvoke,
    }),
    "Native project wake returned an unconfirmed response"
  );
});

test("answerNativeAlreadyRunning skips second observePs when wake returns services", async () => {
  const { runtime, scope } = await makeScope();
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  const configFile = join(scope.projectDir, "hack.config.json");
  await writeFile(
    composeFile,
    "services:\n  web:\n    image: alpine:3.20\n",
    "utf8"
  );
  await writeFile(
    configFile,
    JSON.stringify({
      name: "sleep-fast-wake",
      dev_host: "sleep-fast-wake.hack",
    }),
    "utf8"
  );
  const project: ProjectContext = {
    projectRoot: scope.projectRoot,
    projectDirName: ".hack",
    projectDir: scope.projectDir,
    composeFile,
    envFile: join(scope.projectDir, ".env"),
    configFile,
  };
  const savedRun: NativeProjectRun = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
  };

  let psCalls = 0;
  let wakeCalls = 0;
  let stdout = "";
  const originalWrite = process.stdout.write.bind(process.stdout);
  process.stdout.write = ((chunk: string | Uint8Array) => {
    stdout +=
      typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    return true;
  }) as typeof process.stdout.write;

  try {
    const code = await answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => {
        psCalls += 1;
        return {
          backend: "native",
          status: "observed",
          run: run.run,
          phase: "sleeping",
          items: [
            {
              service: "web",
              container: containerId,
              phase: "started",
              state: "paused",
              health: null,
              exitCode: null,
              readiness: "started",
            },
          ],
        };
      },
      wake: async () => {
        wakeCalls += 1;
        return {
          run: run.run,
          phase: "ready-observed",
          containersUnpaused: 1,
          alreadyAwake: false,
          elapsedMs: 6,
          services: [
            {
              service: "web",
              container: containerId,
              state: "running",
              health: "none",
              readiness: "started",
              exitCode: null,
            },
          ],
        };
      },
    });
    expect(code).toBe(0);
    expect(wakeCalls).toBe(1);
    expect(psCalls).toBe(1);
    const parsed = JSON.parse(stdout) as {
      ok: boolean;
      data: {
        woken: boolean;
        wakeElapsedMs: number;
        services: { started: string[] };
      };
    };
    expect(parsed.ok).toBe(true);
    expect(parsed.data.woken).toBe(true);
    expect(parsed.data.wakeElapsedMs).toBe(6);
    expect(parsed.data.services.started).toEqual(["web"]);
  } finally {
    process.stdout.write = originalWrite;
  }
});

test("nativeProjectDown with sleep opt-in falls back to graph inspect on graph_sleep_refused", async () => {
  restoreEnv("HACK_NATIVE_SLEEP", "1");
  const { runtime, scope } = await makeScope();
  const calls: string[][] = [];
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    calls.push([...opts.args]);
    if (opts.args[1] === "sleep") {
      throw new NativeRuntimeRequestError({
        message: "Graph phase 'stopped-data-retained' cannot enter sleep.",
        nativeCode: "graph_sleep_refused",
      });
    }
    if (opts.args[1] === "inspect") {
      return makeSnapshot("stopped-data-retained", "absent");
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
  expect(calls).toEqual([
    ["graph", "sleep", "--run-id", run.run, "--json"],
    ["graph", "inspect", "--run-id", run.run, "--json"],
  ]);
});

test("nativeProjectExec automatically wakes a sleeping project before refreshing dependencies and executing", async () => {
  const { runtime, scope } = await makeScope();
  const calls: string[][] = [];
  let awake = false;
  const generation = "f".repeat(64);
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    calls.push([...opts.args]);
    if (opts.args[1] === "status") {
      return makeSnapshot(
        awake ? "ready-observed" : "sleeping",
        awake ? "running" : "paused"
      );
    }
    if (opts.args[1] === "wake") {
      awake = true;
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 1,
        already_awake: false,
        elapsed_ms: 8,
        services: [
          {
            service: "web",
            container: containerId,
            state: "running",
            health: "none",
            readiness: "started",
            exit_code: null,
          },
        ],
      };
    }
    if (opts.args[1] === "refresh-dependencies") {
      expect(awake).toBe(true);
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        owner: run.owner,
        namespace: run.namespace,
        generation,
        changed_slots: [],
      };
    }
    if (opts.args[1] === "exec") {
      expect(awake).toBe(true);
      return {
        exit_code: 0,
        stdout_base64: Buffer.from("woke-and-ran\n").toString("base64"),
        stderr_base64: "",
        truncated: false,
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const result = await nativeProjectExec({
    runtime,
    scope,
    service: "web",
    argv: ["echo", "woke-and-ran"],
    invoke,
  });
  expect(result.exitCode).toBe(0);
  expect(result.stdout.toString("utf8")).toBe("woke-and-ran\n");
  expect(result.stderr.toString("utf8")).toBe("");
  expect(result.truncated).toBe(false);
  expect(calls.map((args) => args.slice(0, 2))).toEqual([
    ["graph", "status"],
    ["graph", "wake"],
    ["graph", "refresh-dependencies"],
    ["graph", "status"],
    ["graph", "exec"],
    ["graph", "status"],
  ]);
});

test("nativeProjectPs cross-checks foreground owner on sleeping runs so dead owner routes to recovery", async () => {
  const { runtime, scope } = await makeScope();
  const calls: string[][] = [];
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    calls.push([...opts.args]);
    if (opts.args[1] === "status") {
      return {
        receipt: {
          ...run,
          plan_id: run.planId,
          phase: "sleeping",
          relay_startup: { control_only: true },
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
          "container:web": { state: "paused" },
        },
      };
    }
    if (opts.args[1] === "owner-status") {
      throw new NativeRuntimeRequestError({
        message: "owner gone",
        nativeCode: "graph_owner_recovery",
      });
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const ps = await nativeProjectPs({ runtime, scope, invoke });
  expect(ps.status).toBe("owner_unconfirmed");
  expect(ps.phase).toBe("sleeping");
  expect(calls).toEqual([
    ["graph", "status", "--run-id", run.run, "--json"],
    ["graph", "owner-status", "--run-id", run.run, "--json"],
  ]);
  // Detached `up` MUST route through recovery/launch, never wake a dead-owner sleeping receipt.
  expect(classifyNativeAlreadyRunning(ps)).toEqual({ kind: "launch" });
});

test("nativeProjectPs distinguishes paused from running services and does not mark paused ports observed", async () => {
  const { runtime, scope } = await makeScope();
  const dbId = "f".repeat(64);
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    if (opts.args[1] === "status") {
      return {
        receipt: {
          ...run,
          plan_id: run.planId,
          phase: "sleep-intent",
          readiness: { web: "started", db: "started" },
          resources: {
            "container:web": {
              kind: "container",
              key: "web",
              id: containerId,
              phase: "started",
              loopback_ports: [
                {
                  host_ip: "127.0.0.1",
                  host_port: 18_080,
                  target: 8080,
                  protocol: "tcp",
                },
              ],
            },
            "container:db": {
              kind: "container",
              key: "db",
              id: dbId,
              phase: "started",
              loopback_ports: [
                {
                  host_ip: "127.0.0.1",
                  host_port: 15_432,
                  target: 5432,
                  protocol: "tcp",
                },
              ],
            },
          },
        },
        journal_incomplete: false,
        observations: {
          "container:web": { state: "paused" },
          "container:db": { state: "running", health: "none" },
        },
        port_endpoints: {
          "db:5432": {
            ip: "10.88.0.2",
            port: 5432,
          },
        },
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  const ps = await nativeProjectPs({ runtime, scope, invoke });
  expect(ps.status).toBe("observed");
  expect(ps.phase).toBe("sleep-intent");
  const web = ps.items.find((item) => item.service === "web");
  const db = ps.items.find((item) => item.service === "db");
  expect(web?.state).toBe("paused");
  expect(db?.state).toBe("running");
  const webPort = ps.ports?.find((p) => p.service === "web");
  const dbPort = ps.ports?.find((p) => p.service === "db");
  expect(webPort?.state).toBe("unconfirmed");
  expect(dbPort?.state).toBe("unconfirmed");
});

test("startNativeProject foreground wake refuses unverified owner-status and refuses exited service after wake", async () => {
  const { runtime, scope } = await makeScope({
    ...run,
    effectiveEnvName: null,
    profiles: [],
    aws: null,
  });
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  await writeFile(
    composeFile,
    "services:\n  web:\n    image: alpine:3.20\n",
    "utf8"
  );

  // Case 1: owner-status reports runtime_verified: false -> must refuse BEFORE calling graph wake.
  const calls1: string[][] = [];
  const invokeUnverified = (async (opts: {
    readonly args: readonly string[];
  }) => {
    calls1.push([...opts.args]);
    if (opts.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        message: "owner running",
        nativeCode: "graph_foreground_owner_running",
      });
    }
    if (opts.args[1] === "inspect") {
      return makeSnapshot("sleeping", "paused");
    }
    if (opts.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation: "f".repeat(64),
        foreground_alive: true,
        runtime_verified: false,
        runtime_error: "graph_startup",
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      before: async () => ({ cleanup: async () => {} }),
      dependencies: { invoke: invokeUnverified },
    })
  ).rejects.toThrow("owner running");
  expect(calls1.some((args) => args[1] === "owner-status")).toBe(true);
  expect(calls1.some((args) => args[1] === "wake")).toBe(false);

  // Case 2: owner-status verified, wake returns an exited non-completed service -> must refuse E_STARTUP_INCOMPLETE.
  const progressPhases: string[] = [];
  const invokeExitedAfterWake = (async (opts: {
    readonly args: readonly string[];
  }) => {
    if (opts.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        message: "owner running",
        nativeCode: "graph_foreground_owner_running",
      });
    }
    if (opts.args[1] === "inspect") {
      return makeSnapshot("sleeping", "paused");
    }
    if (opts.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation: "f".repeat(64),
        foreground_alive: true,
        runtime_verified: true,
      };
    }
    if (opts.args[1] === "wake") {
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 1,
        already_awake: false,
        elapsed_ms: 9,
        services: [
          {
            service: "web",
            container: containerId,
            state: "exited",
            health: null,
            readiness: "started",
            exit_code: 1,
          },
        ],
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      before: async () => ({ cleanup: async () => {} }),
      onProgress: (event) => {
        progressPhases.push(event.phase);
      },
      dependencies: { invoke: invokeExitedAfterWake },
    })
  ).rejects.toThrow("these services are not running: web");
  expect(progressPhases).toEqual([]);
});

test("answerNativeAlreadyRunning with wait: true qualifies warming healthchecks after wake before returning", async () => {
  const { runtime, scope } = await makeScope();
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  const configFile = join(scope.projectDir, "hack.config.json");
  await writeFile(
    composeFile,
    "services:\n  db:\n    image: alpine:3.20\n",
    "utf8"
  );
  await writeFile(
    configFile,
    JSON.stringify({
      name: "sleep-wait-demo",
      dev_host: "sleep-wait-demo.hack",
    }),
    "utf8"
  );
  const project: ProjectContext = {
    projectRoot: scope.projectRoot,
    projectDirName: ".hack",
    projectDir: scope.projectDir,
    composeFile,
    envFile: join(scope.projectDir, ".env"),
    configFile,
  };
  const savedRun: NativeProjectRun = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
  };

  let psCalls = 0;
  let stdout = "";
  const originalWrite = process.stdout.write.bind(process.stdout);
  process.stdout.write = ((chunk: string | Uint8Array) => {
    stdout +=
      typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    return true;
  }) as typeof process.stdout.write;

  try {
    const code = await answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      wait: true,
      waitTimeoutMs: 2000,
      waitPollIntervalMs: 10,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => {
        psCalls += 1;
        if (psCalls === 1) {
          return {
            backend: "native",
            status: "observed",
            run: run.run,
            phase: "sleeping",
            items: [
              {
                service: "db",
                container: containerId,
                phase: "started",
                state: "paused",
                health: "unhealthy",
                exitCode: null,
                readiness: "healthy",
              },
            ],
          };
        }
        // First poll after wake: still warming (stale unhealthy from pause window).
        // Second poll after wake: refreshed to healthy!
        return {
          backend: "native",
          status: "observed",
          run: run.run,
          phase: "ready-observed",
          items: [
            {
              service: "db",
              container: containerId,
              phase: "started",
              state: "running",
              health: psCalls === 2 ? "unhealthy" : "healthy",
              exitCode: null,
              readiness: "healthy",
            },
          ],
        };
      },
      wake: async () => ({
        run: run.run,
        phase: "ready-observed",
        containersUnpaused: 1,
        alreadyAwake: false,
        elapsedMs: 12,
        services: [
          {
            service: "db",
            container: containerId,
            state: "running",
            health: "unhealthy",
            readiness: "healthy",
            exitCode: null,
          },
        ],
      }),
    });
    expect(code).toBe(0);
    expect(psCalls).toBe(3);
    const parsed = JSON.parse(stdout) as {
      ok: boolean;
      data: {
        woken: boolean;
        readiness: string;
        services: { started: string[]; warming?: string[] };
      };
    };
    expect(parsed.ok).toBe(true);
    expect(parsed.data.woken).toBe(true);
    expect(parsed.data.readiness).toBe("ready");
    expect(parsed.data.services.started).toEqual(["db"]);
    expect(parsed.data.services.warming).toEqual([]);
  } finally {
    process.stdout.write = originalWrite;
  }
});

test("waitForWokenReadiness fails closed with run_changed when observed run changes", async () => {
  const replacementRun = "run-replacement-9999";
  let observeCalls = 0;
  const result = await waitForWokenReadiness({
    expectedRun: run.run,
    expectedContainers: new Map([["db", containerId]]),
    initial: {
      kind: "running",
      started: [],
      completed: [],
      warming: ["db"],
      readiness: "warming",
    },
    timeoutMs: 2000,
    pollIntervalMs: 5,
    observe: async () => {
      observeCalls += 1;
      return {
        status: "observed",
        run: replacementRun,
        phase: "ready-observed",
        items: [
          {
            service: "db",
            container: "9".repeat(64),
            state: "running",
            health: "healthy",
            readiness: "healthy",
            exitCode: null,
          },
        ],
      };
    },
  });
  expect(observeCalls).toBe(1);
  expect(result).toEqual({ kind: "unconfirmed", reason: "run_changed" });
});

test("waitForWokenReadiness fails closed with containers_changed when container IDs change under the same run ID", async () => {
  const replacementContainer = "9".repeat(64);
  let observeCalls = 0;
  const result = await waitForWokenReadiness({
    expectedRun: run.run,
    expectedContainers: new Map([["db", containerId]]),
    initial: {
      kind: "running",
      started: [],
      completed: [],
      warming: ["db"],
      readiness: "warming",
    },
    timeoutMs: 2000,
    pollIntervalMs: 5,
    observe: async () => {
      observeCalls += 1;
      return {
        status: "observed",
        run: run.run,
        phase: "ready-observed",
        items: [
          {
            service: "db",
            container: replacementContainer,
            state: "running",
            health: "healthy",
            readiness: "healthy",
            exitCode: null,
          },
        ],
      };
    },
  });
  expect(observeCalls).toBe(1);
  expect(result).toEqual({ kind: "unconfirmed", reason: "containers_changed" });
});

test("answerNativeAlreadyRunning fails closed when run changes during --wait polling or fallback ps", async () => {
  const { runtime, scope } = await makeScope();
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  const configFile = join(scope.projectDir, "hack.config.json");
  await writeFile(
    composeFile,
    "services:\n  db:\n    image: alpine:3.20\n",
    "utf8"
  );
  await writeFile(
    configFile,
    JSON.stringify({
      name: "sleep-run-change",
      dev_host: "sleep-run-change.hack",
    }),
    "utf8"
  );
  const project: ProjectContext = {
    projectRoot: scope.projectRoot,
    projectDirName: ".hack",
    projectDir: scope.projectDir,
    composeFile,
    envFile: join(scope.projectDir, ".env"),
    configFile,
  };
  const savedRun: NativeProjectRun = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
  };
  const replacementRun = "run-replaced-by-up-2";

  // Case 1: --wait poll observes a healthy replacement run -> must fail closed with run_changed.
  let waitPsCalls = 0;
  await expect(
    answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      wait: true,
      waitTimeoutMs: 2000,
      waitPollIntervalMs: 5,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => {
        waitPsCalls += 1;
        if (waitPsCalls === 1) {
          return {
            backend: "native",
            status: "observed",
            run: run.run,
            phase: "sleeping",
            items: [
              {
                service: "db",
                container: containerId,
                phase: "started",
                state: "paused",
                health: "unhealthy",
                exitCode: null,
                readiness: "healthy",
              },
            ],
          };
        }
        return {
          backend: "native",
          status: "observed",
          run: replacementRun,
          phase: "ready-observed",
          items: [
            {
              service: "db",
              container: "8".repeat(64),
              phase: "started",
              state: "running",
              health: "healthy",
              exitCode: null,
              readiness: "healthy",
            },
          ],
        };
      },
      wake: async () => ({
        run: run.run,
        phase: "ready-observed",
        containersUnpaused: 1,
        alreadyAwake: false,
        elapsedMs: 12,
        services: [
          {
            service: "db",
            container: containerId,
            state: "running",
            health: "unhealthy",
            readiness: "healthy",
            exitCode: null,
          },
        ],
      }),
    })
  ).rejects.toThrow("run_changed");
  expect(waitPsCalls).toBe(2);

  // Case 2: wake omits services and fallback observePs returns a healthy replacement run -> must fail closed.
  let fallbackPsCalls = 0;
  await expect(
    answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      wait: false,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => {
        fallbackPsCalls += 1;
        if (fallbackPsCalls === 1) {
          return {
            backend: "native",
            status: "observed",
            run: run.run,
            phase: "sleeping",
            items: [
              {
                service: "db",
                container: containerId,
                phase: "started",
                state: "paused",
                health: "healthy",
                exitCode: null,
                readiness: "healthy",
              },
            ],
          };
        }
        return {
          backend: "native",
          status: "observed",
          run: replacementRun,
          phase: "ready-observed",
          items: [
            {
              service: "db",
              container: "7".repeat(64),
              phase: "started",
              state: "running",
              health: "healthy",
              exitCode: null,
              readiness: "healthy",
            },
          ],
        };
      },
      wake: async () => ({
        run: run.run,
        phase: "ready-observed",
        containersUnpaused: 1,
        alreadyAwake: false,
        elapsedMs: 12,
      }),
    })
  ).rejects.toThrow("run_changed");
  expect(fallbackPsCalls).toBe(2);
});

test("answerNativeAlreadyRunning fails closed with containers_changed when containers are replaced under the same run ID", async () => {
  const { runtime, scope } = await makeScope();
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  const configFile = join(scope.projectDir, "hack.config.json");
  await writeFile(
    composeFile,
    "services:\n  db:\n    image: alpine:3.20\n",
    "utf8"
  );
  await writeFile(
    configFile,
    JSON.stringify({
      name: "sleep-container-change",
      dev_host: "sleep-container-change.hack",
    }),
    "utf8"
  );
  const project: ProjectContext = {
    projectRoot: scope.projectRoot,
    projectDirName: ".hack",
    projectDir: scope.projectDir,
    composeFile,
    envFile: join(scope.projectDir, ".env"),
    configFile,
  };
  const savedRun: NativeProjectRun = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
  };
  const replacementContainer = "5".repeat(64);
  const sleepingPs = {
    backend: "native" as const,
    status: "observed" as const,
    run: run.run,
    phase: "sleeping",
    items: [
      {
        service: "db",
        container: containerId,
        phase: "started",
        state: "paused",
        health: "unhealthy",
        exitCode: null,
        readiness: "healthy" as const,
      },
    ],
  };

  // Case 1: wake.services reports a replacement container ID under the same run ID.
  await expect(
    answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      wait: false,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => sleepingPs,
      wake: async () => ({
        run: run.run,
        phase: "ready-observed",
        containersUnpaused: 1,
        alreadyAwake: false,
        elapsedMs: 10,
        services: [
          {
            service: "db",
            container: replacementContainer,
            state: "running",
            health: "healthy",
            readiness: "healthy",
            exitCode: null,
          },
        ],
      }),
    })
  ).rejects.toThrow("containers_changed");

  // Case 2: wake omits services and fallback observePs returns a replacement container under the same run ID.
  let fallbackCalls = 0;
  await expect(
    answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      wait: false,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => {
        fallbackCalls += 1;
        if (fallbackCalls === 1) {
          return sleepingPs;
        }
        return {
          ...sleepingPs,
          phase: "ready-observed",
          items: [
            {
              service: "db",
              container: replacementContainer,
              phase: "started",
              state: "running",
              health: "healthy",
              exitCode: null,
              readiness: "healthy" as const,
            },
          ],
        };
      },
      wake: async () => ({
        run: run.run,
        phase: "ready-observed",
        containersUnpaused: 1,
        alreadyAwake: false,
        elapsedMs: 10,
      }),
    })
  ).rejects.toThrow("containers_changed");
  expect(fallbackCalls).toBe(2);

  // Case 3: --wait poll observes a replacement container ID under the same run ID (same-run restore/recreate).
  let waitCalls = 0;
  await expect(
    answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      wait: true,
      waitTimeoutMs: 2000,
      waitPollIntervalMs: 5,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => {
        waitCalls += 1;
        if (waitCalls === 1) {
          return sleepingPs;
        }
        return {
          ...sleepingPs,
          phase: "ready-observed",
          items: [
            {
              service: "db",
              container: replacementContainer,
              phase: "started",
              state: "running",
              health: "healthy",
              exitCode: null,
              readiness: "healthy" as const,
            },
          ],
        };
      },
      wake: async () => ({
        run: run.run,
        phase: "ready-observed",
        containersUnpaused: 1,
        alreadyAwake: false,
        elapsedMs: 10,
        services: [
          {
            service: "db",
            container: containerId,
            state: "running",
            health: "unhealthy",
            readiness: "healthy",
            exitCode: null,
          },
        ],
      }),
    })
  ).rejects.toThrow("containers_changed");
  expect(waitCalls).toBe(2);
});

test("startNativeProject foreground wake fails closed when saved run or container generation changes", async () => {
  const initialRun: NativeProjectRun = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
    aws: null,
  };
  const { runtime, scope } = await makeScope(initialRun);
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  await writeFile(
    composeFile,
    "services:\n  db:\n    image: alpine:3.20\n",
    "utf8"
  );
  const replacementRun: NativeProjectRun = {
    ...initialRun,
    run: "9".repeat(32),
  };
  const generation = "f".repeat(64);
  const replacementContainer = "6".repeat(64);

  const makeDbSnapshot = (opts: {
    readonly targetRun: NativeProjectRun;
    readonly phase: string;
    readonly container: string;
    readonly state: string;
    readonly health: string;
  }) => ({
    receipt: {
      ...opts.targetRun,
      plan_id: opts.targetRun.planId,
      phase: opts.phase,
      resources: {
        "container:db": {
          kind: "container",
          key: "db",
          id: opts.container,
          phase: "started",
          readiness: "healthy",
        },
      },
    },
    journal_incomplete: false,
    observations: {
      "container:db": {
        state: opts.state,
        health: opts.health,
      },
    },
  });

  const makeSleepingDbSnapshot = () =>
    makeDbSnapshot({
      targetRun: initialRun,
      phase: "sleeping",
      container: containerId,
      state: "paused",
      health: "unhealthy",
    });

  const makeReplacementSnapshot = () =>
    makeDbSnapshot({
      targetRun: replacementRun,
      phase: "ready-observed",
      container: replacementContainer,
      state: "running",
      health: "healthy",
    });

  const replaceSavedRun = async (next: NativeProjectRun) => {
    const current = await loadNativeProjectRun(scope);
    if (current) {
      await removeNativeProjectRun({ ...scope, expected: current });
    }
    await saveNativeProjectRun({ ...scope, run: next });
    const finalization = await beginNativeProjectFinalization({
      scope,
      run: next,
    });
    await finalization.complete();
  };

  // Case 1: wake returns warming db; before the first --wait poll, the project's
  // saved run mapping switches to a healthy replacement run -> must reject with run_changed.
  const progressPhases1: string[] = [];
  let wakeReplacedMapping = false;
  const invokeWaitChange = (async (opts: {
    readonly args: readonly string[];
  }) => {
    if (opts.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        message: "owner running",
        nativeCode: "graph_foreground_owner_running",
      });
    }
    if (opts.args[1] === "inspect" || opts.args[1] === "status") {
      if (wakeReplacedMapping) {
        return makeReplacementSnapshot();
      }
      return makeSleepingDbSnapshot();
    }
    if (opts.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation,
        foreground_alive: true,
        runtime_verified: true,
      };
    }
    if (opts.args[1] === "wake") {
      wakeReplacedMapping = true;
      await replaceSavedRun(replacementRun);
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 1,
        already_awake: false,
        elapsed_ms: 8,
        services: [
          {
            service: "db",
            container: containerId,
            state: "running",
            health: "unhealthy",
            readiness: "healthy",
            exit_code: null,
          },
        ],
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      waitForReady: true,
      before: async () => ({ cleanup: async () => {} }),
      onProgress: (event) => {
        progressPhases1.push(event.phase);
      },
      dependencies: { invoke: invokeWaitChange },
    })
  ).rejects.toThrow("run_changed");
  expect(progressPhases1).toEqual([]);

  // Reset saved mapping to the original sleeping run for Case 2.
  await replaceSavedRun(initialRun);

  // Case 2: wake omits services and fallback observeWoken reads a replacement run -> must reject with run_changed.
  let fallbackReplaced = false;
  const invokeFallbackChange = (async (opts: {
    readonly args: readonly string[];
  }) => {
    if (opts.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        message: "owner running",
        nativeCode: "graph_foreground_owner_running",
      });
    }
    if (opts.args[1] === "inspect" || opts.args[1] === "status") {
      if (fallbackReplaced) {
        return makeReplacementSnapshot();
      }
      return makeSleepingDbSnapshot();
    }
    if (opts.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation,
        foreground_alive: true,
        runtime_verified: true,
      };
    }
    if (opts.args[1] === "wake") {
      fallbackReplaced = true;
      await replaceSavedRun(replacementRun);
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 1,
        already_awake: false,
        elapsed_ms: 8,
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      waitForReady: false,
      before: async () => ({ cleanup: async () => {} }),
      dependencies: { invoke: invokeFallbackChange },
    })
  ).rejects.toThrow("run_changed");

  // Reset saved mapping to the original sleeping run for Case 3 & Case 4 (same run ID, recreated container).
  await replaceSavedRun(initialRun);

  // Case 3: same run ID is restored/recreated with a new container ID before the first --wait poll -> containers_changed.
  let sameRunRecreated = false;
  const invokeSameRunWaitChange = (async (opts: {
    readonly args: readonly string[];
  }) => {
    if (opts.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        message: "owner running",
        nativeCode: "graph_foreground_owner_running",
      });
    }
    if (opts.args[1] === "inspect" || opts.args[1] === "status") {
      if (sameRunRecreated) {
        return makeDbSnapshot({
          targetRun: initialRun,
          phase: "ready-observed",
          container: replacementContainer,
          state: "running",
          health: "healthy",
        });
      }
      return makeSleepingDbSnapshot();
    }
    if (opts.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation,
        foreground_alive: true,
        runtime_verified: true,
      };
    }
    if (opts.args[1] === "wake") {
      sameRunRecreated = true;
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 1,
        already_awake: false,
        elapsed_ms: 8,
        services: [
          {
            service: "db",
            container: containerId,
            state: "running",
            health: "unhealthy",
            readiness: "healthy",
            exit_code: null,
          },
        ],
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      waitForReady: true,
      before: async () => ({ cleanup: async () => {} }),
      dependencies: { invoke: invokeSameRunWaitChange },
    })
  ).rejects.toThrow("containers_changed");

  // Case 4: wake omits services and fallback observeWoken reads a recreated container under the same run ID -> containers_changed.
  let sameRunFallbackRecreated = false;
  const invokeSameRunFallbackChange = (async (opts: {
    readonly args: readonly string[];
  }) => {
    if (opts.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        message: "owner running",
        nativeCode: "graph_foreground_owner_running",
      });
    }
    if (opts.args[1] === "inspect" || opts.args[1] === "status") {
      if (sameRunFallbackRecreated) {
        return makeDbSnapshot({
          targetRun: initialRun,
          phase: "ready-observed",
          container: replacementContainer,
          state: "running",
          health: "healthy",
        });
      }
      return makeSleepingDbSnapshot();
    }
    if (opts.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation,
        foreground_alive: true,
        runtime_verified: true,
      };
    }
    if (opts.args[1] === "wake") {
      sameRunFallbackRecreated = true;
      return {
        run: run.run,
        phase: "ready-observed",
        containers_unpaused: 1,
        already_awake: false,
        elapsed_ms: 8,
      };
    }
    throw new Error(`unexpected args: ${opts.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      waitForReady: false,
      before: async () => ({ cleanup: async () => {} }),
      dependencies: { invoke: invokeSameRunFallbackChange },
    })
  ).rejects.toThrow("containers_changed");
});

test("nativeProjectDown recovers sleeping, sleep-intent, and wake-intent runs with dead owners on the same boot and after pool stop", async () => {
  for (const sleepPhase of [
    "sleeping",
    "sleep-intent",
    "wake-intent",
  ] as const) {
    // Same-boot recovery (plain `hack down` and `hack down --recover`) when foreground owner exited.
    for (const recover of [false, true]) {
      const { runtime, scope } = await makeScope();
      const calls: string[] = [];
      let recovered = false;
      const result = await nativeProjectDown({
        runtime,
        scope,
        recover,
        invoke: async (request) => {
          const command = request.args[1] ?? "";
          calls.push(command);
          if (command === "cleanup") {
            throw new NativeRuntimeRequestError({
              message: "foreground owner recovery required",
              nativeCode: "graph_owner_recovery",
            });
          }
          if (command === "foreground-owner") {
            return {
              version: 1,
              run: run.run,
              owner: run.owner,
              phase: sleepPhase,
              foreground: "exited",
              receipt_sha256: "f".repeat(64),
              cross_boot_relay: true,
              cross_boot_start: false,
              cross_boot_stop: false,
              live_owner_recovery: null,
              dead_owner_recovery: null,
            };
          }
          if (command === "recover-live-owner") {
            recovered = true;
            return {
              run: run.run,
              phase: "stopped-data-retained",
              recovered: true,
              data_retained: true,
              publisher_retired: true,
              same_boot: true,
            };
          }
          if (command === "managed-hostname-authority") {
            return { authority: { present: false } };
          }
          expect(command).toBe("inspect");
          return makeSnapshot(
            recovered ? "stopped-data-retained" : sleepPhase,
            recovered ? "absent" : "paused"
          );
        },
      });
      expect(result).toMatchObject({ status: "stopped", dataPreserved: true });
      expect(calls).toContain("recover-live-owner");
    }

    // Cross-boot recovery (`hack down --recover`) after the VM pool stopped.
    const { runtime, scope } = await makeScope();
    const calls: string[] = [];
    let poolUp = false;
    let recovered = false;
    const result = await nativeProjectDown({
      runtime,
      scope,
      recover: true,
      invoke: async (request) => {
        const command = request.args[1] ?? "";
        calls.push(command);
        if (command === "inspect") {
          if (!poolUp) {
            throw new NativeRuntimeRequestError({
              message: "runtime not running",
              nativeCode: "runtime_not_running",
            });
          }
          return makeSnapshot(
            recovered ? "stopped-data-retained" : sleepPhase,
            recovered ? "absent" : "paused"
          );
        }
        if (command === "foreground-owner") {
          return {
            version: 1,
            run: run.run,
            owner: run.owner,
            phase: sleepPhase,
            foreground: "exited",
            receipt_sha256: "f".repeat(64),
            cross_boot_relay: true,
            cross_boot_start: false,
            cross_boot_stop: false,
            live_owner_recovery: null,
            dead_owner_recovery: poolUp ? "f".repeat(64) : null,
          };
        }
        if (command === "up") {
          poolUp = true;
          return { ok: true };
        }
        if (command === "recover-cleanup") {
          recovered = true;
          return {
            run: run.run,
            phase: "stopped-data-retained",
            recovered: true,
            data_retained: true,
            publisher_retired: true,
          };
        }
        if (command === "retire-recovered-publisher") {
          return {
            run: run.run,
            publisher_retired: true,
            data_retained: true,
          };
        }
        if (command === "managed-hostname-authority") {
          return { authority: { present: false } };
        }
        throw new Error(`unexpected command: ${request.args.join(" ")}`);
      },
    });
    expect(result).toMatchObject({
      status: "stopped",
      dataPreserved: true,
      runtimeStarted: true,
    });
    expect(calls).toContain("up");
    expect(calls).toContain("recover-cleanup");
  }
});

test("wakeNativeProjectRun forwards sorted --expect-container flags for pre-wake verification", async () => {
  const { runtime, scope } = await makeScope();
  const webId = "1".repeat(64);
  const dbId = "2".repeat(64);
  const recorded: string[][] = [];
  const invoke = (async (opts: { readonly args: readonly string[] }) => {
    recorded.push([...opts.args]);
    return {
      run: run.run,
      phase: "ready-observed",
      containers_unpaused: 2,
      already_awake: false,
      elapsed_ms: 9,
    };
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await wakeNativeProjectRun({
    runtime,
    projectRoot: scope.projectRoot,
    run: run.run,
    expectedContainers: new Map([
      ["web", webId],
      ["db", dbId],
    ]),
    invoke,
  });
  expect(recorded).toEqual([
    [
      "graph",
      "wake",
      "--run-id",
      run.run,
      "--expect-container",
      `db=${dbId}`,
      "--expect-container",
      `web=${webId}`,
      "--json",
    ],
  ]);
});

test("pre-wake container pinning keeps replacement containers frozen on refusal across up, already-running, and exec", async () => {
  const { runtime, scope } = await makeScope({
    ...run,
    effectiveEnvName: null,
    profiles: [],
    aws: null,
  });
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  const configFile = join(scope.projectDir, "hack.config.json");
  await writeFile(
    composeFile,
    "services:\n  web:\n    image: alpine:3.20\n",
    "utf8"
  );
  await writeFile(
    configFile,
    JSON.stringify({
      name: "sleep-pin-replacement",
      dev_host: "sleep-pin-replacement.hack",
    }),
    "utf8"
  );
  const project: ProjectContext = {
    projectRoot: scope.projectRoot,
    projectDirName: ".hack",
    projectDir: scope.projectDir,
    composeFile,
    envFile: join(scope.projectDir, ".env"),
    configFile,
  };
  const replacementId = "9".repeat(64);
  const savedRun: NativeProjectRun = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
  };
  let replacementPaused = true;
  let unpauseCalls = 0;
  const wakeArgsSeen: string[][] = [];

  // Fake runtime simulating a peer having replaced and re-slept container `web`
  // under the same run ID between observation and wake dispatch.
  const fakeRuntimeWake = (args: readonly string[]) => {
    wakeArgsSeen.push([...args]);
    const expected = new Map<string, string>();
    for (let i = 0; i < args.length; i += 1) {
      if (args[i] === "--expect-container") {
        const pair = args[i + 1] ?? "";
        const sep = pair.indexOf("=");
        if (sep > 0) {
          expected.set(pair.slice(0, sep), pair.slice(sep + 1));
        }
      }
    }
    if (expected.size > 0 && expected.get("web") !== replacementId) {
      throw new NativeRuntimeRequestError({
        nativeCode: "graph_wake_containers_changed",
        message:
          "Owned containers changed before wake; refusing to unpause replacement containers.",
      });
    }
    // Only reached if the caller failed to pin expected containers!
    unpauseCalls += 1;
    replacementPaused = false;
    return {
      run: run.run,
      phase: "ready-observed",
      containers_unpaused: 1,
      already_awake: false,
      elapsed_ms: 8,
      services: [
        {
          service: "web",
          container: replacementId,
          state: "running",
          health: "none",
          readiness: "started",
          exit_code: null,
        },
      ],
    };
  };

  // Case 1: answerNativeAlreadyRunning using real wakeNativeProjectRun request builder.
  await expect(
    answerNativeAlreadyRunning({
      native: runtime,
      json: true,
      wait: false,
      selection: {},
      resolveProject: async () => project,
      resolveBranch: async () => null,
      loadRun: async () => savedRun,
      ps: async () => ({
        backend: "native",
        status: "observed",
        run: run.run,
        phase: "sleeping",
        items: [
          {
            service: "web",
            container: containerId,
            phase: "started",
            state: "paused",
            health: "none",
            exitCode: null,
            readiness: "started",
          },
        ],
      }),
      wake: (wakeOpts) =>
        wakeNativeProjectRun({
          ...wakeOpts,
          invoke: (async (req: { readonly args: readonly string[] }) =>
            fakeRuntimeWake(
              req.args
            )) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime,
        }),
    })
  ).rejects.toThrow("containers_changed");
  expect(replacementPaused).toBe(true);
  expect(unpauseCalls).toBe(0);
  expect(wakeArgsSeen.at(-1)).toEqual([
    "graph",
    "wake",
    "--run-id",
    run.run,
    "--expect-container",
    `web=${containerId}`,
    "--json",
  ]);

  // Case 2: startNativeProject wake path.
  const startInvoke = (async (req: { readonly args: readonly string[] }) => {
    if (req.args[1] === "retained-preflight") {
      throw new NativeRuntimeRequestError({
        nativeCode: "graph_foreground_owner_running",
        message: "Another hack up of this run is still running.",
      });
    }
    if (req.args[1] === "inspect") {
      return makeSnapshot("sleeping", "paused");
    }
    if (req.args[1] === "owner-status") {
      return {
        ok: true,
        run: run.run,
        plan: run.planId,
        phase: "sleeping",
        generation: "f".repeat(64),
        foreground_alive: true,
        runtime_verified: true,
      };
    }
    if (req.args[1] === "wake") {
      return fakeRuntimeWake(req.args);
    }
    throw new Error(`unexpected args: ${req.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      before: async () => ({ cleanup: async () => {} }),
      dependencies: { invoke: startInvoke },
    })
  ).rejects.toThrow("containers_changed");
  expect(replacementPaused).toBe(true);
  expect(unpauseCalls).toBe(0);

  // Case 3: nativeProjectExec auto-wake path.
  const execInvoke = (async (req: { readonly args: readonly string[] }) => {
    if (req.args[1] === "status") {
      return makeSnapshot("sleeping", "paused");
    }
    if (req.args[1] === "wake") {
      return fakeRuntimeWake(req.args);
    }
    throw new Error(`unexpected args: ${req.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    nativeProjectExec({
      runtime,
      scope,
      service: "web",
      argv: ["echo", "hi"],
      invoke: execInvoke,
    })
  ).rejects.toThrow("containers_changed");
  expect(replacementPaused).toBe(true);
  expect(unpauseCalls).toBe(0);
});

test("ordinary startNativeProject after a pool stop with an exited sleeping owner runs down --recover before re-selecting startup", async () => {
  const { runtime, scope } = await makeScope({
    ...run,
    effectiveEnvName: null,
    profiles: [],
    aws: null,
  });
  const composeFile = join(scope.projectDir, "docker-compose.yml");
  await writeFile(
    composeFile,
    "services:\n  web:\n    image: alpine:3.20\n",
    "utf8"
  );

  let poolUp = false;
  let recovered = false;
  const events: string[] = [];
  const warnings: string[] = [];

  const invoke = (async (req: { readonly args: readonly string[] }) => {
    const cmd = `${req.args[0] ?? ""} ${req.args[1] ?? ""}`.trim();
    events.push(cmd);
    if (cmd === "graph retained-preflight") {
      if (!recovered) {
        // Matches retained_startup.rs classification for an exited sleeping owner.
        throw new NativeRuntimeRequestError({
          nativeCode: "graph_foreground_owner_exited",
          message:
            "The previous foreground owner of this run exited while its services were running and did not retire its publication. Run hack down --recover to stop the orphaned services with data retained, then hack up.",
        });
      }
      // After recovery, preflight succeeds with canonical shape and selectNativeStartup proceeds.
      return {
        version: 1,
        run: run.run,
        owner: run.owner,
        namespace: run.namespace,
        plan: run.planId,
        runtime_phase: "running",
        selection: "7".repeat(64),
        live_resources_verified: false,
      };
    }
    if (cmd === "runtime status") {
      return {
        phase: poolUp ? "running" : "stopped",
        process_alive: poolUp,
      };
    }
    if (cmd === "graph inspect") {
      if (!poolUp) {
        throw new NativeRuntimeRequestError({
          nativeCode: "runtime_not_running",
          message: "runtime not running",
        });
      }
      if (
        recovered &&
        events.filter((e) => e === "graph retained-preflight").length >= 2
      ) {
        throw new Error("RECOVERED_AND_ENTERED_ORDINARY_START");
      }
      return makeSnapshot(
        recovered ? "stopped-data-retained" : "sleeping",
        recovered ? "absent" : "paused"
      );
    }
    if (cmd === "graph foreground-owner") {
      return {
        version: 1,
        run: run.run,
        owner: run.owner,
        phase: "sleeping",
        foreground: "exited",
        receipt_sha256: "f".repeat(64),
        cross_boot_relay: true,
        cross_boot_start: false,
        cross_boot_stop: false,
        live_owner_recovery: null,
        dead_owner_recovery: poolUp ? "f".repeat(64) : null,
      };
    }
    if (cmd === "runtime up") {
      poolUp = true;
      return { ok: true };
    }
    if (cmd === "graph recover-cleanup") {
      recovered = true;
      return {
        run: run.run,
        phase: "stopped-data-retained",
        recovered: true,
        data_retained: true,
        publisher_retired: true,
      };
    }
    if (cmd === "graph retire-recovered-publisher") {
      return {
        run: run.run,
        publisher_retired: true,
        data_retained: true,
      };
    }
    if (cmd === "runtime managed-hostname-authority") {
      return { authority: { present: false } };
    }
    // Sentinel after recovery succeeds and ordinary retained start selection resumes.
    if (cmd === "graph source-compatibility") {
      throw new Error("RECOVERED_AND_ENTERED_ORDINARY_START");
    }
    throw new Error(`unexpected command: ${req.args.join(" ")}`);
  }) as unknown as typeof import("../src/backends/native-runtime-client.ts").invokeNativeRuntime;

  await expect(
    startNativeProject({
      runtime,
      scope,
      composeFile,
      sharedSource: true,
      watchPool: false,
      recoverStoppedPool: async () => {
        const down = await nativeProjectDown({
          runtime,
          scope,
          recover: true,
          invoke,
        });
        expect(down.status).toBe("stopped");
        expect(down.dataPreserved).toBe(true);
      },
      before: async () => ({ cleanup: async () => {} }),
      dependencies: {
        invoke,
        warn: (line) => warnings.push(line),
      },
    })
  ).rejects.toThrow("RECOVERED_AND_ENTERED_ORDINARY_START");

  expect(recovered).toBe(true);
  expect(poolUp).toBe(true);
  expect(events.indexOf("graph recover-cleanup")).toBeGreaterThan(-1);
  expect(events.indexOf("graph recover-cleanup")).toBeLessThan(
    events.lastIndexOf("graph retained-preflight")
  );
  expect(warnings.join("\n")).toContain("recovered with data retained");
});
