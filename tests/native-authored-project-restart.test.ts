import { expect, test } from "bun:test";
import { mkdir, mkdtemp, readdir, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  NativeAuthoredProjectRestartError,
  type NativeAuthoredProjectRestartOptions,
  restartNativeAuthoredProject,
} from "../src/backends/native-authored-project-restart.ts";
import type { stopNativeAuthoredProject } from "../src/backends/native-authored-project-run.ts";
import {
  NativeAuthoredProjectStartError,
  type serveNativeAuthoredProject,
} from "../src/backends/native-authored-project-start.ts";
import { NativeAuthoredStopUnavailableError } from "../src/backends/native-authored-stop-errors.ts";
import { hasLogRestart } from "../src/backends/native-log-restart.ts";

type Stop = Parameters<typeof stopNativeAuthoredProject>[0];
type Startup = Parameters<typeof serveNativeAuthoredProject>[0];
const PRIVATE = "synthetic-private-restart-detail";
const nativeHostTest =
  process.platform === "darwin" || process.platform === "linux"
    ? test
    : test.skip;

function selection(
  extra: Partial<NativeAuthoredProjectRestartOptions> = {}
): NativeAuthoredProjectRestartOptions {
  return {
    runtime: { binary: "/absolute/native", home: "/absolute/home" },
    scope: {
      projectRoot: "/absolute/project",
      projectDir: "/absolute/project/.hack",
      nativeHome: "/absolute/home",
      branch: "feature/$exact",
    },
    run: "a".repeat(32),
    profiles: ["b", "a"],
    overlay: "dev",
    startupTimeoutMs: 1500,
    ...extra,
  };
}

function recorder() {
  const events: string[] = [];
  const stops: Stop[] = [];
  const startups: Startup[] = [];
  return {
    events,
    stops,
    startups,
    stop: (input: Stop) => {
      events.push("stop");
      stops.push(input);
      return Promise.resolve();
    },
    serve: (input: Startup) => {
      events.push("serve");
      startups.push(input);
      return Promise.resolve(19);
    },
  };
}

