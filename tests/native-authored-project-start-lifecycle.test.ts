import { expect, spyOn } from "bun:test";
import { readdirSync } from "node:fs";
import { readdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import {
  parseNativeAuthoredReady,
  parseNativeAuthoredReview,
} from "../src/backends/native-authored-graph-protocol.ts";
import { nativeAuthoredProjectPs } from "../src/backends/native-authored-project-observe.ts";
import {
  loadNativeAuthoredProjectRun,
  stopNativeAuthoredProject,
  withNativeAuthoredProjectAdmission,
} from "../src/backends/native-authored-project-run.ts";
import { NativeAuthoredProjectStartError } from "../src/backends/native-authored-project-start.ts";
import { nativeAuthoredReceiptRoute } from "../src/backends/native-authored-route-https.ts";
import type { NativeHttpsLease } from "../src/backends/native-https-owner.ts";
import { nativeCodesReportRuntimeNotRunning } from "../src/backends/native-runtime-client.ts";
import {
  type ComposeEnvFingerprintRecord,
  evaluateComposeServiceEnvFreshness,
} from "../src/lib/compose-env-fingerprint.ts";
import {
  NATIVE_ROUTE_HOST_PROCESSES_REASON,
  nativeAuthoredRoute,
  nativeStartRefusals,
} from "../src/lib/native-authored-start-admission.ts";
import { acquireNativeExecutionInputs } from "../src/lib/native-execution-inputs.ts";
import { awaitPidFile } from "./helpers/native-authored-settlement.ts";
import { createNativeAuthoredStartHarness } from "./helpers/native-authored-start-fixture.ts";

const {
  run,
  CANARY,
  CASE_TIMEOUT_MS,
  STARTUP_TIMEOUT_MS,
  STOP_TIMEOUT_MS,
  serveNativeAuthoredProject,
  fixture,
  artifacts,
  failure,
  nativeHostTest,
  test,
  confirmTestGroupAbsent,
  slowCompilerOnce,
} = createNativeAuthoredStartHarness();

nativeHostTest(
  "a runtime that stops during serve keeps the wrapped stopped-runtime cause",
  async () => {
    const selected = await fixture({ stoppedDuringServe: true });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "retained"
    );
    expect(error).toHaveProperty("nativeCode", "native_graph_foreground");
    expect(error).toHaveProperty("nativeCauseCode", "runtime_not_running");
    expect(error).toHaveProperty("stage", "runtime");
  }
);

nativeHostTest(
  "a wrapped stopped-runtime refusal from a runtime request keeps its cause code",
  async () => {
    const selected = await fixture({ runtimeStatusWrappedStop: true });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "not-started"
    );
    // failedAdmission takes both codes from the request error, so the CLI can
    // still classify the wrapped form as a stopped runtime.
    expect(error).toHaveProperty("nativeCode", "native_graph_foreground");
    expect(error).toHaveProperty("nativeCauseCode", "runtime_not_running");
    expect(error).toHaveProperty("stage", "reservation");
    expect(
      nativeCodesReportRuntimeNotRunning(
        error as { nativeCode?: string; nativeCauseCode?: string }
      )
    ).toBe(true);
    expect(await artifacts(selected.scope)).toEqual([]);
  }
);

nativeHostTest(
  "cancel during the first runtime status check refuses before any hook or startup intent",
  async () => {
    const selected = await fixture({ runtimeStatusHangs: true });
    const signal = new AbortController();
    const started = serveNativeAuthoredProject({
      ...selected,
      run,
      signal: signal.signal,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
    });
    // Cancel once the status request is in flight and has published its PID.
    // That request is the check after review that starts a stopped runtime
    // (HACK-3007). It treats the aborted request as inconclusive and starts
    // nothing; the start ends there, in stage `review`, and must not go on
    // to a hook or reserve. The stand-in request hangs past the case budget, so
    // this waits on the request's own identity rather than a fixed window, and
    // the cancel cannot land while the stand-in is still recording it.
    await awaitPidFile(selected.statusPid, { budgetMs: CASE_TIMEOUT_MS });
    signal.abort();
    const error = await failure(started, "not-started");
    expect(error).toHaveProperty("canceled", true);
    expect(error).toHaveProperty("stage", "review");
    const calls = (await Bun.file(selected.calls).text())
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as string[]);
    expect(calls.map((args) => args.slice(2, 5).join(" "))).toEqual([
      "graph native plan",
      "runtime status --json",
    ]);
    expect(await artifacts(selected.scope)).toEqual([]);
    expect(
      await nativeAuthoredProjectPs({
        runtime: selected.runtime,
        scope: selected.scope,
      })
    ).toMatchObject({ status: "not_started", run: null, items: [] });
  }
);

