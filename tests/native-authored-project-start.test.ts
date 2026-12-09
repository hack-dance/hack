import { test as bunTest, expect, spyOn } from "bun:test";
import { readdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { NATIVE_AUTHORED_POOL_START_NOTICE } from "../src/backends/native-authored-pool-start.ts";
import { nativeAuthoredProjectPs } from "../src/backends/native-authored-project-observe.ts";
import {
  loadNativeAuthoredProjectRun,
  stopNativeAuthoredProject,
  withNativeAuthoredProjectAdmission,
} from "../src/backends/native-authored-project-run.ts";
import {
  NATIVE_AUTHORED_ENDED_AFTER_READY,
  NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT,
  NATIVE_AUTHORED_HTTPS_OWNER_ENDED,
  NATIVE_AUTHORED_LEASE_KEPT,
  NativeAuthoredEndedAfterReadyError,
  NativeAuthoredHttpsOwnerEndedError,
  NativeAuthoredProjectStartError,
  nativeAuthoredEndedAfterReadyReport,
  nativeAuthoredHttpsOwnerEndedReport,
} from "../src/backends/native-authored-project-start.ts";
import {
  nativeAuthoredUnreservedStartSelected,
  retireNativeAuthoredUnreservedStart,
} from "../src/backends/native-authored-unreserved-start.ts";
import {
  type invokeNativeRuntime,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import {
  type ComposeEnvFingerprintRecord,
  evaluateComposeServiceEnvFreshness,
} from "../src/lib/compose-env-fingerprint.ts";
import * as executionInputs from "../src/lib/native-execution-inputs.ts";
import { createNativeAuthoredStartHarness } from "./helpers/native-authored-start-fixture.ts";
import { NATIVE_FIXTURE_BUN_MARGIN_MS } from "./helpers/native-fixture-cases.ts";

const {
  run,
  CANARY,
  SETTLEMENT_BUDGET_MS,
  CASE_TIMEOUT_MS,
  STARTUP_TIMEOUT_MS,
  STOP_TIMEOUT_MS,
  cases,
  test,
  serveNativeAuthoredProject,
  fixture,
  artifacts,
  failure,
  nativeHostTest,
  confirmTestGroupAbsent,
  slowCompilerOnce,
  groupEnded,
} = createNativeAuthoredStartHarness();

const configurationRefusals = Array.from({ length: 12 }, (_, index) =>
  ["lockfiles", "runtime-files", "cache-volume", "bootstrap"].map((field) => ({
    text_fixed: true,
    service: `service${index}`,
    field: `labels.hack.dependencies.${field}`,
    message: "The dependency cache field is invalid.",
    fix: "Correct this field in the service configuration before starting the project. Use a declared, mounted named volume and relative file paths without variables or parent traversal.",
  }))
).flat();

test("HACK-2963: a subset refusal says what the engine does not support, and no other refusal does", () => {
  const refusals = [
    {
      setting: "routes" as const,
      reason:
        "its route needs native HTTPS, which is not configured on this machine",
    },
    {
      setting: "routes" as const,
      reason:
        "its route cannot be published yet while the project has host processes or host bindings (lifecycle hooks alone are supported)",
    },
  ];
  const refused = new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: false,
    stage: "native-plan",
    nativeCode: "native_graph_subset",
    subsetRefusals: refusals,
  });
  expect(refused.message).toContain(
    "Native authored startup failed (native_graph_subset); stage native-plan; no native consumer was started."
  );
  expect(refused.message).toContain(
    `This project will not start on the native engine yet: ${refusals[0]?.reason}; and ${refusals[1]?.reason}.`
  );
  // The causes stay on the error for `--json`, as given.
  expect(refused.subsetRefusals).toEqual(refusals);
  // Reasons never ride along with another refusal, and none adds no line.
  for (const other of [
    new NativeAuthoredProjectStartError({
      outcome: "not-started",
      canceled: false,
      stage: "native-plan",
      nativeCode: "native_graph_admission",
      subsetRefusals: refusals,
    }),
    new NativeAuthoredProjectStartError({
      outcome: "not-started",
      canceled: false,
      stage: "native-plan",
      nativeCode: "native_graph_subset",
      subsetRefusals: [],
    }),
  ]) {
    expect(other.message).not.toContain("will not start on the native engine");
    expect(other.subsetRefusals).toBeUndefined();
  }
});

test("HACK-2946: a start whose published route did not answer says so after the closed sentence, and only for a checked route", () => {
  const route = {
    hostname: "fixture.hack.local",
    port: 8080,
    service: "web",
    seen: "service" as const,
    statusCode: 503,
    waitedMs: 30_000,
  };
  const failed = new NativeAuthoredProjectStartError({
    outcome: "removed",
    canceled: false,
    stage: "runtime",
    routeUnanswered: route,
  });
  expect(failed.message).toBe(
    "Native authored startup failed; stage runtime; exact native cleanup was confirmed. Values omitted.\nThe route https://fixture.hack.local did not answer within 30 s: the service answered on port 8080 of service web with status 503, and only a status below 500 counts as serving."
  );
  expect(failed.routeUnanswered).toEqual(route);
  // The start keeps evidence when its cleanup was not confirmed; the route
  // sentence is the same.
  expect(
    new NativeAuthoredProjectStartError({
      outcome: "retained",
      canceled: false,
      stage: "runtime",
      routeUnanswered: route,
    }).message
  ).toBe(
    "Native authored startup failed; stage runtime; startup evidence is retained; inspect owned state before retrying. Values omitted.\nThe route https://fixture.hack.local did not answer within 30 s: the service answered on port 8080 of service web with status 503, and only a status below 500 counts as serving."
  );
  // A canceled start waited only until the cancel; anything that is not the
  // closed shape is not printed.
  for (const other of [
    new NativeAuthoredProjectStartError({
      outcome: "removed",
      canceled: true,
      stage: "runtime",
      routeUnanswered: route,
    }),
    new NativeAuthoredProjectStartError({
      outcome: "removed",
      canceled: false,
      stage: "runtime",
      routeUnanswered: {
        ...route,
        hostname: "fixture.hack.local\nPrivate line",
      },
    }),
    new NativeAuthoredProjectStartError({
      outcome: "removed",
      canceled: false,
      stage: "runtime",
      routeUnanswered: "Private line",
    }),
  ]) {
    expect(other.message).toBe(
      "Native authored startup failed; stage runtime; exact native cleanup was confirmed. Values omitted."
    );
    expect(other.routeUnanswered).toBeUndefined();
  }
});

test("HACK-2962: the troubleshooting page quotes the line hack up prints when its graph owner is lost", async () => {
  const { NATIVE_AUTHORED_OWNER_LOST_EXIT } = await import(
    "../src/backends/native-authored-project-start.ts"
  );
  const page = await Bun.file(
    new URL("../docs/versions/v5/troubleshooting.md", import.meta.url)
  ).text();
  // The page must show the exact line, so a user can find it by searching.
  expect(page).toContain(NATIVE_AUTHORED_OWNER_LOST_EXIT);
  // HACK-2972: likewise the line for a shared HTTPS owner that ended.
  expect(page).toContain(NATIVE_AUTHORED_HTTPS_OWNER_ENDED);
  // HACK-2978: and the lines for any other failure after ready, and for a
  // lease that could not be released.
  expect(page).toContain(NATIVE_AUTHORED_ENDED_AFTER_READY);
  expect(page).toContain(NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT);
  expect(page).toContain(NATIVE_AUTHORED_LEASE_KEPT);
});

