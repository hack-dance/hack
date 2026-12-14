import { afterEach, expect, test } from "bun:test";
import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { serveNativeProjectGraph } from "../src/backends/native-project-process.ts";
import {
  NATIVE_EXIT_DRAIN_BOUND_MS,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { expectClosedRefusal } from "./helpers/closed-refusal.ts";

const roots: string[] = [];
const run = "a".repeat(32);
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((path) => rm(path, { recursive: true, force: true }))
  );
});
const quote = (value: string) => `'${value.replaceAll("'", "'\\''")}'`;
test.each([
  false,
  true,
])("early publisher notices are ignored and later notices forwarded, including split frames (%s)", async (split) => {
  const event = `${JSON.stringify({ kind: "graph_publisher_exit", run, port: 18_080 })}\n`;
  const opts = await fixture(`
    process.stdout.write(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"}) + "\\n" + ${JSON.stringify(event)} + JSON.stringify({kind:"graph_foreground_ready",run:"${run}"}) + "\\n" + ${JSON.stringify(split ? event.slice(0, 12) : event)});
    await Bun.sleep(30);
    ${split ? `process.stdout.write(${JSON.stringify(event.slice(12))});` : ""}
    await Bun.sleep(50);
  `);
  let ready = false;
  const notices: string[] = [];
  expect(
    await serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        ready = true;
      },
      onPublicationNotice: (message) => {
        expect(ready).toBe(true);
        notices.push(message);
      },
    })
  ).toBe(0);
  expect(notices).toEqual([expect.stringContaining("127.0.0.1:18080 is down")]);
  expect(notices[0]).toContain("Run hack down");
});
test.each([
  false,
  true,
])("a pre-ready publisher notice preserves startup cleanup and diagnostics (%s)", async (earlyNotice) => {
  const logs = [
    { service: "web", stdout: "", stderr: "startup failed", truncated: false },
  ];
  const reply = JSON.stringify({
    code: "graph_route_publisher",
    startup_logs: { version: 1, services: logs },
  });
  const opts = await fixture(`
    process.on("SIGTERM", async () => {
      await Bun.write("terminated", "SIGTERM");
      process.exit(91);
    });
    ${earlyNotice ? `console.log(JSON.stringify({kind:"graph_publisher_exit",run:"${run}",port:18080}));` : ""}
    await Bun.sleep(150);
    console.error(${JSON.stringify(reply)});
    process.exit(2);
  `);
  const received: unknown[] = [];
  const notices: string[] = [];
  const diagnostics: unknown[] = [];
  await expect(
    serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        throw new Error("must not become ready");
      },
      onStartupLogs: (tails) => {
        received.push(tails);
      },
      onPublicationNotice: (notice) => {
        notices.push(notice);
      },
      onExitDiagnostic: (diagnostic) => {
        diagnostics.push(diagnostic);
      },
    })
  ).rejects.toThrow("graph_route_publisher");
  expect(received).toEqual([logs]);
  expect(notices).toEqual([]);
  expect(diagnostics).toEqual([
    { exitCode: 2, nativeCode: "graph_route_publisher" },
  ]);
  expect(await Bun.file(join(opts.projectRoot, "terminated")).exists()).toBe(
    false
  );
});

// HACK-3012: the start reports the cause its graph owner named, so the exit
// diagnostic carries the runtime's sentence and service, checked as always:
// a sentence only when the runtime marked it fixed, a service only when it
// is a service name.
test.each([
  [
    {
      message:
        "The image of this service is not loaded in the native VM; nothing of the service was created.",
      message_fixed: true,
      service: "web",
    },
    {
      nativeMessage:
        "The image of this service is not loaded in the native VM; nothing of the service was created.",
      nativeService: "web",
    },
  ],
  [
    { message: "synthetic-private-value", service: "web" },
    { nativeService: "web" },
  ],
  [
    {
      message: "A fixed sentence.",
      message_fixed: true,
      service: "synthetic private value",
    },
    { nativeMessage: "A fixed sentence." },
  ],
  [{}, {}],
] as const)("HACK-3012: the exit diagnostic carries the owner's fixed sentence and its service (%#)", async (detail, expected) => {
  const reply = JSON.stringify({ code: "graph_image_not_loaded", ...detail });
  const opts = await fixture(`
    console.error(${JSON.stringify(reply)});
    process.exit(2);
  `);
  const diagnostics: unknown[] = [];
  await expect(
    serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        throw new Error("must not become ready");
      },
      onExitDiagnostic: (diagnostic) => {
        diagnostics.push(diagnostic);
      },
    })
  ).rejects.toThrow("graph_image_not_loaded");
  expect(diagnostics).toEqual([
    { exitCode: 2, nativeCode: "graph_image_not_loaded", ...expected },
  ]);
  expect(Bun.inspect(diagnostics)).not.toContain("synthetic");
});