nativeHostTest(
  "native frontend holds admission through exact ready publication and Removed retirement",
  async () => {
    const selected = await fixture({ branch: "feature" });
    let ready = 0;
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      onReady: (mapping, identity) => {
        ready += 1;
        expect(identity).toEqual({ projectName: "fixture" });
        expect(selected.scope.projectRoot.endsWith("/project")).toBe(true);
        expect(Object.isFrozen(mapping.record.receipt.resources)).toBe(true);
        expect(mapping.record.receipt.review.provenance.run).toBe(run);
        return undefined;
      },
    });
    expect(code).toBe(0);
    expect(ready).toBe(1);
    expect(await loadNativeAuthoredProjectRun(selected.scope)).toBeNull();
    expect(await artifacts(selected.scope)).toEqual([]);
    expect(await readdir(selected.scope.nativeHome)).toEqual([]);
    const delivery = await Bun.file(selected.delivery).json();
    expect(delivery.kind).toBe("native-graph-environment");
    expect(delivery.version).toBe(2);
    expect(delivery.run).toBe(run);
    expect(delivery.keys).toEqual({ web: ["TOKEN"] });
    expect(delivery.digests).toEqual({
      web: { TOKEN: delivery.expectedDigest },
    });
    expect(delivery.lifetime_seconds).toBeGreaterThan(0);
    expect(delivery.lifetime_seconds).toBeLessThan(STARTUP_TIMEOUT_MS / 1000);
    expect(await Bun.file(selected.calls).text()).not.toContain(CANARY);
  }
);

nativeHostTest(
  "a selection without managed keys digests an empty set and a throwing observer never fails startup",
  async () => {
    const selected = await fixture({ noManaged: true });
    let fingerprint: ComposeEnvFingerprintRecord | undefined;
    expect(
      await serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onEnvironmentSelected: (value) => {
          fingerprint = value;
          throw new Error("synthetic observer failure");
        },
      })
    ).toBe(0);
    expect(
      evaluateComposeServiceEnvFreshness({
        record: fingerprint,
        service: "web",
        currentEnv: {},
      })
    ).toBe("unchanged");
  }
);

for (const option of ["failedStatus", "changeDuringStatus"] as const) {
  nativeHostTest(
    `native frontend ${option} refuses ready publication and authenticates cleanup`,
    async () => {
      const selected = await fixture({ [option]: true });
      let ready = false;
      await failure(
        serveNativeAuthoredProject({
          ...selected,
          run,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
          onReady: () => {
            ready = true;
            return undefined;
          },
        }),
        "removed"
      );
      expect(ready).toBe(false);
      expect(await artifacts(selected.scope)).toEqual([]);
      expect(await Bun.file(join(selected.root, "owner-exited")).exists()).toBe(
        true
      );
    }
  );
}

for (const option of ["failedStatus", "changeDuringStatus"] as const) {
  for (const cleanup of ["foreign-id", "foreign-owner"] as const) {
    nativeHostTest(
      `pre-publication ${option} cannot retire from ${cleanup} cleanup`,
      async () => {
        const selected = await fixture({ [option]: true, cleanup });
        let ready = false;
        await failure(
          serveNativeAuthoredProject({
            ...selected,
            run,
            startupTimeoutMs: STARTUP_TIMEOUT_MS,
            onReady: () => {
              ready = true;
              return undefined;
            },
          }),
          "retained"
        );
        expect(ready).toBe(false);
        expect(await loadNativeAuthoredProjectRun(selected.scope)).toBeNull();
        const retained = await artifacts(selected.scope);
        expect(retained).toHaveLength(2);
        expect(retained.some((name) => name.endsWith(".start.json"))).toBe(
          true
        );
        expect(retained.some((name) => name.endsWith(".source.json"))).toBe(
          true
        );
        expect(
          await Bun.file(join(selected.root, "owner-exited")).exists()
        ).toBe(true);
        await failure(
          serveNativeAuthoredProject({
            ...selected,
            run: "9".repeat(32),
            startupTimeoutMs: STARTUP_TIMEOUT_MS,
          }),
          "retained"
        );
        const calls = (await Bun.file(selected.calls).text())
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line));
        expect(
          calls.filter((args: string[]) => args.includes("serve"))
        ).toHaveLength(1);
      }
    );
  }
}