/** The ordinary report of a failed start, as `failedAdmission` builds it. */
function ordinaryReport(
  opts: Partial<
    ConstructorParameters<typeof NativeAuthoredProjectStartError>[0]
  > = {}
): NativeAuthoredProjectStartError {
  return new NativeAuthoredProjectStartError({
    outcome: "removed",
    canceled: false,
    stage: "runtime",
    ...opts,
  });
}

test("HACK-2978: a run that failed after ready is reported in one line, not as a failed startup", () => {
  const removed = nativeAuthoredEndedAfterReadyReport({
    ready: true,
    report: ordinaryReport(),
  });
  expect(removed).toBeInstanceOf(NativeAuthoredEndedAfterReadyError);
  // Callers that handle a start error keep handling it.
  expect(removed).toBeInstanceOf(NativeAuthoredProjectStartError);
  expect(removed).toMatchObject({
    message: NATIVE_AUTHORED_ENDED_AFTER_READY,
    outcome: "removed",
    canceled: false,
    stage: "runtime",
  });
  expect(
    nativeAuthoredEndedAfterReadyReport({
      ready: true,
      report: ordinaryReport({ outcome: "retained" }),
    })
  ).toMatchObject({
    message: NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT,
    outcome: "retained",
  });
  // A native code the runtime reported follows the line, with its cause.
  expect(
    nativeAuthoredEndedAfterReadyReport({
      ready: true,
      report: ordinaryReport({
        nativeCode: "native_graph_foreground",
        nativeCauseCode: "graph_service_failed",
      }),
    })
  ).toMatchObject({
    message: `${NATIVE_AUTHORED_ENDED_AFTER_READY} Reported cause: native_graph_foreground (graph_service_failed).`,
    nativeCode: "native_graph_foreground",
    nativeCauseCode: "graph_service_failed",
  });
  // Only a closed code is printed.
  expect(
    nativeAuthoredEndedAfterReadyReport({
      ready: true,
      report: ordinaryReport({ outcome: "retained", nativeCode: "Not A Code" }),
    })?.message
  ).toBe(NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT);
  // A canceled stop keeps its flag for the command line's canceled note.
  expect(
    nativeAuthoredEndedAfterReadyReport({
      ready: true,
      report: ordinaryReport({ canceled: true }),
    })
  ).toHaveProperty("canceled", true);
  // Each line says the project had started, what happened and what to run.
  for (const line of [
    NATIVE_AUTHORED_ENDED_AFTER_READY,
    NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT,
  ]) {
    expect(line).toStartWith(
      "This native project had started and was ready, then its run ended with a failure"
    );
    expect(line).not.toContain("startup failed");
    expect(line).not.toContain("\n");
  }
  expect(NATIVE_AUTHORED_ENDED_AFTER_READY).toEndWith(
    "the project was stopped and its data is retained. Run hack up to start it again."
  );
  expect(NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT).toEndWith(
    "keeps the run and its data for hack down in this project."
  );
  // Before the project was reported ready it is still a startup failure, and
  // an outcome these lines do not describe keeps the ordinary report.
  for (const [ready, outcome] of [
    [false, "removed"],
    [false, "retained"],
    [true, "unreserved"],
    [true, "not-started"],
  ] as const) {
    expect(
      nativeAuthoredEndedAfterReadyReport({
        ready,
        report: ordinaryReport({ outcome }),
      })
    ).toBeUndefined();
  }
});

// Seen on a Mac at efb791ea92: a failed `down.after` hook runs after ready, and
// the one-line report replaced its `hook-down-after` report with stage
// `runtime`. Only the generic `runtime` report is replaced.
test("HACK-2978: a failure after ready in a hook stage, or any other stage, keeps its stage and its report", () => {
  const stages = [
    "selection",
    "admission",
    "retained-state",
    "route-lease",
    "inputs",
    "storage-tool",
    "source",
    "native-plan",
    "review",
    "runtime-start",
    "source-freshness",
    "reservation",
    "runtime",
    "hook-up-before",
    "hook-up-after",
    "hook-down-before",
    "hook-down-after",
  ] as const;
  for (const outcome of ["removed", "retained"] as const) {
    for (const stage of stages) {
      const report = ordinaryReport({
        outcome,
        stage,
        nativeCode: "native_graph_foreground",
      });
      // The constructor kept the stage: an unknown one would become `selection`.
      expect(report.stage).toBe(stage);
      const ended = nativeAuthoredEndedAfterReadyReport({
        ready: true,
        report,
      });
      if (stage === "runtime") {
        expect(ended).toBeInstanceOf(NativeAuthoredEndedAfterReadyError);
        continue;
      }
      expect(ended).toBeUndefined();
      // What the caller throws instead still names the stage.
      expect(report.message).toStartWith(
        `Native authored startup failed (native_graph_foreground); stage ${stage}; `
      );
    }
  }
});

test("HACK-2978: a report after ready that says more than the generic one is kept", () => {
  const kept = [
    // A compiler code and configuration findings are part of the report.
    ordinaryReport({ compilerCode: "E_COMPILER_RESPONSE" }),
    ordinaryReport({
      nativeCode: "graph_config_invalid",
      configurationRefusals,
    }),
    ordinaryReport({
      nativeCode: "native_graph_subset",
      subsetRefusals: [
        { setting: "routes", reason: "its route is not served" },
      ],
    }),
    // A stopped runtime has the command line's own report, with its next step.
    ordinaryReport({ nativeCode: "runtime_not_running" }),
    ordinaryReport({
      outcome: "retained",
      nativeCode: "native_graph_foreground",
      nativeCauseCode: "runtime_not_running",
    }),
  ];
  expect(kept[0]).toHaveProperty("compilerCode", "E_COMPILER_RESPONSE");
  expect(kept[1]?.nativeConfigurationRefusals).toHaveLength(
    configurationRefusals.length
  );
  expect(kept[2]?.subsetRefusals).toHaveLength(1);
  for (const report of kept) {
    expect(
      nativeAuthoredEndedAfterReadyReport({ ready: true, report })
    ).toBeUndefined();
  }
});

test("HACK-2978: the kept-lease line names both commands that release the lease", () => {
  // `hack down` releases a recorded lease too (HACK-2959).
  expect(NATIVE_AUTHORED_LEASE_KEPT).toContain(
    "hack down in this project releases it, and so does the next hack up before it starts."
  );
  expect(NATIVE_AUTHORED_LEASE_KEPT).not.toContain("\n");
});