test.each([
  false,
  true,
])("the owner reports started in both modes; up returns there unless --wait (wait %s)", async (wait) => {
  const started = JSON.stringify({
    kind: "graph_foreground_started",
    phase: "started-observed",
    run,
  });
  const ready = JSON.stringify({ kind: "graph_foreground_ready", run });
  const opts = await fixture(`
    await Bun.write("argv", JSON.stringify(process.argv.slice(2)));
    console.log(${JSON.stringify(started)});
    await Bun.sleep(40);
    console.log(${JSON.stringify(ready)});
    await Bun.sleep(40);
  `);
  const events: string[] = [];
  expect(
    await serveNativeProjectGraph({
      ...opts,
      returnAtStarted: !wait,
      onStarted: async () => {
        events.push("started");
      },
      onReady: async () => {
        events.push("onReady");
      },
      onAllReady: () => {
        events.push("all-ready");
      },
    })
  ).toBe(0);
  // Without --wait the chain runs at started and the ready line comes after;
  // with --wait the mapping step runs at started and the chain at ready.
  expect(events).toEqual(
    wait ? ["started", "onReady"] : ["onReady", "all-ready"]
  );
  const argv: string[] = JSON.parse(
    await Bun.file(join(opts.projectRoot, "argv")).text()
  );
  expect(argv).toContain("--report-started");
  // Only a start that returns at started records a later failure as after up.
  expect(argv.includes("--returned-at-started")).toBe(!wait);
});

test.each([
  false,
  true,
])("each service ready after started gets its own line, never under --wait (wait %s)", async (wait) => {
  const line = (value: object) => JSON.stringify(value);
  const opts = await fixture(`
    console.log(${JSON.stringify(line({ kind: "graph_foreground_started", phase: "started-observed", run }))});
    console.log(${JSON.stringify(line({ kind: "graph_foreground_service_ready", run, service: "slow" }))});
    // A line for another run is ignored after started (under --wait, before
    // ready, any foreign line is refused as the ready identity, as before).
    ${wait ? "" : `console.log(${JSON.stringify(line({ kind: "graph_foreground_service_ready", run: "b".repeat(32), service: "other" }))});`}
    await Bun.sleep(20);
    console.log(${JSON.stringify(line({ kind: "graph_foreground_ready", run }))});
    // After ready (a redelivery restore), a service line is not shown again.
    console.log(${JSON.stringify(line({ kind: "graph_foreground_service_ready", run, service: "slow" }))});
    await Bun.sleep(40);
  `);
  const events: string[] = [];
  expect(
    await serveNativeProjectGraph({
      ...opts,
      returnAtStarted: !wait,
      onStarted: async () => {
        events.push("started");
      },
      onReady: async () => {
        events.push("onReady");
      },
      onAllReady: () => {
        events.push("all-ready");
      },
      onServiceReady: (service) => {
        events.push(`ready:${service}`);
      },
    })
  ).toBe(0);
  // Under --wait the service line before ready is swallowed: output as before.
  expect(events).toEqual(
    wait ? ["started", "onReady"] : ["onReady", "ready:slow", "all-ready"]
  );
});

test("under --wait a ready frame without a started frame (or with another phase) is refused", async () => {
  for (const before of [
    "",
    `console.log(JSON.stringify({kind:"graph_foreground_started",phase:"preparing",run:"${run}"}));`,
  ]) {
    const opts = await fixture(`
      ${before}
      console.log(JSON.stringify({run:"${run}",kind:"graph_foreground_ready"}));
      await Bun.sleep(30);
    `);
    await expect(
      serveNativeProjectGraph({
        ...opts,
        returnAtStarted: false,
        onReady: async () => {
          throw new Error("must not accept ready");
        },
      })
    ).rejects.toThrow(
      "Native graph readiness identity is invalid or canceled."
    );
  }
});
test("after a started return, a later failure still reports its startup log tails", async () => {
  const logs = [
    { service: "slow", stdout: "", stderr: "never healthy", truncated: false },
  ];
  const reply = JSON.stringify({
    code: "graph_timeout",
    startup_logs: { version: 1, services: logs },
  });
  const opts = await fixture(`
    console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"}));
    await Bun.sleep(50);
    console.error(${JSON.stringify(reply)});
    process.exit(2);
  `);
  const received: unknown[] = [];
  const code = await serveNativeProjectGraph({
    ...opts,
    returnAtStarted: true,
    onReady: async () => undefined,
    onStartupLogs: (tails) => {
      received.push(tails);
    },
  }).catch(() => -1);
  expect(code).not.toBe(0);
  expect(received).toEqual([logs]);
});