nativeHostTest(
  "untyped asynchronous ready observation refuses and consumes private rejection",
  async () => {
    const selected = await fixture();
    const completed = Promise.withResolvers<void>();
    const callback = async () => {
      await Bun.sleep(10);
      completed.resolve();
      throw new Error(CANARY);
    };
    await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onReady: callback as unknown as () => undefined,
      }),
      "removed"
    );
    await completed.promise;
    await Bun.sleep(0);
    expect(await artifacts(selected.scope)).toEqual([]);
  }
);

nativeHostTest(
  "missing storage bundle refuses before hooks, native planning, reservation or private delivery",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      storage: true,
      noManaged: true,
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "storage-tool");
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).exists()
    ).toBe(false);
    expect(await Bun.file(selected.calls).exists()).toBe(false);
    expect(await Bun.file(selected.delivery).exists()).toBe(false);
    expect(await artifacts(selected.scope)).toEqual([]);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "failed down.before retains the supervised runtime and cannot replay before explicit hard cancellation",
  async () => {
    const selected = await fixture({ finiteHooks: true, failDownBefore: true });
    const force = new AbortController();
    let stop: Promise<void> | undefined;
    let retainedAtFailure = false;
    const stages: unknown[] = [];
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      forceSignal: force.signal,
      onHookDiagnostic: (event) => stages.push(event),
      onReady: () => {
        stop = (async () => {
          await expect(
            stopNativeAuthoredProject({
              scope: selected.scope,
              timeoutMs: STOP_TIMEOUT_MS,
            })
          ).rejects.toThrow();
          retainedAtFailure =
            (await loadNativeAuthoredProjectRun(selected.scope)) !== null;
          force.abort();
        })();
        return undefined;
      },
    }).catch((error: unknown) => error);
    await stop;
    expect(JSON.parse(JSON.stringify(stages))).toEqual([
      { phase: "up.before", boundary: "acquire" },
      { phase: "up.before", boundary: "prepare" },
      { phase: "up.before", boundary: "complete" },
      { phase: "up.after", boundary: "acquire" },
      { phase: "up.after", boundary: "prepare" },
      { phase: "up.after", boundary: "complete" },
      { phase: "down.before", boundary: "stop-request" },
      { phase: "down.before", boundary: "acquire" },
      { phase: "down.before", boundary: "prepare" },
      { phase: "down.before", boundary: "complete" },
      { phase: "down.before", boundary: "stop-operation" },
    ]);
    expect(retainedAtFailure).toBe(true);
    expect(code).toBeInstanceOf(NativeAuthoredProjectStartError);
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).text()
    ).toBe("up-before\nup-after\ndown-before\n");
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "known failed down.after retires the hook owner and bindings while preserving failure and permits a fresh run",
  async () => {
    const selected = await fixture({ finiteHooks: true, failDownAfter: true });
    for (const currentRun of [run, "b".repeat(32)]) {
      let stop: Promise<unknown> | undefined;
      const error = await failure(
        serveNativeAuthoredProject({
          ...selected,
          run: currentRun,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
          onReady: () => {
            stop = stopNativeAuthoredProject({
              scope: selected.scope,
              timeoutMs: STOP_TIMEOUT_MS,
            }).catch((caught: unknown) => caught);
            return undefined;
          },
        }),
        "removed"
      );
      expect(error).toHaveProperty("stage", "hook-down-after");
      expect(await stop).toBeInstanceOf(Error);
      expect(await loadNativeAuthoredProjectRun(selected.scope)).toBeNull();
      await withNativeAuthoredProjectAdmission(
        selected.scope,
        async (admission) => {
          expect(await admission.loadStart()).toBeNull();
          expect(await admission.hooksRetained()).toBe(false);
        }
      );
    }
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).text()
    ).toBe("up-before\nup-after\ndown-before\ndown-after\n".repeat(2));
    const calls = (await Bun.file(selected.calls).text())
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line)[4]);
    expect(calls.filter((action) => action === "frontend-serve")).toHaveLength(
      2
    );
  },
  // Two full start and stop cycles. The case ceiling leaves no room for a
  // second case budget; a passing cycle takes a small part of one.
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "unknown down.after completion keeps frontend bindings and hook intent together without replay",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      changeHookOwnerAfter: true,
    });
    let stop: Promise<unknown> | undefined;
    await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onReady: () => {
          stop = stopNativeAuthoredProject({
            scope: selected.scope,
            timeoutMs: STOP_TIMEOUT_MS,
          }).catch((caught: unknown) => caught);
          return undefined;
        },
      }),
      "retained"
    );
    expect(await stop).toBeInstanceOf(Error);
    expect(await loadNativeAuthoredProjectRun(selected.scope)).not.toBeNull();
    await withNativeAuthoredProjectAdmission(
      selected.scope,
      async (admission) => {
        expect(await admission.loadStart()).not.toBeNull();
        expect(await admission.hooksRetained()).toBe(true);
      }
    );
    const files = await artifacts(selected.scope);
    expect(files).toContain(`${run}.hook-down.after-intent.json`);
    expect(files).not.toContain(`${run}.hook-down.after-complete.json`);
    expect(files).toContain(`${run}.source.json`);
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).text()
    ).toBe("up-before\nup-after\ndown-before\ndown-after\n");
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "no-host Removed with unconfirmed original group retains all frontend bindings",
  async () => {
    const selected = await fixture({ liveStop: true });
    const original = process.kill.bind(process);
    let stop: Promise<void> | undefined;
    let group: number | undefined;
    let spy: ReturnType<typeof spyOn<typeof process, "kill">> | undefined;
    try {
      const error = await failure(
        serveNativeAuthoredProject({
          ...selected,
          run,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
          onReady: () => {
            stop = stopNativeAuthoredProject({
              scope: selected.scope,
              timeoutMs: STOP_TIMEOUT_MS,
            });
            void stop.catch(() => undefined);
            return undefined;
          },
          onExitDiagnostic: () => {
            spy = spyOn(process, "kill").mockImplementation((pid, signal) => {
              if (pid < 0 && signal === 0) {
                group = pid;
                throw Object.assign(new Error("synthetic group uncertainty"), {
                  code: "EPERM",
                });
              }
              return original(pid, signal);
            });
          },
        }),
        "retained"
      );
      expect(error).toHaveProperty("stage", "runtime");
      const files = await artifacts(selected.scope);
      expect(files).toContain(`${run}.source.json`);
      expect(files.some((name) => name.endsWith(".start.json"))).toBe(true);
      expect(files.some((name) => name.endsWith(".live-stop.json"))).toBe(true);
      expect(await loadNativeAuthoredProjectRun(selected.scope)).not.toBeNull();
      expect(
        (await Bun.file(join(selected.root, "journal.json")).json()).phase
      ).toBe("removed");
    } finally {
      // Independently settle the injected test uncertainty; no signal or reap.
      await stop?.catch(() => undefined);
      confirmTestGroupAbsent(group, original);
      spy?.mockRestore();
    }
  },
  CASE_TIMEOUT_MS
);