test("HACK-2972: a ready run stopped for a lost HTTPS owner is reported in one line, not as a failed startup", () => {
  const lost = {
    httpsOwnerExited: true,
    ready: true,
    outcome: "removed",
    canceled: false,
  } as const;
  const report = nativeAuthoredHttpsOwnerEndedReport(lost);
  expect(report).toBeInstanceOf(NativeAuthoredHttpsOwnerEndedError);
  // Callers that handle a start error keep handling it.
  expect(report).toBeInstanceOf(NativeAuthoredProjectStartError);
  expect(report).toMatchObject({
    message: NATIVE_AUTHORED_HTTPS_OWNER_ENDED,
    outcome: "removed",
    canceled: false,
    stage: "runtime",
  });
  expect(report?.nativeCode).toBeUndefined();
  // What ended, what happened to the project, and the next command; one line.
  expect(NATIVE_AUTHORED_HTTPS_OWNER_ENDED).toMatch(
    /^The shared HTTPS owner of this native run ended .*; the project was stopped and its data is retained\. Run hack up to start it again\.$/
  );
  expect(NATIVE_AUTHORED_HTTPS_OWNER_ENDED).not.toContain("startup failed");
  // Without every proof the ordinary report stays: the owner did not exit,
  // the run was not ready yet, its removal is not confirmed, or the user
  // canceled.
  for (const other of [
    { ...lost, httpsOwnerExited: false },
    { ...lost, ready: false },
    { ...lost, outcome: "retained" },
    { ...lost, outcome: "unreserved" },
    { ...lost, outcome: "not-started" },
    { ...lost, canceled: true },
  ] as const) {
    expect(nativeAuthoredHttpsOwnerEndedReport(other)).toBeUndefined();
  }
});

test("authored startup keeps validated configuration findings and drops malformed batches", () => {
  expect(JSON.stringify(configurationRefusals).length).toBeGreaterThan(8192);
  const error = new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: false,
    stage: "native-plan",
    nativeCode: "invalid_dependency_cache",
    configurationRefusals,
  });
  expect(error.nativeCode).toBe("invalid_dependency_cache");
  expect(error.nativeConfigurationRefusals).toHaveLength(48);
  for (let index = 0; index < 12; index++) {
    expect(error.message).toContain(
      `Service service${index}, labels.hack.dependencies.`
    );
  }
  const malformed = new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: false,
    configurationRefusals: [...configurationRefusals, { message: CANARY }],
  });
  expect(malformed.nativeConfigurationRefusals).toBeUndefined();
  expect(JSON.stringify(malformed)).not.toContain(CANARY);
  expect(malformed.message).not.toContain(CANARY);
});

nativeHostTest(
  "authored up preserves a configuration refusal larger than 8 KiB before reservation",
  async () => {
    const selected = await fixture({
      planFailure: true,
      planFailureCode: "invalid_dependency_cache",
      planConfigurationRefusals: configurationRefusals,
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "native-plan");
    expect(error).toHaveProperty("nativeCode", "invalid_dependency_cache");
    if (!(error instanceof NativeAuthoredProjectStartError)) {
      throw new Error("Expected authored startup refusal");
    }
    expect(error.nativeConfigurationRefusals).toHaveLength(48);
    for (let index = 0; index < 12; index++) {
      expect(error.message).toContain(
        `Service service${index}, labels.hack.dependencies.`
      );
    }
    expect(await artifacts(selected.scope)).toEqual([]);
    expect(await Bun.file(selected.delivery).exists()).toBe(false);
    const calls = await Bun.file(selected.calls).text();
    expect(calls).toContain('"plan","--source-file"');
    expect(calls).not.toContain('"serve"');
    expect(JSON.stringify(error)).not.toContain("private-rejected-plan-detail");
  }
);

nativeHostTest(
  "HACK-1272: a consumer refused before journal reservation retires its exact start intent",
  async () => {
    // next.5 host repro: a repository@digest image passes planning, then the
    // native consumer refuses native_graph_admission before reserving a journal.
    // Retirement inspection can never authenticate a Removed receipt; only the
    // exact native_graph_unreserved refusal may retire the attempt.
    const selected = await fixture({
      failBeforeReceipt: true,
      failBeforeReceiptCode: "native_graph_admission",
      unreservedInspection: true,
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "unreserved"
    );
    expect(error).toHaveProperty("nativeCode", "native_graph_admission");
    expect(error).toHaveProperty("stage", "runtime");
    expect(String(error)).toContain("never reserved");
    expect(await artifacts(selected.scope)).toEqual([]);
    const status = await nativeAuthoredProjectPs({
      runtime: selected.runtime,
      scope: selected.scope,
      invoke: () => {
        throw new Error("No runtime request for an absent attempt.");
      },
    });
    expect(status.status).toBe("not_started");
    const calls = (await readFile(selected.calls, "utf8"))
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line)[4]);
    // Each `--json` is a read-only `runtime status --json` check: the one
    // after review that starts a stopped runtime (HACK-3007), then, because
    // this stand-in's status proves nothing, the one before the startup
    // intent is reserved.
    expect(calls).toEqual(["plan", "--json", "--json", "serve", "inspect"]);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-3012: a start its graph owner ended names the owner's cause, with the image the project names",
  async () => {
    // The owner's failure reaches the start error through the whole pipeline:
    // the runtime's code, its fixed sentence and the service it named.
    const selected = await fixture({
      failBeforeReceipt: true,
      failBeforeReceiptCode: "graph_image_not_loaded",
      failBeforeReceiptReport: {
        message:
          "The image of this service is not loaded in the native VM; nothing of the service was created.",
        service: "web",
      },
      unreservedInspection: true,
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "unreserved"
    );
    const image = `sha256:${"3".repeat(64)}`;
    const reason = `Service web: image ${image} is not loaded in the native VM, and an image named by its content ID cannot be pulled. Name the image by tag or as name@sha256:<digest> in the project configuration; the start then pulls it.`;
    expect(error).toHaveProperty("nativeCode", "graph_image_not_loaded");
    expect(error).toHaveProperty("stage", "runtime");
    expect(error).toHaveProperty("ownerCause", {
      code: "graph_image_not_loaded",
      service: "web",
      image,
      reason,
    });
    expect(String(error).split("\n")).toContain(reason);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-3012: a sentence the runtime did not mark as fixed is never repeated as the owner's cause",
  async () => {
    // The same failure then names its code and nothing else.
    const unmarked = await fixture({
      failBeforeReceipt: true,
      failBeforeReceiptCode: "bridge_unavailable",
      unreservedInspection: true,
    });
    const silent = await failure(
      serveNativeAuthoredProject({
        ...unmarked,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "unreserved"
    );
    expect(silent).toHaveProperty("nativeCode", "bridge_unavailable");
    expect(Reflect.get(silent as object, "ownerCause")).toBeUndefined();
    expect(String(silent)).not.toContain("Runtime:");
    expect(String(silent)).not.toContain("HACK_NATIVE_HOME");
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-1272: down --recover retires only a provably unreserved retained start",
  async () => {
    // Reproduce the next.5 retained state: inspection named the absent journal
    // native_graph_receipt, so start and source were retained and ps is pending.
    const selected = await fixture({
      failBeforeReceipt: true,
      failBeforeReceiptCode: "native_graph_admission",
    });
    await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "retained"
    );
    expect(await artifacts(selected.scope)).toHaveLength(2);
    const ps = () =>
      nativeAuthoredProjectPs({
        runtime: selected.runtime,
        scope: selected.scope,
        invoke: () => {
          throw new Error("No runtime request without a Ready mapping.");
        },
      });
    expect((await ps()).status).toBe("pending");
    expect(await nativeAuthoredUnreservedStartSelected(selected.scope)).toBe(
      true
    );
    const requests: string[][] = [];
    const refusing =
      (code: string | null): typeof invokeNativeRuntime =>
      (input) => {
        requests.push([...input.args]);
        if (code === null) {
          return Promise.resolve({ receipt: {}, observations: {} });
        }
        return Promise.reject(
          new NativeRuntimeRequestError({
            message: "synthetic refusal",
            nativeCode: code,
          })
        );
      };
    const recover = (code: string | null) =>
      retireNativeAuthoredUnreservedStart({
        scope: selected.scope,
        runtime: selected.runtime,
        timeoutMs: 10_000,
        request: refusing(code),
      });
    // Damaged/foreign receipt evidence, a published owner, a stopped runtime
    // and a present journal all keep every file.
    for (const code of [
      "native_graph_receipt",
      "native_graph_foreground",
      "runtime_not_running",
      null,
    ]) {
      expect(
        await recover(code).catch((caught: unknown) => caught)
      ).toBeInstanceOf(Error);
      expect(await artifacts(selected.scope)).toHaveLength(2);
      expect((await ps()).status).toBe("pending");
    }
    expect(await recover("native_graph_unreserved")).toEqual({ run });
    expect(requests.at(-1)).toEqual([
      "graph",
      "native",
      "inspect",
      "--run-id",
      run,
      "--json",
    ]);
    expect(await artifacts(selected.scope)).toEqual([]);
    expect((await ps()).status).toBe("not_started");
    expect(await nativeAuthoredUnreservedStartSelected(selected.scope)).toBe(
      false
    );
    // Nothing remains to retire; a second recovery refuses without a request.
    const before = requests.length;
    expect(
      await recover("native_graph_unreserved").catch(
        (caught: unknown) => caught
      )
    ).toBeInstanceOf(Error);
    expect(requests).toHaveLength(before);
  },
  CASE_TIMEOUT_MS
);

test("startup diagnostics accept only closed compiler codes", () => {
  const known = new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: false,
    stage: "inputs",
    compilerCode: "E_COMPILER_RESPONSE",
  });
  expect(known.stage).toBe("inputs");
  expect(known.compilerCode).toBe("E_COMPILER_RESPONSE");
  expect(known.message).toContain("stage inputs (E_COMPILER_RESPONSE)");
  const unknown = new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: false,
    stage: "inputs",
    compilerCode: CANARY,
  });
  expect(unknown.compilerCode).toBeUndefined();
  expect(String(unknown)).not.toContain(CANARY);
  expect(JSON.stringify(unknown)).not.toContain(CANARY);
});

nativeHostTest(
  "compiler input refusal retains a closed stage/code without reserving a runtime",
  async () => {
    const selected = await fixture({ compilerFailure: true });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "inputs");
    expect(error).toHaveProperty("compilerCode", "E_COMPILER_RESPONSE");
    expect(await artifacts(selected.scope)).toEqual([]);
    expect(await Bun.file(selected.calls).exists()).toBe(false);
    expect(await Bun.file(selected.delivery).exists()).toBe(false);
  }
);