async function fixture(program: string) {
  const root = await mkdtemp(join(tmpdir(), "native-process-"));
  roots.push(root);
  const script = join(root, "fake.ts"),
    binary = join(root, "fake-native");
  await writeFile(script, program);
  await writeFile(
    binary,
    `#!/bin/sh\nexec ${quote(process.execPath)} ${quote(script)} "$@"\n`
  );
  await chmod(binary, 0o700);
  return {
    runtime: { binary, home: root },
    projectRoot: root,
    run,
    args: ["--project", root],
    startupTimeoutMs: 2000,
  };
}
test("foreground owner receives private stdin, reports readiness once and returns completion", async () => {
  const opts = await fixture(`
    const input = JSON.parse(await Bun.stdin.text());
    if (input.value !== "synthetic-private-input" || process.argv.some(a => a.includes("synthetic-private-input"))) process.exit(19);
    console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"}));
    await Bun.sleep(30);
    console.log(JSON.stringify({phase:"cleaned"}));
  `);
  let ready = 0;
  const code = await serveNativeProjectGraph({
    ...opts,
    privateInput: new TextEncoder().encode(
      JSON.stringify({ value: "synthetic-private-input" })
    ),
    onReady: async () => {
      ready++;
    },
  });
  expect(code).toBe(0);
  expect(ready).toBe(1);
});
test("wrong readiness identity never publishes a mapping and stops the owned child", async () => {
  const opts = await fixture(
    `console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${"b".repeat(32)}"})); await Bun.sleep(10000);`
  );
  let ready = false;
  await expectClosedRefusal(
    serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        ready = true;
      },
    }),
    "identity"
  );
  expect(ready).toBe(false);
});
test("startup timeout and pre-cancellation do not become readiness", async () => {
  const opts = await fixture("await Bun.sleep(10000)");
  let ready = false;
  const interruptions: unknown[] = [];
  await expectClosedRefusal(
    serveNativeProjectGraph({
      ...opts,
      startupTimeoutMs: 30,
      onExitDiagnostic: (source) => {
        interruptions.push(source.startupInterrupt);
      },
      onReady: async () => {
        ready = true;
      },
    }),
    "interrupted"
  );
  expect(interruptions).toEqual(["deadline"]);
  const controller = new AbortController();
  controller.abort();
  await expectClosedRefusal(
    serveNativeProjectGraph({
      ...opts,
      signal: controller.signal,
      onReady: async () => {
        ready = true;
      },
    }),
    "canceled"
  );
  expect(ready).toBe(false);
});
test("HACK-3547: a caller stopping a live graph is distinct from its own startup timer", async () => {
  const opts = await fixture("await Bun.sleep(10000)");
  const controller = new AbortController();
  const interruptions: unknown[] = [];
  await expectClosedRefusal(
    serveNativeProjectGraph({
      ...opts,
      signal: controller.signal,
      startupTimeoutMs: 10,
      onGroup: async () => {
        controller.abort();
        // Keep settlement open past the timer. The prior stop must still win.
        await Bun.sleep(30);
      },
      onExitDiagnostic: (source) => {
        interruptions.push(source.startupInterrupt);
      },
      onReady: async () => {
        throw new Error("Unexpected ready publication");
      },
    }),
    "interrupted"
  );
  expect(interruptions).toEqual(["signal"]);
});

test("failed owner preserves nonzero completion and callback failure terminates ownership", async () => {
  const opts = await fixture(
    `console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"})); await Bun.sleep(20); process.exit(23);`
  );
  expect(
    await serveNativeProjectGraph({ ...opts, onReady: async () => {} })
  ).toBe(23);
  const waiting = await fixture(
    `console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"})); await Bun.sleep(10000);`
  );
  await expect(
    serveNativeProjectGraph({
      ...waiting,
      onReady: async () => {
        throw new Error("mapping refused");
      },
    })
  ).rejects.toThrow("mapping refused");
});