for (const [httpsPort, branch, url] of [
  [8443, "main", "https://main.fixture.hack.local:8443"],
  [undefined, "main", "https://main.fixture.hack.local"],
  [8443, null, "https://fixture.hack.local:8443"],
] as const) {
  nativeHostTest(
    `authored native source carries public runtime host metadata (port ${httpsPort ?? "none"}, branch ${branch ?? "none"})`,
    async () => {
      const selected = await fixture({ branch });
      expect(
        await serveNativeAuthoredProject({
          ...selected,
          run,
          httpsPort,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
        })
      ).toBe(0);
      const recorded = (await Bun.file(selected.sources).text())
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line));
      expect(recorded.length).toBeGreaterThan(0);
      for (const metadata of recorded) {
        expect(Object.keys(metadata.runtime).sort()).toEqual(["off", "web"]);
        const web = metadata.runtime.web;
        expect(web.HACK_BRANCH).toBe(branch ?? "");
        expect(web.HACK_COMPOSE_PROJECT).toBe(
          branch ? `fixture--${branch}` : "fixture"
        );
        expect(web.HACK_DEV_URL).toBe(url);
        expect(web.HACK_SERVICE_NAME).toBe("web");
        expect(metadata.runtime.off.HACK_SERVICE_NAME).toBe("off");
        expect(JSON.stringify(metadata)).not.toContain(CANARY);
      }
    }
  );
}