/** The stand-in runtime's requests, as `graph native plan` or `runtime up --json`. */
async function runtimeRequests(calls: string): Promise<string[]> {
  return (await Bun.file(calls).text())
    .trim()
    .split("\n")
    .map((line) => (JSON.parse(line) as string[]).slice(2, 5).join(" "));
}

nativeHostTest(
  "HACK-3007: a start boots a stopped runtime after review, then serves on it",
  async () => {
    const selected = await fixture({
      runtimeStopped: true,
      runtimeUp: "starts",
    });
    const events: string[] = [];
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      pool: {
        starting: (created) => events.push(`starting:${created}`),
        started: () => events.push("started"),
        notice: (line) => events.push(line),
      },
      onReady: () => {
        events.push("ready");
        return undefined;
      },
    });
    expect(code).toBe(0);
    expect(events).toEqual([
      "starting:false",
      NATIVE_AUTHORED_POOL_START_NOTICE,
      "started",
      "ready",
    ]);
    // The stopped runtime is started exactly as its record describes, before
    // anything of the project is reserved or served. It answered as running,
    // so the check before the startup intent does not ask again.
    expect((await runtimeRequests(selected.calls)).slice(0, 4)).toEqual([
      "graph native plan",
      "runtime status --json",
      "runtime up --json",
      "graph native serve",
    ]);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-3007: a runtime that cannot be started refuses before the startup intent, with the runtime's code",
  async () => {
    const selected = await fixture({
      runtimeStopped: true,
      runtimeUp: "refused",
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        pool: { notice: () => undefined },
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "runtime-start");
    expect(error).toHaveProperty("nativeCode", "recovery_required");
    expect(error).toHaveProperty("canceled", false);
    expect(error).toHaveProperty(
      "runtimeStart",
      expect.stringContaining(
        "The native runtime could not be started (recovery_required), so this project was not started."
      )
    );
    expect(await runtimeRequests(selected.calls)).toEqual([
      "graph native plan",
      "runtime status --json",
      "runtime up --json",
    ]);
    expect(await Bun.file(selected.delivery).exists()).toBe(false);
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
  "a runtime found stopped right before the startup intent refuses, so ps stays not_started",
  async () => {
    // The first status check could not be read, so nothing was started; the
    // check before the startup intent then reads a stopped runtime.
    const selected = await fixture({ runtimeStoppedOnRecheck: true });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "not-started"
    );
    expect(error).toHaveProperty("nativeCode", "runtime_not_running");
    expect(error).toHaveProperty("stage", "reservation");
    expect(error).toHaveProperty("runtimeStart", undefined);
    // Planning ran; the read-only status check refused before reservation, so
    // no graph was served and no environment was delivered.
    expect(await runtimeRequests(selected.calls)).toEqual([
      "graph native plan",
      "runtime status --json",
      "runtime status --json",
    ]);
    expect(await Bun.file(selected.delivery).exists()).toBe(false);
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
  "native frontend observes value-free digests of the delivered managed selection before ready",
  async () => {
    const selected = await fixture();
    const events: string[] = [];
    let fingerprint: ComposeEnvFingerprintRecord | undefined;
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      onEnvironmentSelected: (value) => {
        events.push("selected");
        fingerprint = value;
        return undefined;
      },
      onReady: () => {
        events.push("ready");
        return undefined;
      },
    });
    expect(code).toBe(0);
    expect(events).toEqual(["selected", "ready"]);
    expect(Object.keys(fingerprint?.services ?? {})).toEqual(["web"]);
    expect(JSON.stringify(fingerprint)).not.toContain(CANARY);
    expect(JSON.stringify(fingerprint)).not.toContain("TOKEN");
    expect(
      evaluateComposeServiceEnvFreshness({
        record: fingerprint,
        service: "web",
        currentEnv: { TOKEN: CANARY },
      })
    ).toBe("unchanged");
    expect(
      evaluateComposeServiceEnvFreshness({
        record: fingerprint,
        service: "web",
        currentEnv: { TOKEN: "synthetic-edited" },
      })
    ).toBe("changed");
  }
);