test("structured startup failure exposes its code without stderr values", async () => {
  const opts = await fixture(
    'console.error(JSON.stringify({code:"graph_budget",message:"synthetic-private-detail"}));process.exit(2);'
  );
  let failure = "";
  try {
    await serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        throw new Error("must not become ready");
      },
    });
  } catch (error) {
    failure = String(error);
  }
  expect(failure).toContain("graph_budget");
  expect(failure).not.toContain("synthetic-private-detail");
});

test("an application failure during dependency startup names its service", async () => {
  // The runtime's reply when an initializer exits non-zero while host
  // dependency relays are attached: a formatted (non-fixed) message and the
  // validated service.
  const reply = JSON.stringify({
    code: "graph_startup_application_failed",
    message:
      "Owned graph service deps exited with code 3; no further services will start.",
    service: "deps",
  });
  const opts = await fixture(
    `console.error(${JSON.stringify(reply)}); process.exit(2);`
  );
  let failure = "";
  try {
    await serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        throw new Error("must not become ready");
      },
    });
  } catch (error) {
    failure = String(error);
  }
  expect(failure).toContain("(graph_startup_application_failed)");
  expect(failure).toContain("Service: deps.");
  expect(failure).not.toContain("validation failed");
});

test("a startup failure passes failed services' bounded output only to its callback", async () => {
  const reply = JSON.stringify({
    code: "graph_startup_application_failed",
    message: "synthetic-private-detail",
    startup_logs: {
      version: 1,
      services: [
        {
          service: "web",
          stdout: "",
          stderr: "boot failed: synthetic-secret\u001b[31m",
          truncated: false,
        },
      ],
    },
  });
  const opts = await fixture(
    `console.error(${JSON.stringify(reply)}); process.exit(2);`
  );
  const received: unknown[] = [];
  let failure = "";
  try {
    await serveNativeProjectGraph({
      ...opts,
      onStartupLogs: (logs) => {
        received.push(logs);
      },
      onReady: async () => {
        throw new Error("must not become ready");
      },
    });
  } catch (error) {
    failure = String(error);
  }
  expect(received).toEqual([
    [
      {
        service: "web",
        stdout: "",
        stderr: "boot failed: synthetic-secret\u001b[31m",
        truncated: false,
      },
    ],
  ]);
  // The thrown message keeps its closed form; display is the caller's job.
  expect(failure).toContain("graph_startup_application_failed");
  expect(failure).not.toContain("synthetic");
  expect(failure).not.toContain("boot failed");

  const malformed = await fixture(
    `console.error(${JSON.stringify(
      JSON.stringify({
        code: "graph_budget",
        startup_logs: { version: 1, services: [{ service: "web" }] },
      })
    )}); process.exit(2);`
  );
  const ignored: unknown[] = [];
  await expect(
    serveNativeProjectGraph({
      ...malformed,
      onStartupLogs: (logs) => {
        ignored.push(logs);
      },
      onReady: async () => {},
    })
  ).rejects.toThrow("graph_budget");
  expect(ignored).toEqual([]);
});

test("cancellation preserves the owner's graceful cleanup beyond five seconds", async () => {
  const opts = await fixture(`
    process.on("SIGTERM", async () => {
      await Bun.sleep(6000);
      await Bun.write(${JSON.stringify("PLACEHOLDER")}, "cleaned");
      process.exit(0);
    });
    console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"}));
    await Bun.sleep(30000);
  `);
  const marker = join(opts.projectRoot, "cleanup-complete");
  const file = join(opts.projectRoot, "fake.ts");
  await Bun.write(
    file,
    (await Bun.file(file).text()).replace("PLACEHOLDER", marker)
  );
  const controller = new AbortController();
  await expectClosedRefusal(
    serveNativeProjectGraph({
      ...opts,
      signal: controller.signal,
      onReady: async () => {
        setTimeout(() => controller.abort(), 20);
      },
    }),
    "interrupted"
  );
  expect(await Bun.file(marker).text()).toBe("cleaned");
}, 15_000);

test("early receiver rejection drains its safe code despite a broken private-input pipe", async () => {
  const opts = await fixture(`
    import { appendFileSync, closeSync } from "node:fs";
    appendFileSync("attempts", "attempt\\n");
    closeSync(0);
    await Bun.sleep(20);
    console.error(JSON.stringify({code:"graph_budget",message:"synthetic-private-detail"}));
    process.exit(2);
  `);
  let failure = "";
  let ready = 0;
  try {
    await serveNativeProjectGraph({
      ...opts,
      privateInput: new TextEncoder().encode(
        "synthetic-private-payload".repeat(10_000)
      ),
      onReady: async () => {
        ready++;
      },
    });
  } catch (error) {
    failure = String(error);
  }
  expect(failure).toContain("graph_budget");
  expect(failure).not.toContain("synthetic-private");
  expect(ready).toBe(0);
  expect(await Bun.file(join(opts.projectRoot, "attempts")).text()).toBe(
    "attempt\n"
  );
});