// HACK-1458: the loaded hang of "Source5 cancellation after readiness". The
// cancel's down.before acquisition kept the compiler's fixed 10 s default, so
// a slow compiler failed the graceful stop, and the start then retained the
// live owner and host processes until a hard cancellation that never came.
nativeHostTest(
  "HACK-1458: Source5 cancellation after readiness settles when its down acquisition compiler is slow",
  async () => {
    const selected = await fixture({ finiteHooks: true, hostProcesses: true });
    const slow = await slowCompilerOnce({ root: selected.root });
    const signal = new AbortController();
    const stages: string[] = [];
    expect(
      await serveNativeAuthoredProject({
        ...selected,
        run,
        signal: signal.signal,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onHookDiagnostic: (event) => {
          stages.push(`${event.phase}:${event.boundary}`);
        },
        onReady: () => {
          // The next compiler invocation is the cancel's down acquisition.
          slow.install();
          signal.abort();
          return undefined;
        },
      })
    ).toBe(0);
    expect(await Bun.file(slow.slept).exists()).toBe(true);
    expect(stages).not.toContain("down.before:stop-operation");
    expect(stages).toContain("down.after:complete");
    expect(
      await Bun.file(join(selected.scope.projectRoot, "process-order")).text()
    ).toBe("started\nstopped\n");
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).text()
    ).toBe("up-before\nup-after\ndown-before\ndown-after\n");
    const files = await artifacts(selected.scope);
    expect(
      files.some((name) => name.endsWith(".host-process-owner.json"))
    ).toBe(false);
    expect(files.some((name) => name.endsWith(".hooks.json"))).toBe(false);
  }
);

// HACK-2947: a native-format project with lifecycle hooks and the one served
// route. Its hook owner used to refuse `routes`; it now publishes the route
// like the plain graph owner, takes the shared HTTPS lease before up.after and
// releases it after down.after.

type Routed = Awaited<ReturnType<typeof fixture>>;

/** What each planning and serving source of a routed case said about the route. */
async function routeSources(selected: Routed) {
  const text = await readFile(selected.routeSources, "utf8").catch(() => "");
  return text
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      const value = JSON.parse(line) as {
        action: string;
        version: number;
        publish_route: true | null;
      };
      return [value.action, value.version, value.publish_route];
    });
}

/** The run store's lease records, read synchronously for a ready observer. */
function leaseRecords(selected: Routed): string[] {
  return readdirSync(
    join(selected.scope.projectDir, ".internal", "native-authored-runs")
  ).filter((name) => name.endsWith(".https-lease.json"));
}

/**
 * The shared HTTPS owner of a routed case, replaced by seams: nothing starts a
 * process or opens a socket. Each event records the hooks that had run by then.
 */
function routeOwner(selected: Routed) {
  const events: string[] = [];
  const hooksRun = async () =>
    (
      await readFile(
        join(selected.scope.projectRoot, "hook-order"),
        "utf8"
      ).catch(() => "")
    )
      .split("\n")
      .filter(Boolean)
      .join(",");
  const routeHttps: NonNullable<
    Parameters<typeof serveNativeAuthoredProject>[0]["routeHttps"]
  > = {
    sleep: () => Promise.resolve(),
    recoverLease: () => {
      events.push("confirm");
      return Promise.resolve();
    },
    acquireLease: async (request) => {
      const identity = {
        version: 1 as const,
        ownerGeneration: "1".repeat(32),
        leaseId: "2".repeat(32),
        owner: request.pool.owner,
        run: request.lease.run,
        attempt: request.lease.attempt,
        namespace: request.lease.namespace,
        planId: request.lease.planId,
      };
      await request.onIntent?.(identity);
      events.push(`acquire after [${await hooksRun()}]`);
      return {
        identity,
        exited: new Promise(() => undefined),
        verifyHostname: (hostname: string, path: string) => {
          events.push(`verify ${hostname}${path}`);
          return Promise.resolve({ statusCode: 200, upstreamVerified: true });
        },
        releaseAfterCleanup: async () => {
          events.push(`release after [${await hooksRun()}]`);
        },
      } as unknown as NativeHttpsLease;
    },
  };
  return {
    events,
    routeHttps,
    https: {
      caddyBinary: "/fixture/caddy",
      caddySha256: "d".repeat(64),
      httpsPort: 18_443,
    },
  };
}