for (const option of [
  "planFailure",
  "foreignPlan",
  "foreignNamespace",
] as const) {
  nativeHostTest(
    `native frontend ${option} refuses before reservation or private delivery`,
    async () => {
      const selected = await fixture({ [option]: true });
      const error = await failure(
        serveNativeAuthoredProject({
          ...selected,
          run,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
        }),
        "not-started"
      );
      expect(error).toHaveProperty(
        "stage",
        option === "planFailure" ? "native-plan" : "review"
      );
      expect(await artifacts(selected.scope)).toEqual([]);
      expect(await Bun.file(selected.delivery).exists()).toBe(false);
      expect(await Bun.file(selected.calls).text()).not.toContain('"serve"');
    }
  );
}

nativeHostTest(
  "native frontend cancellation awaits owned cleanup after ready publication",
  async () => {
    const selected = await fixture();
    const signal = new AbortController();
    let ready = false;
    await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        signal: signal.signal,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onReady: () => {
          ready = true;
          signal.abort();
          return undefined;
        },
      }),
      "removed"
    );
    expect(ready).toBe(true);
    expect(await artifacts(selected.scope)).toEqual([]);
    expect(await Bun.file(join(selected.root, "owner-exited")).exists()).toBe(
      true
    );
  }
);

test("invalid or pre-canceled native frontend selection has no input or runtime effects", async () => {
  const selected = await fixture();
  const signal = AbortSignal.abort();
  await failure(
    serveNativeAuthoredProject({
      ...selected,
      run,
      signal,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
    }),
    "not-started"
  );
  await failure(
    serveNativeAuthoredProject({
      ...selected,
      run: "invalid",
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
    }),
    "not-started"
  );
  expect(await Bun.file(selected.calls).exists()).toBe(false);
  expect(await Bun.file(selected.delivery).exists()).toBe(false);
  expect(await readdir(selected.scope.projectDir)).not.toContain(".internal");
});

nativeHostTest(
  "asynchronous exit observation cannot leak diagnostics or replace confirmed cleanup",
  async () => {
    const selected = await fixture();
    const completed = Promise.withResolvers<void>();
    expect(
      await serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onExitDiagnostic: async () => {
          await Bun.sleep(10);
          completed.resolve();
          throw new Error(CANARY);
        },
      })
    ).toBe(0);
    await completed.promise;
    await Bun.sleep(0);
    expect(await artifacts(selected.scope)).toEqual([]);
  }
);

nativeHostTest(
  "authored four-phase hooks execute once around ready/Removed and ordinary down uses the live owner",
  async () => {
    const selected = await fixture({ finiteHooks: true });
    let stop: Promise<void> | undefined;
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      onReady: () => {
        stop = stopNativeAuthoredProject({
          scope: selected.scope,
          timeoutMs: STOP_TIMEOUT_MS,
        });
        return undefined;
      },
    });
    await stop;
    expect(code).toBe(0);
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).text()
    ).toBe("up-before\nup-after\ndown-before\ndown-after\n");
    expect(await loadNativeAuthoredProjectRun(selected.scope)).toBeNull();
    const calls = await Bun.file(selected.calls).text();
    expect(calls).toContain('"frontend-plan"');
    expect(calls).toContain('"frontend-serve"');
    expect(calls).not.toContain(CANARY);
    const files = await artifacts(selected.scope);
    expect(files.filter((name) => name.endsWith("-intent.json"))).toHaveLength(
      4
    );
    expect(
      files.filter((name) => name.endsWith("-complete.json"))
    ).toHaveLength(4);
    expect(files.some((name) => name.endsWith(".hooks.json"))).toBe(false);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "authored semantic drift after up.before refuses before reservation or native execution",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      semanticAfterHook: true,
    });
    await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      }),
      "not-started"
    );
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).text()
    ).toBe("up-before\n");
    expect(await loadNativeAuthoredProjectRun(selected.scope)).toBe(null);
    expect(
      await withNativeAuthoredProjectAdmission(selected.scope, (admission) =>
        admission.loadStart()
      )
    ).toBe(null);
    // `--json` is the `runtime status --json` check that runs after review
    // and before the hook (HACK-3007).
    expect(
      (await Bun.file(selected.calls).text())
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line)[4])
    ).toEqual(["frontend-plan", "--json"]);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "no-host storage generations use the live stop owner and preserve data across down/up",
  async () => {
    const selected = await fixture({ storage: true, liveStop: true });
    const data = join(selected.root, "synthetic-retained-data");
    await writeFile(data, "stand-in seed once", { mode: 0o600 });
    const identities: string[] = [];
    for (const currentRun of [run, "b".repeat(32)]) {
      let stop: Promise<void> | undefined;
      const code = await serveNativeAuthoredProject({
        ...selected,
        run: currentRun,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onReady: (mapping) => {
          const data = mapping.record.receipt.data?.data;
          if (!data || data.state.status !== "enrolled") {
            throw new Error("Expected enrolled stand-in data.");
          }
          identities.push(data.state.volume.name);
          stop = stopNativeAuthoredProject({
            scope: selected.scope,
            timeoutMs: STOP_TIMEOUT_MS,
          });
          return undefined;
        },
      });
      await stop;
      expect(code).toBe(0);
      expect(await artifacts(selected.scope)).toEqual([]);
      expect(await Bun.file(data).text()).toBe("stand-in seed once");
    }
    expect(identities[0]).toBe(identities[1]);
    expect(identities[0]).toStartWith("hkp-");
    const calls = await Bun.file(selected.calls).text();
    expect(calls).not.toContain('"frontend-serve"');
    expect(calls).not.toContain('"frontend-plan"');
    expect(
      await Bun.file(join(selected.scope.projectRoot, "hook-order")).exists()
    ).toBe(false);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-1458: a startup compiler call may outlast the compiler's 10 s default while the startup deadline remains",
  async () => {
    const selected = await fixture({ noManaged: true });
    const slow = await slowCompilerOnce({
      root: selected.root,
      operation: "compile",
    });
    slow.install();
    expect(
      await serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
      })
    ).toBe(0);
    expect(await Bun.file(slow.slept).exists()).toBe(true);
    expect(await artifacts(selected.scope)).toEqual([]);
  }
);

