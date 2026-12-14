import { expect, test } from "bun:test";
import {
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { readNativeHostDependencies } from "../src/backends/native-project-dependencies.ts";
import { nativeProjectDown } from "../src/backends/native-project-down.ts";
import { prepareNativeProjectInput } from "../src/backends/native-project-input.ts";
import {
  nativeRestartStopSignals,
  restartNativeProject,
} from "../src/backends/native-project-restart.ts";
import {
  nativeRestartSelection,
  preflightNativeRestart,
} from "../src/backends/native-project-restart-preflight.ts";
import { selectNativeRetainedImages } from "../src/backends/native-project-retained-images.ts";
import {
  completeNativeRestartCleanup,
  loadNativeProjectRun,
  loadNativeRestartIntent,
  type NativeRestartIntent,
  removeNativeRestartIntent,
  retireCleanedNativeRestart,
  saveNativeProjectRun,
  saveNativeRestartIntent,
  withNativeRestartLock,
} from "../src/backends/native-project-run.ts";
import { NativeStartupCanceledError } from "../src/backends/native-project-start.ts";
import {
  type NativeVerifiedStaticStartReview,
  requireNativeStaticStartReview,
} from "../src/backends/native-project-start-preflight.ts";
import { NativeRuntimeRequestError } from "../src/backends/native-runtime-client.ts";
import { ClosedCliError, HackCliError } from "../src/lib/cli-result.ts";
import { withCommandTimings } from "../src/lib/command-timings.ts";
import { readTimingLine } from "../src/lib/timing-record.ts";
import {
  expectClosedRefusal,
  expectCodedRefusal,
} from "./helpers/closed-refusal.ts";
import { nativeSourceSizeReceipt } from "./helpers/native-source-size.ts";
import { withOwnedProcessListeners } from "./helpers/owned-process-listeners.ts";

test("SIGHUP during restart preparation requests retaining cleanup and exit 129", async () => {
  await withOwnedProcessListeners("SIGHUP", () => {
    const stop = nativeRestartStopSignals();
    try {
      process.emit("SIGHUP");
      expect(stop.signal.aborted).toBe(true);
      expect(stop.interruptedExit()).toBe(129);
    } finally {
      stop.dispose();
    }
  });
});

const run = {
  run: "a".repeat(32),
  owner: "b".repeat(32),
  namespace: "c".repeat(64),
  planId: "d".repeat(64),
  effectiveEnvName: "qa",
  profiles: ["app"],
  aws: null,
  // The stubbed input preparation reports no managed env file.
  unmanagedEnvironment: true as const,
};
const token = {
  version: 1 as const,
  attempt: "e".repeat(32),
  scope: "f".repeat(64),
  run: run.run,
  owner: run.owner,
  namespace: run.namespace,
  planId: run.planId,
};
const scope = {
  projectRoot: "/fixture",
  projectDir: "/fixture/.hack",
  nativeHome: "/candidate",
  branch: null,
};
function activeImageFixture() {
  return {
    images: new Map<string, string>(),
    proof: {
      ...run,
      plan: run.planId,
      service: "app",
      container: "2".repeat(64),
      boot: "owned-boot",
      generation: "3".repeat(64),
    },
  };
}
function activeImageObservation(image: string) {
  return {
    journal_incomplete: false,
    receipt: {
      ...run,
      plan_id: run.planId,
      phase: "ready-observed",
      normalized_input: {
        namespace: run.namespace,
        original_compose_sha256: "1".repeat(64),
        normalized_compose_sha256: "3".repeat(64),
      },
      resources: {
        "container:app": {
          kind: "container",
          key: "app",
          id: "2".repeat(64),
          image,
        },
      },
    },
  };
}
function fixture(pending: NativeRestartIntent | null = null) {
  const events: string[] = [];
  const state = { pending };
  const options: Parameters<typeof restartNativeProject>[0] = {
    scope,
    preflight: async () => {
      events.push("preflight");
    },
    down: async () => {
      events.push("down");
    },
    start: async ({ run: selected, onReady }) => {
      expect(selected).toEqual(run);
      events.push("start");
      await onReady();
      events.push("serving");
      return 0;
    },
    dependencies: {
      load: async () => (pending ? null : run),
      pending: async () => state.pending,
      save: async ({ intent }) => {
        state.pending = intent;
        events.push("intent");
      },
      cleaned: async ({ expected }) => {
        state.pending = { ...expected, phase: "cleaned" };
        return state.pending;
      },
      remove: async () => {
        state.pending = null;
        events.push("remove");
      },
      capture: async () => {
        events.push("capture");
        return token;
      },
      wait: async ({ token: selected }) => {
        expect(selected).toEqual(token);
        events.push("finalized");
      },
      lock: async (_scope, action) =>
        await action(async () => {
          events.push("unlock");
        }),
    },
  };
  return { options, events, state };
}
test("restart preflights before retaining cleanup and waits for frontend finalization", async () => {
  const f = fixture();
  expect(await restartNativeProject(f.options)).toBe(0);
  expect(f.events).toEqual([
    "preflight",
    "capture",
    "intent",
    "down",
    "finalized",
    "start",
    "remove",
    "unlock",
    "serving",
  ]);
});
test("restart timing phases are observation only and cover each serial stage", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-restart-timings-"));
  const file = join(root, "timings.jsonl");
  try {
    const f = fixture();
    expect(
      await withCommandTimings(file, () => restartNativeProject(f.options))
    ).toBe(0);
    // The same serial order as without timing.
    expect(f.events).toEqual([
      "preflight",
      "capture",
      "intent",
      "down",
      "finalized",
      "start",
      "remove",
      "unlock",
      "serving",
    ]);
    const steps = (await readFile(file, "utf8"))
      .trim()
      .split("\n")
      .map((line) => readTimingLine(line)?.step);
    for (const step of [
      "cli.restart.preflight",
      "cli.restart.down",
      "cli.restart.finalize.wait",
      "cli.restart.start",
    ]) {
      expect(steps).toContain(step);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
test("changed selection and preflight failure do not stop the app", async () => {
  for (const options of [{ envName: "prod" }, { profiles: [] }]) {
    const f = fixture();
    await expect(
      restartNativeProject({ ...f.options, ...options })
    ).rejects.toThrow();
    expect(f.events).toEqual([]);
  }
  const f = fixture();
  await expect(
    restartNativeProject({
      ...f.options,
      preflight: async () => {
        throw new Error("changed plan");
      },
    })
  ).rejects.toThrow("changed plan");
  expect(f.events).toEqual([]);
});
test("failed finalization keeps pending data and never starts replacement", async () => {
  const f = fixture();
  await expect(
    restartNativeProject({
      ...f.options,
      dependencies: {
        ...f.options.dependencies,
        wait: async () => {
          throw new Error("not finalized");
        },
      },
    })
  ).rejects.toThrow("not finalized");
  expect(f.state.pending?.run).toEqual(run);
  expect(f.events).not.toContain("start");
});
test("resume uses persisted intent without new capture or cleanup", async () => {
  const f = fixture({ run, finalization: token, phase: "cleaned" });
  await restartNativeProject(f.options);
  expect(f.events).toEqual([
    "preflight",
    "finalized",
    "start",
    "remove",
    "unlock",
    "serving",
  ]);
});
test("a cleaned intent selects retained-state review with or without a matching mapping", async () => {
  for (const current of [null, run]) {
    const f = fixture({ run, finalization: token, phase: "cleaned" });
    await restartNativeProject({
      ...f.options,
      preflight: async (selected, { cleanedRetry }) => {
        expect(selected).toEqual(run);
        expect(cleanedRetry).toBe(true);
      },
      dependencies: { ...f.options.dependencies, load: async () => current },
    });
    expect(f.events.includes("down")).toBe(current !== null);
  }
});
test("HACK-1953: a prepared intent left by an interrupted stop resumes through the exact old selection", async () => {
  // The old owner stopped its graph itself after the interrupted restart
  // exited; the mapping still names the same run, owner, namespace and plan.
  const prepared: NativeRestartIntent = {
    run,
    finalization: token,
    phase: "prepared",
  };
  const f = fixture(prepared);
  const seen: unknown[] = [];
  expect(
    await restartNativeProject({
      ...f.options,
      preflight: async (selected, options) => {
        expect(selected).toEqual(run);
        seen.push(options);
        f.events.push("preflight");
      },
      dependencies: { ...f.options.dependencies, load: async () => run },
    })
  ).toBe(0);
  // Preflight may confirm a stopped graph; the down then only confirms the
  // stop (it requests none for a stopped graph) and the exact old frontend
  // finalization is still awaited before the replacement starts.
  expect(seen).toEqual([
    {
      cleanedRetry: false,
      preparedRetry: true,
      signal: expect.any(AbortSignal),
    },
  ]);
  expect(f.events).toEqual([
    "preflight",
    "down",
    "finalized",
    "start",
    "remove",
    "unlock",
    "serving",
  ]);
  expect(f.state.pending).toBeNull();
});
test("HACK-1953: a prepared intent never resumes against a changed mapping", async () => {
  const f = fixture({ run, finalization: token, phase: "prepared" });
  for (const changed of [
    { ...run, owner: "9".repeat(32) },
    { ...run, planId: "8".repeat(64) },
    { ...run, namespace: "7".repeat(64) },
  ]) {
    await expectClosedRefusal(
      restartNativeProject({
        ...f.options,
        dependencies: { ...f.options.dependencies, load: async () => changed },
      }),
      "Native restart mapping changed; no cleanup requested."
    );
  }
  expect(f.events).toEqual([]);
  expect(f.state.pending).toMatchObject({ phase: "prepared" });
});
test("explicit dead-owner recovery runs after preflight and retained cleanup, before replacement", async () => {
  const f = fixture({ run, finalization: token, phase: "cleaned" });
  await restartNativeProject({
    ...f.options,
    recovery: {
      expectAttempt: token.attempt,
      legacyPid: 52_141,
      verifyEffects: async ({ run: selected, token: selectedToken }) => {
        expect(selected).toEqual(run);
        expect(selectedToken).toEqual(token);
        f.events.push("effects");
      },
      retirePublisher: async (selected) => {
        expect(selected).toEqual(run);
        f.events.push("publisher-retired");
      },
    },
    dependencies: {
      ...f.options.dependencies,
      recover: async ({ expectAttempt, legacyPid, verifyEffects }) => {
        expect(expectAttempt).toBe(token.attempt);
        expect(legacyPid).toBe(52_141);
        await verifyEffects();
        f.events.push("recovered");
      },
    },
  });
  expect(f.events).toEqual([
    "preflight",
    "effects",
    "recovered",
    "publisher-retired",
    "finalized",
    "start",
    "remove",
    "unlock",
    "serving",
  ]);
});
test("failed publisher retirement preserves pending restart and never starts replacement", async () => {
  const f = fixture({ run, finalization: token, phase: "cleaned" });
  await expect(
    restartNativeProject({
      ...f.options,
      recovery: {
        expectAttempt: token.attempt,
        legacyPid: 52_141,
        verifyEffects: async () => undefined,
        retirePublisher: async () => {
          throw new Error("publisher still owned");
        },
      },
      dependencies: {
        ...f.options.dependencies,
        recover: async () => undefined,
      },
    })
  ).rejects.toThrow("publisher still owned");
  expect(f.state.pending?.phase).toBe("cleaned");
  expect(f.events).not.toContain("start");
});
test("failed replacement never drops intent or falls back to a fresh run", async () => {
  const f = fixture();
  await expect(
    restartNativeProject({
      ...f.options,
      start: async () => {
        throw new Error("admission failed");
      },
    })
  ).rejects.toThrow("admission failed");
  expect(f.state.pending?.run.run).toBe(run.run);
  expect(f.events).not.toContain("remove");
});
test("legacy unknown selections refuse and omitted flags preserve saved values", () => {
  expect(nativeRestartSelection({ run })).toEqual({
    envName: "qa",
    profiles: ["app"],
    aws: undefined,
    gcloud: undefined,
  });
  expect(
    nativeRestartSelection({ run: { ...run, gcloud: { mode: "file" } } }).gcloud
  ).toEqual({ mode: "file" });
  expect(() =>
    nativeRestartSelection({ run: { ...run, profiles: undefined } })
  ).toThrow("legacy");
  // Restart preflight refusals are closed: one line, no stack, in the CLI.
  let refusal: unknown;
  try {
    nativeRestartSelection({ run, envName: "other" });
  } catch (error: unknown) {
    refusal = error;
  }
  expect(refusal).toBeInstanceOf(ClosedCliError);
  expect(String(refusal)).toContain(
    "cannot change the startup environment or profiles"
  );
});

test("preflight compares actual reviewed identity before cleanup eligibility", async () => {
  const { preflightNativeRestart } = await import(
    "../src/backends/native-project-restart-preflight.ts"
  );
  const calls: string[] = [];
  const image = `sha256:${"9".repeat(64)}`;
  const input = {
    originalSha256: "1".repeat(64),
    environmentFiles: [],
    serviceNames: ["app"],
    normalizedComposeJson: JSON.stringify({ services: { app: { image } } }),
    managedEnvironment: {},
    lifecycleHostEnvironment: {},
    effectiveEnvName: "qa",
  };
  const options: Parameters<typeof preflightNativeRestart>[0] = {
    runtime: { binary: "/unused", home: "/candidate" },
    scope,
    composeFile: "/fixture/.hack/docker-compose.yml",
    run,
    dependencies: {
      activeImages: async () => activeImageFixture(),
      prepare: async ({ envName }) => {
        expect(envName).toBe("qa");
        return input;
      },
      adapt: async ({ input: prepared }) => prepared,
      dependencies: async () => [],
      invoke: async ({ args }) => {
        if (args[0] === "graph") {
          expect(args[1]).toBe("source-compatibility");
          return {};
        }
        if (args[1] === "probe") {
          expect(args).toEqual([
            "runtime",
            "probe",
            "--profile",
            "development",
            "--json",
          ]);
          return { admitted: true };
        }
        expect(args).toEqual(["runtime", "status", "--json"]);
        return { network: "internet" };
      },
      review: async (options) => {
        calls.push("review");
        expect(options.profiles).toEqual(["app"]);
        return await options.run({
          planId: "0".repeat(64),
          namespace: run.namespace,
          report: {},
          projectArgs: [],
        });
      },
    },
  };
  await expect(preflightNativeRestart(options)).rejects.toThrow(
    "compatibility changed"
  );
  expect(calls).toEqual(["review"]);
  // The native receipt, not the immutable ownership plan, records current routes.
  await expectClosedRefusal(
    preflightNativeRestart({
      ...options,
      dependencies: {
        ...options.dependencies,
        review: async (reviewOptions) =>
          await reviewOptions.run({
            planId: run.planId,
            namespace: run.namespace,
            report: { plan: { hostname_change_sha256: "f".repeat(64) } },
            projectArgs: [],
          }),
      },
    }),
    "compatibility changed"
  );
});

test("restart preflight limits captured source before review and stopping, never image-only source", async () => {
  const image = `sha256:${"9".repeat(64)}`;
  const preflight = (app: Record<string, unknown>) => {
    const calls: string[] = [];
    const result = preflightNativeRestart({
      runtime: { binary: "/unused", home: "/candidate" },
      scope,
      composeFile: "/fixture/.hack/docker-compose.yml",
      run,
      dependencies: {
        activeImages: async () => activeImageFixture(),
        prepare: async () => ({
          originalSha256: "1".repeat(64),
          environmentFiles: [],
          serviceNames: ["app"],
          normalizedComposeJson: JSON.stringify({
            services: { app: { image, ...app } },
          }),
          managedEnvironment: {},
          lifecycleHostEnvironment: {},
          effectiveEnvName: "qa",
        }),
        adapt: async ({ input: prepared }) => prepared,
        dependencies: async () => [],
        invoke: async ({ args }) => {
          calls.push(args.slice(0, 2).join(" "));
          if (args[1] === "source-size") {
            return nativeSourceSizeReceipt({ totalBytes: 140 * 1024 * 1024 });
          }
          if (args[1] === "probe") {
            return { admitted: true };
          }
          return { network: "internet" };
        },
        review: async () => {
          calls.push("review");
          throw new Error("reviewed");
        },
      },
    });
    return { calls, result };
  };
  // Image-only: no source is captured, so the oversized checkout is not measured.
  const imageOnly = preflight({});
  await expect(imageOnly.result).rejects.toThrow("reviewed");
  expect(imageOnly.calls).not.toContain("project source-size");
  expect(imageOnly.calls).toContain("review");
  // An active bind mount or dependency cache captures source: refuse before review.
  for (const app of [
    { volumes: ["./src:/app:ro"] },
    {
      volumes: ["modules:/app/node_modules"],
      labels: { "hack.dependencies.cache-volume": "modules" },
    },
  ]) {
    const captured = preflight(app);
    const refusal = await captured.result.catch((error: unknown) => error);
    expect(refusal).toBeInstanceOf(HackCliError);
    expect((refusal as HackCliError).code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
    expect((refusal as HackCliError).message).toContain(
      "Native up refuses source over the limit"
    );
    expect(captured.calls).toContain("project source-size");
    expect(captured.calls).not.toContain("review");
  }
  // A bind mount only in a profile the retained run does not select captures nothing.
  const inactive = preflight({
    profiles: ["tools"],
    volumes: ["./src:/app:ro"],
  });
  await expect(inactive.result).rejects.toThrow("reviewed");
  expect(inactive.calls).not.toContain("project source-size");
});

test("preflight selects the per-env adaptation and dependency files by the retained env", async () => {
  const { preflightNativeRestart } = await import(
    "../src/backends/native-project-restart-preflight.ts"
  );
  const image = `sha256:${"9".repeat(64)}`;
  const selected: Record<string, string | undefined> = {};
  const preflight = (effectiveEnvName: string | null) =>
    preflightNativeRestart({
      runtime: { binary: "/unused", home: "/candidate" },
      scope,
      composeFile: "/fixture/.hack/docker-compose.yml",
      run,
      adaptationFile: "/fixture/.hack/native/adaptation.json",
      adaptationFileByEnv: { qa: "/fixture/.hack/native/adaptation.qa.json" },
      dependencyFile: "/machine/dependencies.json",
      dependencyFileByEnv: { qa: "/machine/dependencies.qa.json" },
      dependencies: {
        activeImages: async () => activeImageFixture(),
        prepare: async () => ({
          originalSha256: "1".repeat(64),
          environmentFiles: [],
          serviceNames: ["app"],
          normalizedComposeJson: JSON.stringify({
            services: { app: { image } },
          }),
          managedEnvironment: {},
          lifecycleHostEnvironment: {},
          effectiveEnvName,
        }),
        adapt: async ({ input: prepared, path }) => {
          selected.adaptation = path;
          return prepared;
        },
        dependencies: async ({ path }) => {
          selected.dependencies = path;
          throw new ClosedCliError("stop after dependency selection");
        },
        invoke: async ({ args }) =>
          args[1] === "probe" ? { admitted: true } : { network: "internet" },
        review: async (options) =>
          await options.run({
            planId: run.planId,
            namespace: run.namespace,
            report: {},
            projectArgs: [],
          }),
      },
    });
  await expectClosedRefusal(preflight("qa"), "stop after dependency selection");
  expect(selected).toEqual({
    adaptation: "/fixture/.hack/native/adaptation.qa.json",
    dependencies: "/machine/dependencies.qa.json",
  });
  await expectClosedRefusal(preflight(null), "stop after dependency selection");
  expect(selected).toEqual({
    adaptation: "/fixture/.hack/native/adaptation.json",
    dependencies: "/machine/dependencies.json",
  });
});

const RESTART_OVERLAY_REMOVED =
  "Native restart refused: .hack/hack.env.qa.yaml or .hack/hack.env.qa.local.yaml was removed since this run started. Restore it and run hack restart again, or run hack down (with it restored if the project has down hooks), then hack up, to start without it. The current graph was not stopped.";
const RESTART_OVERLAY_APPEARED =
  "Native restart refused: .hack/hack.env.qa.yaml appeared since this run started. Run hack down, then hack up, to start with it. The current graph was not stopped.";
test("preflight keeps the retained env's per-env files without managed env files", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-restart-env-"))
  );
  try {
    const projectDir = join(root, ".hack");
    await mkdir(projectDir);
    const composeFile = join(projectDir, "docker-compose.yml");
    await writeFile(
      composeFile,
      JSON.stringify({
        services: { app: { image: `sha256:${"9".repeat(64)}` } },
      })
    );
    const selected: Record<string, string | undefined> = {};
    const preflight = (
      effectiveEnvName: string | null,
      startedWithManagedFiles = false
    ) =>
      preflightNativeRestart({
        runtime: { binary: "/unused", home: "/candidate" },
        scope: { ...scope, projectRoot: root, projectDir },
        composeFile,
        run: {
          ...run,
          effectiveEnvName,
          unmanagedEnvironment: startedWithManagedFiles ? undefined : true,
        },
        adaptationFile: "/fixture/.hack/native/adaptation.json",
        adaptationFileByEnv: { qa: "/fixture/.hack/native/adaptation.qa.json" },
        dependencyFile: "/machine/dependencies.json",
        dependencyFileByEnv: { qa: "/machine/dependencies.qa.json" },
        dependencies: {
          activeImages: async () => activeImageFixture(),
          adapt: async ({ input: prepared, path }) => {
            selected.adaptation = path;
            selected.env = prepared.effectiveEnvName ?? undefined;
            return prepared;
          },
          dependencies: async ({ path }) => {
            selected.dependencies = path;
            throw new ClosedCliError("stop after dependency selection");
          },
          invoke: async ({ args }) =>
            args[1] === "probe" ? { admitted: true } : { network: "internet" },
        },
      });
    // The project has no hack.env.* file, so the recorded env names only the files.
    await expectClosedRefusal(
      preflight("qa"),
      "stop after dependency selection"
    );
    expect(selected).toEqual({
      adaptation: "/fixture/.hack/native/adaptation.qa.json",
      env: "qa",
      dependencies: "/machine/dependencies.qa.json",
    });
    await expectClosedRefusal(
      preflight(null),
      "stop after dependency selection"
    );
    expect(selected).toEqual({
      adaptation: "/fixture/.hack/native/adaptation.json",
      env: undefined,
      dependencies: "/machine/dependencies.json",
    });
    // A run that started with managed env files refuses once they are all gone,
    // before any adaptation, dependency or cleanup step.
    for (const key of Object.keys(selected)) {
      delete selected[key];
    }
    await expectClosedRefusal(preflight("qa", true), RESTART_OVERLAY_REMOVED);
    expect(selected).toEqual({});
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("preflight keeps a base-only named env and refuses a changed overlay", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-restart-base-only-"))
  );
  try {
    const projectDir = join(root, ".hack");
    await mkdir(projectDir);
    const composeFile = join(projectDir, "docker-compose.yml");
    await writeFile(
      composeFile,
      JSON.stringify({
        services: { app: { image: `sha256:${"9".repeat(64)}` } },
      })
    );
    const envFile = async (name: string) =>
      await writeFile(
        join(projectDir, `hack.env.${name}.yaml`),
        JSON.stringify({
          version: 1,
          environment: name,
          secretsprovider: "project_key",
          values: { global: {} },
        })
      );
    // The project has a managed base env file but no qa overlay.
    await envFile("default");
    const selected: Record<string, string | undefined> = {};
    const preflight = (markers: Record<string, true | undefined>) =>
      preflightNativeRestart({
        runtime: { binary: "/unused", home: "/candidate" },
        scope: { ...scope, projectRoot: root, projectDir },
        composeFile,
        run: {
          ...run,
          effectiveEnvName: "qa",
          unmanagedEnvironment: undefined,
          ...markers,
        },
        adaptationFile: "/fixture/.hack/native/adaptation.json",
        adaptationFileByEnv: { qa: "/fixture/.hack/native/adaptation.qa.json" },
        dependencies: {
          activeImages: async () => activeImageFixture(),
          adapt: async ({ path }) => {
            selected.adaptation = path;
            throw new ClosedCliError("stop after adaptation selection");
          },
          invoke: async ({ args }) =>
            args[1] === "probe" ? { admitted: true } : { network: "internet" },
        },
      });

    // Recorded as started with the base only: unchanged, so restart proceeds.
    await expectClosedRefusal(
      preflight({ baseOnlyEnvironment: true }),
      "stop after adaptation selection"
    );
    expect(selected).toEqual({
      adaptation: "/fixture/.hack/native/adaptation.qa.json",
    });
    // A mapping without the marker started with the overlay, which is missing now.
    await expectClosedRefusal(preflight({}), RESTART_OVERLAY_REMOVED);
    // An overlay that appears after a base-only start is a changed selection.
    await envFile("qa");
    await expectClosedRefusal(
      preflight({ baseOnlyEnvironment: true }),
      RESTART_OVERLAY_APPEARED
    );
    // And one recorded with the overlay keeps working while it exists.
    await expectClosedRefusal(preflight({}), "stop after adaptation selection");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("preflight refuses a stale host listener before restart cleanup", async () => {
  const { preflightNativeRestart } = await import(
    "../src/backends/native-project-restart-preflight.ts"
  );
  const directory = await mkdtemp(
    join(tmpdir(), "hack-restart-listener-test-")
  );
  try {
    await writeFile(join(directory, "hack-relay-guest"), "relay fixture");
    const calls: string[] = [];
    const input = {
      originalSha256: "1".repeat(64),
      environmentFiles: [],
      serviceNames: ["app"],
      normalizedComposeJson: JSON.stringify({
        services: { app: { image: `sha256:${"9".repeat(64)}` } },
      }),
      managedEnvironment: {},
      lifecycleHostEnvironment: {},
      effectiveEnvName: "qa",
    };
    await expectClosedRefusal(
      preflightNativeRestart({
        runtime: { binary: join(directory, "hack-native"), home: "/candidate" },
        scope,
        composeFile: "/fixture/.hack/docker-compose.yml",
        run,
        dependencyFile: "/private/selection.json",
        dependencies: {
          activeImages: async () => activeImageFixture(),
          prepare: async () => input,
          adapt: async ({ input: prepared }) => prepared,
          dependencies: async () => [
            {
              service: "app",
              binding: "qa",
              slot: 0,
              guest_port: 8444,
              aliases: ["qa.example.com"],
              host_pid: 12_345,
              host_port: 8444,
            },
          ],
          invoke: async ({ args }) => {
            calls.push(`${args[0]} ${args[1]}`);
            if (args[1] === "status") {
              return { network: "internet" };
            }
            if (args[1] === "probe") {
              return { admitted: true };
            }
            expect(args.slice(0, 3)).toEqual([
              "graph",
              "dependency-plan",
              "--dependencies",
            ]);
            const selection = JSON.parse(await readFile(args[3] ?? "", "utf8"));
            expect(selection.plan).toBe(run.planId);
            expect(selection.dependencies[0].host_pid).toBe(12_345);
            throw new Error("process_identity_unavailable");
          },
          review: async (options) =>
            await options.run({
              planId: run.planId,
              namespace: run.namespace,
              report: {},
              projectArgs: [],
            }),
        },
      }),
      "host dependency listener is unavailable or changed"
    );
    expect(calls).toEqual([
      "runtime status",
      "runtime probe",
      "graph dependency-plan",
    ]);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("unconfirmed down hooks cannot be silently skipped on resume", async () => {
  const f = fixture({ run, finalization: token, phase: "prepared" });
  await expect(restartNativeProject(f.options)).rejects.toThrow("down hooks");
  expect(f.events).not.toContain("start");
  expect(f.events).not.toContain("preflight");
});

test("network mismatch refuses before an otherwise valid restart", async () => {
  const { requireNativeRestartNetwork } = await import(
    "../src/backends/native-project-restart-preflight.ts"
  );
  expect(() =>
    requireNativeRestartNetwork({
      network: { "approved-hosts": { hosts: ["example.com"] } },
    })
  ).toThrow("not stopped");
  expect(() =>
    requireNativeRestartNetwork({ network: "internet" })
  ).not.toThrow();
  expect(() =>
    requireNativeRestartNetwork(
      { network: { "approved-hosts": { hosts: ["example.com"] } } },
      ["example.com"]
    )
  ).not.toThrow();
});

test("restart preflight refuses failed or unknown admission before reading environment", async () => {
  const { preflightNativeRestart } = await import(
    "../src/backends/native-project-restart-preflight.ts"
  );
  for (const admission of [{ admitted: false }, {}, null]) {
    const calls: string[] = [];
    await expectClosedRefusal(
      preflightNativeRestart({
        runtime: { binary: "/unused", home: "/candidate" },
        scope,
        composeFile: "/fixture/.hack/docker-compose.yml",
        run,
        dependencies: {
          invoke: async ({ args }) => {
            calls.push(String(args[1]));
            return args[1] === "status" ? { network: "internet" } : admission;
          },
          prepare: async () => {
            throw new Error("environment should not be read");
          },
        },
      }),
      "admission failed before cleanup"
    );
    expect(calls).toEqual(["status", "probe"]);
  }
});

test("HACK-3001: restart preflight says why admission failed, with the runtime's numbers, before cleanup", async () => {
  const { preflightNativeRestart } = await import(
    "../src/backends/native-project-restart-preflight.ts"
  );
  const GIB = 1024 ** 3;
  const refused = async (refusal: unknown) => {
    const calls: string[] = [];
    const error: unknown = await preflightNativeRestart({
      runtime: { binary: "/unused", home: "/candidate" },
      scope,
      composeFile: "/fixture/.hack/docker-compose.yml",
      run,
      dependencies: {
        invoke: async ({ args }) => {
          calls.push(String(args[1]));
          return args[1] === "status"
            ? { network: "internet" }
            : {
                admitted: false,
                reasons: ["synthetic-secret-diagnostic"],
                refusal,
              };
        },
        prepare: async () => {
          throw new Error("environment should not be read");
        },
      },
    }).catch((caught: unknown) => caught);
    expect(calls).toEqual(["status", "probe"]);
    expect(error).toBeInstanceOf(Error);
    const message = (error as Error).message;
    expect(message).not.toContain("synthetic-secret-diagnostic");
    expect(message).toEndWith(" The current graph was not stopped.");
    return message;
  };
  // A stopped pool's disks are in place, so the restart needs the reserve.
  expect(
    await refused({
      version: 1,
      reasons: [
        {
          kind: "memory",
          available_bytes: 6.25 * GIB,
          required_bytes: 10 * GIB,
          basis: "free-plus-file-cache-estimate",
        },
        {
          kind: "disk",
          free_bytes: 12 * GIB,
          required_bytes: 16 * GIB,
          basis: "verified-stopped-owned-pool-host-reserve",
        },
      ],
    })
  ).toBe(
    "Native restart refused before cleanup (admission_rejected): Available memory is 6.2 GiB (free plus file cache); a native start needs 10 GiB. Free disk is 12 GiB; a native start with the VM in place needs 16 GiB free. Free disk space and close applications to free memory, then run the command again. The current graph was not stopped."
  );
  expect(await refused({ version: 1, reasons: [{ kind: "thermal" }] })).toBe(
    "Native restart refused before cleanup (admission_rejected): macOS reports a thermal or performance warning; a native start needs none. Let the machine settle, then run the command again. The current graph was not stopped."
  );
  // Reasons this version cannot read: the earlier sentence, nothing in part.
  for (const refusal of [
    undefined,
    { version: 2, reasons: [{ kind: "thermal" }] },
    { version: 1, reasons: [{ kind: "thermal" }, { kind: "synthetic" }] },
  ]) {
    expect(await refused(refusal)).toBe(
      "Native restart admission failed before cleanup; inspect runtime probe --profile development. The current graph was not stopped."
    );
  }
});

function stoppedRetainedGraph() {
  return {
    journal_incomplete: false,
    receipt: {
      run: run.run,
      owner: run.owner,
      namespace: run.namespace,
      plan_id: run.planId,
      phase: "stopped-data-retained",
      resources: {
        app: { kind: "container", key: "app" },
        default: { kind: "network", key: "default" },
        data: { kind: "volume", key: "data" },
      },
    },
    observations: {
      "container:app": { state: "absent" },
      "network:default": { state: "absent" },
      "volume:data": { state: "present" },
    },
  };
}

async function listenerIntentFixture() {
  const directory = await mkdtemp(join(tmpdir(), "hack-restart-intent-test-"));
  const path = join(directory, "dependencies.json");
  const selection = {
    version: 1,
    dependencies: [
      {
        service: "app",
        binding: "qa",
        guest_port: 8444,
        aliases: ["qa.example.com"],
        host_port: 8444,
        host_executable: "/usr/bin/ssh",
      },
    ],
  };
  await writeFile(path, JSON.stringify(selection), { mode: 0o600 });
  await writeFile(join(directory, "hack-relay-guest"), "relay fixture");
  const calls: string[] = [];
  const input = {
    originalSha256: "1".repeat(64),
    environmentFiles: [],
    serviceNames: ["app"],
    normalizedComposeJson: JSON.stringify({
      services: { app: { image: `sha256:${"9".repeat(64)}` } },
    }),
    managedEnvironment: {},
    lifecycleHostEnvironment: {},
    effectiveEnvName: "qa",
  };
  const options: Parameters<typeof preflightNativeRestart>[0] = {
    runtime: { binary: join(directory, "hack-native"), home: "/candidate" },
    scope,
    composeFile: "/fixture/.hack/docker-compose.yml",
    run,
    dependencyFile: path,
    dependencies: {
      retainedImages: async () => new Map(),
      prepare: async ({ envName }) => {
        expect(envName).toBe("qa");
        return input;
      },
      adapt: async ({ input: prepared }) => prepared,
      invoke: async ({ args }) => {
        calls.push(`${args[0]} ${args[1]}`);
        if (args[1] === "inspect") {
          expect(args).toEqual([
            "graph",
            "inspect",
            "--run-id",
            run.run,
            "--json",
          ]);
          return stoppedRetainedGraph();
        }
        if (args[1] === "status") {
          return { network: "internet" };
        }
        if (args[1] === "probe") {
          return { admitted: true };
        }
        expect(args[1]).toBe("dependency-discover");
        throw new Error("host_endpoint_identity");
      },
      review: async (review) => {
        calls.push("review");
        expect(
          JSON.parse(review.input.normalizedComposeJson).services.app.init
        ).toBe(true);
        return await review.run({
          planId: run.planId,
          namespace: run.namespace,
          report: {},
          projectArgs: [],
        });
      },
    },
  };
  return { directory, path, selection, calls, options };
}

test.each([
  "SIGINT",
  "SIGTERM",
] as const)("HACK-2035: preflight wrappers preserve %s before frontend abort", async (stopSignal) => {
  const listener = await listenerIntentFixture();
  try {
    for (const request of [
      "inspect",
      "dependency-plan",
      "dependency-discover",
    ] as const) {
      const failure = new NativeRuntimeRequestError({
        message: "request interrupted",
        stopSignal,
      });
      const calls: string[] = [];
      const prepared: NativeRestartIntent = {
        run,
        finalization: token,
        phase: "prepared",
      };
      const f = stopFixture("never", request === "inspect" ? prepared : null);
      const result = await restartNativeProject({
        ...f.options,
        preflight: async (selected, { preparedRetry }) => {
          await preflightNativeRestart({
            ...listener.options,
            run: selected,
            preparedRetry,
            dependencies: {
              ...listener.options.dependencies,
              activeImages: async () => activeImageFixture(),
              ...(request === "dependency-plan"
                ? {
                    dependencies: async () => [
                      {
                        service: "app",
                        binding: "qa",
                        slot: 0,
                        guest_port: 8444,
                        aliases: ["qa.example.com"],
                        host_pid: 12_345,
                        host_port: 8444,
                      },
                    ],
                  }
                : {}),
              invoke: async ({ args }) => {
                calls.push(args[1] ?? "unknown");
                if (args[1] === request) {
                  throw failure;
                }
                if (args[1] === "status") {
                  return { network: "internet" };
                }
                if (args[1] === "probe") {
                  return { admitted: true };
                }
                throw new Error("Unexpected request");
              },
            },
          });
        },
      });
      expect(result).toBe(stopSignal === "SIGTERM" ? 143 : 130);
      expect(calls.at(-1)).toBe(request);
      expect(f.events).toEqual(["stopped"]);
      expect(f.pending()).toEqual(request === "inspect" ? prepared : null);
      f.interrupt();
    }
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("cleaned retry with absent listeners reaches startup hooks before actual identity capture", async () => {
  const listener = await listenerIntentFixture();
  try {
    const f = fixture({ run, finalization: token, phase: "cleaned" });
    const captured: number[] = [];
    let hookStarted = false;
    expect(
      await restartNativeProject({
        ...f.options,
        preflight: async (selected, { cleanedRetry }) => {
          expect(cleanedRetry).toBe(true);
          await preflightNativeRestart({
            ...listener.options,
            run: selected,
            cleanedRetry,
          });
        },
        start: async ({ onReady }) => {
          f.events.push("up.before");
          hookStarted = true;
          // Normal startup reads this same intent after its hook has launched the
          // listener. The earlier provisional PID must never become authority.
          const dependencies = await readNativeHostDependencies({
            path: listener.path,
            services: ["app"],
            discover: async ({ hostPort, executable }) => {
              expect(hookStarted).toBe(true);
              expect(hostPort).toBe(8444);
              expect(executable).toBe("/usr/bin/ssh");
              return { host_pid: 12_345, endpoint_fingerprint: "8".repeat(64) };
            },
          });
          captured.push(
            ...dependencies.map((dependency) => dependency.host_pid)
          );
          await onReady();
          return 0;
        },
      })
    ).toBe(0);
    expect(captured).toEqual([12_345]);
    expect(listener.calls).toEqual([
      "graph inspect",
      "runtime status",
      "runtime probe",
      "review",
    ]);
    expect(f.events).toEqual(["finalized", "up.before", "remove", "unlock"]);
    expect(JSON.parse(await readFile(listener.path, "utf8"))).toEqual(
      listener.selection
    );
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("explicit stopped recovery without an intent retains the normal cleanup and startup sequence", async () => {
  const listener = await listenerIntentFixture();
  try {
    const f = fixture();
    expect(
      await restartNativeProject({
        ...f.options,
        preflight: async (selected, { cleanedRetry }) => {
          expect(cleanedRetry).toBe(false);
          await preflightNativeRestart({
            ...listener.options,
            run: selected,
            cleanedRetry,
            recoverStopped: true,
          });
        },
      })
    ).toBe(0);
    expect(listener.calls).toEqual([
      "graph inspect",
      "runtime status",
      "runtime probe",
      "review",
      "graph inspect",
    ]);
    expect(f.events).toEqual([
      "capture",
      "intent",
      "down",
      "finalized",
      "start",
      "remove",
      "unlock",
      "serving",
    ]);
    expect(JSON.parse(await readFile(listener.path, "utf8"))).toEqual(
      listener.selection
    );
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("explicit stopped recovery refuses incomplete, foreign or missing retained observations before cleanup", async () => {
  const listener = await listenerIntentFixture();
  try {
    const complete = stoppedRetainedGraph();
    for (const observed of [
      { ...complete, journal_incomplete: true },
      { ...complete, receipt: { ...complete.receipt, run: "9".repeat(32) } },
      { ...complete, receipt: { ...complete.receipt, owner: "9".repeat(32) } },
      {
        ...complete,
        observations: {
          ...complete.observations,
          "volume:data": { state: "absent" },
        },
      },
      {
        ...complete,
        observations: {
          ...complete.observations,
          "container:app": { state: "unknown" },
        },
      },
    ]) {
      const f = fixture();
      const calls: string[] = [];
      await expectClosedRefusal(
        restartNativeProject({
          ...f.options,
          preflight: async () =>
            await preflightNativeRestart({
              ...listener.options,
              recoverStopped: true,
              dependencies: {
                ...listener.options.dependencies,
                invoke: async ({ args }) => {
                  calls.push(String(args[1]));
                  return observed;
                },
              },
            }),
        }),
        "cannot confirm the stopped retained graph"
      );
      expect(calls).toEqual(["inspect"]);
      expect(f.events).toEqual([]);
      expect(f.state.pending).toBeNull();
    }
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("explicit stopped recovery rechecks compute and retained data after review", async () => {
  const listener = await listenerIntentFixture();
  try {
    for (const changed of ["compute", "data"]) {
      const f = fixture();
      let inspections = 0;
      await expectClosedRefusal(
        restartNativeProject({
          ...f.options,
          preflight: async () =>
            await preflightNativeRestart({
              ...listener.options,
              recoverStopped: true,
              dependencies: {
                ...listener.options.dependencies,
                invoke: async (options) => {
                  if (options.args[1] !== "inspect") {
                    return await listener.options.dependencies!.invoke!(
                      options
                    );
                  }
                  inspections += 1;
                  const observed = stoppedRetainedGraph();
                  if (inspections === 2) {
                    observed.observations[
                      changed === "compute" ? "container:app" : "volume:data"
                    ].state = changed === "compute" ? "present" : "absent";
                  }
                  return observed;
                },
              },
            }),
        }),
        "stopped recovery changed during review"
      );
      expect(inspections).toBe(2);
      expect(f.events).toEqual([]);
      expect(f.state.pending).toBeNull();
    }
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("HACK-1953: a prepared retry reviews a graph its old owner stopped as retained and rechecks it after review", async () => {
  const listener = await listenerIntentFixture();
  try {
    const prepared: NativeRestartIntent = {
      run,
      finalization: token,
      phase: "prepared",
    };
    const f = fixture(prepared);
    expect(
      await restartNativeProject({
        ...f.options,
        preflight: async (selected, options) =>
          await preflightNativeRestart({
            ...listener.options,
            run: selected,
            ...options,
          }),
        dependencies: { ...f.options.dependencies, load: async () => run },
      })
    ).toBe(0);
    // No active image selection or live listener discovery: the stopped graph
    // is confirmed before review and again after it.
    expect(listener.calls).toEqual([
      "graph inspect",
      "runtime status",
      "runtime probe",
      "review",
      "graph inspect",
    ]);
    expect(f.events).toEqual([
      "down",
      "finalized",
      "start",
      "remove",
      "unlock",
      "serving",
    ]);
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("HACK-1953: a prepared retry refuses an unconfirmed stopped graph and keeps active checks for a live one", async () => {
  const listener = await listenerIntentFixture();
  try {
    const unconfirmed = { ...stoppedRetainedGraph(), journal_incomplete: true };
    await expectClosedRefusal(
      preflightNativeRestart({
        ...listener.options,
        preparedRetry: true,
        dependencies: {
          ...listener.options.dependencies,
          invoke: async () => unconfirmed,
        },
      }),
      "cannot confirm the stopped retained graph"
    );
    // The old owner never received the stop: the live graph is stopped by the
    // resumed restart only after the normal active checks.
    await expectCodedRefusal(
      preflightNativeRestart({
        ...listener.options,
        preparedRetry: true,
        dependencies: {
          ...listener.options.dependencies,
          invoke: async (options) =>
            options.args[1] === "inspect"
              ? {
                  ...stoppedRetainedGraph(),
                  receipt: {
                    ...stoppedRetainedGraph().receipt,
                    phase: "ready-observed",
                  },
                }
              : await listener.options.dependencies!.invoke!(options),
        },
      }),
      "E_CONFIG_INVALID",
      "Native host dependencies refused for dependency #1"
    );
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("frontend recovery on an active graph still requires live host listeners", async () => {
  const listener = await listenerIntentFixture();
  try {
    const f = fixture();
    await expectCodedRefusal(
      restartNativeProject({
        ...f.options,
        preflight: async () =>
          await preflightNativeRestart({
            ...listener.options,
            recoverStopped: true,
            dependencies: {
              ...listener.options.dependencies,
              invoke: async (options) =>
                options.args[1] === "inspect"
                  ? {
                      ...stoppedRetainedGraph(),
                      receipt: {
                        ...stoppedRetainedGraph().receipt,
                        phase: "ready",
                      },
                    }
                  : await listener.options.dependencies!.invoke!(options),
            },
          }),
      }),
      "E_CONFIG_INVALID",
      "Native host dependencies refused for dependency #1"
    );
    expect(listener.calls).toEqual([
      "runtime status",
      "runtime probe",
      "graph dependency-discover",
    ]);
    expect(f.events).toEqual([]);
    expect(f.state.pending).toBeNull();
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("stopped recovery reviews retained image IDs and resolves tags only after original input changes", async () => {
  const listener = await listenerIntentFixture();
  try {
    for (const changedOriginal of [false, true]) {
      let imageResolutions = 0;
      let reviewedImage: unknown;
      const oldImage = `sha256:${"7".repeat(64)}`;
      const newImage = `sha256:${"8".repeat(64)}`;
      await preflightNativeRestart({
        ...listener.options,
        recoverStopped: true,
        dependencies: {
          ...listener.options.dependencies,
          retainedImages: selectNativeRetainedImages,
          prepare: async () => ({
            originalSha256: changedOriginal ? "2".repeat(64) : "1".repeat(64),
            environmentFiles: [],
            serviceNames: ["app"],
            normalizedComposeJson: JSON.stringify({
              services: { app: { image: "example/app:latest" } },
            }),
            managedEnvironment: {},
            lifecycleHostEnvironment: {},
            effectiveEnvName: "qa",
          }),
          invoke: async (options) => {
            if (options.args[1] === "inspect") {
              const observed = stoppedRetainedGraph();
              return {
                ...observed,
                receipt: {
                  ...observed.receipt,
                  normalized_input: {
                    namespace: run.namespace,
                    original_compose_sha256: "1".repeat(64),
                    normalized_compose_sha256: "3".repeat(64),
                  },
                  resources: {
                    default: observed.receipt.resources.default,
                    data: observed.receipt.resources.data,
                    "container:app": {
                      kind: "container",
                      key: "app",
                      image: oldImage,
                    },
                  },
                },
              };
            }
            if (options.args[1] === "ensure-image") {
              imageResolutions += 1;
              return { image_id: newImage };
            }
            return await listener.options.dependencies!.invoke!(options);
          },
          review: async (review) => {
            reviewedImage = JSON.parse(review.input.normalizedComposeJson)
              .services.app.image;
            return await review.run({
              planId: run.planId,
              namespace: run.namespace,
              report: {},
              projectArgs: [],
            });
          },
        },
      });
      expect(reviewedImage).toBe(changedOriginal ? newImage : oldImage);
      expect(imageResolutions).toBe(changedOriginal ? 1 : 0);
    }
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("restart checks an active build service's build key, pins its retained image, drops its build declaration and leaves inactive ones unbuilt", async () => {
  const listener = await listenerIntentFixture();
  const previous = process.env.HACK_NATIVE_BUILDS;
  // Unset: builds are on by default (HACK-2532), so this reaches the
  // in-process admission path with no opt-in.
  Reflect.deleteProperty(process.env, "HACK_NATIVE_BUILDS");
  try {
    let reviewed: Record<string, unknown> | undefined;
    let inactive: Record<string, unknown> | undefined;
    const builtImage = `sha256:${"7".repeat(64)}`;
    let builds = 0;
    await preflightNativeRestart({
      ...listener.options,
      // The build request names the canonical project root, so it must exist.
      scope: { ...listener.options.scope, projectRoot: listener.directory },
      composeFile: join(listener.directory, ".hack", "docker-compose.yml"),
      recoverStopped: true,
      dependencies: {
        ...listener.options.dependencies,
        // An unchanged build key: the runtime answers with the running image.
        build: async () => {
          builds += 1;
          return {
            imageId: builtImage,
            buildKey: "c".repeat(64),
            reused: true,
          };
        },
        retainedImages: selectNativeRetainedImages,
        prepare: async () => ({
          originalSha256: "1".repeat(64),
          environmentFiles: [],
          serviceNames: ["app"],
          normalizedComposeJson: JSON.stringify({
            services: {
              app: { build: { context: "..", args: { A: "1" } } },
              // Outside the run's profiles: never built, pinned or required.
              tools: { build: "..", profiles: ["tools"] },
            },
          }),
          managedEnvironment: {},
          lifecycleHostEnvironment: {},
          effectiveEnvName: "qa",
        }),
        invoke: async (options) => {
          if (options.args[1] === "inspect") {
            const observed = stoppedRetainedGraph();
            return {
              ...observed,
              receipt: {
                ...observed.receipt,
                normalized_input: {
                  namespace: run.namespace,
                  original_compose_sha256: "1".repeat(64),
                  normalized_compose_sha256: "3".repeat(64),
                },
                resources: {
                  default: observed.receipt.resources.default,
                  data: observed.receipt.resources.data,
                  "container:app": {
                    kind: "container",
                    key: "app",
                    image: builtImage,
                  },
                },
              },
            };
          }
          if (options.args[1] === "ensure-image") {
            throw new Error("restart must not resolve or build images");
          }
          return await listener.options.dependencies!.invoke!(options);
        },
        review: async (review) => {
          const services = JSON.parse(
            review.input.normalizedComposeJson
          ).services;
          reviewed = services.app;
          inactive = services.tools;
          return await review.run({
            planId: run.planId,
            namespace: run.namespace,
            report: {},
            projectArgs: [],
          });
        },
      },
    });
    expect(reviewed?.image).toBe(builtImage);
    expect(reviewed).not.toHaveProperty("build");
    expect(inactive).toEqual({ build: "..", profiles: ["tools"] });
    expect(builds).toBe(1);
  } finally {
    if (previous === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_BUILDS");
    } else {
      process.env.HACK_NATIVE_BUILDS = previous;
    }
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("invalid retained image provenance refuses stopped preflight before tag resolution", async () => {
  const listener = await listenerIntentFixture();
  try {
    const f = fixture();
    const calls: string[] = [];
    await expectClosedRefusal(
      restartNativeProject({
        ...f.options,
        preflight: async () =>
          await preflightNativeRestart({
            ...listener.options,
            recoverStopped: true,
            dependencies: {
              ...listener.options.dependencies,
              retainedImages: selectNativeRetainedImages,
              invoke: async (options) => {
                calls.push(String(options.args[1]));
                if (options.args[1] === "inspect") {
                  const observed = stoppedRetainedGraph();
                  return {
                    ...observed,
                    receipt: {
                      ...observed.receipt,
                      normalized_input: {
                        namespace: "9".repeat(64),
                        original_compose_sha256: "1".repeat(64),
                        normalized_compose_sha256: "3".repeat(64),
                      },
                    },
                  };
                }
                return await listener.options.dependencies!.invoke!(options);
              },
            },
          }),
      }),
      "retained image provenance is invalid"
    );
    expect(calls).not.toContain("ensure-image");
    expect(f.events).toEqual([]);
    expect(f.state.pending).toBeNull();
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("persisted retaining cleanup keeps its mapping and retry captures listeners after hooks", async () => {
  const listener = await listenerIntentFixture();
  try {
    const projectRoot = await realpath(listener.directory);
    const projectDir = join(projectRoot, ".hack");
    const nativeHome = join(projectRoot, "candidate");
    await mkdir(projectDir);
    await mkdir(nativeHome);
    const retainedScope = { projectRoot, projectDir, nativeHome, branch: null };
    const intent: NativeRestartIntent = {
      phase: "prepared",
      run,
      finalization: token,
    };
    await saveNativeProjectRun({ ...retainedScope, run });
    await saveNativeRestartIntent({ ...retainedScope, intent });
    const cleaned = await completeNativeRestartCleanup({
      ...retainedScope,
      expected: intent,
    });
    expect(cleaned.phase).toBe("cleaned");
    expect(await loadNativeProjectRun(retainedScope)).toEqual(run);
    expect(await loadNativeRestartIntent(retainedScope)).toEqual(cleaned);
    const runtime = { ...listener.options.runtime, home: nativeHome };
    const f = fixture(cleaned);
    let hookStarted = false;
    const captured: number[] = [];
    expect(
      await restartNativeProject({
        ...f.options,
        scope: retainedScope,
        preflight: async (selected, { cleanedRetry }) => {
          expect(cleanedRetry).toBe(true);
          await preflightNativeRestart({
            ...listener.options,
            runtime,
            scope: retainedScope,
            run: selected,
            cleanedRetry,
          });
        },
        down: async () => {
          await nativeProjectDown({
            runtime,
            scope: retainedScope,
            deferFinalization: true,
            invoke: listener.options.dependencies?.invoke,
            before: async () => {
              throw new Error("down hooks must not replay");
            },
            after: async () => {
              throw new Error("down hooks must not replay");
            },
            retireHostProcesses: async () => {
              f.events.push("retire");
            },
          });
        },
        start: async ({ onReady }) => {
          f.events.push("up.before");
          hookStarted = true;
          const dependencies = await readNativeHostDependencies({
            path: listener.path,
            services: ["app"],
            discover: async () => {
              expect(hookStarted).toBe(true);
              expect(await loadNativeProjectRun(retainedScope)).toEqual(run);
              return { host_pid: 12_345, endpoint_fingerprint: "8".repeat(64) };
            },
          });
          captured.push(
            ...dependencies.map((dependency) => dependency.host_pid)
          );
          await onReady();
          return 0;
        },
        dependencies: {
          ...f.options.dependencies,
          load: loadNativeProjectRun,
          pending: loadNativeRestartIntent,
          cleaned: completeNativeRestartCleanup,
          remove: removeNativeRestartIntent,
          lock: withNativeRestartLock,
        },
      })
    ).toBe(0);
    expect(captured).toEqual([12_345]);
    expect(listener.calls).toEqual([
      "graph inspect",
      "runtime status",
      "runtime probe",
      "review",
      "graph inspect",
    ]);
    expect(f.events).toEqual(["retire", "finalized", "up.before"]);
    expect(await loadNativeProjectRun(retainedScope)).toEqual(run);
    expect(await loadNativeRestartIntent(retainedScope)).toBeNull();
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("cleaned intent cannot bypass live, uncertain, foreign or malformed retained graph observations", async () => {
  const listener = await listenerIntentFixture();
  try {
    const stopped = stoppedRetainedGraph();
    const invalid: unknown[] = [
      null,
      { ...stopped, journal_incomplete: true },
      { ...stopped, receipt: { ...stopped.receipt, phase: "ready-observed" } },
      ...["run", "owner", "namespace", "plan_id"].map((field) => ({
        ...stopped,
        receipt: { ...stopped.receipt, [field]: "foreign" },
      })),
      ...["container:app", "network:default"].map((key) => ({
        ...stopped,
        observations: { ...stopped.observations, [key]: { state: "present" } },
      })),
      ...["absent", "uncertain"].map((state) => ({
        ...stopped,
        observations: { ...stopped.observations, "volume:data": { state } },
      })),
      {
        ...stopped,
        observations: {
          ...stopped.observations,
          "container:other": { state: "absent" },
        },
      },
      {
        ...stopped,
        observations: {
          "container:app": stopped.observations["container:app"],
          "network:default": stopped.observations["network:default"],
        },
      },
      ...[["container"], { kind: "container" }, "unknown"].map((kind) => ({
        ...stopped,
        receipt: {
          ...stopped.receipt,
          resources: {
            ...stopped.receipt.resources,
            app: { key: "app", kind },
          },
        },
      })),
      {
        ...stopped,
        receipt: {
          ...stopped.receipt,
          resources: {
            ...stopped.receipt.resources,
            duplicate: stopped.receipt.resources.app,
          },
        },
      },
      {
        ...stopped,
        receipt: { ...stopped.receipt, resources: {} },
        observations: {},
      },
    ];
    for (const observed of invalid) {
      listener.calls.length = 0;
      const f = fixture({ run, finalization: token, phase: "cleaned" });
      await expectClosedRefusal(
        restartNativeProject({
          ...f.options,
          preflight: async (selected, { cleanedRetry }) =>
            await preflightNativeRestart({
              ...listener.options,
              run: selected,
              cleanedRetry,
              dependencies: {
                ...listener.options.dependencies,
                invoke: async ({ args }) => {
                  listener.calls.push(`${args[0]} ${args[1]}`);
                  return observed;
                },
              },
            }),
          dependencies: { ...f.options.dependencies, load: async () => run },
        }),
        "cannot confirm the stopped retained graph"
      );
      expect(listener.calls).toEqual(["graph inspect"]);
      expect(f.events).toEqual([]);
      expect(f.state.pending?.phase).toBe("cleaned");
    }
    const f = fixture({ run, finalization: token, phase: "cleaned" });
    await expectClosedRefusal(
      restartNativeProject({
        ...f.options,
        preflight: async (selected, { cleanedRetry }) =>
          await preflightNativeRestart({
            ...listener.options,
            run: selected,
            cleanedRetry,
            dependencies: {
              ...listener.options.dependencies,
              invoke: async () => {
                throw new Error("sensitive fixture failure");
              },
            },
          }),
        dependencies: { ...f.options.dependencies, load: async () => run },
      }),
      "cannot confirm the stopped retained graph"
    );
    expect(f.events).toEqual([]);
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("active restart still refuses absent or wrong-executable listeners before cleanup", async () => {
  const listener = await listenerIntentFixture();
  try {
    const f = fixture();
    await expectCodedRefusal(
      restartNativeProject({
        ...f.options,
        preflight: async (selected, { cleanedRetry }) => {
          expect(cleanedRetry).toBe(false);
          await preflightNativeRestart({
            ...listener.options,
            run: selected,
            cleanedRetry,
          });
        },
      }),
      "E_CONFIG_INVALID",
      "Native host dependencies refused for dependency #1"
    );
    expect(listener.calls).toEqual([
      "runtime status",
      "runtime probe",
      "graph dependency-discover",
    ]);
    expect(f.events).toEqual([]);
    expect(f.state.pending).toBeNull();
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("malformed dependency intent refuses cleaned retry without capture or startup hooks", async () => {
  const listener = await listenerIntentFixture();
  try {
    for (const binding of [
      { ...listener.selection.dependencies[0], host_executable: "relative" },
      { ...listener.selection.dependencies[0], aliases: ["127.0.0.1"] },
      { ...listener.selection.dependencies[0], host_pid: 0 },
      {
        ...listener.selection.dependencies[0],
        unexpected: "sensitive-fixture-value",
      },
    ]) {
      listener.calls.length = 0;
      await writeFile(
        listener.path,
        JSON.stringify({ version: 1, dependencies: [binding] })
      );
      const f = fixture({ run, finalization: token, phase: "cleaned" });
      await expectClosedRefusal(
        restartNativeProject({
          ...f.options,
          preflight: async (selected, { cleanedRetry }) =>
            await preflightNativeRestart({
              ...listener.options,
              run: selected,
              cleanedRetry,
            }),
        }),
        "dependency intent is invalid; values omitted"
      );
      expect(listener.calls).toEqual([
        "graph inspect",
        "runtime status",
        "runtime probe",
      ]);
      expect(f.events).toEqual([]);
      expect(f.state.pending?.phase).toBe("cleaned");
    }
  } finally {
    await rm(listener.directory, { recursive: true, force: true });
  }
});

test("active legacy restart preserves adapted labels and rechecks authenticated selection before cleanup", async () => {
  const root = await mkdtemp(join(tmpdir(), "native-active-review-"));
  try {
    const projectRoot = await realpath(root);
    for (const drift of [false, true]) {
      const f = fixture();
      const scoped = {
        ...scope,
        projectRoot,
        projectDir: join(projectRoot, ".hack"),
        branch: "feature-a",
      };
      const calls: string[] = [];
      let compatible = false;
      const input = {
        originalSha256: "1".repeat(64),
        environmentFiles: [],
        serviceNames: ["app"],
        normalizedComposeJson: JSON.stringify({
          services: {
            app: {
              image: `sha256:${"a".repeat(64)}`,
              labels: {
                caddy: "app.hack, app.hack.gy",
                "caddy.tls": "internal",
                "caddy.reverse_proxy": "{{upstreams 3000}}",
              },
            },
          },
        }),
        managedEnvironment: {},
        lifecycleHostEnvironment: {},
        effectiveEnvName: "qa",
      };
      const result = restartNativeProject({
        ...f.options,
        scope: scoped,
        preflight: async () =>
          await preflightNativeRestart({
            runtime: { binary: "/unused", home: "/candidate" },
            scope: scoped,
            composeFile: join(projectRoot, "compose.yml"),
            run,
            dependencies: {
              prepare: async () => input,
              adapt: async ({ input: value }) => value,
              dependencies: async () => [],
              invoke: async ({ args }) => {
                calls.push(args[1] ?? "unknown");
                if (args[1] === "status") {
                  return { network: "internet" };
                }
                if (args[1] === "probe") {
                  return { admitted: true };
                }
                if (args[0] === "project") {
                  if (args.includes("--normalized-file")) {
                    const value = JSON.parse(
                      await readFile(
                        args[args.indexOf("--normalized-file") + 1] ?? "",
                        "utf8"
                      )
                    );
                    expect(value.services.app.labels.caddy).toBe(
                      "app.hack, app.hack.gy"
                    );
                    expect(args).not.toContain("--branch");
                  }
                  return {
                    plan_id: "e".repeat(64),
                    plan: {
                      source: projectRoot,
                      namespace: args.includes("--branch")
                        ? "f".repeat(64)
                        : run.namespace,
                      compose_sha256: input.originalSha256,
                      services: { app: { active: true } },
                    },
                  };
                }
                if (args[1] === "run-selection") {
                  expect(args[args.indexOf("--service") + 1]).toBe("app");
                  return {
                    ok: true,
                    run: run.run,
                    owner: run.owner,
                    namespace: run.namespace,
                    plan: run.planId,
                    service: "app",
                    container: "2".repeat(64),
                    boot: compatible && drift ? "changed-boot" : "owned-boot",
                    generation: "3".repeat(64),
                  };
                }
                if (args[1] === "inspect") {
                  return activeImageObservation(`sha256:${"a".repeat(64)}`);
                }
                if (args[1] === "source-compatibility") {
                  compatible = true;
                  return {
                    run: run.run,
                    owner: run.owner,
                    namespace: run.namespace,
                    plan: run.planId,
                    reviewed_plan: "e".repeat(64),
                    source_revision: null,
                  };
                }
                throw new Error("Unexpected effect");
              },
            },
          }),
      });
      if (drift) {
        await expectClosedRefusal(result, "active review identity changed");
        expect(f.events).toEqual([]);
      } else {
        expect(await result).toBe(0);
        expect(f.events).toContain("down");
      }
      expect(calls.at(-1)).toBe("run-selection");
      expect(calls.filter((action) => action === "run-selection")).toHaveLength(
        4
      );
      expect(calls).not.toContain("restore-selection");
      expect(calls).not.toContain("run-service");
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("active restart selects an image again when the service's emulation policy changed", async () => {
  const oldImage = `sha256:${"7".repeat(64)}`;
  const newImage = `sha256:${"8".repeat(64)}`;
  for (const retainedPolicy of ["prefer-native", "amd64"] as const) {
    const f = fixture();
    const ensured: string[][] = [];
    let reviewed: Record<string, Record<string, unknown>> = {};
    const result = restartNativeProject({
      ...f.options,
      preflight: async () =>
        await preflightNativeRestart({
          runtime: { binary: "/unused", home: "/candidate" },
          scope,
          composeFile: "/fixture/.hack/docker-compose.yml",
          run,
          dependencies: {
            // The adaptation now selects `amd64` for app; redis stays native.
            prepare: async () => ({
              originalSha256: "1".repeat(64),
              environmentFiles: [],
              serviceNames: ["app", "redis"],
              normalizedComposeJson: JSON.stringify({
                services: {
                  app: {
                    image: "app:latest",
                    "x-hack-amd64-emulation": "amd64",
                  },
                  redis: { image: "redis:latest" },
                },
              }),
              amd64Emulation: { app: "amd64" },
              managedEnvironment: {},
              lifecycleHostEnvironment: {},
              effectiveEnvName: "qa",
            }),
            adapt: async ({ input }) => input,
            dependencies: async () => [],
            invoke: async ({ args }) => {
              switch (args[1]) {
                case "status":
                  return { network: "internet" };
                case "probe":
                  return { admitted: true };
                case "inspect": {
                  const observed = activeImageObservation(oldImage);
                  return {
                    ...observed,
                    receipt: {
                      ...observed.receipt,
                      resources: {
                        "container:app": {
                          ...observed.receipt.resources["container:app"],
                          amd64_emulation: retainedPolicy,
                        },
                        "container:redis": {
                          kind: "container",
                          key: "redis",
                          id: "4".repeat(64),
                          image: oldImage,
                        },
                      },
                    },
                  };
                }
                case "run-selection":
                  return { ok: true, ...activeImageFixture().proof };
                case "ensure-image":
                  ensured.push([...args]);
                  return { image_id: newImage, platform: "linux/amd64" };
                default:
                  throw new Error("Unexpected effect");
              }
            },
            review: async (options) => {
              reviewed = JSON.parse(
                options.input.normalizedComposeJson
              ).services;
              return await options.run({
                planId: run.planId,
                namespace: run.namespace,
                report: {},
                projectArgs: [],
              });
            },
          },
        }),
    });
    expect(await result).toBe(0);
    // The image retained under `prefer-native` (possibly arm64) is not reused for the
    // explicit amd64 request; the unchanged policy and the native service keep theirs.
    const changed = retainedPolicy !== "amd64";
    expect(reviewed.app?.image).toBe(changed ? newImage : oldImage);
    expect(reviewed.redis?.image).toBe(oldImage);
    expect(ensured).toEqual(
      changed
        ? [
            [
              "runtime",
              "ensure-image",
              "--reference",
              "app:latest",
              "--emulation",
              "amd64",
              "--json",
            ],
          ]
        : []
    );
  }
});

test("active restart preserves admitted images despite moved tags and refuses changed input or generation before cleanup", async () => {
  const oldImage = `sha256:${"7".repeat(64)}`;
  const newImage = `sha256:${"8".repeat(64)}`;
  for (const scenario of ["unchanged", "edited", "generation-drift"] as const) {
    const f = fixture();
    const effects: string[] = [];
    let reviewed = false;
    const result = restartNativeProject({
      ...f.options,
      preflight: async () =>
        await preflightNativeRestart({
          runtime: { binary: "/unused", home: "/candidate" },
          scope,
          composeFile: "/fixture/.hack/docker-compose.yml",
          run,
          dependencies: {
            prepare: async () => ({
              originalSha256: (scenario === "edited" ? "2" : "1").repeat(64),
              environmentFiles: [],
              serviceNames: ["app", "redis"],
              normalizedComposeJson: JSON.stringify({
                services: {
                  app: { image: "app:latest" },
                  redis: { image: "redis:latest" },
                },
              }),
              managedEnvironment: {},
              lifecycleHostEnvironment: {},
              effectiveEnvName: "qa",
            }),
            adapt: async ({ input }) => input,
            dependencies: async () => [],
            invoke: async ({ args }) => {
              effects.push(args[1] ?? "unknown");
              switch (args[1]) {
                case "status":
                  return { network: "internet" };
                case "probe":
                  return { admitted: true };
                case "inspect": {
                  const observed = activeImageObservation(oldImage);
                  return {
                    ...observed,
                    receipt: {
                      ...observed.receipt,
                      resources: {
                        ...observed.receipt.resources,
                        "container:redis": {
                          kind: "container",
                          key: "redis",
                          id: "4".repeat(64),
                          image: oldImage,
                        },
                      },
                    },
                  };
                }
                case "run-selection":
                  return {
                    ok: true,
                    ...activeImageFixture().proof,
                    generation:
                      reviewed && scenario === "generation-drift"
                        ? "4".repeat(64)
                        : "3".repeat(64),
                  };
                case "ensure-image":
                  return { image_id: newImage };
                case "source-compatibility":
                  throw new Error("changed declarations refused");
                default:
                  throw new Error("Unexpected effect");
              }
            },
            review: async (options) => {
              const services = JSON.parse(
                options.input.normalizedComposeJson
              ).services;
              expect(services.app.image).toBe(
                scenario === "edited" ? newImage : oldImage
              );
              expect(services.redis.image).toBe(
                scenario === "edited" ? newImage : oldImage
              );
              reviewed = true;
              return await options.run({
                planId: scenario === "edited" ? "9".repeat(64) : run.planId,
                namespace: run.namespace,
                report: {},
                projectArgs: [],
              });
            },
          },
        }),
    });
    if (scenario === "unchanged") {
      expect(await result).toBe(0);
      expect(f.events).toContain("down");
      expect(effects).not.toContain("ensure-image");
      expect(
        effects.filter((effect) => effect === "run-selection")
      ).toHaveLength(2);
    } else {
      await expect(result).rejects.toThrow(
        scenario === "edited"
          ? "changed declarations refused"
          : "active review identity changed"
      );
      expect(f.events).toEqual([]);
      expect(f.state.pending).toBeNull();
      expect(
        effects.filter((effect) => effect === "ensure-image")
      ).toHaveLength(scenario === "edited" ? 2 : 0);
    }
  }
});

function stopFixture(
  abortAt: "preflight" | "down" | "start" | "never",
  initialPending: NativeRestartIntent | null = null
) {
  const events: string[] = [];
  const controller = new AbortController();
  let exit = 130;
  let disposed = 0;
  const signals = {
    signal: controller.signal,
    interruptedExit: () => exit,
    dispose: () => {
      disposed++;
    },
  };
  const interrupt = (code = 130) => {
    exit = code;
    controller.abort();
  };
  let pending: NativeRestartIntent | null = initialPending;
  const options: Parameters<typeof restartNativeProject>[0] = {
    scope,
    preflight: async () => {
      events.push("preflight");
      if (abortAt === "preflight") {
        interrupt();
      }
    },
    down: async () => {
      if (abortAt === "down") {
        interrupt();
      }
      events.push("down");
    },
    progress: (event) =>
      events.push(event.phase === "stopping" ? "stopping" : "stopped"),
    start: async ({ signal, onStopSignals }) => {
      events.push("start");
      if (abortAt === "start") {
        interrupt();
      }
      if (signal.aborted) {
        throw new ClosedCliError("canceled before hand-off");
      }
      onStopSignals();
      return 0;
    },
    dependencies: {
      signals: () => signals,
      load: async () => run,
      pending: async () => pending,
      save: async ({ intent }) => {
        pending = intent;
        events.push("intent");
      },
      cleaned: async ({ expected }) => {
        pending = { ...expected, phase: "cleaned" };
        return pending;
      },
      remove: async () => {
        pending = null;
        events.push("remove");
      },
      capture: async () => token,
      wait: async () => {
        events.push("finalized");
      },
      lock: async (_scope, action) => await action(async () => undefined),
    },
  };
  return {
    options,
    events,
    interrupt,
    disposed: () => disposed,
    pending: () => pending,
  };
}

test("a stop request during preflight cancels the restart before anything is stopped", async () => {
  const f = stopFixture("preflight");
  expect(await restartNativeProject(f.options)).toBe(130);
  expect(f.events).toEqual(["preflight", "stopped"]);
  expect(f.pending()).toBeNull();
  expect(f.disposed()).toBeGreaterThan(0);
});

test("a stop request during cleanup finishes the owned stop and does not start the new run", async () => {
  const f = stopFixture("down");
  expect(await restartNativeProject(f.options)).toBe(130);
  expect(f.events).toEqual([
    "preflight",
    "intent",
    "stopping",
    "down",
    "finalized",
    "remove",
    "stopped",
  ]);
  // A plain `hack up` resumes the retained run; no restart stays pending.
  expect(f.pending()).toBeNull();
});

test("a stop request before the start's own handlers ends as a stopped project", async () => {
  const f = stopFixture("start");
  expect(await restartNativeProject(f.options)).toBe(130);
  expect(f.events).toEqual([
    "preflight",
    "intent",
    "down",
    "finalized",
    "start",
    "stopping",
    "remove",
    "stopped",
  ]);
  expect(f.pending()).toBeNull();
});

test("after the hand-off the restart's handlers are gone and the start owns the stop", async () => {
  const f = stopFixture("never");
  let disposedAtHandOff = -1;
  const start = f.options.start;
  const options = {
    ...f.options,
    start: async (input: Parameters<typeof start>[0]) =>
      await start({
        ...input,
        onStopSignals: () => {
          input.onStopSignals();
          disposedAtHandOff = f.disposed();
          // A later request reaches only the start; the restart must not react.
          f.interrupt();
        },
      }),
  };
  expect(await restartNativeProject(options)).toBe(0);
  expect(disposedAtHandOff).toBeGreaterThan(0);
  expect(f.events).toEqual([
    "preflight",
    "intent",
    "down",
    "finalized",
    "start",
  ]);
});

test("a new start stopped by request before ready leaves no pending restart", async () => {
  const f = stopFixture("never");
  expect(
    await restartNativeProject({
      ...f.options,
      start: async ({ onStopSignals, onStopRequested }) => {
        onStopSignals();
        onStopRequested();
        return 130;
      },
    })
  ).toBe(130);
  expect(f.pending()).toBeNull();
  expect(f.events).toEqual([
    "preflight",
    "intent",
    "down",
    "finalized",
    "remove",
  ]);
});

test("a start canceled after the hand-off before any service retires the intent so up resumes", async () => {
  const f = stopFixture("never");
  expect(
    await restartNativeProject({
      ...f.options,
      start: async ({ onStopSignals }) => {
        onStopSignals();
        // Ctrl-C while discovering host dependencies or waiting for runtime up.
        throw new NativeStartupCanceledError(130, true);
      },
    })
  ).toBe(130);
  expect(f.pending()).toBeNull();
  expect(f.events).toEqual([
    "preflight",
    "intent",
    "down",
    "finalized",
    "remove",
    "stopping",
    "stopped",
  ]);
});

test.each([
  { name: "uncertain cleanup", error: new Error("lifecycle cleanup failed") },
  {
    name: "a cancellation without confirmed cleanup",
    error: new NativeStartupCanceledError(130, false),
  },
])("a start that ends in $name after the hand-off keeps the pending restart", async ({
  error,
}) => {
  const f = stopFixture("never");
  await expect(
    restartNativeProject({
      ...f.options,
      start: async ({ onStopSignals }) => {
        onStopSignals();
        throw error;
      },
    })
  ).rejects.toBe(error);
  expect(f.pending()).toMatchObject({ phase: "cleaned" });
});

test("a new start that fails without a stop request keeps the pending restart", async () => {
  const f = stopFixture("never");
  expect(
    await restartNativeProject({
      ...f.options,
      start: async ({ onStopSignals }) => {
        onStopSignals();
        return 1;
      },
    })
  ).toBe(1);
  expect(f.pending()).toMatchObject({ phase: "cleaned" });
});

test("HACK-1953: a stop lost to the interrupt keeps the prepared intent and names hack restart, not hack up", async () => {
  const f = stopFixture("never");
  const error = await expectClosedRefusal(
    restartNativeProject({
      ...f.options,
      down: async () => {
        f.interrupt();
        // The terminal's Ctrl-C ended the runtime request mid-stop.
        throw new Error("Native runtime request failed");
      },
    }),
    "Run hack restart to finish it"
  );
  expect(error.message).not.toContain("Run hack up");
  expect(f.pending()).toMatchObject({ phase: "prepared" });
  expect(f.events).toEqual(["preflight", "intent", "stopping"]);
});

test.each([
  "SIGINT",
  "SIGTERM",
] as const)("HACK-2035: %s child exit before frontend abort classifies both restart phases", async (stopSignal) => {
  for (const phase of ["preflight", "down"] as const) {
    const f = stopFixture("never");
    const failure = new NativeRuntimeRequestError({
      message: "request interrupted",
      stopSignal,
    });
    const result = restartNativeProject({
      ...f.options,
      [phase]: async () => {
        // No abort is delivered until the classification has finished.
        throw failure;
      },
    });
    if (phase === "preflight") {
      expect(await result).toBe(stopSignal === "SIGTERM" ? 143 : 130);
      expect(f.events).toEqual(["stopped"]);
      expect(f.pending()).toBeNull();
    } else {
      await expectClosedRefusal(result, "Run hack restart to finish it");
      expect(f.events).toEqual(["preflight", "intent", "stopping"]);
      expect(f.pending()).toMatchObject({ phase: "prepared" });
    }
    f.interrupt(stopSignal === "SIGTERM" ? 143 : 130);
    expect(f.disposed()).toBeGreaterThan(0);
  }
});

test("HACK-1953: a stop that fails without an interrupt keeps its own error and the intent", async () => {
  const f = stopFixture("never");
  const failure = new Error("down hook failed");
  await expect(
    restartNativeProject({
      ...f.options,
      down: async () => {
        throw failure;
      },
    })
  ).rejects.toBe(failure);
  expect(f.pending()).toMatchObject({ phase: "prepared" });
});

test("HACK-1953: a preflight request lost to the interrupt ends as canceled before cleanup", async () => {
  const f = stopFixture("never");
  expect(
    await restartNativeProject({
      ...f.options,
      preflight: async () => {
        f.events.push("preflight");
        f.interrupt();
        throw new Error("Native runtime request failed");
      },
    })
  ).toBe(130);
  expect(f.events).toEqual(["preflight", "stopped"]);
  expect(f.pending()).toBeNull();
});

test("HACK-1953: canceling a resumed prepared restart before cleanup says it is still pending", async () => {
  const f = stopFixture("preflight");
  const summaries: string[] = [];
  const prepared: NativeRestartIntent = {
    run,
    finalization: token,
    phase: "prepared",
  };
  expect(
    await restartNativeProject({
      ...f.options,
      progress: (event) => {
        if (event.phase === "stopped") {
          summaries.push(event.summary);
        }
      },
      dependencies: {
        ...f.options.dependencies,
        pending: async () => prepared,
      },
    })
  ).toBe(130);
  expect(summaries).toEqual([
    expect.stringContaining("run hack restart to finish it"),
  ]);
});

test("SIGTERM during cleanup exits 143 after the owned stop", async () => {
  const f = stopFixture("never");
  const down = f.options.down;
  expect(
    await restartNativeProject({
      ...f.options,
      down: async () => {
        f.interrupt(143);
        await down();
      },
    })
  ).toBe(143);
  expect(f.events.at(-1)).toBe("stopped");
});

test.each([
  {
    hold: "preflight",
    lines: [
      "phase preflight",
      "stopped: Native restart canceled before cleanup; nothing was stopped.",
    ],
    absent: ["phase down", "phase start"],
  },
  {
    hold: "down",
    lines: [
      "phase down",
      "stopping",
      "old run stopped",
      "old frontend finalized",
      "intent removed",
      "stopped: Native project stopped; owned cleanup confirmed.",
    ],
    absent: ["phase start"],
  },
  {
    hold: "start",
    lines: [
      "phase start",
      "stopping",
      "intent removed",
      "stopped: Native project stopped; owned cleanup confirmed.",
    ],
    absent: ["ready"],
  },
  {
    hold: "starting",
    lines: [
      "phase starting",
      "new run stopped by its own owner",
      "intent removed",
    ],
    absent: ["ready", "stopping", "stopped:"],
  },
  {
    hold: "serving",
    lines: ["ready", "phase serving", "new run stopped by its own owner"],
    absent: ["stopping", "stopped:"],
  },
])("the first real SIGINT stops a restart held in $hold, even when inherited as ignored", async ({
  hold,
  lines,
  absent,
}) => {
  // A background job in a non-interactive shell starts with SIGINT ignored;
  // the restart must still handle the first one. Its own process group keeps
  // the signal from reaching this test runner.
  const worker = join(
    import.meta.dir,
    "fixtures/native-restart-signal-worker.ts"
  );
  const child = Bun.spawn(
    [
      "/bin/sh",
      "-c",
      'trap "" INT; exec "$0" "$1" "$2"',
      process.execPath,
      worker,
      hold,
    ],
    { stdin: "ignore", stdout: "pipe", stderr: "pipe", detached: true }
  );
  const timer = setTimeout(() => child.kill("SIGKILL"), 15_000);
  try {
    let output = "";
    const reader = child.stdout.getReader();
    const decoder = new TextDecoder();
    while (!output.includes(`phase ${hold}`)) {
      const chunk = await reader.read();
      if (chunk.done) {
        break;
      }
      output += decoder.decode(chunk.value);
    }
    child.kill("SIGINT");
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) {
        break;
      }
      output += decoder.decode(chunk.value);
    }
    const code = await child.exited;
    expect({ code, stderr: await new Response(child.stderr).text() }).toEqual({
      code: 130,
      stderr: "",
    });
    for (const line of lines) {
      expect(output).toContain(line);
    }
    for (const line of absent) {
      expect(output).not.toContain(line);
    }
    // One "stopping" line at most, and no handler left behind by the restart.
    expect(output.split("stopping").length).toBeLessThanOrEqual(2);
    expect(output).toContain("exit 130 listeners=0");
  } finally {
    clearTimeout(timer);
  }
}, 20_000);

test.each([
  {
    group: "own",
    code: 130,
    lines: [
      "phase down",
      "stopping",
      "old run stopped",
      "old frontend finalized",
      "intent removed",
      "stopped: Native project stopped; owned cleanup confirmed.",
      "pending none",
    ],
    absent: ["error ", "phase start"],
  },
  {
    // The pre-HACK-1953 shape: the runtime request shares the terminal's
    // process group, so Ctrl-C ends it mid-stop. The restart keeps its exact
    // prepared intent and names hack restart, never hack up.
    group: "inherit",
    code: 1,
    lines: [
      "phase down",
      "stopping",
      "error Native restart was interrupted before it could confirm the old run's stop",
      "Run hack restart to finish it",
      "pending prepared",
    ],
    absent: ["old run stopped", "Run hack up", "phase start"],
  },
])("HACK-1953: a terminal Ctrl-C to the whole process group during the old run's stop ($group runtime group)", async ({
  group,
  code,
  lines,
  absent,
}) => {
  const directory = await realpath(
    await mkdtemp(join(tmpdir(), "hack-restart-group-sigint-"))
  );
  const runtime = join(directory, "hack-native");
  const started = join(directory, "started");
  // Stands in for `graph cleanup`: a request that takes a while to finish.
  await writeFile(
    runtime,
    '#!/bin/sh\n: > "$TMPDIR/started"\nsleep 2\nprintf \'{"ok":true}\\n\'\n',
    { mode: 0o700 }
  );
  const worker = join(
    import.meta.dir,
    "fixtures/native-restart-signal-worker.ts"
  );
  // Its own process group stands in for the terminal's foreground group and
  // keeps the signal from reaching this test runner.
  const child = Bun.spawn(
    [process.execPath, worker, "runtime", runtime, group],
    {
      env: { ...process.env, TMPDIR: directory },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      detached: true,
    }
  );
  const timer = setTimeout(() => child.kill("SIGKILL"), 15_000);
  try {
    const deadline = Date.now() + 10_000;
    while (!(await Bun.file(started).exists())) {
      if (Date.now() > deadline) {
        throw new Error("the runtime request never started");
      }
      await Bun.sleep(20);
    }
    // As a terminal's Ctrl-C does: every process in the foreground group.
    process.kill(-child.pid, "SIGINT");
    const output = await new Response(child.stdout).text();
    expect({
      code: await child.exited,
      stderr: await new Response(child.stderr).text(),
    }).toEqual({ code, stderr: "" });
    for (const line of lines) {
      expect(output).toContain(line);
    }
    for (const line of absent) {
      expect(output).not.toContain(line);
    }
    expect(output).toContain(`exit ${code} listeners=0`);
  } finally {
    clearTimeout(timer);
    await rm(directory, { recursive: true, force: true });
  }
}, 20_000);

test("oversized shell delivery is refused before restart cleanup, after adapter merge and active-service filtering", async () => {
  for (const active of [true, false]) {
    const f = fixture();
    const value = "synthetic-shell-private-".repeat(900);
    const input = {
      originalSha256: "1".repeat(64),
      environmentFiles: [],
      serviceNames: ["app"],
      normalizedComposeJson: JSON.stringify({
        services: {
          app: {
            image: `sha256:${"9".repeat(64)}`,
            environment: { TOKEN: null },
          },
        },
      }),
      managedEnvironment: {},
      shellEnvironment: { app: { TOKEN: value } },
      lifecycleHostEnvironment: {},
      effectiveEnvName: "qa",
    };
    const preflight = async () =>
      await preflightNativeRestart({
        runtime: { binary: "/unused", home: "/candidate" },
        scope,
        composeFile: "/fixture/.hack/docker-compose.yml",
        run: { ...run, gcloud: { mode: "file" } },
        dependencies: {
          activeImages: async () => activeImageFixture(),
          prepare: async () => input,
          adapt: async ({ input }) => input,
          gcloud: async ({ input }) => ({
            input: {
              ...input,
              managedEnvironment: {
                app: {
                  ...input.managedEnvironment.app,
                  ADAPTER: "x".repeat(16 * 1024),
                },
              },
            },
            receipt: { mode: "file", types: [], services: ["app"] },
          }),
          dependencies: async () => [],
          invoke: async ({ args }) =>
            args[1] === "probe" ? { admitted: true } : { network: "internet" },
          review: async (options) => {
            await options.run({
              planId: run.planId,
              namespace: run.namespace,
              report: { plan: { services: { app: { active } } } },
              projectArgs: [],
            });
            throw new ClosedCliError(
              "delivery admitted; test stops before cleanup"
            );
          },
        },
      });
    const error = await restartNativeProject({ ...f.options, preflight }).catch(
      (error: unknown) => error
    );
    expect(error).toBeInstanceOf(ClosedCliError);
    if (active) {
      expect((error as Error).message).toContain("over 32 KiB");
      expect((error as Error).message).toContain(
        "The current graph was not stopped"
      );
    } else {
      expect((error as Error).message).not.toContain("over 32 KiB");
    }
    expect(String(error)).not.toContain("synthetic-shell-private-");
    expect(f.events).not.toContain("down");
    expect(f.events).not.toContain("capture");
    expect(f.events).not.toContain("start");
  }
});

test("aggregate private delivery refuses restart before stopping the current graph", async () => {
  for (const activeCount of [8, 9]) {
    const f = fixture();
    const proof = {
      run: run.run,
      owner: run.owner,
      namespace: run.namespace,
      plan: run.planId,
      service: "app",
      container: "2".repeat(64),
      boot: "owned-boot",
      generation: "3".repeat(64),
    };
    const services = Object.fromEntries(
      Array.from({ length: 9 }, (_, index) => [
        index === 0 ? "app" : `app${index}`,
        { image: `sha256:${"9".repeat(64)}`, environment: { TOKEN: null } },
      ])
    );
    const value = "synthetic-shell-private-".padEnd(30 * 1024, "p");
    const input = {
      originalSha256: "1".repeat(64),
      environmentFiles: [],
      serviceNames: Object.keys(services),
      normalizedComposeJson: JSON.stringify({ services }),
      managedEnvironment: {},
      shellEnvironment: Object.fromEntries(
        Object.keys(services).map((name) => [name, { TOKEN: value }])
      ),
      lifecycleHostEnvironment: {},
      effectiveEnvName: "qa",
    };
    const preflight = async () =>
      await preflightNativeRestart({
        runtime: { binary: "/unused", home: "/candidate" },
        scope,
        composeFile: "/fixture/.hack/docker-compose.yml",
        run,
        dependencies: {
          activeImages: async () => ({
            images: new Map<string, string>(),
            proof,
          }),
          prepare: async () => input,
          adapt: async ({ input }) => input,
          dependencies: async () => [],
          invoke: async ({ args }) => {
            if (args[1] === "probe") {
              return { admitted: true };
            }
            if (args[1] === "run-selection") {
              return { ok: true, ...proof };
            }
            return { network: "internet" };
          },
          review: async (options) => {
            return await options.run({
              planId: run.planId,
              namespace: run.namespace,
              report: {
                plan: {
                  services: Object.fromEntries(
                    Object.keys(services).map((name, index) => [
                      name,
                      { active: index < activeCount },
                    ])
                  ),
                },
              },
              projectArgs: [],
            });
          },
        },
      });
    const error = await restartNativeProject({ ...f.options, preflight }).catch(
      (error: unknown) => error
    );
    if (activeCount === 9) {
      expect(error).toBeInstanceOf(ClosedCliError);
      expect(String(error)).toContain("over 256 KiB");
      expect(String(error)).toContain("The current graph was not stopped");
      expect(f.events).not.toContain("down");
      expect(f.events).not.toContain("capture");
      expect(f.events).not.toContain("start");
    } else {
      expect(error).toBe(0);
      expect(f.events).toContain("down");
      expect(f.events).toContain("start");
    }
    expect(String(error)).not.toContain("synthetic-shell-private-");
  }
});

/**
 * HACK-2096: a replacement start that loses its VM ends the process from its
 * pool watch, so the restart's `finally` never runs. Before, that left the
 * owner-less operation lock held for good: every later `hack restart` refused
 * as "already owned or was interrupted", and `hack up` refused the pending
 * intent. The start now releases the lock (`releaseLock`) before it exits; the
 * cleaned intent stays until `hack down --recover` retires it with the run.
 */
test("a replacement that ends the process on a lost VM leaves the restart lock free and the intent cleaned", async () => {
  const projectRoot = await realpath(
    await mkdtemp(join(tmpdir(), "hack-restart-lost-vm-"))
  );
  try {
    const projectDir = join(projectRoot, ".hack");
    const nativeHome = join(projectRoot, "candidate");
    await mkdir(projectDir);
    await mkdir(nativeHome, { mode: 0o700 });
    const lostScope = { projectRoot, projectDir, nativeHome, branch: null };
    await saveNativeProjectRun({ ...lostScope, run });
    const f = fixture();
    let lockFree: boolean | undefined;
    let retired: string | undefined;
    const code = await restartNativeProject({
      ...f.options,
      scope: lostScope,
      start: async ({ releaseLock }) => {
        // What the start does on a lost VM, just before process.exit(1).
        await releaseLock();
        // After the exit: the next hack restart (or recovery) can take the
        // lock, and the intent is still the cleaned one.
        lockFree = await withNativeRestartLock(lostScope, async () => true);
        expect((await loadNativeRestartIntent(lostScope))?.phase).toBe(
          "cleaned"
        );
        // `hack down --recover` then retires it once the run is stopped.
        retired = (
          await retireCleanedNativeRestart({
            ...lostScope,
            run: run.run,
            stillStopped: async () => true,
          })
        ).status;
        // The real process has exited by now; the fixture just returns.
        return 1;
      },
      dependencies: {
        ...f.options.dependencies,
        load: loadNativeProjectRun,
        pending: loadNativeRestartIntent,
        save: saveNativeRestartIntent,
        cleaned: completeNativeRestartCleanup,
        remove: removeNativeRestartIntent,
        lock: withNativeRestartLock,
      },
    });
    expect(code).toBe(1);
    expect(lockFree).toBe(true);
    expect(retired).toBe("retired");
    expect(await loadNativeRestartIntent(lostScope)).toBeNull();
    // The restart's own release after the start returned is a no-op.
    expect(await withNativeRestartLock(lostScope, async () => true)).toBe(true);
  } finally {
    await rm(projectRoot, { recursive: true, force: true });
  }
});

test("preflightNativeRestart drops the static review witness when config mutates inside the review callback", async () => {
  const projectRoot = await mkdtemp(join(tmpdir(), "hack-restart-witness-"));
  const projectDir = join(projectRoot, ".hack");
  const composeFile = join(projectDir, "docker-compose.yml");
  const configFile = join(projectDir, "hack.config.json");
  const image = `sha256:${"9".repeat(64)}`;
  const runtimeMetadata = {
    projectName: "witness-demo",
    devHost: "witness-demo.hack.local",
    aliasHost: null,
  };
  try {
    await mkdir(projectDir, { recursive: true });
    await writeFile(
      composeFile,
      JSON.stringify({ services: { app: { image } } })
    );
    await writeFile(
      configFile,
      JSON.stringify({ name: "witness-demo", native: { sourceLimitMiB: 16 } })
    );
    const prepared = await prepareNativeProjectInput({
      projectRoot,
      projectDir,
      composeFile,
      profiles: ["app"],
    });
    const restartRun = {
      ...run,
      runtimeMetadata: true as const,
    };
    const restartScope = {
      projectRoot,
      projectDir,
      nativeHome: "/candidate",
      branch: null,
    };
    const activeProof = {
      run: restartRun.run,
      owner: restartRun.owner,
      namespace: restartRun.namespace,
      plan: restartRun.planId,
      service: "app",
      container: "2".repeat(64),
      boot: "owned-boot",
      generation: "3".repeat(64),
    };
    const invokeBase: NonNullable<
      NonNullable<
        Parameters<typeof preflightNativeRestart>[0]["dependencies"]
      >["invoke"]
    > = async ({ args }) => {
      if (args[1] === "status") {
        return { network: "internet" };
      }
      if (args[1] === "probe") {
        return { admitted: true };
      }
      if (args[1] === "run-selection") {
        return { ok: true, ...activeProof };
      }
      throw new Error(`Unexpected invoke: ${args.join(" ")}`);
    };

    // 1. Mutating .hack/hack.config.json inside deps.review before witness issuance
    //    must suppress witness issuance (beforeKey !== afterKey).
    let mutatedWitness: NativeVerifiedStaticStartReview | undefined;
    await preflightNativeRestart({
      runtime: { binary: "/unused", home: "/candidate" },
      scope: restartScope,
      composeFile,
      run: restartRun,
      runtimeMetadata,
      httpsPort: 443,
      onStaticReviewVerified: (witness) => {
        mutatedWitness = witness;
      },
      dependencies: {
        activeImages: async () => ({
          images: new Map<string, string>(),
          proof: activeProof,
        }),
        prepare: async () => prepared,
        adapt: async ({ input }) => input,
        dependencies: async () => [],
        invoke: invokeBase,
        review: async (reviewOptions) => {
          await writeFile(
            configFile,
            JSON.stringify({
              name: "witness-demo",
              native: { sourceLimitMiB: 32 },
            })
          );
          return await reviewOptions.run({
            planId: restartRun.planId,
            namespace: restartRun.namespace,
            report: {
              start_refusals: [],
              plan: {
                enrollment_compatible: true,
                services: { app: { active: true } },
              },
            },
            projectArgs: [],
          });
        },
      },
    });
    expect(mutatedWitness).toBeUndefined();

    // 2. Stable snapshot issues a witness that requireNativeStaticStartReview reuses
    //    with zero native calls when runtimeMetadata and httpsPort match.
    let stableWitness: NativeVerifiedStaticStartReview | undefined;
    await preflightNativeRestart({
      runtime: { binary: "/unused", home: "/candidate" },
      scope: restartScope,
      composeFile,
      run: restartRun,
      runtimeMetadata,
      httpsPort: 443,
      onStaticReviewVerified: (witness) => {
        stableWitness = witness;
      },
      dependencies: {
        activeImages: async () => ({
          images: new Map<string, string>(),
          proof: activeProof,
        }),
        prepare: async () => prepared,
        adapt: async ({ input }) => input,
        dependencies: async () => [],
        invoke: invokeBase,
        review: async (reviewOptions) =>
          await reviewOptions.run({
            planId: restartRun.planId,
            namespace: restartRun.namespace,
            report: {
              start_refusals: [],
              plan: {
                enrollment_compatible: true,
                services: { app: { active: true } },
              },
            },
            projectArgs: [],
          }),
      },
    });
    expect(stableWitness).toBeDefined();

    let startPlanCalls = 0;
    await requireNativeStaticStartReview({
      runtime: { binary: "/unused", home: "/candidate" },
      projectRoot,
      projectDir,
      composeFile,
      input: prepared,
      profiles: ["app"],
      deferredRestore: true,
      buildServices: new Set(),
      runtimeMetadata,
      httpsPort: 443,
      verified: stableWitness,
      invoke: async () => {
        startPlanCalls += 1;
        throw new Error("should reuse witness on stable snapshot");
      },
    });
    expect(startPlanCalls).toBe(0);

    // 3. A configured dependencyFile suppresses witness issuance even when zero
    //    host dependencies resolve.
    let depWitness: NativeVerifiedStaticStartReview | undefined;
    await preflightNativeRestart({
      runtime: { binary: "/unused", home: "/candidate" },
      scope: restartScope,
      composeFile,
      run: restartRun,
      runtimeMetadata,
      httpsPort: 443,
      dependencyFile: join(projectDir, "deps.json"),
      onStaticReviewVerified: (witness) => {
        depWitness = witness;
      },
      dependencies: {
        activeImages: async () => ({
          images: new Map<string, string>(),
          proof: activeProof,
        }),
        prepare: async () => prepared,
        adapt: async ({ input }) => input,
        dependencies: async () => [],
        invoke: invokeBase,
        review: async (reviewOptions) =>
          await reviewOptions.run({
            planId: restartRun.planId,
            namespace: restartRun.namespace,
            report: {
              start_refusals: [],
              plan: {
                enrollment_compatible: true,
                services: { app: { active: true } },
              },
            },
            projectArgs: [],
          }),
      },
    });
    expect(depWitness).toBeUndefined();
  } finally {
    await rm(projectRoot, { recursive: true, force: true });
  }
});