/** Run the stand-in owner on a source and read the one line it answers with. */
async function standInOwner(
  selected: Routed,
  action: "frontend-plan" | "frontend-serve",
  source: string
) {
  const child = Bun.spawn(
    [
      selected.runtime.binary,
      "--candidate-root",
      selected.runtime.home,
      "graph",
      "native",
      action,
      "--source-file",
      source,
      "--json",
    ],
    { detached: true, stdin: "ignore", stdout: "pipe", stderr: "inherit" }
  );
  const reader = child.stdout.getReader();
  const decoder = new TextDecoder();
  let text = "";
  while (!text.includes("\n")) {
    const { done, value } = await reader.read();
    if (done) {
      break;
    }
    text += decoder.decode(value, { stream: true });
  }
  reader.releaseLock();
  return { child, answer: JSON.parse(text) as unknown };
}

// Every platform: the routed fixture itself. The Mac-only cases below drive a
// start with it, so this proves the stand-in compiler's routed answers pass the
// frontend's own validation and have the served shape, that a finite-hook
// source carries the route under both permits, and that the stand-in owner's
// routed ready receipt is one the frontend accepts.
async function routedFixtureCase(expected: {
  readonly route: true | "oauth";
  /** The branch instance (`--branch`, HACK-3048); the base instance when absent. */
  readonly branch?: string;
  /** The project host of the instance. */
  readonly hostname?: string;
  /** The host OAuth uses, when the project derives one. */
  readonly oauthHostname?: string;
  /** Every host of the route, sorted, as the owner's receipt lists them. */
  readonly hostnames: readonly string[];
}) {
  const branch = expected.branch ?? null;
  const selected = await fixture({
    finiteHooks: true,
    route: expected.route,
    ...(branch === null ? {} : { branch }),
  });
  expect(selected.scope.branch).toBe(branch);
  const inputs = await acquireNativeExecutionInputs({
    projectRoot: selected.scope.projectRoot,
    ...(branch === null ? {} : { compilerBranch: branch }),
    runtimeMetadata: { branch, httpsPort: null },
  });
  const plan = inputs.result.plan;
  const resolution = inputs.result.routing_resolution;
  expect(nativeAuthoredRoute({ plan, resolution, instance: branch })).toEqual({
    service: "web",
    hostname: expected.hostname ?? "fixture.hack.local",
    ...(expected.oauthHostname === undefined
      ? {}
      : { oauthHostname: expected.oauthHostname }),
    hostnames: expected.hostnames,
    port: 80,
  });
  expect(
    nativeStartRefusals(plan, resolution, {
      https: true,
      hostProcesses: false,
      instance: branch,
    })
  ).toEqual([]);
  expect(
    nativeStartRefusals(plan, resolution, {
      https: true,
      hostProcesses: true,
      instance: branch,
    })
  ).toEqual([
    { setting: "routes", reason: NATIVE_ROUTE_HOST_PROCESSES_REASON },
  ]);
  await withNativeAuthoredProjectAdmission(
    selected.scope,
    async (admission) => {
      const owner = await admission.createHooks({
        run,
        selectionHash: "b".repeat(64),
      });
      const routed = async (role: "preflight" | "execution") =>
        await admission.prepareSource({
          run,
          metadata: inputs.metadata,
          publishRoute: true,
          hookPermit: await owner.permit({
            role,
            semanticHash: inputs.result.semantic_hash,
          }),
        });
      const preflight = await routed("preflight");
      await preflight.assertFresh();
      expect(JSON.parse(await readFile(preflight.path, "utf8"))).toMatchObject({
        version: 3,
        publish_route: true,
      });
      await preflight.remove();
      await owner.phase({
        phase: "up.before",
        assertFresh: admission.assertHeld,
        beforeSpawn: () => undefined,
        prepare: async () => async () => ({
          outcome: "complete",
          exitCode: 0,
          timedOut: false,
          canceled: false,
        }),
      });
      const source = await routed("execution");
      await source.assertFresh();
      const planned = await standInOwner(
        selected,
        "frontend-plan",
        source.path
      );
      expect(await planned.child.exited).toBe(0);
      const review = parseNativeAuthoredReview(planned.answer);
      await admission.reserve({ review });
      const served = await standInOwner(
        selected,
        "frontend-serve",
        source.path
      );
      try {
        const receipt = parseNativeAuthoredReady(served.answer, review);
        expect(nativeAuthoredReceiptRoute(receipt)).toEqual({
          hostnames: expected.hostnames,
          port: 80,
        });
      } finally {
        served.child.kill("SIGTERM");
        await served.child.exited;
      }
    }
  );
  expect(await routeSources(selected)).toEqual([
    ["frontend-plan", 3, true],
    ["frontend-serve", 3, true],
  ]);
}