for (const proof of [
  "removed",
  "live",
  "foreign",
  "hard-canceled",
  "unconfirmed-group",
] as const) {
  nativeHostTest(
    `pre-Ready host retirement requires settled authenticated removal: ${proof}`,
    async () => {
      const selected = await fixture({
        finiteHooks: true,
        hostProcesses: true,
        removedBeforeReady: true,
        releaseHostAfterTest: true,
        cleanup: proof === "live" ? "live" : "removed",
        foreignRemovalReview: proof === "foreign",
      });
      const signal = new AbortController();
      const force = new AbortController();
      let ready = false;
      const acquired = executionInputs.acquireNativeExecutionInputs;
      const teardownSignals: AbortSignal[] = [];
      const acquireSpy = spyOn(
        executionInputs,
        "acquireNativeExecutionInputs"
      ).mockImplementation((opts) => {
        if (signal.signal.aborted && opts.signal) {
          teardownSignals.push(opts.signal);
        }
        return acquired(opts);
      });
      const originalKill = process.kill.bind(process);
      let group: number | undefined;
      let killSpy: ReturnType<typeof spyOn<typeof process, "kill">> | undefined;
      try {
        const error = await failure(
          serveNativeAuthoredProject({
            ...selected,
            run,
            signal: signal.signal,
            forceSignal: force.signal,
            startupTimeoutMs: STARTUP_TIMEOUT_MS,
            onReady: () => {
              ready = true;
              return undefined;
            },
            onExitDiagnostic: () => {
              signal.abort();
              if (proof === "unconfirmed-group") {
                killSpy = spyOn(process, "kill").mockImplementation(
                  (pid, signal) => {
                    // Refuse only the consumer's first settlement probe. A later
                    // real ESRCH must not replace its missing onSettled event.
                    if (pid < 0 && signal === 0 && group === undefined) {
                      group = pid;
                      throw Object.assign(
                        new Error("synthetic group uncertainty"),
                        { code: "EPERM" }
                      );
                    }
                    return originalKill(pid, signal);
                  }
                );
              }
              if (proof === "hard-canceled") {
                force.abort();
              }
            },
          }),
          proof === "removed" ? "removed" : "retained"
        );
        expect(error).toHaveProperty("canceled", true);
        expect(ready).toBe(false);
        // Retention alone is weak evidence: stale canceled startup inputs also
        // retain everything. Each case must reach the fresh teardown admission.
        expect(teardownSignals.length).toBe(
          proof === "unconfirmed-group" ? 0 : 1
        );
        if (proof !== "unconfirmed-group") {
          expect(teardownSignals[0]?.aborted).toBe(proof === "hard-canceled");
          expect(teardownSignals[0]).not.toBe(signal.signal);
        }
        expect(
          await Bun.file(
            join(selected.scope.projectRoot, "process-order")
          ).text()
        ).toBe(proof === "removed" ? "started\nstopped\n" : "started\n");
        const files = await artifacts(selected.scope);
        expect(files.some((name) => name.endsWith(".start.json"))).toBe(
          proof !== "removed"
        );
        expect(
          files.some((name) => name.endsWith(".host-process-owner.json"))
        ).toBe(proof !== "removed");
      } finally {
        acquireSpy.mockRestore();
        if (killSpy) {
          confirmTestGroupAbsent(group, originalKill);
          killSpy.mockRestore();
        }
        // Only this test's cooperating stand-in observes this marker. It does not
        // turn an unproved production cleanup into an accepted stop.
        await Bun.write(
          join(selected.scope.projectRoot, "release-host-test"),
          "release"
        );
      }
    }
  );
}

// HACK-1458 item 4: a failed case must not leave the stand-in groups running.
// Bun runs this body outside `cases.test`, because the guarded case fails here.
bunTest.skipIf(process.platform !== "darwin" && process.platform !== "linux")(
  "HACK-1458: a failed case ends the stand-in mux groups it left running",
  async () => {
    let group: number | undefined;
    let root: string | undefined;
    try {
      await expect(
        cases.run(async () => {
          const selected = await fixture({ hostProcesses: true });
          root = selected.root;
          const mux = join(selected.root, "bin", "tmux");
          for (const args of [
            ["new-session", "-s", "failed-case", "-c", selected.root],
            ["new-window", "-n", "held", "-c", selected.root, "sleep 300"],
          ]) {
            const child = Bun.spawn([mux, ...args], {
              env: process.env,
              stdout: "ignore",
              stderr: "ignore",
            });
            expect(await child.exited).toBe(0);
          }
          const state = JSON.parse(
            await readFile(join(selected.root, "mux.json"), "utf8")
          ) as {
            readonly windows: { readonly held: { readonly pid: number } };
          };
          group = state.windows.held.pid;
          process.kill(-group, 0);
          throw new Error("deliberate case failure");
        }, CASE_TIMEOUT_MS)
      ).rejects.toThrow("deliberate case failure");
      if (group === undefined) {
        throw new Error("the stand-in window was never recorded");
      }
      expect(await groupEnded(group)).toBe(true);
    } finally {
      await cases.drain();
      if (root !== undefined) {
        await rm(root, { recursive: true, force: true });
      }
    }
  },
  CASE_TIMEOUT_MS + SETTLEMENT_BUDGET_MS + NATIVE_FIXTURE_BUN_MARGIN_MS
);

// HACK-2715 review round 2 (seen on a real VM at 3c88966f, rows 1 and 3): once a
// ready run's pool boot ended, its graph owner exits with no cleanup effect. If
// the frontend owner then returned normally, it released its admission lock and
// left ready, start and live-stop records that the dead-owner recovery cannot
// select (it needs the interrupted lock of a dead owner), so `hack down`, `up -d`
// and `exec` all refused. It now ends as a crash would: every record, the
// settlement proof and the admission lock are still in place when it exits.
nativeHostTest(
  "HACK-2715 review round 2: a ready live-stop owner whose pool boot ended exits as a crash would, keeping its records and admission lock",
  async () => {
    const selected = await fixture({
      liveStop: true,
      poolEndsAfterReady: true,
    });
    const runs = join(
      selected.scope.projectDir,
      ".internal",
      "native-authored-runs"
    );
    const ended = new Error("ended as a crash would");
    let kept: string[] | undefined;
    const result = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      onReady: () => {
        void writeFile(join(selected.root, "pool-ended"), "ended", {
          mode: 0o600,
        });
        return undefined;
      },
      exitOnPoolEnd: async () => {
        kept = (await readdir(runs)).sort();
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
      ".live-stop.json",
      ".live-stop.json.settled",
    ]) {
      expect(names.some((name) => name.endsWith(suffix))).toBe(true);
    }
    expect(names).toContain(`${run}.source.json`);
    // The ready record itself (`<key>.json`) is kept too.
    expect(
      names.filter(
        (name) =>
          name.endsWith(".json") &&
          !name.endsWith(".start.json") &&
          !name.endsWith(".live-stop.json") &&
          !name.endsWith(".source.json")
      )
    ).toHaveLength(1);
  },
  CASE_TIMEOUT_MS
);

// HACK-2908 (seen on a real VM at 528d0d0649): the graph owner of a ready run
// was killed while its frontend lived. The frontend sends no cleanup; it used
// to return, which released its admission lock and left ready, start and
// live-stop records with the run still up, so `hack down` and `hack up` both
// refused until the pool was forced down. It now ends as a crash would, as for
// an ended pool boot, so the dead-owner recovery can select the run.
nativeHostTest(
  "HACK-2908: a ready live-stop owner whose graph owner was killed exits as a crash would, keeping its records and admission lock",
  async () => {
    const selected = await fixture({
      liveStop: true,
      ownerKilledAfterReady: true,
    });
    const runs = join(
      selected.scope.projectDir,
      ".internal",
      "native-authored-runs"
    );
    const ended = new Error("ended as a crash would");
    let kept: string[] | undefined;
    const result = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      onReady: () => {
        void writeFile(join(selected.root, "owner-killed"), "killed", {
          mode: 0o600,
        });
        return undefined;
      },
      exitOnOwnerLost: async () => {
        kept = (await readdir(runs)).sort();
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
      ".live-stop.json",
    ]) {
      expect(names.some((name) => name.endsWith(suffix))).toBe(true);
    }
    expect(names).toContain(`${run}.source.json`);
  },
  CASE_TIMEOUT_MS
);