test("readiness rejection retains identity while observing safe native cleanup code", async () => {
  const opts = await fixture(`
    process.on("SIGTERM", () => {
      console.error(JSON.stringify({code:"graph_owner_recovery",message:"synthetic-private-cleanup"}));
      process.exit(2);
    });
    console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"}));
    await Bun.sleep(10000);
  `);
  const failure = new Error("synthetic TLS failure");
  let diagnostic: unknown;
  await expect(
    serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        throw failure;
      },
      onExitDiagnostic: (value) => {
        diagnostic = value;
        throw new Error("observer failure");
      },
    })
  ).rejects.toBe(failure);
  expect(diagnostic).toEqual({
    exitCode: 2,
    nativeCode: "graph_owner_recovery",
  });
  expect(Bun.inspect(diagnostic)).not.toContain("synthetic-private-cleanup");
});

/** Slack for host load between the stand-in's recorded exit and settlement. */
const DRAIN_SETTLE_MARGIN_MS = 5000;
/**
 * How much earlier than its delay a timer may appear to fire when measured
 * with whole-millisecond wall clocks in two processes.
 */
const TIMER_CLOCK_TOLERANCE_MS = 50;
/**
 * Fixed delay before the descendant writes the closed code, measured from the
 * test observing the stand-in reaped: well above the former 250 ms window.
 */
const LATE_CODE_DELAY_MS = 1000;
/**
 * Injected drain bound for the late-writer case: wide enough that host load
 * cannot push the delayed write past it, so the case proves that EOF, not a
 * fixed window, ends the drain. The held-descendant cases keep the production
 * bound and prove that it still ends a drain EOF cannot.
 */
const LATE_WRITER_DRAIN_BOUND_MS = 25_000;
/**
 * Gap between creating the stand-in's pid file and writing its digits. It
 * makes the empty-file window that a loaded host opens by chance happen on
 * every run, so a reader that only waits for existence fails every time.
 */
const TORN_HANDSHAKE_GAP_MS = 50;
/** Budget for a handshake file (a pid) to appear on a loaded host. */
const HANDSHAKE_BUDGET_MS = 20_000;
/** The stand-in's startup deadline; exit, not readiness, ends these cases. */
const STARTUP_TIMEOUT_MS = 60_000;
/** A held descendant always retires by itself, even if this test process dies. */
const DESCENDANT_CAP_MS = 60_000;
const SETTLEMENT_WAIT_MS = DESCENDANT_CAP_MS + 5000;
const CASE_TIMEOUT_MS = SETTLEMENT_WAIT_MS + STARTUP_TIMEOUT_MS;

async function waitForFile(path: string, budgetMs: number): Promise<boolean> {
  const deadline = performance.now() + budgetMs;
  while (!(await Bun.file(path).exists())) {
    if (performance.now() >= deadline) {
      return false;
    }
    await Bun.sleep(10);
  }
  return true;
}

/**
 * Wait until a fixture's pid handshake holds a complete pid. A fixture's
 * writeFileSync creates the file before it writes the digits, so a read that
 * only waited for existence can see "": Number("") is 0, and kill(0, 0)
 * always succeeds, so the absence wait would never end. Returns undefined
 * when no complete pid appears within the budget.
 */
async function waitForPid(
  path: string,
  budgetMs: number
): Promise<number | undefined> {
  const deadline = performance.now() + budgetMs;
  for (;;) {
    const file = Bun.file(path);
    if (await file.exists()) {
      const pid = Number(await file.text());
      if (Number.isSafeInteger(pid) && pid > 1) {
        return pid;
      }
    }
    if (performance.now() >= deadline) {
      return undefined;
    }
    await Bun.sleep(10);
  }
}

function processPresent(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    if (
      error !== null &&
      typeof error === "object" &&
      "code" in error &&
      error.code === "ESRCH"
    ) {
      return false;
    }
    throw error;
  }
}

/**
 * Run `body`, then release the stand-in's descendant through `release` and
 * confirm it finished. An unconfirmed descendant retains the fixture root.
 */