test("HACK-2947: the routed hook fixture compiles to the one served route, its hook sources carry the route and its stand-in owner reports it", () =>
  routedFixtureCase({ route: true, hostnames: ["fixture.hack.local"] }));

// HACK-3048: the same for a project with `oauth.enabled`. The route has the
// project host and the alias host; the owner's receipt lists both, sorted.
test("HACK-3048: the routed fixture with oauth.enabled compiles to the route with the alias host, and its stand-in owner reports both hosts", () =>
  routedFixtureCase({
    route: "oauth",
    oauthHostname: "fixture.hack.gy",
    hostnames: ["fixture.hack.gy", "fixture.hack.local"],
  }));

// HACK-3048: a branch instance (`--branch b1`) compiles to the same route on
// its own branch-qualified hosts, and its owner reports those hosts.
test("HACK-3048: a branch instance of the routed fixture compiles to the route on its branch-qualified host, and its stand-in owner reports it", () =>
  routedFixtureCase({
    route: true,
    branch: "b1",
    hostname: "b1.fixture.hack.local",
    hostnames: ["b1.fixture.hack.local"],
  }));

test("HACK-3048: a branch instance with oauth.enabled has the branch-qualified project and alias hosts", () =>
  routedFixtureCase({
    route: "oauth",
    branch: "b1",
    hostname: "b1.fixture.hack.local",
    oauthHostname: "b1.fixture.hack.gy",
    hostnames: ["b1.fixture.hack.gy", "b1.fixture.hack.local"],
  }));

nativeHostTest(
  "HACK-3048: a start of a project with oauth.enabled sees the project host and the alias host answer under one lease, and tells the ready observer the host hack open gives",
  async () => {
    const selected = await fixture({ finiteHooks: true, route: "oauth" });
    const owner = routeOwner(selected);
    let stop: Promise<void> | undefined;
    let heldAtReady: string[] | undefined;
    let opened: string | undefined;
    let served: unknown;
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      https: owner.https,
      routeHttps: owner.routeHttps,
      onReady: (selection, identity) => {
        heldAtReady = leaseRecords(selected);
        opened = identity.openHostname;
        served = nativeAuthoredReceiptRoute(selection.record.receipt);
        stop = stopNativeAuthoredProject({
          scope: selected.scope,
          timeoutMs: STOP_TIMEOUT_MS,
        });
        return undefined;
      },
    });
    await stop;
    expect(code).toBe(0);
    // One lease for the run: taken once, each host asked, released once.
    expect(owner.events).toEqual([
      "acquire after [up-before]",
      "verify fixture.hack.gy/",
      "verify fixture.hack.local/",
      "release after [up-before,up-after,down-before,down-after]",
      "confirm",
    ]);
    expect(served).toEqual({
      hostnames: ["fixture.hack.gy", "fixture.hack.local"],
      port: 80,
    });
    expect(opened).toBe("fixture.hack.gy");
    expect(heldAtReady).toHaveLength(1);
    expect(leaseRecords(selected)).toEqual([]);
    expect(await loadNativeAuthoredProjectRun(selected.scope)).toBeNull();
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-3048: a start of a branch instance verifies its own branch-qualified host under its own lease, and tells the ready observer that host",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      route: true,
      branch: "b1",
    });
    const owner = routeOwner(selected);
    let stop: Promise<void> | undefined;
    let heldAtReady: string[] | undefined;
    let opened: string | undefined;
    let served: unknown;
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      https: owner.https,
      routeHttps: owner.routeHttps,
      onReady: (selection, identity) => {
        heldAtReady = leaseRecords(selected);
        opened = identity.openHostname;
        served = nativeAuthoredReceiptRoute(selection.record.receipt);
        stop = stopNativeAuthoredProject({
          scope: selected.scope,
          timeoutMs: STOP_TIMEOUT_MS,
        });
        return undefined;
      },
    });
    await stop;
    expect(code).toBe(0);
    expect(owner.events).toEqual([
      "acquire after [up-before]",
      "verify b1.fixture.hack.local/",
      "release after [up-before,up-after,down-before,down-after]",
      "confirm",
    ]);
    expect(served).toEqual({ hostnames: ["b1.fixture.hack.local"], port: 80 });
    expect(opened).toBe("b1.fixture.hack.local");
    expect(heldAtReady).toHaveLength(1);
    expect(leaseRecords(selected)).toEqual([]);
    expect(await loadNativeAuthoredProjectRun(selected.scope)).toBeNull();
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-2947: a hook project with the served route publishes it; the lease is taken before up.after and released after down.after",
  async () => {
    const selected = await fixture({ finiteHooks: true, route: true });
    const owner = routeOwner(selected);
    let stop: Promise<void> | undefined;
    let heldAtReady: string[] | undefined;
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      https: owner.https,
      routeHttps: owner.routeHttps,
      onReady: () => {
        heldAtReady = leaseRecords(selected);
        stop = stopNativeAuthoredProject({
          scope: selected.scope,
          timeoutMs: STOP_TIMEOUT_MS,
        });
        return undefined;
      },
    });
    await stop;
    expect(code).toBe(0);
    // The preflight source, the execution source and the serving owner's
    // source all name the route under the finite-hook permit.
    expect(await routeSources(selected)).toEqual([
      ["frontend-plan", 3, true],
      ["frontend-plan", 3, true],
      ["frontend-serve", 3, true],
    ]);
    expect(owner.events).toEqual([
      "acquire after [up-before]",
      "verify fixture.hack.local/",
      "release after [up-before,up-after,down-before,down-after]",
      "confirm",
    ]);
    expect(heldAtReady).toHaveLength(1);
    expect(leaseRecords(selected)).toEqual([]);
    expect(await loadNativeAuthoredProjectRun(selected.scope)).toBeNull();
    const files = await artifacts(selected.scope);
    expect(files.some((name) => name.endsWith(".hooks.json"))).toBe(false);
    expect(await Bun.file(selected.calls).text()).not.toContain(CANARY);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-2947: a failed up.before of a routed hook project publishes nothing: no owner starts and no lease is asked for",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      route: true,
      failBefore: true,
    });
    const owner = routeOwner(selected);
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        https: owner.https,
        routeHttps: owner.routeHttps,
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "hook-up-before");
    // Only the preflight review saw the route; nothing served or published it.
    expect(await routeSources(selected)).toEqual([["frontend-plan", 3, true]]);
    expect(owner.events).toEqual([]);
    expect(leaseRecords(selected)).toEqual([]);
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).text()
    ).toBe("up-before\n");
  },
  CASE_TIMEOUT_MS
);