// HACK-2715 review round 4 (High): a project with lifecycle hooks takes the hook
// path once its pool boot ended. That path's `confirmRemoved` cannot succeed on
// an ended pool, and unwinding released the admission lock, the same root cause
// as the no-host regression. It now ends as a crash would too, keeping the hook
// owner journal, the ready and start records and the admission lock for the
// dead-owner recovery, with no down hook run on the ended pool.
nativeHostTest(
  "HACK-2715 review round 4: a hook project's owner whose pool boot ended exits as a crash would, keeping its hook journal and admission lock",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      poolEndsAfterReady: true,
    });
    const runs = join(
      selected.scope.projectDir,
      ".internal",
      "native-authored-runs"
    );
    const ended = new Error("ended as a crash would");
    let kept: string[] | undefined;
    let hookOrder: string | undefined;
    const result = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      onReady: () => {
        void writeFile(join(selected.root, "pool-ended"), "ended", {
          mode: 0o600,
        });
        return undefined;
      },
      exitOnPoolEnd: async () => {
        kept = (await readdir(runs)).sort();
        hookOrder = await readFile(
          join(selected.scope.projectRoot, "hook-order"),
          "utf8"
        ).catch(() => "");
        throw ended;
      },
    }).catch((error: unknown) => error);
    expect(result).toBeInstanceOf(NativeAuthoredProjectStartError);
    expect(kept).toBeDefined();
    const names = kept ?? [];
    for (const suffix of [".admission.lock", ".start.json", ".hooks.json"]) {
      expect(names.some((name) => name.endsWith(suffix))).toBe(true);
    }
    // No down hook ran against the ended pool.
    expect(hookOrder ?? "").not.toContain("down-");
  },
  CASE_TIMEOUT_MS
);

// HACK-2715 review round 5: a graph group member still present when the hook
// owner ends (or a reused group) makes `graphSettled` refuse. That refusal must
// not unwind and release the admission lock: the owner still ends as a crash
// would, and the recovery's own check of the graph group refuses until the
// group is gone, before it retires anything.
nativeHostTest(
  "HACK-2715 review round 5: an unsettled graph group still ends the pool-ended hook owner as a crash would, and its recovery waits for the group",
  async () => {
    const selected = await fixture({
      finiteHooks: true,
      poolEndsAfterReady: true,
      poolEndLeavesGroupMember: true,
    });
    const runs = join(
      selected.scope.projectDir,
      ".internal",
      "native-authored-runs"
    );
    const { holdDirectory } = await import(
      "../src/lib/native-compose-private-state.ts"
    );
    const { retireNativeAuthoredRecoveredHooks } = await import(
      "../src/backends/native-authored-hook-journal.ts"
    );
    const { createHash } = await import("node:crypto");
    const memberPid = async () =>
      Number(await readFile(join(selected.root, "group-member.pid"), "utf8"));
    const ended = new Error("ended as a crash would");
    let kept: string[] | undefined;
    let refusedWhileMember = false;
    let clearedAfterMember = false;
    try {
      const result = await serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        onReady: () => {
          void writeFile(join(selected.root, "pool-ended"), "ended", {
            mode: 0o600,
          });
          return undefined;
        },
        exitOnPoolEnd: async () => {
          kept = (await readdir(runs)).sort();
          const root = await holdDirectory(runs, true);
          const store = {
            root,
            held: [root],
            key: createHash("sha256")
              .update(JSON.stringify(selected.scope.branch))
              .digest("hex"),
            projectRoot: selected.scope.projectRoot,
            branch: selected.scope.branch,
            check: async () => undefined,
          };
          try {
            refusedWhileMember = await retireNativeAuthoredRecoveredHooks(
              store,
              run,
              true
            ).then(
              () => false,
              () => true
            );
            process.kill(await memberPid(), "SIGKILL");
            const deadline = performance.now() + 5000;
            while (performance.now() < deadline) {
              try {
                process.kill(await memberPid(), 0);
                await Bun.sleep(20);
              } catch {
                break;
              }
            }
            clearedAfterMember = await retireNativeAuthoredRecoveredHooks(
              store,
              run,
              true
            ).then(
              () => true,
              () => false
            );
          } finally {
            await root.file.close();
          }
          throw ended;
        },
      }).catch((error: unknown) => error);
      expect(result).toBeInstanceOf(NativeAuthoredProjectStartError);
    } finally {
      await memberPid()
        .then((pid) => process.kill(pid, "SIGKILL"))
        .catch(() => undefined);
    }
    expect(kept).toBeDefined();
    const names = kept ?? [];
    for (const suffix of [".admission.lock", ".start.json", ".hooks.json"]) {
      expect(names.some((name) => name.endsWith(suffix))).toBe(true);
    }
    expect(refusedWhileMember).toBe(true);
    expect(clearedAfterMember).toBe(true);
  },
  CASE_TIMEOUT_MS
);