async function settleDescendant(opts: {
  readonly root: string;
  readonly release: string;
  readonly finished: string;
  readonly body: () => Promise<void>;
}): Promise<void> {
  let failed: unknown;
  try {
    await opts.body();
  } catch (error: unknown) {
    failed = error;
  } finally {
    await Bun.write(join(opts.root, opts.release), "release");
  }
  const completed = await waitForFile(
    join(opts.root, opts.finished),
    SETTLEMENT_WAIT_MS
  );
  if (!completed) {
    roots.splice(roots.indexOf(opts.root), 1);
    throw new AggregateError(
      failed === undefined ? [] : [failed],
      `Owned descendant completion is unconfirmed; fixture retained at ${opts.root}.`
    );
  }
  if (failed !== undefined) {
    throw failed;
  }
}

// Keeps the stand-in's stdout and stderr open until the test releases it.
const HOLDING_KEEPER = `import {existsSync, writeFileSync} from "node:fs";
writeFileSync("keeper-pid", String(process.pid));
const end = Date.now() + ${DESCENDANT_CAP_MS};
while (!existsSync("release") && Date.now() < end) await Bun.sleep(20);
writeFileSync("keeper-finished", "finished");`;

test.each([
  ["ready", 0],
  ["early failure", 2],
] as const)(
  "%s exit settles within the named drain bound while a descendant holds stdout and stderr",
  async (mode, exitCode) => {
    const ready = mode === "ready";
    const nativeCode = ready ? "graph_owner_recovery" : "graph_budget";
    const opts = await fixture(`
    import { spawn } from "node:child_process";
    import { existsSync, writeFileSync } from "node:fs";
    spawn(process.execPath, ["--eval", ${JSON.stringify(HOLDING_KEEPER)}], {
      detached: true, stdio: ["ignore", 1, 2],
    }).unref();
    const deadline = Date.now() + ${HANDSHAKE_BUDGET_MS};
    while (!existsSync("keeper-pid") && Date.now() < deadline) await Bun.sleep(10);
    if (!existsSync("keeper-pid")) process.exit(3);
    ${ready ? `console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"}));` : ""}
    console.error(JSON.stringify({code:"${nativeCode}",message:"synthetic-private-detail"}));
    writeFileSync("exited-at", String(Date.now()));
    process.exit(${exitCode});
  `);
    const root = opts.projectRoot;
    await settleDescendant({
      root,
      release: "release",
      finished: "keeper-finished",
      body: async () => {
        let diagnostic: unknown;
        let readyCount = 0;
        let result: number | undefined;
        let caught: unknown;
        try {
          result = await serveNativeProjectGraph({
            ...opts,
            startupTimeoutMs: STARTUP_TIMEOUT_MS,
            onReady: async () => {
              readyCount++;
            },
            onExitDiagnostic: (value) => {
              diagnostic = value;
            },
          });
        } catch (error: unknown) {
          caught = error;
        }
        const settledAt = Date.now();
        const exitedAt = Number(await Bun.file(join(root, "exited-at")).text());
        const keeper = await waitForPid(
          join(root, "keeper-pid"),
          HANDSHAKE_BUDGET_MS
        );
        expect(keeper).toBeDefined();
        // The bound, not the descendant's EOF, ended the drain: it is still holding.
        expect(processPresent(keeper ?? 0)).toBe(true);
        expect(await Bun.file(join(root, "keeper-finished")).exists()).toBe(
          false
        );
        expect(settledAt - exitedAt).toBeLessThan(
          NATIVE_EXIT_DRAIN_BOUND_MS + DRAIN_SETTLE_MARGIN_MS
        );
        // No seam is passed, so the production bound is the one in effect:
        // the drain kept reading the held pipes for all of it (HACK-1425).
        expect(settledAt - exitedAt).toBeGreaterThanOrEqual(
          NATIVE_EXIT_DRAIN_BOUND_MS - TIMER_CLOCK_TOLERANCE_MS
        );
        if (ready) {
          expect(caught).toBeUndefined();
          expect(result).toBe(0);
          expect(readyCount).toBe(1);
        } else {
          expect(readyCount).toBe(0);
          const refusal = await expectClosedRefusal(
            Promise.reject(caught),
            nativeCode
          );
          expect(refusal.message).not.toContain("synthetic-private-detail");
        }
        expect(diagnostic).toEqual({ exitCode, nativeCode });
        expect(Bun.inspect(diagnostic)).not.toContain(
          "synthetic-private-detail"
        );
      },
    });
  },
  CASE_TIMEOUT_MS
);

// Writes the closed code on the stand-in's inherited stderr only after the
// test has observed the stand-in reaped, i.e. after its exit was reported.
const LATE_CODE_WRITER = `import {existsSync, writeFileSync} from "node:fs";
writeFileSync("writer-pid", String(process.pid));
const end = Date.now() + ${DESCENDANT_CAP_MS};
while (!existsSync("exit-observed") && Date.now() < end) await Bun.sleep(10);
if (existsSync("exit-observed")) {
  await Bun.sleep(${LATE_CODE_DELAY_MS});
  process.stderr.write(JSON.stringify({code:"graph_budget",message:"synthetic-private-detail"}));
}
writeFileSync("writer-finished", "finished");`;

test(
  "closed code written after the reported exit is kept regardless of a late reader",
  async () => {
    expect(LATE_CODE_DELAY_MS).toBeLessThan(LATE_WRITER_DRAIN_BOUND_MS);
    const opts = await fixture(`
    import { spawn } from "node:child_process";
    import { existsSync, writeFileSync } from "node:fs";
    spawn(process.execPath, ["--eval", ${JSON.stringify(LATE_CODE_WRITER)}], {
      detached: true, stdio: ["ignore", "ignore", 2],
    }).unref();
    const deadline = Date.now() + ${HANDSHAKE_BUDGET_MS};
    while (!existsSync("writer-pid") && Date.now() < deadline) await Bun.sleep(10);
    // Publish the pid in two steps, as a torn handshake: the reader must wait
    // for a complete pid, not just for the file to exist.
    writeFileSync("child-pid", "");
    await Bun.sleep(${TORN_HANDSHAKE_GAP_MS});
    writeFileSync("child-pid", String(process.pid));
    process.exit(existsSync("writer-pid") ? 2 : 3);
  `);
    const root = opts.projectRoot;
    await settleDescendant({
      root,
      release: "exit-observed",
      finished: "writer-finished",
      body: async () => {
        let diagnostic: unknown;
        let readyCount = 0;
        const outcome = serveNativeProjectGraph({
          ...opts,
          startupTimeoutMs: STARTUP_TIMEOUT_MS,
          exitDrainBoundMs: LATE_WRITER_DRAIN_BOUND_MS,
          onReady: async () => {
            readyCount++;
          },
          onExitDiagnostic: (value) => {
            diagnostic = value;
          },
        });
        void outcome.catch(() => undefined);
        const child = await waitForPid(
          join(root, "child-pid"),
          HANDSHAKE_BUDGET_MS * 2
        );
        if (child === undefined) {
          throw new Error("Stand-in pid handshake did not complete.");
        }
        // Absence means the CLI reaped the stand-in: its exit has been reported.
        const deadline = performance.now() + HANDSHAKE_BUDGET_MS;
        while (processPresent(child) && performance.now() < deadline) {
          await Bun.sleep(10);
        }
        expect(processPresent(child)).toBe(false);
        await Bun.write(join(root, "exit-observed"), "observed");
        const refusal = await expectClosedRefusal(outcome, "graph_budget");
        expect(refusal.message).not.toContain("synthetic-private-detail");
        expect(readyCount).toBe(0);
        expect(diagnostic).toEqual({ exitCode: 2, nativeCode: "graph_budget" });
      },
    });
  },
  CASE_TIMEOUT_MS
);

test("a stop request after readiness runs beforeStop before the detached owner is asked to stop", async () => {
  const opts = await fixture(`
    process.on("SIGTERM", async () => {
      const seen = await Bun.file(${JSON.stringify("BEFORE")}).exists();
      await Bun.write(${JSON.stringify("MARKER")}, seen ? "before-seen" : "before-missing");
      process.exit(0);
    });
    console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"}));
    await Bun.sleep(30000);
  `);
  const before = join(opts.projectRoot, "before-ran");
  const marker = join(opts.projectRoot, "owner-stopped");
  const file = join(opts.projectRoot, "fake.ts");
  await Bun.write(
    file,
    (await Bun.file(file).text())
      .replace("BEFORE", before)
      .replace("MARKER", marker)
  );
  const controller = new AbortController();
  const force = new AbortController();
  const code = await serveNativeProjectGraph({
    ...opts,
    signal: controller.signal,
    forceSignal: force.signal,
    requireGroupSettlement: false,
    beforeStop: async () => {
      await Bun.write(before, "ran");
      return true;
    },
    onReady: async () => {
      setTimeout(() => controller.abort(), 20);
    },
  });
  expect(code).toBe(0);
  expect(await Bun.file(marker).text()).toBe("before-seen");
}, 15_000);

test("a second stop request during beforeStop forces the owner to stop", async () => {
  const opts = await fixture(`
    process.on("SIGTERM", () => process.exit(0));
    console.log(JSON.stringify({kind:"graph_foreground_started",phase:"started-observed",run:"${run}"})); console.log(JSON.stringify({kind:"graph_foreground_ready",run:"${run}"}));
    await Bun.sleep(30000);
  `);
  const controller = new AbortController();
  const force = new AbortController();
  let canceled = false;
  await expectClosedRefusal(
    serveNativeProjectGraph({
      ...opts,
      signal: controller.signal,
      forceSignal: force.signal,
      requireGroupSettlement: false,
      beforeStop: async () => {
        setTimeout(() => force.abort(), 20);
        await new Promise<void>((resolve) =>
          force.signal.addEventListener("abort", () => resolve(), {
            once: true,
          })
        );
        canceled = true;
        return true;
      },
      onReady: async () => {
        setTimeout(() => controller.abort(), 20);
      },
    }),
    "interrupted"
  );
  expect(canceled).toBe(true);
}, 15_000);

test("HACK-1939: a startup failure reports every named process refusal to the exit diagnostic", async () => {
  const reply = JSON.stringify({
    code: "environment_user",
    message: "synthetic-private-detail",
    process_refusals: {
      version: 1,
      refusals: [
        { service: "db", field: "user" },
        { service: "web", field: "healthcheck" },
      ],
    },
  });
  const opts = await fixture(
    `console.error(${JSON.stringify(reply)}); process.exit(2);`
  );
  const diagnostics: unknown[] = [];
  const failure = await serveNativeProjectGraph({
    ...opts,
    onExitDiagnostic: (diagnostic) => {
      diagnostics.push(diagnostic);
    },
    onReady: async () => {
      throw new Error("must not become ready");
    },
  }).catch((error: unknown) => String(error));
  expect(failure).toContain("environment_user");
  expect(failure).not.toContain("synthetic-private-detail");
  expect(diagnostics).toEqual([
    {
      exitCode: 2,
      nativeCode: "environment_user",
      processRefusals: [
        { service: "db", field: "user" },
        { service: "web", field: "healthcheck" },
      ],
    },
  ]);
});

test("a malformed process refusal list is dropped whole", async () => {
  for (const process_refusals of [
    { version: 2, refusals: [{ service: "db", field: "user" }] },
    { version: 1, refusals: [{ service: "db", field: "argv" }] },
    { version: 1, refusals: [{ service: "../db", field: "user" }] },
    { version: 1, refusals: [] },
    { version: 1, refusals: [{ service: "db", field: "user", value: "x" }] },
  ]) {
    const reply = JSON.stringify({
      code: "environment_user",
      process_refusals,
    });
    const opts = await fixture(
      `console.error(${JSON.stringify(reply)}); process.exit(2);`
    );
    const diagnostics: Record<string, unknown>[] = [];
    await serveNativeProjectGraph({
      ...opts,
      onExitDiagnostic: (diagnostic) => {
        diagnostics.push(diagnostic);
      },
      onReady: async () => {},
    }).catch(() => undefined);
    expect(diagnostics[0]?.processRefusals).toBeUndefined();
    expect(diagnostics[0]?.nativeCode).toBe("environment_user");
  }
});

test("startup failure retains only the runtime's validated fixed detail for detached reporting", async () => {
  for (const fixed of [true, false]) {
    const reply = JSON.stringify({
      code: "graph_port_publication",
      message_fixed: fixed,
      message: fixed
        ? "Native publishes only TCP ports; keep UDP publication on the Compose backend."
        : "synthetic-private-detail",
      service: "web",
    });
    const opts = await fixture(
      `console.error(${JSON.stringify(reply)}); process.exit(2);`
    );
    const failure = await serveNativeProjectGraph({
      ...opts,
      onReady: async () => {
        throw new Error("must not become ready");
      },
    }).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(NativeRuntimeRequestError);
    if (!(failure instanceof NativeRuntimeRequestError)) {
      throw new Error("Missing structured failure");
    }
    expect(failure.nativeCode).toBe("graph_port_publication");
    expect(failure.nativeService).toBe("web");
    expect(failure.nativeMessage).toBe(
      fixed
        ? "Native publishes only TCP ports; keep UDP publication on the Compose backend."
        : undefined
    );
    expect(String(failure)).not.toContain("synthetic-private-detail");
  }
});