// Before HACK-2947 a hook owner whose graph owner was killed unwound: it
// released its admission lock and left its hook journal, its ready and start
// records and (once routed) its lease record where `hack down` could not select
// them, with the run still up. It now ends as a crash would, like a live-stop
// owner (HACK-2908), so the dead-owner recovery stops the run and releases the
// lease. `tests/native-authored-project-recovery.test.ts` covers that recovery.
nativeHostTest(
  "HACK-2947: a ready routed hook owner whose graph owner was killed exits as a crash would, keeping its hook journal, lease record and admission lock",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      route: true,
      ownerKilledAfterReady: true,
    });
    const owner = routeOwner(selected);
    const ended = new Error("ended as a crash would");
    let kept: string[] | undefined;
    let hookOrder: string | undefined;
    const result = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      https: owner.https,
      routeHttps: owner.routeHttps,
      onReady: () => {
        void writeFile(join(selected.root, "owner-killed"), "killed", {
          mode: 0o600,
        });
        return undefined;
      },
      exitOnOwnerLost: async () => {
        kept = readdirSync(
          join(selected.scope.projectDir, ".internal", "native-authored-runs")
        ).sort();
        hookOrder = await readFile(
          join(selected.scope.projectRoot, "hook-order"),
          "utf8"
        ).catch(() => "");
        throw ended;
      },
    }).catch((error: unknown) => error);
    // The real exit never returns; the test seam throws, and the start reports it retained.
    expect(result).toBeInstanceOf(NativeAuthoredProjectStartError);
    expect(kept).toBeDefined();
    const names = kept ?? [];
    for (const suffix of [
      ".admission.lock",
      ".start.json",
      ".hooks.json",
      ".https-lease.json",
    ]) {
      expect(names.some((name) => name.endsWith(suffix))).toBe(true);
    }
    expect(names).toContain(`${run}.source.json`);
    // No down hook ran, and this frontend released nothing: the recovery does.
    expect(hookOrder ?? "").toBe("up-before\nup-after\n");
    expect(owner.events).toEqual([
      "acquire after [up-before]",
      "verify fixture.hack.local/",
    ]);
  },
  CASE_TIMEOUT_MS
);