/** HACK-3008: the `image_pins` of each planning and serving source the stand-in read. */
async function imageSources(path: string): Promise<unknown[]> {
  return (await readFile(path, "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as unknown);
}

nativeHostTest(
  "HACK-3008: a start resolves a tag to a content ID before the plan, and the review binds it",
  async () => {
    const selected = await fixture({
      image: "busybox:1.37.0",
      runtimeStopped: true,
      runtimeUp: "starts",
    });
    const events: string[] = [];
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      pool: {
        starting: (created) => events.push(`starting:${created}`),
        started: () => events.push("started"),
        notice: (line) => events.push(line),
      },
      images: {
        starting: () => events.push("images"),
        resolved: () => events.push("resolved"),
        notice: (line) => events.push(line),
        env: {},
      },
      onReady: () => {
        events.push("ready");
        return undefined;
      },
    });
    expect(code).toBe(0);
    // The start output shows which content ID the tag resolved to.
    expect(events).toEqual([
      "starting:false",
      NATIVE_AUTHORED_POOL_START_NOTICE,
      "started",
      "images",
      "Resolving 1 image reference.",
      `Image busybox:1.37.0: ready, resolved to sha256:${"3".repeat(64)}`,
      "resolved",
      "ready",
    ]);
    // The form check needs no VM; the VM holds the images, so it is started
    // before the pull, and the pull comes before the plan. The VM answered as
    // running, so nothing asks for its state again.
    expect((await runtimeRequests(selected.calls)).slice(0, 6)).toEqual([
      "runtime admit-image --reference",
      "runtime status --json",
      "runtime up --json",
      "runtime ensure-image --reference",
      "graph native plan",
      "graph native serve",
    ]);
    // The plan and the served graph read the same pins, and the stand-in's
    // review carries their hash: a start whose own hash differed would have
    // refused that review.
    const pins = { "busybox:1.37.0": `sha256:${"3".repeat(64)}` };
    expect(await imageSources(selected.imageSources)).toEqual([
      { action: "plan", image_pins: pins },
      { action: "serve", image_pins: pins },
    ]);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-3032: a start says when the runtime downloads an image, before the line that it is ready",
  async () => {
    const selected = await fixture({
      image: "busybox:1.37.0",
      imagePull: "downloads",
      runtimeStopped: true,
      runtimeUp: "starts",
    });
    const lines: string[] = [];
    const code = await serveNativeAuthoredProject({
      ...selected,
      run,
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      pool: { notice: () => undefined },
      images: { notice: (line) => lines.push(line), env: {} },
      onReady: () => undefined,
    });
    expect(code).toBe(0);
    expect(lines).toEqual([
      "Resolving 1 image reference.",
      "Image busybox:1.37.0: not in the native VM; pulling it.",
      `Image busybox:1.37.0: ready, resolved to sha256:${"3".repeat(64)}`,
    ]);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-3008: an image its registry does not have ends the start before the plan, by name, with nothing reserved",
  async () => {
    const selected = await fixture({
      image: "busybox:9.99",
      imagePull: "not-found",
      runtimeStopped: true,
      runtimeUp: "starts",
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        pool: { notice: () => undefined },
        images: { notice: () => undefined, env: {} },
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "images");
    expect(error).toHaveProperty("nativeCode", "registry_image_not_found");
    expect(error).toHaveProperty("canceled", false);
    expect(error).toHaveProperty("imageUnsupported", false);
    expect(error).toHaveProperty(
      "imageReport",
      "Service web: image busybox:9.99 was not found in its registry; check the name and the tag (registry_image_not_found).\nNo service of this project was started and nothing is retained."
    );
    expect(error).toHaveProperty("imageRefusals", [
      {
        workloads: ["web"],
        reference: "busybox:9.99",
        code: "registry_image_not_found",
        reason: "was not found in its registry; check the name and the tag",
      },
    ]);
    expect(await runtimeRequests(selected.calls)).toEqual([
      "runtime admit-image --reference",
      "runtime status --json",
      "runtime up --json",
      "runtime ensure-image --reference",
    ]);
    expect(await Bun.file(selected.delivery).exists()).toBe(false);
    expect(await artifacts(selected.scope)).toEqual([]);
    const status = await nativeAuthoredProjectPs({
      runtime: selected.runtime,
      scope: selected.scope,
      invoke: () => {
        throw new Error("No runtime request for an absent attempt.");
      },
    });
    expect(status.status).toBe("not_started");
  },
  CASE_TIMEOUT_MS
);

// HACK-3046: Ctrl-C reaches the frontend and the runtime request it waits for
// together. The stand-in request ends itself by the signal and the frontend
// receives none, so its own signal is never aborted: the order in which the
// start used to report a failed startup instead of the cancel.
for (const stopSignal of ["SIGINT", "SIGTERM"] as const) {
  nativeHostTest(
    `HACK-3046: an image download ended by ${stopSignal} before the frontend saw the signal is a canceled start with nothing reserved`,
    async () => {
      const selected = await fixture({
        image: "busybox:1.37.0",
        runtimeStopped: true,
        runtimeUp: "starts",
        requestEndedBySignal: { request: "ensure-image", signal: stopSignal },
      });
      const controller = new AbortController();
      const error = await failure(
        serveNativeAuthoredProject({
          ...selected,
          run,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
          signal: controller.signal,
          pool: { notice: () => undefined },
          images: { notice: () => undefined, env: {} },
        }),
        "not-started"
      );
      expect(controller.signal.aborted).toBe(false);
      expect(error).toMatchObject({ stage: "images", canceled: true });
      expect(await runtimeRequests(selected.calls)).toEqual([
        "runtime admit-image --reference",
        "runtime status --json",
        "runtime up --json",
        "runtime ensure-image --reference",
      ]);
      expect(await Bun.file(selected.delivery).exists()).toBe(false);
      expect(await artifacts(selected.scope)).toEqual([]);
    },
    CASE_TIMEOUT_MS
  );

  nativeHostTest(
    `HACK-3046: a start of the native VM ended by ${stopSignal} before the frontend saw the signal is a canceled start with nothing reserved`,
    async () => {
      const selected = await fixture({
        runtimeStopped: true,
        requestEndedBySignal: { request: "up", signal: stopSignal },
      });
      const controller = new AbortController();
      const error = await failure(
        serveNativeAuthoredProject({
          ...selected,
          run,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
          signal: controller.signal,
          pool: { notice: () => undefined },
        }),
        "not-started"
      );
      expect(controller.signal.aborted).toBe(false);
      expect(error).toMatchObject({ stage: "runtime-start", canceled: true });
      expect(await runtimeRequests(selected.calls)).toEqual([
        "graph native plan",
        "runtime status --json",
        "runtime up --json",
      ]);
      expect(await Bun.file(selected.delivery).exists()).toBe(false);
      expect(await artifacts(selected.scope)).toEqual([]);
    },
    CASE_TIMEOUT_MS
  );
}

nativeHostTest(
  "HACK-3008: a reference form the runtime refuses ends the start before the VM is started",
  async () => {
    const selected = await fixture({
      image: "Refused/Name:1",
      runtimeStopped: true,
      runtimeUp: "starts",
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        pool: { notice: () => undefined },
        images: { notice: () => undefined, env: {} },
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "images");
    expect(error).toHaveProperty("nativeCode", "native_image_reference");
    expect(error).toHaveProperty("imageUnsupported", true);
    expect(error).toHaveProperty(
      "imageReport",
      expect.stringContaining(
        "Service web: image Refused/Name:1 is not an image reference the native engine can pull;"
      )
    );
    // Only the form check ran: no VM start, no pull, no plan.
    expect(await runtimeRequests(selected.calls)).toEqual([
      "runtime admit-image --reference",
    ]);
    expect(await artifacts(selected.scope)).toEqual([]);
  },
  CASE_TIMEOUT_MS
);

nativeHostTest(
  "HACK-3008: a reference this frontend refuses makes no runtime request at all",
  async () => {
    const selected = await fixture({
      image: "busybox:1.37.0!",
      runtimeStopped: true,
      runtimeUp: "starts",
    });
    const error = await failure(
      serveNativeAuthoredProject({
        ...selected,
        run,
        startupTimeoutMs: STARTUP_TIMEOUT_MS,
        pool: { notice: () => undefined },
        images: { notice: () => undefined, env: {} },
      }),
      "not-started"
    );
    expect(error).toHaveProperty("stage", "images");
    expect(error).toHaveProperty("nativeCode", "native_image_reference");
    expect(error).toHaveProperty("imageUnsupported", true);
    expect(await Bun.file(selected.calls).exists()).toBe(false);
    expect(await artifacts(selected.scope)).toEqual([]);
  },
  CASE_TIMEOUT_MS
);