nativeHostTest(
  "restart admission refusal leaves the native home empty",
  async () => {
    const home = await realpath(
      await mkdtemp(join(tmpdir(), "restart-refusal-"))
    );
    try {
      let starts = 0;
      const input = selection();
      await expect(
        restartNativeAuthoredProject({
          ...input,
          runtime: { ...input.runtime, home },
          scope: {
            ...input.scope,
            projectRoot: home,
            projectDir: join(home, ".hack"),
            nativeHome: home,
          },
          dependencies: {
            serve: async () => {
              starts++;
              return 0;
            },
          },
        })
      ).rejects.toMatchObject({ phase: "stop" });
      expect(starts).toBe(0);
      expect(await readdir(home)).toEqual([]);
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }
);

nativeHostTest.each(["ready", "stop-failed", "start-failed"] as const)(
  "restart notice starts at stop admission and retires on %s",
  async (outcome) => {
    const home = await realpath(
      await mkdtemp(join(tmpdir(), "restart-notice-"))
    );
    try {
      const input = selection();
      const scope = { ...input.scope, nativeHome: home };
      const result = await restartNativeAuthoredProject({
        ...input,
        runtime: { ...input.runtime, home },
        scope,
        dependencies: {
          stop: async ({ onStopping }) => {
            expect(await readdir(home)).toEqual([]);
            await onStopping?.({ remainingMs: 1000 });
            expect(await hasLogRestart(scope)).toBe(true);
            if (outcome === "stop-failed") {
              throw new Error("stop failed");
            }
          },
          serve: async () => {
            expect(await hasLogRestart(scope)).toBe(true);
            if (outcome === "start-failed") {
              throw new Error("start failed");
            }
            return 0;
          },
        },
      }).catch((error: unknown) => error);
      if (outcome === "ready") {
        expect(result).toBe(0);
      } else {
        expect(result).toHaveProperty(
          "phase",
          outcome === "stop-failed" ? "stop" : "start"
        );
      }
      expect(await hasLogRestart(scope)).toBe(false);
      expect(await readdir(join(home, "log-restart-notices"))).toEqual([]);
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }
);

nativeHostTest(
  "proven stop precedes a fresh foreground start with the captured selection",
  async () => {
    const seams = recorder();
    const profiles = ["b", "a"];
    const controller = new AbortController();
    const force = new AbortController();
    const input = selection({
      profiles,
      signal: controller.signal,
      forceSignal: force.signal,
      onStopped: () => {
        seams.events.push("stopped");
        return undefined;
      },
      dependencies: seams,
    });
    const pending = restartNativeAuthoredProject(input);
    profiles.push("replacement");
    expect(await pending).toBe(19);
    expect(seams.events).toEqual(["stop", "stopped", "serve"]);
    const [stop] = seams.stops;
    const [startup] = seams.startups;
    if (!(stop && startup)) {
      throw new Error("fixture requires both delegated owners");
    }
    expect(stop.scope).toEqual(input.scope);
    expect(stop.timeoutMs).toBe(1500);
    expect(stop.signal).toBe(controller.signal);
    expect(startup.runtime).toEqual(input.runtime);
    expect(startup.scope).toEqual(input.scope);
    expect(startup.run).toBe("a".repeat(32));
    expect(startup.profiles).toEqual(["b", "a"]);
    expect(startup.overlay).toBe("dev");
    expect(startup.startupTimeoutMs).toBe(1500);
    expect(startup.signal).toBe(controller.signal);
    expect(startup.forceSignal).toBe(force.signal);
  }
);

nativeHostTest(
  "the start half receives the HTTPS selection of a routed project",
  async () => {
    // HACK-2908: without it the replacement run omits its route publication and
    // the runtime refuses the routed project the stop half just stopped.
    const seams = recorder();
    const https = {
      caddyBinary: "/absolute/caddy",
      caddySha256: "c".repeat(64),
      httpsPort: 18_443,
    };
    expect(
      await restartNativeAuthoredProject(
        selection({
          httpsPort: https.httpsPort,
          https,
          dependencies: { stop: seams.stop, serve: seams.serve },
        })
      )
    ).toBe(19);
    expect(seams.startups).toHaveLength(1);
    expect(seams.startups[0]?.https).toEqual(https);
    expect(seams.startups[0]?.httpsPort).toBe(18_443);
    // HACK-2962: the command line's owner-lost exit reaches the start half too.
    const exit = () => Promise.reject(new Error("never called here"));
    await restartNativeAuthoredProject(
      selection({
        exitOnOwnerLost: exit,
        dependencies: { stop: seams.stop, serve: seams.serve },
      })
    );
    expect(seams.startups[1]?.exitOnOwnerLost).toBe(exit);
    await restartNativeAuthoredProject(
      selection({
        exitOnPoolEnd: exit,
        dependencies: { stop: seams.stop, serve: seams.serve },
      })
    );
    expect(seams.startups[2]?.exitOnPoolEnd).toBe(exit);
  }
);

nativeHostTest(
  "the fresh start waits for the stop owner to settle",
  async () => {
    const seams = recorder();
    const settled = Promise.withResolvers<void>();
    const pending = restartNativeAuthoredProject(
      selection({
        dependencies: {
          stop: () => {
            seams.events.push("stop");
            return settled.promise;
          },
          serve: seams.serve,
        },
      })
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(seams.events).toEqual(["stop"]);
    settled.resolve();
    expect(await pending).toBe(19);
    expect(seams.events).toEqual(["stop", "serve"]);
  }
);

nativeHostTest(
  "an unproven stop retains the generation and never starts",
  async () => {
    const seams = recorder();
    let stopped = 0;
    const error = await restartNativeAuthoredProject(
      selection({
        onStopped: () => {
          stopped++;
          return undefined;
        },
        dependencies: {
          stop: () => Promise.reject(new Error(PRIVATE)),
          serve: seams.serve,
        },
      })
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
    expect(error).toHaveProperty("phase", "stop");
    expect(error).toHaveProperty("canceled", false);
    expect(error).toHaveProperty("startup", undefined);
    expect(String(error)).not.toContain(PRIVATE);
    expect(String(error)).toContain("nothing was restarted");
    expect(stopped).toBe(0);
    expect(seams.events).toEqual([]);
  }
);

nativeHostTest.each(["signal", "forceSignal"] as const)(
  "%s cancellation between the proven stop and the fresh start starts nothing",
  async (kind) => {
    const seams = recorder();
    const controller = new AbortController();
    let stopped = 0;
    const error = await restartNativeAuthoredProject(
      selection({
        [kind]: controller.signal,
        onStopped: () => {
          stopped++;
          return undefined;
        },
        dependencies: {
          stop: () => {
            seams.events.push("stop");
            controller.abort();
            return Promise.resolve();
          },
          serve: seams.serve,
        },
      })
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
    expect(error).toHaveProperty("phase", "start");
    expect(error).toHaveProperty("canceled", true);
    expect(error).toHaveProperty("startup", undefined);
    expect(String(error)).toContain("canceled after the proven stop");
    expect(stopped).toBe(0);
    expect(seams.events).toEqual(["stop"]);
  }
);

nativeHostTest(
  "a startup refusal after the proven stop keeps only the closed startup diagnostic",
  async () => {
    const seams = recorder();
    const startup = new NativeAuthoredProjectStartError({
      outcome: "not-started",
      canceled: false,
      stage: "inputs",
      compilerCode: "E_COMPILER_RESPONSE",
    });
    for (const thrown of [startup, new Error(PRIVATE)]) {
      const error = await restartNativeAuthoredProject(
        selection({
          dependencies: {
            stop: seams.stop,
            serve: () => Promise.reject(thrown),
          },
        })
      ).catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
      expect(error).toHaveProperty("phase", "start");
      expect(error).toHaveProperty("canceled", false);
      expect(String(error)).not.toContain(PRIVATE);
      if (thrown === startup) {
        expect(error).toHaveProperty("startup", startup);
        expect(String(error)).toContain("stage inputs (E_COMPILER_RESPONSE)");
      } else {
        expect(error).toHaveProperty("startup", undefined);
        expect(String(error)).toContain("startup is unconfirmed");
      }
    }
    expect(seams.events).toEqual(["stop", "stop"]);
  }
);

nativeHostTest(
  "a canceled startup after the proven stop reports the owner's cancellation",
  async () => {
    const seams = recorder();
    const error = await restartNativeAuthoredProject(
      selection({
        dependencies: {
          stop: seams.stop,
          serve: () =>
            Promise.reject(
              new NativeAuthoredProjectStartError({
                outcome: "removed",
                canceled: true,
              })
            ),
        },
      })
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
    expect(error).toHaveProperty("phase", "start");
    expect(error).toHaveProperty("canceled", true);
    expect(error).toHaveProperty("startup.outcome", "removed");
  }
);

nativeHostTest(
  "an invalid selection refuses before the stop owner",
  async () => {
    const aborted = new AbortController();
    aborted.abort();
    for (const extra of [
      { run: "not-a-run" },
      { run: "A".repeat(32) },
      { startupTimeoutMs: 0 },
      { startupTimeoutMs: 300_001 },
      { startupTimeoutMs: Number.NaN },
      { startupTimeoutMs: 1.5 },
      { runtime: { binary: "relative", home: "/absolute/home" } },
      { runtime: { binary: "/absolute/native", home: "/absolute/other" } },
      { signal: aborted.signal },
      { forceSignal: aborted.signal },
    ] satisfies readonly Partial<NativeAuthoredProjectRestartOptions>[]) {
      const seams = recorder();
      const error = await restartNativeAuthoredProject(
        selection({ ...extra, dependencies: seams })
      ).catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
      expect(error).toHaveProperty("phase", "stop");
      expect(error).toHaveProperty(
        "canceled",
        "signal" in extra && extra.signal === aborted.signal
      );
      expect(seams.events).toEqual([]);
    }
  }
);

test("restart diagnostics stay fixed across phases", () => {
  const startup = new NativeAuthoredProjectStartError({
    outcome: "retained",
    canceled: false,
  });
  expect(
    new NativeAuthoredProjectRestartError({ phase: "stop", canceled: true })
  ).toMatchObject({ phase: "stop", canceled: true, startup: undefined });
  // A startup diagnostic never attaches to the stop phase.
  expect(
    new NativeAuthoredProjectRestartError({
      phase: "stop",
      canceled: false,
      startup,
    })
  ).toHaveProperty("startup", undefined);
  expect(
    String(
      new NativeAuthoredProjectRestartError({
        phase: "start",
        canceled: false,
        startup,
      })
    )
  ).toContain("startup evidence is retained");
});

if (process.platform !== "darwin" && process.platform !== "linux") {
  test("unsupported host refuses native restart before the stop owner", async () => {
    const seams = recorder();
    const error = await restartNativeAuthoredProject(
      selection({ dependencies: seams })
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
    expect(error).toHaveProperty("phase", "stop");
    expect(seams.events).toEqual([]);
  });
}

nativeHostTest(
  "HACK-2854: the stop half keeps the host budget while the fresh start takes the project deadline",
  async () => {
    const seams = recorder();
    expect(
      await restartNativeAuthoredProject(
        selection({
          startupTimeoutMs: 60_000,
          stopTimeoutMs: 90_000,
          expectedStartTimeoutSeconds: 60,
          dependencies: seams,
        })
      )
    ).toBe(19);
    const [stop] = seams.stops;
    const [startup] = seams.startups;
    expect(stop?.timeoutMs).toBe(90_000);
    expect(startup?.startupTimeoutMs).toBe(60_000);
    expect(startup?.expectedStartTimeoutSeconds).toBe(60);
  }
);

test("HACK-2715: the troubleshooting page quotes the line hack up prints when its pool boot ended", async () => {
  const { NATIVE_AUTHORED_POOL_ENDED_EXIT } = await import(
    "../src/backends/native-authored-project-start.ts"
  );
  const page = await Bun.file(
    new URL("../docs/versions/v5/troubleshooting.md", import.meta.url)
  ).text();
  // The page must show the exact line, so a user can find it by searching.
  expect(page).toContain(NATIVE_AUTHORED_POOL_ENDED_EXIT);
});

// HACK-3004: a selection that was never started has no generation to stop. The
// real stop owner sends no request, the real retained-state check finds
// nothing, and the restart is the start half alone. The stop half and the check
// leave the native home empty.
nativeHostTest(
  "restart of a never-started selection starts it and its stop half leaves the project and the native home empty",
  async () => {
    const root = await realpath(
      await mkdtemp(join(tmpdir(), "restart-never-started-"))
    );
    try {
      const projectDir = join(root, ".hack");
      const home = join(root, "native-home");
      await mkdir(projectDir, { mode: 0o700 });
      await mkdir(home, { mode: 0o700 });
      const events: string[] = [];
      const input = selection();
      expect(
        await restartNativeAuthoredProject({
          ...input,
          runtime: { ...input.runtime, home },
          scope: {
            ...input.scope,
            projectRoot: root,
            projectDir,
            nativeHome: home,
          },
          onStopped: () => {
            events.push("stopped");
            return undefined;
          },
          onNothingRunning: () => {
            events.push("nothing-running");
            return undefined;
          },
          dependencies: {
            serve: async () => {
              events.push("serve");
              expect(await readdir(home)).toEqual([]);
              expect(await readdir(projectDir)).toEqual([]);
              return 19;
            },
          },
        })
      ).toBe(19);
      expect(events).toEqual(["nothing-running", "serve"]);
      expect(await readdir(home)).toEqual([]);
      expect(await readdir(projectDir)).toEqual([]);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
);

nativeHostTest.each([
  {
    name: "state is retained",
    nothingRetained: () => Promise.resolve(false),
  },
  {
    name: "the retained-state check fails",
    nothingRetained: () => Promise.reject(new Error(PRIVATE)),
  },
])(
  "a stop owner that is unavailable refuses the restart when $name",
  async ({ nothingRetained }) => {
    const seams = recorder();
    const error = await restartNativeAuthoredProject(
      selection({
        onNothingRunning: () => {
          seams.events.push("nothing-running");
          return undefined;
        },
        dependencies: {
          stop: () => Promise.reject(new NativeAuthoredStopUnavailableError()),
          serve: seams.serve,
          nothingRetained,
        },
      })
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
    expect(error).toHaveProperty("phase", "stop");
    expect(String(error)).not.toContain(PRIVATE);
    expect(seams.events).toEqual([]);
  }
);

nativeHostTest(
  "only an unavailable stop owner asks the retained-state check; any other stop refusal starts nothing",
  async () => {
    const seams = recorder();
    let asked = 0;
    const error = await restartNativeAuthoredProject(
      selection({
        dependencies: {
          stop: () => Promise.reject(new Error(PRIVATE)),
          serve: seams.serve,
          nothingRetained: () => {
            asked++;
            return Promise.resolve(true);
          },
        },
      })
    ).catch((caught: unknown) => caught);
    expect(error).toHaveProperty("phase", "stop");
    expect(asked).toBe(0);
    expect(seams.events).toEqual([]);
  }
);

nativeHostTest.each(["signal", "forceSignal"] as const)(
  "%s cancellation while the stop owner is unavailable starts nothing",
  async (name) => {
    const seams = recorder();
    const controller = new AbortController();
    let asked = 0;
    const error = await restartNativeAuthoredProject(
      selection({
        [name]: controller.signal,
        dependencies: {
          stop: () => {
            controller.abort();
            return Promise.reject(new NativeAuthoredStopUnavailableError());
          },
          serve: seams.serve,
          nothingRetained: () => {
            asked++;
            return Promise.resolve(true);
          },
        },
      })
    ).catch((caught: unknown) => caught);
    expect(error).toHaveProperty("phase", "stop");
    expect(asked).toBe(0);
    expect(seams.events).toEqual([]);
  }
);

nativeHostTest.each([
  ["signal", "run"],
  ["forceSignal", "run"],
  ["signal", "lease"],
  ["forceSignal", "lease"],
] as const)(
  "%s cancellation during the empty %s check does not claim a successful stop",
  async (name, stage) => {
    const controller = new AbortController();
    const { events, serve } = recorder();
    const error = await restartNativeAuthoredProject(
      selection({
        [name]: controller.signal,
        onNothingRunning: () => {
          events.push("empty");
          return undefined;
        },
        dependencies: {
          stop: () => Promise.reject(new NativeAuthoredStopUnavailableError()),
          nothingRetained: async () => {
            events.push("run");
            if (stage === "run") {
              controller.abort();
            }
            return true;
          },
          leaseRecordsPending: async () => {
            events.push("lease");
            if (stage === "lease") {
              controller.abort();
            }
            return false;
          },
          serve,
        },
      })
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeAuthoredProjectRestartError);
    expect(error).toHaveProperty("phase", "stop");
    expect(error).toHaveProperty("canceled", true);
    expect(String(error)).not.toContain("after the proven stop");
    expect(events).toEqual(stage === "run" ? ["run"] : ["run", "lease"]);
  }
);
