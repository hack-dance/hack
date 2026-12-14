import { afterEach, test as bunTest, expect, spyOn } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  closeNativeServicePool,
  hasInitializedNativePool,
  invokeNativeRuntime,
  isNativeRuntimeNotRunning,
  NATIVE_BUILD_RETENTION_TIMEOUT_MS,
  NATIVE_EXIT_DRAIN_BOUND_MS,
  NativeRuntimeRequestError,
  nativeCodesReportRuntimeNotRunning,
  nativeFailureDetail,
  nativeFailureMessage,
  resolveNativeRuntimeSelection,
  takeLeaseWaitLines,
} from "../src/backends/native-runtime-client.ts";
import { ClosedCliError, HackCliError } from "../src/lib/cli-result.ts";
import { nativePoolStopCommand } from "../src/lib/doctor-native-pool.ts";
import {
  expectClosedRefusal,
  expectCodedRefusal,
} from "./helpers/closed-refusal.ts";
import { waitForFileContent } from "./helpers/wait-for-file-content.ts";

const roots: string[] = [];
afterEach(async () => {
  closeNativeServicePool();
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true }))
  );
});

/**
 * Request deadline for cases that are not about the deadline itself. Spawning
 * the stand-in runtime (and its descendants) on a loaded host can take seconds.
 */
const REQUEST_TIMEOUT_MS = 30_000;
/** Budget for a fixture handshake file to appear. */
const HANDSHAKE_BUDGET_MS = 30_000;
/**
 * A keeper its case never releases still exits after this cap. That bounds the
 * orphan rather than preventing it: the cap outlasts the case's Bun timeout.
 */
const KEEPER_RELEASE_CAP_MS = 120_000;
/** Bun timeout for every case here: most spawn the stand-in runtime. */
const CASE_TIMEOUT_MS = 2 * HANDSHAKE_BUDGET_MS;
/**
 * Slack for host load between the stand-in's recorded exit (or the caller's
 * abort) and the request settling. Added to the named drain bound, the sum
 * stays far below the request timeout, so an unbounded drain still fails.
 */
const DRAIN_SETTLE_MARGIN_MS = 5000;
/**
 * Fixed delay before a descendant writes the closed code on the stand-in's
 * inherited stderr, measured from the test observing the stand-in reaped. It
 * is well above the former 250 ms window, which dropped such a code.
 */
const LATE_CODE_DELAY_MS = 1000;
/**
 * Injected drain bound for the late-writer cases: wide enough that host load
 * cannot push the delayed write past it, so those cases prove that EOF, not a
 * fixed window, ends the drain. The held-descendant cases keep the production
 * bound and prove that it still ends a drain EOF cannot.
 */
const LATE_WRITER_DRAIN_BOUND_MS = 25_000;
/**
 * The production exit drain bound's documented floor (the doc comment on
 * NATIVE_EXIT_DRAIN_BOUND_MS). Every other case reads the constant itself, so
 * without this pin a smaller production bound would pass them all (HACK-1425).
 */
const DOCUMENTED_EXIT_DRAIN_BOUND_MS = 5000;
/**
 * How much earlier than its delay a timer may appear to fire when measured
 * with whole-millisecond wall clocks in two processes.
 */
const TIMER_CLOCK_TOLERANCE_MS = 50;
/**
 * Gap between creating a stand-in's pid file and writing its digits. It makes
 * the empty-file window that a loaded host opens by chance happen on every
 * run, so a reader that only waits for existence fails every time.
 */
const TORN_HANDSHAKE_GAP_MS = 50;

/** Every case gets a named budget; none relies on Bun's 5 s default. */
function test(
  name: string,
  body: Parameters<typeof bunTest>[1],
  timeoutMs = CASE_TIMEOUT_MS
): void {
  bunTest(name, body, timeoutMs);
}

/**
 * Wait until a fixture's completion file holds exactly `expected`. Every
 * handshake here is read through waitForFileContent; no case waits for
 * existence and then reads.
 */
async function waitForFileText(
  path: string,
  expected: string,
  budgetMs = HANDSHAKE_BUDGET_MS
): Promise<void> {
  await waitForFileContent({
    path,
    budgetMs,
    what: "completion text",
    complete: (text) => (text === expected ? true : undefined),
  });
}

/**
 * Wait until a fixture's pid handshake holds a complete pid. Read early, the
 * file can hold "": Number("") is 0, and kill(0, 0) always succeeds, so an
 * absence wait on it would never end.
 */
async function waitForPid(
  path: string,
  budgetMs = HANDSHAKE_BUDGET_MS
): Promise<number> {
  return await waitForFileContent({
    path,
    budgetMs,
    what: "pid handshake",
    complete: (text) => {
      const pid = Number(text);
      return Number.isSafeInteger(pid) && pid > 1 ? pid : undefined;
    },
  });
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

async function fixture() {
  const home = await mkdtemp(join(tmpdir(), "hack-native-client-"));
  roots.push(home);
  const binary = join(home, "native");
  await Bun.write(
    binary,
    `#!${process.execPath}
if (process.argv.includes("image-wait-fixture")) {
  process.stderr.write("hack.image-wa");
  await Bun.sleep(10);
  process.stderr.write("it:begin\\nhack.image-wait:end\\n");
  console.error(JSON.stringify({code:"image_tag_download_busy"}));
  process.exit(2);
}
if (process.argv.includes("lease-wait-fixture")) {
  if (process.env.HACK_INTERNAL_REPORT_LEASE_WAIT !== "1") {
    console.error(JSON.stringify({code:"lease_wait_unrequested"}));
    process.exit(2);
  }
  process.stderr.write("hack.lease-wa");
  await Bun.sleep(10);
  process.stderr.write("it:begin project-stop\\nhack.lease-wait:end\\n");
  console.error(JSON.stringify({code:"provider_busy",message:"Provider lease acquisition refused; recorded holder: project stop; no operation was admitted.",message_fixed:true}));
  process.exit(2);
}
if (process.argv.includes("lease-image-fixture")) {
  process.stderr.write("hack.lease-wait:begin start\\nhack.image-wait:begin\\nhack.lease-wait:end\\nhack.image-wait:end\\n");
  console.error(JSON.stringify({code:"provider_busy"}));
  process.exit(2);
}
if (process.argv.includes("hang")) await Bun.sleep(60_000);
if (process.argv.includes("configuration-batch")) { console.error(JSON.stringify({code:"invalid_dependency_cache",message:"synthetic-secret-diagnostic",configuration_refusals:Array.from({length:128},(_,i)=>({text_fixed:true,service:"s"+i,field:"labels.hack.dependencies.lockfiles",message:"The file list is invalid.",fix:"Use relative paths without variables."})),startup_logs:[{service:"web",lines:["synthetic-secret-diagnostic"]}]})); process.exit(2); }
if (process.argv.includes("b".repeat(32)) && process.argv.includes("control")) {
  console.error(JSON.stringify({code:"native_graph_foreground",cause_code:"process_identity_unavailable"}));
  process.exit(2);
}
if (process.argv.includes("old-provider")) { console.error(JSON.stringify({code:"provider_pin_changed",message:"synthetic-secret-diagnostic"})); process.exit(2); }
if (process.argv.includes("provider-line")) { console.error(JSON.stringify({code:"provider_command_failed",message:"Provider command exited exit status: 1; no automatic retry. synthetic-secret-diagnostic",provider_line:"Error: machine not found"})); process.exit(2); }
if (process.argv.includes("provider-line-stalled")) { console.error(JSON.stringify({code:"provider_boot_stalled",message:"The provider ended the start: the VM made no boot progress within the provider's limit.",message_fixed:true,provider_line:"Error: agent did not become ready within 30 seconds: no boot progress for 30 seconds"})); process.exit(2); }
if (process.argv.includes("provider-line-long-fixed")) { console.error(JSON.stringify({code:"provider_boot_stalled",message:"F".repeat(330),message_fixed:true,provider_line:"L".repeat(200)})); process.exit(2); }
if (process.argv.includes("provider-line-full-fixed")) { console.error(JSON.stringify({code:"provider_boot_stalled",message:"F".repeat(380),message_fixed:true,provider_line:"Error: something"})); process.exit(2); }
if (process.argv.includes("provider-line-home")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:"open " + process.env.HOME + "/native/x.sock and " + (process.env.TMPDIR ?? "/nonexistent-tmp").replace(/\\/+$/, "") + "/y: denied"})); process.exit(2); }
if (process.argv.includes("provider-line-other-code")) { console.error(JSON.stringify({code:"graph_image",message:"Pinned image architecture or implicit volumes are incompatible.",message_fixed:true,provider_line:"Authorization: Bearer synthetic-token-value"})); process.exit(2); }
if (process.argv.includes("provider-line-hostile")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:"pull https://user:hunter2@registry.example/v2 Authorization: Bearer synthetic-token-value TOKEN=abcdefghijklmnopqrstuvwxyz vm cf86560b70f1f4c9abcd port=8080"})); process.exit(2); }
if (process.argv.includes("provider-line-trailing")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:"Error: failed" + (process.argv.includes("lf") ? "\\n" : process.argv.includes("cr") ? "\\r" : "\\r\\n")})); process.exit(2); }
if (process.argv.includes("provider-line-short-values")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:"start failed PASSWORD=hunter2 --password=hunter2 TOKEN=ab12cd34ef https://user:hun=ter2@registry.example/v2?scope=pull port=8080 debug=true left= pin=12345678901"})); process.exit(2); }
if (process.argv.includes("provider-line-urls")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:"mirrors https://u:alpha@a.example,https://v:br@vo@b.example/x failed https://b.example/user@host https://u:p@c.example?token=alpha@bravo 1://u:p@d.example#x@y"})); process.exit(2); }
if (process.argv.includes("provider-line-spaced")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:'Authorization: Bearer  synthetic-token-value then "https://user:hunter2@registry.example/v2" done'})); process.exit(2); }
if (process.argv.includes("provider-line-expanding")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:Array(18).fill("http://a@b").join(" ")})); process.exit(2); }
if (process.argv.includes("provider-line-unsafe")) { console.error(JSON.stringify({code:"provider_command_failed",message:"x",provider_line:process.argv.includes("unsafe-newline") ? "two\\nlines" : process.argv.includes("unsafe-escape") ? "esc\\u001b[0m" : process.argv.includes("unsafe-long") ? "x".repeat(201) : process.argv.includes("unsafe-unicode") ? "caf\\u00e9" : process.argv.includes("unsafe-empty") ? "" : 7})); process.exit(2); }
if (process.argv.includes("admission-refusal")) { console.error(JSON.stringify({code:"admission_rejected",message:"synthetic-secret-diagnostic",admission:JSON.parse(process.argv[process.argv.indexOf("admission-refusal") + 1])})); process.exit(2); }
if (process.argv.includes("fixed-message")) { console.error(JSON.stringify({code:"graph_image",message:"Pinned image architecture or implicit volumes are incompatible.",message_fixed:true,service:"web"})); process.exit(2); }
if (process.argv.includes("bridge-socket-failure")) { console.error(JSON.stringify({code:"bridge_socket_timeout",message:"Native bridge sockets did not become private and owned before the startup deadline. Run the same selected executor with the identical --candidate-root argument used for the failed start, followed by runtime recover --json before retrying.",message_fixed:true})); process.exit(2); }
if (process.argv.includes("route-probe-failure")) { console.error(JSON.stringify({code:"graph_service_failed",message:"synthetic-private-response",service:"web",route_probe:{version:1,port:3000}})); process.exit(2); }
if (process.argv.includes("unsafe-fixed")) { console.error(JSON.stringify({code:"graph_image",message:"synthetic-secret-diagnostic\\nsecond line",message_fixed:true,service:"../synthetic-secret-diagnostic"})); process.exit(2); }
if (process.argv.includes("plan-change")) { console.error(JSON.stringify({code:"graph_plan_reconcile",message:"synthetic-secret-diagnostic",plan_change:{version:1,service:"deps",field:"dependency_cache_volume"}})); process.exit(23); }
if (process.argv.includes("plan-change-unsafe")) { console.error(JSON.stringify({code:"graph_hostname_change",message:"synthetic-secret-diagnostic",plan_change:{version:1,service:"synthetic secret diagnostic",field:"hostnames"}})); process.exit(23); }
if (process.argv.includes("structured")) { console.error(JSON.stringify({code:"source_conflict",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("foreground-stopped")) { console.error(JSON.stringify({code:"native_graph_foreground",cause_code:"runtime_not_running",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("foreground-other")) { console.error(JSON.stringify({code:"native_graph_foreground",cause_code:"engine_protocol",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("foreground-run-lease")) { console.error(JSON.stringify({code:"native_graph_foreground",cause_code:"graph_authored_run_lease_busy",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("foreground-run-mounts")) { console.error(JSON.stringify({code:"native_graph_foreground",cause_code:"graph_authored_run_mounts_unsupported",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("foreground-not-started")) { console.error(JSON.stringify({code:"native_graph_foreground",cause_code:"graph_authored_command_not_started",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("foreground-exec-lease")) { console.error(JSON.stringify({code:"native_graph_foreground",cause_code:"graph_authored_exec_lease_busy",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("one-off-fail")) { console.error(JSON.stringify({code:"graph_one_off_failed",cause_code:"graph_one_off_cancelled",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("one-off-unsafe")) { console.error(JSON.stringify({code:"graph_one_off_failed",cause_code:"synthetic-secret-diagnostic",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("owner-fail")) { const {appendFileSync}=await import("node:fs"); appendFileSync("attempts","attempt"); console.error(JSON.stringify({code:"graph_owner_recovery",cause_code:"graph_relay_identity",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("owner-unsafe")) { console.error(JSON.stringify({code:"graph_owner_recovery",cause_code:"synthetic-secret-diagnostic",message:"synthetic-secret-diagnostic"})); process.exit(23); }
if (process.argv.includes("fail")) { console.error("synthetic-secret-diagnostic"); process.exit(23); }
if (process.argv.includes("garbage")) { process.stdout.write("not-json"); process.exit(0); }
if (process.argv.includes("hot-reload-probe")) { const {appendFileSync}=await import("node:fs"); appendFileSync("hot-reload-spawns","s"); console.log(JSON.stringify({ hotReload: process.env.HACK_NATIVE_HOT_RELOAD ?? null })); process.exit(0); }
if (process.argv.includes("admission-reuse-probe")) { const {appendFileSync}=await import("node:fs"); appendFileSync("admission-reuse-spawns","s"); console.log(JSON.stringify({ admissionReuse: process.env.HACK_NATIVE_ADMISSION_REUSE_SECONDS ?? null, hotReload: process.env.HACK_NATIVE_HOT_RELOAD ?? null })); process.exit(0); }
if (process.argv.includes("vmm-backend-probe")) { const {appendFileSync}=await import("node:fs"); appendFileSync("vmm-backend-spawns","s"); console.log(JSON.stringify({ vmm: process.env.HACK_NATIVE_VMM ?? null, vmmBinary: process.env.HACK_VMM_BINARY ?? null, vmmLibkrun: process.env.HACK_VMM_LIBKRUN ?? null })); process.exit(0); }
if (process.argv.includes("overflow")) { process.stdout.write("x".repeat(17 * 1024 * 1024)); }
else {
 const input = await Bun.stdin.text();
 console.log(JSON.stringify({ args:process.argv.slice(2), inputBytes:Buffer.byteLength(input), inherited:process.env.HACK_RUNTIME_CLIENT_CANARY ?? null }));
}
`
  );
  await chmod(binary, 0o700);
  return { home, binary };
}

for (const stopSignal of ["SIGINT", "SIGTERM"] as const) {
  test(`request preserves child termination by ${stopSignal} without a frontend abort`, async () => {
    const home = await mkdtemp(join(tmpdir(), "hack-native-signal-"));
    roots.push(home);
    const binary = join(home, "native");
    await Bun.write(binary, `#!/bin/sh\nkill -${stopSignal.slice(3)} $$\n`);
    await chmod(binary, 0o700);
    const error = await expectClosedRefusal(
      invokeNativeRuntime({ runtime: { binary, home }, args: [], cwd: home }),
      "Native runtime request was interrupted"
    );
    expect(error).toBeInstanceOf(NativeRuntimeRequestError);
    expect(error).toHaveProperty("stopSignal", stopSignal);
  });
}

test("native selection is explicit and requires an isolated absolute home", () => {
  expect(resolveNativeRuntimeSelection({})).toBeNull();
  expect(() =>
    resolveNativeRuntimeSelection({ HACK_RUNTIME_BACKEND: "native" })
  ).toThrow();
  expect(() =>
    resolveNativeRuntimeSelection({
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_BINARY: "hack-native",
      HACK_NATIVE_HOME: "/tmp/home",
    })
  ).toThrow();
  // The refusal is closed: the CLI prints this one line without a stack.
  let refusal: unknown;
  try {
    resolveNativeRuntimeSelection({ HACK_RUNTIME_BACKEND: "native" });
  } catch (error: unknown) {
    refusal = error;
  }
  if (process.platform === "darwin" && process.arch === "arm64") {
    expect(refusal).toBeInstanceOf(ClosedCliError);
    expect(String(refusal)).toContain(
      "standard Apple Silicon macOS Hack install"
    );
  } else {
    expect(refusal).toBeInstanceOf(HackCliError);
    expect(refusal).toMatchObject({ code: "E_UNSUPPORTED_PLATFORM" });
  }
  expect(
    resolveNativeRuntimeSelection({
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_BINARY: "/tmp/hack-native",
      HACK_NATIVE_HOME: "/tmp/home",
    })
  ).toEqual({ binary: "/tmp/hack-native", home: "/tmp/home" });
});

test("bounded native status draining cannot select another action or legacy command", async () => {
  const runtime = {
    home: "/absent-native-status-home",
    binary: "/absent-native-status-binary",
  };
  for (const args of [
    [
      "graph",
      "native",
      "control",
      "--run-id",
      "a".repeat(32),
      "--action",
      "cleanup",
      "--json",
    ],
    [
      "graph",
      "control",
      "--run-id",
      "a".repeat(32),
      "--action",
      "status",
      "--json",
    ],
    [
      "graph",
      "native",
      "control",
      "--run-id",
      "../foreign",
      "--action",
      "status",
      "--json",
    ],
  ]) {
    await expect(
      invokeNativeRuntime({
        runtime,
        cwd: runtime.home,
        args,
        boundNativeStatusDrain: true,
      })
    ).rejects.toThrow("budget");
  }
});

test("native authored read draining admits only exact public plan and inspect requests", async () => {
  const runtime = await fixture();
  for (const args of [
    [
      "graph",
      "native",
      "plan",
      "--source-file",
      join(runtime.home, "source.json"),
      "--json",
    ],
    ["graph", "native", "inspect", "--run-id", "a".repeat(32), "--json"],
  ]) {
    expect(
      await invokeNativeRuntime({
        runtime,
        cwd: runtime.home,
        args,
        boundNativeAuthoredReadDrain: true,
      })
    ).toMatchObject({ args: ["--candidate-root", runtime.home, ...args] });
  }
  const absent = {
    home: "/absent-native-read-home",
    binary: "/absent-native-read-binary",
  };
  for (const args of [
    ["graph", "native", "plan", "--source-file", "relative", "--json"],
    ["graph", "native", "inspect", "--run-id", "../foreign", "--json"],
    ["graph", "native", "cleanup", "--run-id", "a".repeat(32), "--json"],
    ["graph", "inspect", "--run-id", "a".repeat(32), "--json"],
    [
      "graph",
      "native",
      "inspect",
      "--run-id",
      "a".repeat(32),
      "--json",
      "--json",
    ],
  ]) {
    await expect(
      invokeNativeRuntime({
        runtime: absent,
        cwd: absent.home,
        args,
        boundNativeAuthoredReadDrain: true,
      })
    ).rejects.toThrow("budget");
  }
  await expect(
    invokeNativeRuntime({
      runtime: absent,
      cwd: absent.home,
      args: [
        "graph",
        "native",
        "inspect",
        "--run-id",
        "a".repeat(32),
        "--json",
      ],
      privateInput: new Uint8Array([1]),
      boundNativeAuthoredReadDrain: true,
    })
  ).rejects.toThrow("budget");
});

test("native recovery draining requires exact independent selectors and refuses private stdin before spawn", async () => {
  const runtime = await fixture();
  const run = "a".repeat(32);
  const selection = [
    "graph",
    "native",
    "recovery-selection",
    "--run-id",
    run,
    "--json",
  ];
  const cleanup = [
    "graph",
    "native",
    "recover-live-owner",
    "--run-id",
    run,
    "--expect-receipt",
    "b".repeat(64),
    "--expect-owner",
    "c".repeat(64),
    "--json",
  ];
  for (const [mode, args] of [
    ["selection", selection],
    ["cleanup", cleanup],
  ] as const) {
    expect(
      await invokeNativeRuntime({
        runtime,
        cwd: runtime.home,
        args,
        boundNativeAuthoredRecoveryDrain: mode,
      })
    ).toMatchObject({
      args: ["--candidate-root", runtime.home, ...args],
      inputBytes: 0,
    });
  }
  const absent = {
    home: "/absent-native-recovery-home",
    binary: "/absent-native-recovery-binary",
  };
  for (const [mode, args] of [
    ["cleanup", selection],
    ["selection", cleanup],
    ["selection", [...selection, "--json"]],
    ["selection", ["graph", "recovery-selection", "--run-id", run, "--json"]],
    [
      "cleanup",
      cleanup.map((arg) => (arg === "--expect-owner" ? "--source-file" : arg)),
    ],
    [
      "cleanup",
      cleanup.map((arg) => (arg === "c".repeat(64) ? "../foreign" : arg)),
    ],
    ["cleanup", cleanup.map((arg) => (arg === run ? run.toUpperCase() : arg))],
  ] as const) {
    await expect(
      invokeNativeRuntime({
        runtime: absent,
        cwd: absent.home,
        args,
        boundNativeAuthoredRecoveryDrain: mode,
      })
    ).rejects.toThrow("budget");
  }
  for (const [mode, args] of [
    ["selection", selection],
    ["cleanup", cleanup],
  ] as const) {
    await expect(
      invokeNativeRuntime({
        runtime: absent,
        cwd: absent.home,
        args,
        privateInput: new Uint8Array(),
        boundNativeAuthoredRecoveryDrain: mode,
      })
    ).rejects.toThrow("budget");
  }
});

test("the production exit drain bound keeps its documented floor and outlasts a late writer", () => {
  expect(NATIVE_EXIT_DRAIN_BOUND_MS).toBeGreaterThanOrEqual(
    DOCUMENTED_EXIT_DRAIN_BOUND_MS
  );
  // A closed code written this long after the exit must still be read under
  // the production bound, not only under the late-writer cases' wide seam.
  expect(NATIVE_EXIT_DRAIN_BOUND_MS).toBeGreaterThan(
    LATE_CODE_DELAY_MS + TIMER_CLOCK_TOLERANCE_MS
  );
});

bunTest.each([
  ["read", "exit"],
  ["read", "abort"],
  ["selection", "exit"],
  ["selection", "abort"],
  ["cleanup", "exit"],
  ["cleanup", "abort"],
] as const)(
  "authored %s %s finishes while a descendant retains stdout and stderr",
  async (selection, mode) => {
    const runtime = await fixture();
    const holding = join(runtime.home, "holding");
    const release = join(runtime.home, "release");
    const finished = join(runtime.home, "finished");
    const exiting = join(runtime.home, "exiting");
    // The keeper holds the request's stdout/stderr until the test releases it,
    // so the request can only finish by bounding its drain. The bound is
    // measured from the stand-in's own exit (or the abort), never from spawn,
    // so slow process startup under load cannot decide the outcome. Its
    // completion write opens the empty-file window on every run, so the
    // completion wait below must wait for the text, not for existence.
    const keeper = `import {existsSync,writeFileSync} from 'node:fs';
writeFileSync(${JSON.stringify(holding)},String(process.pid));
const cap=performance.now()+${KEEPER_RELEASE_CAP_MS};
while(!existsSync(${JSON.stringify(release)})&&performance.now()<cap)await Bun.sleep(10);
writeFileSync(${JSON.stringify(finished)},'');
await Bun.sleep(${TORN_HANDSHAKE_GAP_MS});
writeFileSync(${JSON.stringify(finished)},'finished');`;
    await Bun.write(
      runtime.binary,
      `#!${process.execPath}
import {spawn} from 'node:child_process';
spawn(${JSON.stringify(process.execPath)},['--eval',${JSON.stringify(keeper)}],{detached:true,stdio:['ignore',1,2]}).unref();
const cap=performance.now()+${KEEPER_RELEASE_CAP_MS};
while(!(await Bun.file(${JSON.stringify(holding)}).exists())&&performance.now()<cap)await Bun.sleep(10);
if(!(await Bun.file(${JSON.stringify(holding)}).exists()))process.exit(2);
console.log(JSON.stringify({ready:true}));
${mode === "abort" ? "await Bun.sleep(60_000);" : `(await import('node:fs')).writeFileSync(${JSON.stringify(exiting)},String(Date.now()));process.exit(0);`}
`
    );
    const controller = new AbortController();
    const run = "a".repeat(32);
    const args =
      selection === "read"
        ? ["graph", "native", "inspect", "--run-id", run, "--json"]
        : selection === "selection"
          ? ["graph", "native", "recovery-selection", "--run-id", run, "--json"]
          : [
              "graph",
              "native",
              "recover-live-owner",
              "--run-id",
              run,
              "--expect-receipt",
              "b".repeat(64),
              "--expect-owner",
              "c".repeat(64),
              "--json",
            ];
    const request = invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args,
      timeoutMs: REQUEST_TIMEOUT_MS,
      signal: controller.signal,
      boundNativeAuthoredReadDrain: selection === "read",
      boundNativeAuthoredRecoveryDrain:
        selection === "read" ? undefined : selection,
    });
    let settledAt: number | undefined;
    const stamp = () => {
      settledAt = Date.now();
    };
    request.then(stamp, stamp);
    void request.catch(() => undefined);
    let failed: unknown;
    let completed = false;
    try {
      let endedAt: number;
      if (mode === "abort") {
        await waitForPid(holding);
        endedAt = Date.now();
        controller.abort();
        await expect(request).rejects.toThrow("canceled");
      } else {
        expect(await request).toEqual({ ready: true });
        endedAt = Number(await Bun.file(exiting).text());
      }
      // The drain is bounded: settlement follows the child's end promptly even
      // though the unreleased keeper still holds both pipes.
      expect(settledAt).toBeDefined();
      expect((settledAt ?? Number.POSITIVE_INFINITY) - endedAt).toBeLessThan(
        NATIVE_EXIT_DRAIN_BOUND_MS + DRAIN_SETTLE_MARGIN_MS
      );
      if (mode === "exit") {
        // No seam is passed, so the production bound is the one in effect:
        // the drain kept reading the held pipes for all of it (HACK-1425).
        expect((settledAt ?? 0) - endedAt).toBeGreaterThanOrEqual(
          NATIVE_EXIT_DRAIN_BOUND_MS - TIMER_CLOCK_TOLERANCE_MS
        );
      }
      expect(await Bun.file(finished).exists()).toBe(false);
      const keeperPid = await waitForPid(holding);
      expect(() => process.kill(keeperPid, 0)).not.toThrow();
    } catch (error: unknown) {
      failed = error;
    } finally {
      controller.abort();
      await request.catch(() => undefined);
      await Bun.write(release, "release");
      completed = await waitForFileText(finished, "finished").then(
        () => true,
        () => false
      );
      if (!completed) {
        roots.splice(roots.indexOf(runtime.home), 1);
      }
    }
    if (!completed) {
      throw new AggregateError(
        failed === undefined ? [] : [failed],
        "owned keeper completion is unconfirmed; fixture retained"
      );
    }
    if (failed !== undefined) {
      throw failed;
    }
    expect(await Bun.file(finished).text()).toBe("finished");
  },
  CASE_TIMEOUT_MS
);

const RUN_ID = "a".repeat(32);
const LATE_WRITER_SELECTIONS = {
  status: {
    args: [
      "graph",
      "native",
      "control",
      "--run-id",
      RUN_ID,
      "--action",
      "status",
      "--json",
    ],
    flags: { boundNativeStatusDrain: true },
  },
  observe: {
    args: [
      "graph",
      "native",
      "control",
      "--run-id",
      RUN_ID,
      "--action",
      "observe",
      "--json",
    ],
    flags: { boundNativeStatusDrain: true },
  },
  read: {
    args: ["graph", "native", "inspect", "--run-id", RUN_ID, "--json"],
    flags: { boundNativeAuthoredReadDrain: true },
  },
  logs: {
    args: [
      "graph",
      "native",
      "logs",
      "--run-id",
      RUN_ID,
      "--service",
      "web",
      "--tail",
      "10",
      "--json",
    ],
    flags: { boundNativeAuthoredLogsDrain: true },
  },
  exec: {
    args: [
      "graph",
      "native",
      "exec",
      "--run-id",
      RUN_ID,
      "--service",
      "web",
      "--json",
      "--",
      "true",
    ],
    flags: { boundNativeAuthoredExecDrain: true },
  },
  "one-off": {
    args: [
      "graph",
      "native",
      "one-off",
      "--run-id",
      RUN_ID,
      "--service",
      "web",
      "--json",
      "--",
      "true",
    ],
    flags: { boundNativeAuthoredOneOffDrain: true },
  },
  selection: {
    args: [
      "graph",
      "native",
      "recovery-selection",
      "--run-id",
      RUN_ID,
      "--json",
    ],
    flags: { boundNativeAuthoredRecoveryDrain: "selection" },
  },
  cleanup: {
    args: [
      "graph",
      "native",
      "recover-live-owner",
      "--run-id",
      RUN_ID,
      "--expect-receipt",
      "b".repeat(64),
      "--expect-owner",
      "c".repeat(64),
      "--json",
    ],
    flags: { boundNativeAuthoredRecoveryDrain: "cleanup" },
  },
} as const;

bunTest.each(
  Object.keys(LATE_WRITER_SELECTIONS) as (keyof typeof LATE_WRITER_SELECTIONS)[]
)(
  "authored %s keeps a closed code written after the reported exit",
  async (selection) => {
    const runtime = await fixture();
    const writerPid = join(runtime.home, "writer-pid");
    const childPid = join(runtime.home, "child-pid");
    const exitObserved = join(runtime.home, "exit-observed");
    const finished = join(runtime.home, "finished");
    // The writer inherits only stderr. It writes the closed code after the
    // test has seen the stand-in reaped, i.e. after the client observed the
    // exit, and then closes the pipe. A fixed post-exit window drops the code;
    // draining to EOF keeps it. The stand-in publishes its pid as a torn
    // handshake (an empty file first), so the reader must wait for a complete
    // pid rather than for the file to exist.
    const writer = `import {existsSync,writeFileSync} from 'node:fs';
writeFileSync(${JSON.stringify(writerPid)},String(process.pid));
const cap=performance.now()+${KEEPER_RELEASE_CAP_MS};
while(!existsSync(${JSON.stringify(exitObserved)})&&performance.now()<cap)await Bun.sleep(10);
if(existsSync(${JSON.stringify(exitObserved)})){
  await Bun.sleep(${LATE_CODE_DELAY_MS});
  process.stderr.write(JSON.stringify({code:"graph_budget",message:"synthetic-secret-diagnostic"}));
}
writeFileSync(${JSON.stringify(finished)},'finished');`;
    await Bun.write(
      runtime.binary,
      `#!${process.execPath}
import {spawn} from 'node:child_process';
import {existsSync,writeFileSync} from 'node:fs';
spawn(${JSON.stringify(process.execPath)},['--eval',${JSON.stringify(writer)}],{detached:true,stdio:['ignore','ignore',2]}).unref();
const cap=performance.now()+${HANDSHAKE_BUDGET_MS};
while(!existsSync(${JSON.stringify(writerPid)})&&performance.now()<cap)await Bun.sleep(10);
writeFileSync(${JSON.stringify(childPid)},'');
await Bun.sleep(${TORN_HANDSHAKE_GAP_MS});
writeFileSync(${JSON.stringify(childPid)},String(process.pid));
process.exit(existsSync(${JSON.stringify(writerPid)})?23:3);
`
    );
    const { args, flags } = LATE_WRITER_SELECTIONS[selection];
    const request = invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args,
      timeoutMs: REQUEST_TIMEOUT_MS,
      exitDrainBoundMs: LATE_WRITER_DRAIN_BOUND_MS,
      ...flags,
    });
    void request.catch(() => undefined);
    let failed: unknown;
    let completed = false;
    try {
      const child = await waitForPid(childPid);
      // Absence means the client reaped the stand-in: its exit was reported.
      const deadline = performance.now() + HANDSHAKE_BUDGET_MS;
      while (processPresent(child) && performance.now() < deadline) {
        await Bun.sleep(10);
      }
      expect(processPresent(child)).toBe(false);
      await Bun.write(exitObserved, "observed");
      const error: unknown = await request.catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(NativeRuntimeRequestError);
      expect(error).toMatchObject({ nativeCode: "graph_budget" });
      expect(String(error)).toContain(
        "Native runtime request failed (graph_budget)"
      );
      expect(String(error)).not.toContain("synthetic-secret-diagnostic");
    } catch (error: unknown) {
      failed = error;
    } finally {
      await Bun.write(exitObserved, "observed");
      await request.catch(() => undefined);
      completed = await waitForFileText(finished, "finished").then(
        () => true,
        () => false
      );
      if (!completed) {
        roots.splice(roots.indexOf(runtime.home), 1);
      }
    }
    if (!completed) {
      throw new AggregateError(
        failed === undefined ? [] : [failed],
        "owned writer completion is unconfirmed; fixture retained"
      );
    }
    if (failed !== undefined) {
      throw failed;
    }
  },
  CASE_TIMEOUT_MS
);

test("managed input uses stdin with EOF and is absent from argv and inherited env", async () => {
  const runtime = await fixture();
  const prior = process.env.HACK_RUNTIME_CLIENT_CANARY;
  process.env.HACK_RUNTIME_CLIENT_CANARY = "synthetic-private-canary";
  try {
    const reply = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["inspect", "--json"],
      privateInput: new TextEncoder().encode("synthetic-private-canary"),
    });
    expect(reply).toEqual({
      args: ["--candidate-root", runtime.home, "inspect", "--json"],
      inputBytes: 24,
      inherited: null,
    });
    expect(JSON.stringify(reply)).not.toContain("synthetic-private-canary");
  } finally {
    if (prior === undefined) {
      Reflect.deleteProperty(process.env, "HACK_RUNTIME_CLIENT_CANARY");
    } else {
      process.env.HACK_RUNTIME_CLIENT_CANARY = prior;
    }
  }
});

test("large configuration batches keep codes and services on every request path", async () => {
  const runtime = await fixture();
  const plan = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: [
      "project",
      "plan",
      "--project",
      runtime.home,
      "--file",
      "configuration-batch",
      "--json",
    ],
  }).catch((error: unknown) => error);
  expect(plan).toBeInstanceOf(NativeRuntimeRequestError);
  expect(plan).toMatchObject({ nativeCode: "invalid_dependency_cache" });
  if (!(plan instanceof NativeRuntimeRequestError)) {
    throw new Error("Expected plan refusal");
  }
  expect(plan.nativeConfigurationRefusals).toHaveLength(128);
  expect(JSON.stringify(plan)).not.toContain("synthetic-secret-diagnostic");
  for (const args of [
    ["graph", "configuration-batch"],
    [
      "graph",
      "native",
      "plan",
      "--source-file",
      "configuration-batch",
      "--json",
    ],
    [
      "graph",
      "native",
      "frontend-plan",
      "--source-file",
      "configuration-batch",
      "--json",
    ],
  ]) {
    const control = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args,
    }).catch((error: unknown) => error);
    expect(control).toBeInstanceOf(NativeRuntimeRequestError);
    expect(control).toMatchObject({ nativeCode: "invalid_dependency_cache" });
    if (!(control instanceof NativeRuntimeRequestError)) {
      throw new Error("Expected configuration refusal");
    }
    expect(
      control.nativeConfigurationRefusals?.map((item) => item.service)
    ).toEqual(Array.from({ length: 128 }, (_, i) => `s${i}`));
    expect(JSON.stringify(control)).not.toContain(
      "synthetic-secret-diagnostic"
    );
  }
});

test("native failure preserves only its validated structured code", async () => {
  const runtime = await fixture();
  try {
    await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["structured"],
    });
    throw new Error("expected structured native refusal");
  } catch (error) {
    expect(error).toBeInstanceOf(NativeRuntimeRequestError);
    expect(error).toMatchObject({ nativeCode: "source_conflict" });
    expect(String(error)).not.toContain("synthetic-secret-diagnostic");
  }
});

test("a refused Compose edit names its service and field and how to apply it", async () => {
  const runtime = await fixture();
  const reconcile: unknown = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["plan-change"],
  }).catch((caught: unknown) => caught);
  expect(reconcile).toBeInstanceOf(NativeRuntimeRequestError);
  expect(reconcile).toMatchObject({ nativeCode: "graph_plan_reconcile" });
  const message = String(reconcile);
  expect(message).toContain(
    "Native runtime request failed (graph_plan_reconcile); this Compose edit (service `deps`, `hack.dependencies.cache-volume`) cannot be applied to the retained run."
  );
  expect(message).toContain("`hack down --remove-data` and then `hack up`");
  expect(message).not.toContain("synthetic-secret-diagnostic");
  // An unbounded service name is dropped; the closed guidance remains.
  const hostname = String(
    await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["plan-change-unsafe"],
    }).catch((caught: unknown) => caught)
  );
  expect(hostname).toContain(
    "Native runtime request failed (graph_hostname_change); the hostname change cannot be applied"
  );
  expect(hostname).not.toContain("synthetic");
});

test("failures omit subprocess diagnostics and timeouts are bounded", async () => {
  const runtime = await fixture();
  await expect(
    invokeNativeRuntime({ runtime, cwd: runtime.home, args: ["fail"] })
  ).rejects.toThrow(
    "Native runtime request failed; inspect owned state before retrying."
  );
  await expect(
    invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["hang"],
      timeoutMs: 100,
    })
  ).rejects.toThrow("Native runtime request timed out");
});

test(
  "cancellation starts at most one native request and reaps only its owned child",
  async () => {
    for (const mode of ["before", "running", "timeout"]) {
      const runtime = await fixture();
      const marker = join(runtime.home, "attempts");
      const pidFile = join(runtime.home, "pid");
      // The pid is published as a torn handshake (an empty file first), so a
      // cancel that only waited for the file to exist would kill the child
      // before its digits and leave "" behind on every run (HACK-1439).
      await Bun.write(
        runtime.binary,
        `#!${process.execPath}
import { appendFileSync, writeFileSync } from "node:fs";
${mode === "timeout" ? "await Bun.sleep(60_000);" : ""}
appendFileSync(${JSON.stringify(marker)}, "attempt\\n");
writeFileSync(${JSON.stringify(pidFile)}, "");
await Bun.sleep(${TORN_HANDSHAKE_GAP_MS});
writeFileSync(${JSON.stringify(pidFile)}, String(process.pid));
await Bun.sleep(60_000);
`
      );
      const controller = new AbortController();
      if (mode === "before") {
        controller.abort();
      }
      // Pass through every real spawn; observe only this unique fixture binary.
      const spawn = spyOn(Bun, "spawn");
      let child: ReturnType<typeof Bun.spawn> | undefined;
      try {
        const attempt = invokeNativeRuntime({
          runtime,
          cwd: runtime.home,
          args: ["runtime", "up", "--json"],
          signal: controller.signal,
          // Only the timeout mode is about the deadline; the others must reach
          // their cancellation, however slowly the child starts.
          timeoutMs: mode === "timeout" ? 250 : REQUEST_TIMEOUT_MS,
        });
        void attempt.catch(() => undefined);
        const ownCalls = () =>
          spawn.mock.calls.flatMap(([argv], index) =>
            Array.isArray(argv) && argv[0] === runtime.binary ? [index] : []
          );
        let exited = false;
        if (mode !== "before") {
          expect(ownCalls()).toHaveLength(1);
          const result = spawn.mock.results[ownCalls()[0] ?? -1];
          if (result?.type !== "return") {
            throw new Error("fixture spawn did not return its owned child");
          }
          child = result.value;
          void child.exited.then(() => {
            exited = true;
          });
        }
        if (mode === "running") {
          await waitForPid(pidFile);
          controller.abort();
        }
        await expect(attempt).rejects.toThrow(
          mode === "timeout" ? "timed out" : "canceled"
        );
        expect(ownCalls()).toHaveLength(mode === "before" ? 0 : 1);
        if (mode === "running") {
          if (!child) {
            throw new Error("running fixture lost its parent-owned child");
          }
          expect(await Bun.file(marker).text()).toBe("attempt\n");
          expect(Number(await Bun.file(pidFile).text())).toBe(child.pid);
        } else {
          expect(await Bun.file(marker).exists()).toBe(false);
          expect(await Bun.file(pidFile).exists()).toBe(false);
        }
        // Timeout deliberately precedes the child marker. Parent identity and exit
        // completion must still prove reaping before the request rejects.
        if (child) {
          expect(exited).toBe(true);
          expect(child.signalCode).toBe("SIGKILL");
          let probeFailure: unknown;
          try {
            process.kill(child.pid, 0);
          } catch (error) {
            probeFailure = error;
          }
          expect(probeFailure).toMatchObject({ code: "ESRCH" });
        }
      } finally {
        spawn.mockRestore();
        if (child?.exitCode === null && child.signalCode === null) {
          child.kill("SIGKILL");
          await child.exited;
        }
      }
    }
  },
  CASE_TIMEOUT_MS
);

test("build retention admits its full budget through the native client", async () => {
  const runtime = await fixture();
  const args = ["runtime", "retain-build-bases", "--json"];
  const request = { runtime, cwd: runtime.home, args };
  const result = await invokeNativeRuntime({
    ...request,
    timeoutMs: NATIVE_BUILD_RETENTION_TIMEOUT_MS,
  });
  expect(result).toHaveProperty("args", expect.arrayContaining(args));
  await expectCodedRefusal(
    invokeNativeRuntime({
      ...request,
      timeoutMs: NATIVE_BUILD_RETENTION_TIMEOUT_MS + 1,
    }),
    "E_CONFIG_INVALID",
    "input or time budget"
  );
});

test("private-input and response bounds reject instead of truncating", async () => {
  const runtime = await fixture();
  // A managed environment or a selected timeout can exceed the bounds: a
  // coded configuration refusal, not an unexpected exception.
  await expectCodedRefusal(
    invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: [],
      privateInput: new Uint8Array(256 * 1024 + 1),
    }),
    "E_CONFIG_INVALID",
    "input or time budget"
  );
  await expectCodedRefusal(
    invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: [],
      timeoutMs: 600_001,
    }),
    "E_CONFIG_INVALID",
    "input or time budget"
  );
  await expectClosedRefusal(
    invokeNativeRuntime({ runtime, cwd: runtime.home, args: ["overflow"] }),
    "output budget"
  );
});

test("an unparseable control response is a closed refusal", async () => {
  const runtime = await fixture();
  await expectClosedRefusal(
    invokeNativeRuntime({ runtime, cwd: runtime.home, args: ["garbage"] }),
    "Native runtime returned an invalid control response."
  );
});

test("a runtime message marked fixed is shown with its validated service", async () => {
  const runtime = await fixture();
  const error: unknown = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["fixed-message"],
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(NativeRuntimeRequestError);
  expect((error as Error).message).toBe(
    "Native runtime request failed (graph_image); inspect owned state before retrying. Service web: Pinned image architecture or implicit volumes are incompatible."
  );
  expect(error).toHaveProperty("nativeCode", "graph_image");
  expect(error).toHaveProperty(
    "nativeMessage",
    "Pinned image architecture or implicit volumes are incompatible."
  );
  expect(error).toHaveProperty("nativeService", "web");
  // A fixed flag never admits a multi-line message or a non-identifier service.
  const unsafe: unknown = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["unsafe-fixed"],
  }).catch((caught: unknown) => caught);
  expect((unsafe as Error).message).toBe(
    "Native runtime request failed (graph_image); inspect owned state before retrying."
  );
  expect(String(unsafe)).not.toContain("synthetic-secret-diagnostic");
});

test("HACK-3001: a refused start says each reason with its numbers and never the runtime's text", async () => {
  const runtime = await fixture();
  const GIB = 1024 ** 3;
  const refused = async (admission: unknown) =>
    await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["admission-refusal", JSON.stringify(admission)],
    }).catch((caught: unknown) => caught);
  const reasons: readonly (readonly [Record<string, unknown>, string])[] = [
    [{ kind: "host" }, "The native engine needs an Apple Silicon Mac."],
    [
      {
        kind: "memory",
        available_bytes: 6.25 * GIB,
        required_bytes: 10 * GIB,
        basis: "free-plus-file-cache-estimate",
      },
      "Available memory is 6.2 GiB (free plus file cache); a native start needs 10 GiB.",
    ],
    [
      { kind: "memory_pressure", state: "critical" },
      "macOS reports critical memory pressure; a native start needs it to ease first.",
    ],
    [
      { kind: "load" },
      "The one-minute load is at or above this profile's ceiling.",
    ],
    [
      {
        kind: "disk",
        free_bytes: 55.5 * GIB,
        required_bytes: 58 * GIB,
        basis: "new-pool-storage-overlay-host-reserve",
        existing_pool_required_bytes: 16 * GIB,
      },
      "Free disk is 55.5 GiB; the first native start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB.",
    ],
    [
      { kind: "thermal" },
      "macOS reports a thermal or performance warning; a native start needs none.",
    ],
    [
      { kind: "swap" },
      "macOS swapped memory out while the start was being checked; a native start needs a host that is not swapping.",
    ],
  ];
  for (const [reason, sentence] of reasons) {
    const error = await refused({ version: 1, reasons: [reason] });
    expect(error).toBeInstanceOf(NativeRuntimeRequestError);
    const failure = error as NativeRuntimeRequestError;
    expect(failure.nativeCode).toBe("admission_rejected");
    expect(failure.message).toStartWith(
      `Native start refused (admission_rejected): the native VM was not started. ${sentence} `
    );
    expect(failure.message).toEndWith(", then run the command again.");
    expect(failure.nativeAdmission?.reasons.map((item) => item.kind)).toEqual([
      reason.kind as never,
    ]);
    // Nothing was started, so nothing points at state to inspect or stop.
    for (const text of [
      "inspect owned state",
      "hack ps",
      "retained",
      "may still be running",
      "synthetic-secret-diagnostic",
    ]) {
      expect(failure.message).not.toContain(text);
    }
  }
  // Every reason of one refusal is said, in the runtime's order.
  const both = (await refused({
    version: 1,
    reasons: [reasons[1]?.[0], reasons[4]?.[0]],
  })) as NativeRuntimeRequestError;
  expect(both.message).toBe(
    `Native start refused (admission_rejected): the native VM was not started. ${reasons[1]?.[1]} ${reasons[4]?.[1]} Free disk space and close applications to free memory, then run the command again.`
  );
  expect(both.nativeAdmission).toEqual({
    reasons: [
      {
        kind: "memory",
        availableBytes: 6.25 * GIB,
        requiredBytes: 10 * GIB,
        basis: "free-plus-file-cache-estimate",
      },
      {
        kind: "disk",
        freeBytes: 55.5 * GIB,
        requiredBytes: 58 * GIB,
        basis: "new-pool-storage-overlay-host-reserve",
        existingPoolRequiredBytes: 16 * GIB,
      },
    ],
  });
  // A diagnostic this version cannot read is not printed in part. The start
  // was refused all the same, so the line still names nothing to inspect.
  for (const admission of [
    { version: 2, reasons: [{ kind: "host" }] },
    { version: 1, reasons: [{ kind: "host" }, { kind: "synthetic" }] },
    {
      version: 1,
      reasons: [{ kind: "host", note: "synthetic-secret-diagnostic" }],
    },
    "synthetic-secret-diagnostic",
  ]) {
    const error = (await refused(admission)) as NativeRuntimeRequestError;
    expect(error.message).toStartWith(
      "Native start refused (admission_rejected): the native VM was not started. The runtime did not name its reasons in a form this version reads. Run "
    );
    expect(error.message).toEndWith(
      " doctor for the native start capacity check."
    );
    expect(error.message).not.toContain("synthetic");
    expect(error.message).not.toContain("inspect owned state");
    expect(error.nativeAdmission).toBeUndefined();
  }
});

test("HACK-3001: reasons belong to a refused admission only", () => {
  const admission = { version: 1, reasons: [{ kind: "thermal" }] };
  expect(
    nativeFailureDetail({
      code: "admission_rejected",
      message: "synthetic-secret-diagnostic",
      admission,
    })
  ).toEqual({
    message:
      "macOS reports a thermal or performance warning; a native start needs none.",
  });
  // Any other code ignores the field, and its unfixed message stays unprinted.
  expect(
    nativeFailureDetail({
      code: "runtime_pressure",
      message: "synthetic-secret-diagnostic",
      admission,
    })
  ).toEqual({});
});

test("a failed bridge boot names its one recovery command through the runtime client", async () => {
  const runtime = await fixture();
  const error: unknown = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["bridge-socket-failure"],
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(NativeRuntimeRequestError);
  expect(error).toHaveProperty("nativeCode", "bridge_socket_timeout");
  expect(String(error)).toContain("runtime recover --json");
  expect(String(error)).not.toContain("nothing was started");
});

test("structured failures expose only a bounded code, never their message", async () => {
  const runtime = await fixture();
  await expect(
    invokeNativeRuntime({ runtime, cwd: runtime.home, args: ["structured"] })
  ).rejects.toThrow(
    "Native runtime request failed (source_conflict); inspect owned state before retrying."
  );
});

test("a version 2 route probe failure says what the probe observed (HACK-2416)", () => {
  const reply = {
    code: "graph_service_failed",
    service: "web",
    route_probe: {
      version: 2,
      port: 3000,
      reason: "failures_exhausted",
      sequence: 31,
      failures: 3,
      last_elapsed_ms: 1000,
      since_start_ms: 271_400,
    },
    message: "synthetic-private-response",
  };
  const detail = nativeFailureDetail(reply);
  expect(detail.message).toBe(
    "Inferred route probe on port 3000 is unhealthy. The probe observed that the route answered no request in time, retries exhausted after 31 requests (3 failed in a row, the last took 1000 ms), 271 s after it started. Check hack logs web in the same project/branch, fix the route port, or declare healthcheck.x-hack-http with a longer start_period_ms and a readiness path, within the 300-second graph budget."
  );
  expect(detail.message).not.toContain("synthetic-private-response");
  const exec = nativeFailureDetail({
    ...reply,
    route_probe: {
      version: 2,
      port: 3000,
      reason: "exec_exited",
      since_start_ms: 900,
    },
  });
  expect(exec.message).toContain(
    "The probe observed that the probe process inside the container exited, 1 s after it started."
  );
  // Unknown reasons, extra fields or bad counts render nothing of the probe.
  for (const route_probe of [
    { ...reply.route_probe, reason: "anything" },
    { ...reply.route_probe, reason: "toString" },
    { ...reply.route_probe, reason: "constructor" },
    { ...reply.route_probe, reason: "__proto__" },
    { ...reply.route_probe, response: "text" },
    { ...reply.route_probe, sequence: -1 },
    { ...reply.route_probe, since_start_ms: "1" },
  ]) {
    expect(
      nativeFailureDetail({ ...reply, route_probe }).message ?? ""
    ).not.toContain("Inferred route probe");
  }
});

test("inferred route failures render only validated service and port guidance", async () => {
  const reply = {
    code: "graph_service_failed",
    service: "web",
    route_probe: { version: 1, port: 3000 },
    message: "synthetic-private-response",
  };
  const expected = {
    service: "web",
    message:
      "Inferred route probe on port 3000 is unhealthy. Check hack logs web in the same project/branch, fix the route port, or declare healthcheck.x-hack-http with a longer start_period_ms and a readiness path, within the 300-second graph budget.",
  };
  expect(nativeFailureDetail(reply)).toEqual(expected);
  const longest = nativeFailureDetail({ ...reply, service: "w".repeat(128) });
  expect(longest.message?.length).toBeLessThanOrEqual(400);
  const runtime = await fixture();
  const failure: unknown = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["route-probe-failure"],
  }).catch((caught: unknown) => caught);
  expect(failure).toBeInstanceOf(NativeRuntimeRequestError);
  expect((failure as Error).message).toContain(
    `Service web: ${expected.message}`
  );
  expect((failure as Error).message).not.toContain(
    "synthetic-private-response"
  );
  expect(
    nativeFailureDetail({ ...reply, code: "graph_startup_application_failed" })
  ).toEqual(expected);
  for (const patch of [
    { code: "graph_timeout" },
    { route_probe: { version: 2, port: 3000 } },
    { route_probe: { version: 1, port: 0 } },
    { route_probe: { version: 1, port: 65_536 } },
    { route_probe: { version: 1, port: 1.5 } },
    { route_probe: { version: 1, port: "synthetic-private-value" } },
    { route_probe: { version: 1, port: 3000, extra: "private" } },
    { service: "web\nprivate" },
  ]) {
    const detail = nativeFailureDetail({ ...reply, ...patch });
    expect(detail.message).toBeUndefined();
    expect(JSON.stringify(detail)).not.toContain("private");
  }
});

bunTest.each([
  {
    argument: "foreground-stopped",
    stopped: true,
    cause: "runtime_not_running",
  },
  { argument: "foreground-other", stopped: false, cause: undefined },
  // HACK-2739: the authored owner's pre-effect exec lease refusal.
  {
    argument: "foreground-exec-lease",
    stopped: false,
    cause: "graph_authored_exec_lease_busy",
  },
  // HACK-2742: the owner's run lease and refused-check codes.
  {
    argument: "foreground-run-lease",
    stopped: false,
    cause: "graph_authored_run_lease_busy",
  },
  {
    argument: "foreground-not-started",
    stopped: false,
    cause: "graph_authored_command_not_started",
  },
  // HACK-2752: a one-off of a storage-backed service.
  {
    argument: "foreground-run-mounts",
    stopped: false,
    cause: "graph_authored_run_mounts_unsupported",
  },
])(
  "authored control failure preserves only its closed causes: $argument",
  async ({ argument, stopped, cause }) => {
    const runtime = await fixture();
    const error: unknown = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: [argument],
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeRuntimeRequestError);
    expect(error).toHaveProperty("nativeCode", "native_graph_foreground");
    expect(error).toHaveProperty("nativeCauseCode", cause);
    expect(isNativeRuntimeNotRunning(error)).toBe(stopped);
    expect(String(error)).not.toContain("synthetic-secret-diagnostic");
    expect(
      isNativeRuntimeNotRunning(
        new NativeRuntimeRequestError({
          message: "unrelated ownership refusal",
          nativeCode: "graph_owner_recovery",
          nativeCauseCode: "runtime_not_running",
        })
      )
    ).toBe(false);
    expect(
      isNativeRuntimeNotRunning({ nativeCode: "runtime_not_running" })
    ).toBe(false);
  },
  CASE_TIMEOUT_MS
);

test("a carried code pair reports a direct or foreground-wrapped stopped runtime only", () => {
  expect(
    nativeCodesReportRuntimeNotRunning({ nativeCode: "runtime_not_running" })
  ).toBe(true);
  expect(
    nativeCodesReportRuntimeNotRunning({
      nativeCode: "native_graph_foreground",
      nativeCauseCode: "runtime_not_running",
    })
  ).toBe(true);
  for (const codes of [
    { nativeCode: "native_graph_foreground" },
    {
      nativeCode: "graph_owner_recovery",
      nativeCauseCode: "runtime_not_running",
    },
    {},
  ]) {
    expect(nativeCodesReportRuntimeNotRunning(codes)).toBe(false);
  }
});

test("one-off failures expose only a validated owner cause code", async () => {
  const runtime = await fixture();
  await expect(
    invokeNativeRuntime({ runtime, cwd: runtime.home, args: ["one-off-fail"] })
  ).rejects.toThrow("graph_one_off_failed: graph_one_off_cancelled");
  await expect(
    invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["one-off-unsafe"],
    })
  ).rejects.toThrow(
    "Native runtime request failed (graph_one_off_failed); inspect owned state before retrying."
  );
});

test("owner cleanup failures preserve a bounded cause without replay or raw diagnostics", async () => {
  const runtime = await fixture();
  const error = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["owner-fail"],
  }).catch((failure: unknown) => failure);
  expect(error).toBeInstanceOf(NativeRuntimeRequestError);
  expect(error).toMatchObject({
    nativeCode: "graph_owner_recovery",
    nativeCauseCode: "graph_relay_identity",
  });
  expect(String(error)).toContain("graph_owner_recovery: graph_relay_identity");
  expect(String(error)).not.toContain("synthetic-secret-diagnostic");
  expect(await Bun.file(join(runtime.home, "attempts")).text()).toBe("attempt");

  const unsafe = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["owner-unsafe"],
  }).catch((failure: unknown) => failure);
  expect(unsafe).toBeInstanceOf(NativeRuntimeRequestError);
  expect(unsafe).toMatchObject({
    nativeCode: "graph_owner_recovery",
    nativeCauseCode: undefined,
  });
  expect(String(unsafe)).not.toContain("synthetic-secret-diagnostic");
});

// HACK-3039: the cause the runtime gives for a HOME alias it could not create.
// A code-shaped cause it does not send for this refusal is dropped.
for (const [sent, kept] of [
  ["already_exists", "already_exists"],
  ["os_error_13", "os_error_13"],
  ["io_permission_denied", "io_permission_denied"],
  ["engine_protocol", undefined],
  ["os_error_", undefined],
] as const) {
  test(`HACK-3039: a HOME alias the runtime could not create names its cause (${sent})`, async () => {
    const runtime = await fixture();
    await Bun.write(
      runtime.binary,
      `#!${process.execPath}
console.error(await Bun.file("diagnostic.json").text());
process.exit(23);
`
    );
    await Bun.write(
      join(runtime.home, "diagnostic.json"),
      JSON.stringify({
        code: "socket_alias_collision",
        cause_code: sent,
        message: "synthetic-secret-diagnostic",
      })
    );
    const error = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["runtime", "up"],
    }).catch((failure: unknown) => failure);
    expect(error).toBeInstanceOf(NativeRuntimeRequestError);
    expect(error).toMatchObject({
      nativeCode: "socket_alias_collision",
      nativeCauseCode: kept,
    });
    expect(String(error)).toContain(
      kept ? `(socket_alias_collision: ${kept})` : "(socket_alias_collision)"
    );
    expect(String(error)).not.toContain("synthetic-secret-diagnostic");
  });
}

test("stop diagnostics identify admitted services and fixed stages without replaying requests", async () => {
  const runtime = await fixture();
  await Bun.write(
    runtime.binary,
    `#!${process.execPath}
import {appendFileSync} from "node:fs";
appendFileSync("attempts", "attempt");
console.error(await Bun.file("diagnostic.json").text());
process.exit(23);
`
  );
  const diagnostic = {
    code: "graph_owner_recovery",
    cause_code: "engine_protocol",
    message: "synthetic-secret-diagnostic",
    stop_failures: {
      version: 1,
      failures: [
        { service: "web", stage: "timeout" },
        { service: "ws", stage: "connect_timeout" },
      ],
    },
  };
  await Bun.write(
    join(runtime.home, "diagnostic.json"),
    JSON.stringify(diagnostic)
  );
  const error = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["graph", "cleanup"],
  }).catch((failure: unknown) => failure);
  expect(error).toMatchObject({
    nativeCode: "graph_owner_recovery",
    nativeCauseCode: "engine_protocol",
    nativeStopFailures: diagnostic.stop_failures.failures,
  });
  expect(String(error)).toContain("web (timeout), ws (connect_timeout)");
  expect(String(error)).not.toContain("synthetic-secret-diagnostic");
  expect(await Bun.file(join(runtime.home, "attempts")).text()).toBe("attempt");

  for (const stop_failures of [
    { ...diagnostic.stop_failures, version: 2 },
    ...["\n", "\r", "\u2028", "\u2029"].map((ending) => ({
      version: 1,
      failures: [{ service: `web${ending}`, stage: "timeout" }],
    })),
    { ...diagnostic.stop_failures, extra: "synthetic-secret-diagnostic" },
    {
      version: 1,
      failures: [
        { service: "/private/synthetic-secret-diagnostic", stage: "timeout" },
      ],
    },
    {
      version: 1,
      failures: [{ service: "web", stage: "synthetic-secret-diagnostic" }],
    },
    {
      version: 1,
      failures: [
        {
          service: "web",
          stage: "timeout",
          message: "synthetic-secret-diagnostic",
        },
      ],
    },
    {
      version: 1,
      failures: [
        { service: "web", stage: "timeout" },
        { service: "web", stage: "connect" },
      ],
    },
    {
      version: 1,
      failures: Array.from({ length: 33 }, (_, i) => ({
        service: `web${i}`,
        stage: "timeout",
      })),
    },
  ]) {
    await Bun.write(
      join(runtime.home, "diagnostic.json"),
      JSON.stringify({ ...diagnostic, stop_failures })
    );
    const invalid = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["graph", "cleanup"],
    }).catch((failure: unknown) => failure);
    expect(invalid).toMatchObject({
      nativeCode: "graph_owner_recovery",
      nativeStopFailures: undefined,
    });
    expect(Bun.inspect(invalid)).not.toContain("synthetic-secret-diagnostic");
  }
  await Bun.write(
    join(runtime.home, "diagnostic.json"),
    JSON.stringify({ ...diagnostic, code: "source_conflict" })
  );
  const unrelated = await invokeNativeRuntime({
    runtime,
    cwd: runtime.home,
    args: ["graph", "cleanup"],
  }).catch((failure: unknown) => failure);
  expect(unrelated).toMatchObject({
    nativeCode: "source_conflict",
    nativeStopFailures: undefined,
  });
});

test(
  "early structured rejection survives a full private-input pipe without replay",
  async () => {
    const runtime = await fixture();
    const marker = join(runtime.home, "attempts");
    await Bun.write(
      runtime.binary,
      `#!${process.execPath}
import { appendFileSync, closeSync } from "node:fs";
appendFileSync(${JSON.stringify(marker)}, "attempt\\n");
closeSync(0);
await Bun.sleep(20);
console.error(JSON.stringify({code:"graph_budget",message:"synthetic-private-diagnostic"}));
process.exit(23);
`
    );
    let failure = "";
    try {
      await invokeNativeRuntime({
        runtime,
        cwd: runtime.home,
        args: [],
        timeoutMs: REQUEST_TIMEOUT_MS,
        privateInput: new TextEncoder().encode(
          "synthetic-private-payload".repeat(10_000)
        ),
      });
    } catch (error) {
      failure = String(error);
    }
    expect(failure).toContain("Native runtime request failed (graph_budget)");
    expect(failure).not.toContain("synthetic-private");
    expect(await Bun.file(marker).text()).toBe("attempt\n");
  },
  CASE_TIMEOUT_MS
);

test("exec accepts matching nonzero completion only through its explicit transport contract", async () => {
  const runtime = await fixture();
  const reply = {
    exit_code: 7,
    stdout_base64: "AP8=",
    stderr_base64: "ZXJy",
    truncated: false,
  };
  for (const variant of ["valid", "mismatch", "malformed", "native-error"]) {
    await Bun.write(
      runtime.binary,
      `#!${process.execPath}\nconsole.log(${JSON.stringify(variant === "malformed" ? "not-json" : JSON.stringify({ ...reply, exit_code: variant === "mismatch" ? 8 : 7 }))});\n${variant === "native-error" ? 'console.error(JSON.stringify({code:"graph_service_exec",message:"synthetic-secret"}));' : ""}process.exit(7);`
    );
    const request = {
      runtime,
      cwd: runtime.home,
      args: ["graph", "exec", "--json", "--", "true"],
      serviceExecResponse: true,
    };
    if (variant === "valid") {
      expect(await invokeNativeRuntime(request)).toEqual(reply);
      await expect(
        invokeNativeRuntime({ ...request, serviceExecResponse: false })
      ).rejects.toThrow("request failed");
      await expect(
        invokeNativeRuntime({
          ...request,
          args: ["graph", "cleanup", "--json"],
        })
      ).rejects.toThrow("budget");
    } else if (variant === "native-error") {
      await expect(invokeNativeRuntime(request)).rejects.toThrow();
    } else {
      await expectClosedRefusal(
        invokeNativeRuntime(request),
        "Native exec returned an invalid or inconsistent completion response; command effects may have occurred."
      );
    }
  }
});

test("run-service uses explicit command completion transport without accepting unrelated operations", async () => {
  const runtime = await fixture();
  const reply = {
    job: "a".repeat(32),
    cleanup_confirmed: true,
    exit_code: 19,
    stdout_base64: "AP8=",
    stderr_base64: "",
    truncated: false,
  };
  await Bun.write(
    runtime.binary,
    `#!${process.execPath}\nconsole.log(${JSON.stringify(JSON.stringify(reply))});process.exit(19);`
  );
  const request = {
    runtime,
    cwd: runtime.home,
    serviceExecResponse: true,
    args: ["graph", "run-service", "--json", "--"],
  };
  expect(await invokeNativeRuntime(request)).toEqual(reply);
  await expect(
    invokeNativeRuntime({
      ...request,
      args: ["graph", "run-selection", "--json", "--"],
    })
  ).rejects.toThrow("budget");
});

test("authored controls preserve an identity refusal and suggest recovery on status reads only", async () => {
  const runtime = await fixture();
  for (const action of ["observe", "cleanup"]) {
    const error = await expectClosedRefusal(
      invokeNativeRuntime({
        runtime,
        cwd: runtime.home,
        args: [
          "graph",
          "native",
          "control",
          "--run-id",
          "b".repeat(32),
          "--action",
          action,
          "--json",
        ],
      }),
      "process_identity_unavailable"
    );
    expect(error).toHaveProperty(
      "nativeCauseCode",
      "process_identity_unavailable"
    );
    if (action === "observe") {
      expect(error.message).toContain(
        "If the VM exited, run hack native recover"
      );
    } else {
      expect(error.message).not.toContain("run hack native recover");
    }
  }
});

test("a different provider pin names the original release's recovery, without exposing dynamic native text", async () => {
  const f = await fixture();
  const error = await expectClosedRefusal(
    invokeNativeRuntime({ runtime: f, cwd: f.home, args: ["old-provider"] }),
    "different provider version"
  );
  expect(error.message).toContain("release that started its pool");
  expect(error.message).toContain("pool-stop command doctor prints");
  expect(error.message).not.toContain("runtime down --json");
  expect(error.message).toContain("Keep this home for its data");
  expect(error.message).not.toContain("PID file changed");
  expect(error.message).not.toContain("synthetic-secret-diagnostic");
});

bunTest(
  "network failures expose only a bounded host and attempt diagnostic",
  () => {
    expect(
      nativeFailureDetail({
        code: "registry_image",
        message: "synthetic-private-transport-error",
        network_request: {
          version: 1,
          host: "registry.example.test",
          attempts: 3,
        },
      }).message
    ).toBe(
      "Network request to registry.example.test failed after 3 attempt(s)."
    );
    for (const request of [
      {
        version: 1,
        host: "https://user:secret@example.test/token?secret",
        attempts: 3,
      },
      { version: 1, host: "example.test\nsecret", attempts: 3 },
      { version: 1, host: "example.test", attempts: 4 },
      { version: 1, host: "example.test", attempts: -1 },
      { version: 1, host: "example.test", attempts: 1.5 },
      { version: 1, host: "example.test", attempts: 3, extra: "secret" },
    ]) {
      expect(
        nativeFailureDetail({
          code: "registry_image",
          network_request: request,
        }).message
      ).toBeUndefined();
    }
  }
);

bunTest(
  "HACK-2324: invalid_state names the state path relative to the native home, and nothing else",
  () => {
    expect(
      nativeFailureDetail({
        code: "invalid_state",
        message: "Candidate state component is not a directory: <tmp>/state",
        state_component: { version: 1, path: ".hack-local/run/graphs" },
      }).message
    ).toBe(
      "The native state path .hack-local/run/graphs exists but is not a directory. Inspect it in the native home; do not delete it to retry."
    );
    for (const component of [
      { version: 1, path: "/absolute/private/path" },
      { version: 1, path: ".hack-local/../escape" },
      { version: 1, path: "with space" },
      { version: 1, path: ".hack-local//double" },
      { version: 2, path: ".hack-local/run" },
      { version: 1, path: ".hack-local/run", extra: "secret" },
    ]) {
      expect(
        nativeFailureDetail({
          code: "invalid_state",
          state_component: component,
        }).message
      ).toBeUndefined();
    }
    // Only invalid_state renders it.
    expect(
      nativeFailureDetail({
        code: "registry_image",
        state_component: { version: 1, path: ".hack-local/run" },
      }).message
    ).toBeUndefined();
  }
);

bunTest(
  "HACK-2341: bridge_socket_timeout adds the socket counts after the fixed recovery sentence",
  () => {
    const fixed =
      "Native bridge sockets did not become private and owned before the startup deadline. Run the same selected executor with the identical --candidate-root argument used for the failed start, followed by runtime recover --json before retrying.";
    const sockets = {
      version: 1,
      expected: 10,
      missing: 3,
      not_private: 1,
      budget_seconds: 20,
    };
    expect(
      nativeFailureDetail({
        code: "bridge_socket_timeout",
        message: fixed,
        message_fixed: true,
        bridge_sockets: sockets,
      }).message
    ).toBe(
      `${fixed} At the 20-second deadline, bridge sockets missing: 3 of 10; not yet private: 1.`
    );
    for (const bad of [
      { ...sockets, version: 2 },
      { ...sockets, missing: 10 },
      { ...sockets, expected: 0, missing: 0, not_private: 0 },
      { ...sockets, missing: -1 },
      { ...sockets, budget_seconds: 1.5 },
      { ...sockets, path: "/run/hack-local/bridge-00.sock" },
    ]) {
      expect(
        nativeFailureDetail({
          code: "bridge_socket_timeout",
          bridge_sockets: bad,
        }).message
      ).toBeUndefined();
    }
    // Only bridge_socket_timeout renders the counts.
    expect(
      nativeFailureDetail({ code: "invalid_state", bridge_sockets: sockets })
        .message
    ).toBeUndefined();
  }
);

bunTest(
  "HACK-2357: private exec failures name the step and say whether the command can have run",
  () => {
    const notRun =
      "Private exec stopped before the command ran, so it had no effects. No request was replayed; it is safe to retry.";
    expect(
      nativeFailureDetail({
        code: "graph_service_exec_not_run",
        message: notRun,
        message_fixed: true,
        exec_stage: {
          version: 1,
          stage: "hello",
          reason: "deadline",
          command_may_have_run: false,
        },
      }).message
    ).toBe(`${notRun} The hello step failed: the deadline passed.`);
    const uncertain =
      "Private exec completion is uncertain; command effects may have occurred. No request was replayed.";
    expect(
      nativeFailureDetail({
        code: "graph_service_exec_uncertain",
        message: uncertain,
        message_fixed: true,
        exec_stage: {
          version: 1,
          stage: "output",
          reason: "closed",
          command_may_have_run: true,
        },
      }).message
    ).toBe(`${uncertain} The output step failed: the stream closed early.`);
    const good = {
      version: 1,
      stage: "deliver",
      reason: "io",
      command_may_have_run: false,
    };
    for (const [code, exec] of [
      ["graph_service_exec_not_run", { ...good, stage: "unknown" }],
      ["graph_service_exec_not_run", { ...good, reason: "secret" }],
      ["graph_service_exec_not_run", { ...good, version: 2 }],
      ["graph_service_exec_not_run", { ...good, command_may_have_run: true }],
      ["graph_service_exec_uncertain", good],
      ["graph_service_exec_not_run", { ...good, argv: "sh -c" }],
      ["invalid_state", good],
    ] as const) {
      expect(nativeFailureDetail({ code, exec_stage: exec }).message).toBe(
        undefined
      );
    }
  }
);

bunTest(
  "network diagnostics retain admitted underscore hosts and zero-attempt deadlines",
  () => {
    expect(
      nativeFailureDetail({
        code: "registry_image",
        network_request: {
          version: 1,
          host: "registry_fixture.test",
          attempts: 0,
        },
      }).message
    ).toBe(
      "Network request to registry_fixture.test failed after 0 attempt(s)."
    );
  }
);

bunTest(
  "HACK-2330: a failed registry layer download names its host, attempts and closed reason",
  () => {
    const layer = (request: Record<string, unknown>) =>
      nativeFailureDetail({
        code: "registry_image",
        message: "synthetic-private-transport-error",
        network_request: request,
      }).message;
    const base = { version: 2, host: "registry.example.test", attempts: 3 };
    expect(layer({ ...base, reason: "short_read" })).toBe(
      "Registry layer download from registry.example.test failed after 3 attempt(s): the connection ended before the whole layer arrived."
    );
    expect(layer({ ...base, reason: "timeout" })).toBe(
      "Registry layer download from registry.example.test failed after 3 attempt(s): the transfer timed out."
    );
    expect(layer({ ...base, reason: "digest_mismatch" })).toContain(
      "did not match its digest."
    );
    expect(layer({ ...base, reason: "size_mismatch" })).toContain(
      "did not match its size."
    );
    expect(layer({ ...base, attempts: 2, reason: "deadline" })).toBe(
      "Registry layer download from registry.example.test failed after 2 attempt(s): the 360-second image deadline was reached."
    );
    expect(layer({ ...base, reason: "http_status", status: 502 })).toBe(
      "Registry layer download from registry.example.test failed after 3 attempt(s): the registry answered HTTP 502."
    );
    // Anything outside the closed shape renders nothing, never the runtime text.
    for (const request of [
      { ...base, reason: "connection reset by peer" },
      { ...base, reason: "toString" },
      { ...base, reason: "http_status" },
      { ...base, reason: "http_status", status: 700 },
      { ...base, reason: "http_status", status: "502" },
      { ...base, reason: "timeout", status: 502 },
      { ...base, reason: "timeout", extra: "secret" },
      { ...base, version: 1, reason: "timeout" },
      { ...base, version: 3, reason: "timeout" },
      { ...base, attempts: 4, reason: "timeout" },
      {
        ...base,
        host: "https://user:secret@example.test/v2?x",
        reason: "timeout",
      },
      { version: 2, host: "registry.example.test", attempts: 3 },
    ]) {
      expect(layer(request)).toBeUndefined();
    }
    // Version 2 belongs to registry layer downloads only.
    expect(
      nativeFailureDetail({
        code: "setup_download",
        network_request: { ...base, reason: "timeout" },
      }).message
    ).toBeUndefined();
  }
);

test("HACK-2409: the hot-reload setting crosses the subprocess boundary for runtime up only, and a mistyped value never starts the runtime", async () => {
  const runtime = await fixture();
  const prior = process.env.HACK_NATIVE_HOT_RELOAD;
  const up = ["runtime", "up", "hot-reload-probe", "--json"];
  const ask = (args: string[]) =>
    invokeNativeRuntime({ runtime, cwd: runtime.home, args });
  try {
    Reflect.deleteProperty(process.env, "HACK_NATIVE_HOT_RELOAD");
    expect(await ask(up)).toEqual({ hotReload: null });
    for (const value of ["auto", "on", "off"]) {
      process.env.HACK_NATIVE_HOT_RELOAD = value;
      expect(await ask(up)).toEqual({ hotReload: value });
      // No other runtime command receives it.
      expect(await ask(["runtime", "status", "hot-reload-probe"])).toEqual({
        hotReload: null,
      });
    }
    process.env.HACK_NATIVE_HOT_RELOAD = "";
    expect(await ask(up)).toEqual({ hotReload: null });
    const spawns = async () =>
      (await readFile(join(runtime.home, "hot-reload-spawns"), "utf8")).length;
    const before = await spawns();
    for (const value of ["ON", "true", "1", " off"]) {
      process.env.HACK_NATIVE_HOT_RELOAD = value;
      await expect(ask(up)).rejects.toMatchObject({
        code: "E_CONFIG_INVALID",
        message: "HACK_NATIVE_HOT_RELOAD must be auto, on or off.",
      });
      // Other commands do not read the setting and are not refused for it.
      expect(await ask(["runtime", "status", "hot-reload-probe"])).toEqual({
        hotReload: null,
      });
    }
    expect(await spawns()).toBe(before + 4);
  } finally {
    if (prior === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_HOT_RELOAD");
    } else {
      process.env.HACK_NATIVE_HOT_RELOAD = prior;
    }
  }
});

test("the admission reuse bound crosses the subprocess boundary for runtime up only, and a bad value never starts the runtime", async () => {
  const runtime = await fixture();
  const name = "HACK_NATIVE_ADMISSION_REUSE_SECONDS";
  const prior = {
    bound: process.env[name],
    hotReload: process.env.HACK_NATIVE_HOT_RELOAD,
  };
  const up = ["runtime", "up", "admission-reuse-probe", "--json"];
  const others = [
    ["runtime", "status", "admission-reuse-probe"],
    ["runtime", "down", "admission-reuse-probe"],
    ["project", "plan", "admission-reuse-probe"],
  ];
  const ask = (args: string[]) =>
    invokeNativeRuntime({ runtime, cwd: runtime.home, args });
  const none = { admissionReuse: null, hotReload: null };
  try {
    Reflect.deleteProperty(process.env, "HACK_NATIVE_HOT_RELOAD");
    Reflect.deleteProperty(process.env, name);
    expect(await ask(up)).toEqual(none);
    // 0 turns reuse off in the runtime, so it must arrive, not be dropped.
    for (const value of ["0", "60", "600", "000600"]) {
      process.env[name] = value;
      expect(await ask(up)).toEqual({ ...none, admissionReuse: value });
      // No other runtime command receives it.
      for (const other of others) {
        expect(await ask(other)).toEqual(none);
      }
    }
    // The two settings travel together and neither displaces the other.
    process.env.HACK_NATIVE_HOT_RELOAD = "off";
    expect(await ask(up)).toEqual({
      admissionReuse: "000600",
      hotReload: "off",
    });
    Reflect.deleteProperty(process.env, "HACK_NATIVE_HOT_RELOAD");
    process.env[name] = "";
    expect(await ask(up)).toEqual(none);
    const spawns = async () =>
      (await readFile(join(runtime.home, "admission-reuse-spawns"), "utf8"))
        .length;
    const before = await spawns();
    const bad = ["-1", "601", "1.5", "60s", " 60", "1000000", "\u0666\u0660"];
    for (const value of bad) {
      process.env[name] = value;
      await expect(ask(up)).rejects.toMatchObject({
        code: "E_CONFIG_INVALID",
        message: `${name} must be a whole number of seconds from 0 to 600; 0 turns reuse off. A larger value is refused, not reduced to 600.`,
      });
      // Other commands do not read the setting and are not refused for it.
      expect(await ask(others[0] ?? [])).toEqual(none);
    }
    // Only the status requests started a process: no refused up did.
    expect(await spawns()).toBe(before + bad.length);
  } finally {
    for (const [key, value] of [
      [name, prior.bound],
      ["HACK_NATIVE_HOT_RELOAD", prior.hotReload],
    ] as const) {
      if (value === undefined) {
        Reflect.deleteProperty(process.env, key);
      } else {
        process.env[key] = value;
      }
    }
  }
});

test("the VM backend selector and path overrides reach runtime, graph and direct-vmm subprocesses", async () => {
  const runtime = await fixture();
  const keys = [
    "HACK_NATIVE_VMM",
    "HACK_VMM_BINARY",
    "HACK_VMM_LIBKRUN",
  ] as const;
  const prior = Object.fromEntries(
    keys.map((key) => [key, process.env[key]])
  ) as Record<(typeof keys)[number], string | undefined>;
  const up = ["runtime", "up", "vmm-backend-probe", "--json"];
  const poolRequests = [
    ["runtime", "status", "vmm-backend-probe"],
    ["runtime", "down", "vmm-backend-probe"],
    ["runtime", "ensure-image", "vmm-backend-probe"],
    ["graph", "status", "vmm-backend-probe"],
    ["direct-vmm", "ps", "vmm-backend-probe"],
  ];
  const projectPlan = ["project", "plan", "vmm-backend-probe"];
  const ask = (args: string[]) =>
    invokeNativeRuntime({ runtime, cwd: runtime.home, args });
  const none = { vmm: null, vmmBinary: null, vmmLibkrun: null };
  try {
    for (const key of keys) {
      Reflect.deleteProperty(process.env, key);
    }
    // Unset uses default hack-vmm with no overrides set.
    expect(await ask(up)).toEqual(none);

    // Explicit `hack-vmm` forwards selector + binary + libkrun overrides to
    // runtime lifecycle and direct-vmm commands, not project plan.
    process.env.HACK_NATIVE_VMM = "hack-vmm";
    process.env.HACK_VMM_BINARY = "/opt/hack/bin/hack-vmm";
    process.env.HACK_VMM_LIBKRUN = "/opt/hack/lib/libkrun.dylib";
    expect(await ask(up)).toEqual({
      vmm: "hack-vmm",
      vmmBinary: "/opt/hack/bin/hack-vmm",
      vmmLibkrun: "/opt/hack/lib/libkrun.dylib",
    });
    for (const cmd of poolRequests) {
      expect(await ask(cmd)).toEqual({
        vmm: "hack-vmm",
        vmmBinary: "/opt/hack/bin/hack-vmm",
        vmmLibkrun: "/opt/hack/lib/libkrun.dylib",
      });
    }
    expect(await ask(projectPlan)).toEqual(none);

    // Empty string acts like unset (default hack-vmm, still forwarding binary/libkrun overrides).
    process.env.HACK_NATIVE_VMM = "";
    expect(await ask(up)).toEqual({
      vmm: null,
      vmmBinary: "/opt/hack/bin/hack-vmm",
      vmmLibkrun: "/opt/hack/lib/libkrun.dylib",
    });

    // Invalid HACK_NATIVE_VMM values (including removed 'smolvm') fail closed before spawning any subprocess.
    const spawns = async () =>
      (await readFile(join(runtime.home, "vmm-backend-spawns"), "utf8")).length;
    const before = await spawns();
    const bad = ["bogus", "HACK-VMM", "smolvm", " smolvm", "libkrun"];
    for (const value of bad) {
      process.env.HACK_NATIVE_VMM = value;
      await expect(ask(up)).rejects.toMatchObject({
        code: "E_CONFIG_INVALID",
        message:
          "HACK_NATIVE_VMM must be 'hack-vmm' (or unset); 'smolvm' has been removed.",
      });
      await expect(
        ask(["graph", "status", "vmm-backend-probe"])
      ).rejects.toMatchObject({ code: "E_CONFIG_INVALID" });
      expect(await ask(projectPlan)).toEqual(none);
    }
    // The project plan probes account for every subprocess.
    expect(await spawns()).toBe(before + bad.length);
  } finally {
    for (const key of keys) {
      const value = prior[key];
      if (value === undefined) {
        Reflect.deleteProperty(process.env, key);
      } else {
        process.env[key] = value;
      }
    }
  }
});

test("HACK-2418: a failed provider command shows the provider's own last line, validated here whatever the runtime sent", async () => {
  const runtime = await fixture();
  const failure = async (...args: string[]) =>
    (
      (await invokeNativeRuntime({ runtime, cwd: runtime.home, args }).catch(
        (caught: unknown) => caught
      )) as Error
    ).message;
  // No fixed message: the line is the note, and the runtime's own text never is.
  expect(await failure("provider-line")).toBe(
    "Native runtime request failed (provider_command_failed); inspect owned state before retrying. Runtime: The provider's own error: Error: machine not found"
  );
  expect(await failure("provider-line")).not.toContain(
    "synthetic-secret-diagnostic"
  );
  // A fixed message keeps its place and the line follows it.
  expect(await failure("provider-line-stalled")).toBe(
    "Native runtime request failed (provider_boot_stalled); inspect owned state before retrying. Runtime: The provider's own error: Error: agent did not become ready within 30 seconds: no boot progress for 30 seconds".replace(
      "Runtime: ",
      "Runtime: The provider ended the start: the VM made no boot progress within the provider's limit. "
    )
  );
  // Together they stay one bounded line: the fixed sentence whole, the line cut to what is left.
  const cut = await failure("provider-line-long-fixed");
  const note = cut.slice(cut.indexOf("Runtime: ") + "Runtime: ".length);
  expect(note.length).toBeLessThanOrEqual(400);
  expect(note.startsWith("F".repeat(330))).toBe(true);
  expect(note.endsWith("...")).toBe(true);
  expect(note).toContain("The provider's own error: LLL");
  // No room for a useful part of the line: the fixed sentence alone.
  expect(await failure("provider-line-full-fixed")).toBe(
    `Native runtime request failed (provider_boot_stalled); inspect owned state before retrying. Runtime: ${"F".repeat(380)}`
  );
  // The user's home and temporary directory are replaced here too.
  const home = await failure("provider-line-home");
  expect(home).toContain("open ~/native/x.sock and ");
  expect(home).not.toContain(process.env.HOME ?? "/nonexistent-home");
  // The line belongs to provider failures only: with any other code it is ignored.
  const other = await failure("provider-line-other-code");
  expect(other).toContain("Pinned image architecture");
  expect(other).not.toContain("provider's own error");
  expect(other).not.toContain("synthetic-token-value");
  // Printable is not the same as safe: the usual shapes of a credential and
  // long identifiers are redacted here, whatever the runtime did.
  expect(await failure("provider-line-hostile")).toBe(
    "Native runtime request failed (provider_command_failed); inspect owned state before retrying. Runtime: The provider's own error: pull https://<credentials>@registry.example/v2 Authorization: Bearer <value> TOKEN=<value> vm <id> port=8080"
  );
  // A short value is not safe by being short: only a short number or a fixed
  // word stays after an equals sign.
  expect(await failure("provider-line-short-values")).toBe(
    "Native runtime request failed (provider_command_failed); inspect owned state before retrying. Runtime: The provider's own error: start failed PASSWORD=<value> --password=<value> TOKEN=<value> https://<credentials>@registry.example/v2?scope=<value> port=8080 debug=true left= pin=<value>"
  );
  // Every URL in a token loses its credentials, and a password may hold an at sign.
  expect(await failure("provider-line-urls")).toBe(
    "Native runtime request failed (provider_command_failed); inspect owned state before retrying. Runtime: The provider's own error: mirrors https://<credentials>@a.example,https://<credentials>@b.example/x failed https://b.example/user@host https://<credentials>@c.example?token=<value> 1://<credentials>@d.example#x@y"
  );
  // Runs of spaces and quoted URLs do not get a credential through.
  expect(await failure("provider-line-spaced")).toBe(
    'Native runtime request failed (provider_command_failed); inspect owned state before retrying. Runtime: The provider\'s own error: Authorization: Bearer <value> then "https://<credentials>@registry.example/v2" done'
  );
  // Redaction can lengthen a line; what is shown stays within the bound.
  const expanded = await failure("provider-line-expanding");
  const shown = expanded.slice(expanded.indexOf("own error: ") + 11);
  expect(shown.length).toBe(200);
  expect(shown.endsWith("...")).toBe(true);
  expect(shown).not.toContain("a@b");
  // A line that ends in a line break is not one line.
  for (const ending of ["lf", "cr", "crlf"]) {
    expect(await failure("provider-line-trailing", ending)).toBe(
      "Native runtime request failed (provider_command_failed); inspect owned state before retrying."
    );
  }
  // Anything but one bounded printable line is dropped whole.
  for (const kind of [
    "unsafe-newline",
    "unsafe-escape",
    "unsafe-long",
    "unsafe-unicode",
    "unsafe-empty",
    "unsafe-number",
  ]) {
    expect(await failure("provider-line-unsafe", kind)).toBe(
      "Native runtime request failed (provider_command_failed); inspect owned state before retrying."
    );
  }
});

bunTest(
  "HACK-2724: a start's lease wait report survives split stderr, and the refusal keeps the holder",
  async () => {
    const runtime = await fixture();
    const holders: string[] = [];
    const error = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["lease-wait-fixture"],
      onLeaseWait: (holder) => holders.push(holder),
    }).catch((failure: unknown) => failure);
    // One begin per wait; the end line is consumed without a report.
    expect(holders).toEqual(["project-stop"]);
    expect(error).toBeInstanceOf(NativeRuntimeRequestError);
    expect((error as NativeRuntimeRequestError).nativeCode).toBe(
      "provider_busy"
    );
    expect((error as NativeRuntimeRequestError).nativeMessage).toBe(
      "Provider lease acquisition refused; recorded holder: project stop; no operation was admitted."
    );
    // Without a reporter the runtime is not asked to report at all.
    const unrequested = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["lease-wait-fixture"],
    }).catch((failure: unknown) => failure);
    expect((unrequested as NativeRuntimeRequestError).nativeCode).toBe(
      "lease_wait_unrequested"
    );
    // Image and lease lines interleave without losing the refusal.
    const wait: boolean[] = [];
    const interleaved = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["lease-image-fixture"],
      onImageWait: (waiting) => wait.push(waiting),
      onLeaseWait: (holder) => holders.push(holder),
    }).catch((failure: unknown) => failure);
    expect(wait).toEqual([true, false]);
    expect(holders).toEqual(["project-stop", "start"]);
    expect((interleaved as NativeRuntimeRequestError).nativeCode).toBe(
      "provider_busy"
    );
  }
);

bunTest(
  "HACK-2724: only well-formed leading lease-wait lines are consumed",
  () => {
    const holders: string[] = [];
    const report = (holder: string) => holders.push(holder);
    expect(
      takeLeaseWaitLines(
        'hack.lease-wait:begin cleanup\nhack.lease-wait:end\n{"code":"x"}',
        report
      )
    ).toBe('{"code":"x"}');
    // A partial line waits for the rest of its bytes.
    expect(takeLeaseWaitLines("hack.lease-wait:beg", report)).toBe(
      "hack.lease-wait:beg"
    );
    // A malformed token or other leading text stops the scan untouched.
    expect(
      takeLeaseWaitLines("hack.lease-wait:begin Project Stop\n{}", report)
    ).toBe("hack.lease-wait:begin Project Stop\n{}");
    expect(takeLeaseWaitLines('{"code":"x"}', report)).toBe('{"code":"x"}');
    expect(holders).toEqual(["cleanup"]);
  }
);

bunTest(
  "image wait markers survive split stderr and preserve the final refusal",
  async () => {
    const runtime = await fixture();
    const wait: boolean[] = [];
    const error = await invokeNativeRuntime({
      runtime,
      cwd: runtime.home,
      args: ["image-wait-fixture"],
      onImageWait: (waiting) => wait.push(waiting),
    }).catch((failure: unknown) => failure);
    expect(wait).toEqual([true, false]);
    expect(error).toBeInstanceOf(NativeRuntimeRequestError);
    expect((error as NativeRuntimeRequestError).nativeCode).toBe(
      "image_tag_download_busy"
    );
  }
);

bunTest(
  "a project larger than this pool gets a fresh-home command while other bridge conflicts keep their own diagnostic",
  () => {
    const message = nativeFailureMessage({
      code: "bridge_conflict",
      message:
        "Existing pool has insufficient bridge capacity. No resize or replacement was attempted.",
    });
    expect(message).toContain(
      'export HACK_NATIVE_HOME="$(mktemp -d "$HOME/hack-native-XXXXXX")"'
    );
    expect(message).toContain("then hack native setup and hack up -d");
    expect(
      nativeFailureMessage({
        code: "bridge_conflict",
        message: "Bridge ownership changed before the operation lock.",
      })
    ).not.toContain("fresh volumes");
  }
);

const TEST_SERVICE_BUILD_ID = "a1".repeat(32);

bunTest(
  "hack-runtime-service Unix-socket fast-path serves read-only RPCs without spawning the CLI binary",
  async () => {
    const { mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const seenOps: string[] = [];
    let connections = 0;
    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };

    const server = createServer((socket) => {
      connections += 1;
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
            args?: Record<string, unknown>;
          };
          buf = buf.subarray(4 + len);
          seenOps.push(req.op);
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  schema: "hack.runtime.service.hello.v1",
                  frame: 1,
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: [
                    { name: "hello", versions: [1] },
                    { name: "runtime.status", versions: [1] },
                    { name: "runtime.admit_images", versions: [1] },
                    { name: "graph.status", versions: [1] },
                  ],
                },
              })
            );
            continue;
          }
          if (req.op === "runtime.status") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  ok: true,
                  value: { phase: "running", via: "service" },
                },
              })
            );
            continue;
          }
          if (req.op === "graph.status") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  ok: true,
                  value: { phase: "ready-observed", run: req.args?.run_id },
                },
              })
            );
            continue;
          }
          if (req.op === "runtime.admit_images") {
            const refs = (req.args?.references ?? []) as string[];
            if (refs.includes("localhost:5000/secret:1")) {
              socket.write(
                encodeFrame({
                  id: req.id,
                  ok: true,
                  result: {
                    ok: false,
                    error: {
                      code: "registry_image",
                      message: "Local registry refused.",
                    },
                  },
                })
              );
              continue;
            }
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  ok: true,
                  value: refs.map((reference) => ({
                    reference: `docker.io/library/${reference}`,
                    kind: "docker_hub",
                  })),
                },
              })
            );
          }
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    // Failing CLI stub with matching build_id marker proves the CLI subprocess is never spawned.
    const unspawnableBinary = join(home, "never-spawn.sh");
    await writeFile(
      unspawnableBinary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nexit 99\n`,
      { mode: 0o700 }
    );
    await chmod(unspawnableBinary, 0o700);
    try {
      const unspawnable = { binary: unspawnableBinary, home };
      const status = await invokeNativeRuntime({
        runtime: unspawnable,
        cwd: home,
        args: ["runtime", "status", "--json"],
      });
      expect(status).toEqual({ phase: "running", via: "service" });

      const runId = "a".repeat(32);
      const graphStatus = await invokeNativeRuntime({
        runtime: unspawnable,
        cwd: home,
        args: ["graph", "status", "--run-id", runId, "--json"],
      });
      expect(graphStatus).toEqual({ phase: "ready-observed", run: runId });

      const singleAdmit = await invokeNativeRuntime({
        runtime: unspawnable,
        cwd: home,
        args: [
          "runtime",
          "admit-image",
          "--reference",
          "alpine:3.21",
          "--json",
        ],
      });
      expect(singleAdmit).toEqual({
        reference: "docker.io/library/alpine:3.21",
        kind: "docker_hub",
      });

      const batchAdmit = await invokeNativeRuntime({
        runtime: unspawnable,
        cwd: home,
        args: ["runtime", "admit-images", "--json"],
        privateInput: new TextEncoder().encode(
          JSON.stringify(["alpine:3.21", "nginx:1.27"])
        ),
      });
      expect(batchAdmit).toEqual([
        { reference: "docker.io/library/alpine:3.21", kind: "docker_hub" },
        { reference: "docker.io/library/nginx:1.27", kind: "docker_hub" },
      ]);

      // CandidateError from service propagates as NativeRuntimeRequestError.
      const refusal = await invokeNativeRuntime({
        runtime: unspawnable,
        cwd: home,
        args: [
          "runtime",
          "admit-image",
          "--reference",
          "localhost:5000/secret:1",
          "--json",
        ],
      }).catch((error: unknown) => error);
      expect(refusal).toBeInstanceOf(NativeRuntimeRequestError);
      expect((refusal as NativeRuntimeRequestError).nativeCode).toBe(
        "registry_image"
      );

      // Persistent connection pooling: all 5 sequential RPCs reuse 1 socket & 1 hello.
      expect(connections).toBe(1);
      expect(seenOps.filter((op) => op === "hello")).toHaveLength(1);
      expect(seenOps).toContain("runtime.status");
      expect(seenOps).toContain("graph.status");
      expect(seenOps).toContain("runtime.admit_images");
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service client transparently falls back to CLI on draining, unsupported op, insecure perms, or disable flag",
  async () => {
    const { mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-fb-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    // Stand-in CLI binary that echoes fallback JSON.
    const binary = join(home, "fake-runtime.sh");
    await writeFile(
      binary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nprintf '{"via":"cli-fallback"}\\n'\n`,
      { mode: 0o700 }
    );
    await chmod(binary, 0o700);

    let mode: "draining" | "no-op" = "draining";
    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };
    const server = createServer((socket) => {
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
          };
          buf = buf.subarray(4 + len);
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops:
                    mode === "no-op"
                      ? [{ name: "hello", versions: [1] }]
                      : [
                          { name: "hello", versions: [1] },
                          { name: "runtime.status", versions: [1] },
                        ],
                },
              })
            );
            continue;
          }
          socket.write(
            encodeFrame({
              id: req.id,
              ok: false,
              error: {
                code: "E_SERVICE_DRAINING",
                message: "The service is stopping.",
                admitted: false,
              },
            })
          );
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    const runtime = { binary, home };
    const previousDisable = process.env.HACK_NATIVE_SERVICE_DISABLE;
    const previousMode = process.env.HACK_NATIVE_RUNTIME_SERVICE;
    try {
      // 1. Draining refusal -> fallback to CLI.
      mode = "draining";
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "cli-fallback" });

      // 2. Service does not advertise op -> fallback to CLI.
      mode = "no-op";
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "cli-fallback" });

      // 3. Insecure directory permissions (0o755) -> ignored, falls back to CLI.
      await chmod(serviceDir, 0o755);
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "cli-fallback" });
      await chmod(serviceDir, 0o700);

      // 4. Explicit disable env -> skips socket, uses CLI.
      process.env.HACK_NATIVE_SERVICE_DISABLE = "1";
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "cli-fallback" });
      Reflect.deleteProperty(process.env, "HACK_NATIVE_SERVICE_DISABLE");

      // 5. HACK_NATIVE_RUNTIME_SERVICE=0 opt-out -> skips socket, uses CLI.
      process.env.HACK_NATIVE_RUNTIME_SERVICE = "0";
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "cli-fallback" });
    } finally {
      if (previousDisable === undefined) {
        Reflect.deleteProperty(process.env, "HACK_NATIVE_SERVICE_DISABLE");
      } else {
        process.env.HACK_NATIVE_SERVICE_DISABLE = previousDisable;
      }
      if (previousMode === undefined) {
        Reflect.deleteProperty(process.env, "HACK_NATIVE_RUNTIME_SERVICE");
      } else {
        process.env.HACK_NATIVE_RUNTIME_SERVICE = previousMode;
      }
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service routes expanded read-only ops over one pooled connection and recovers after disconnect",
  async () => {
    const { mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-exp-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const binary = join(home, "fake-cli.sh");
    await writeFile(
      binary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nprintf '{"via":"cli"}\\n'\n`,
      {
        mode: 0o700,
      }
    );
    await chmod(binary, 0o700);

    const seen: { op: string; args?: Record<string, unknown> }[] = [];
    let connections = 0;
    let lastSocket: import("node:net").Socket | undefined;
    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };
    const advertisedOps = [
      "hello",
      "runtime.setup_inspect",
      "runtime.check_project_share",
      "runtime.managed_hostname_authority",
      "graph.inspect",
      "graph.logs",
      "graph.retained_preflight",
      "graph.restore_selection",
      "graph.source_compatibility",
      "graph.foreground_owner",
      "graph.sleep",
      "graph.wake",
      "graph.cleanup",
      "project.plan",
      "project.source_size",
    ];
    let forceLeaseFallback = false;
    let loseLogReply = false;
    const server = createServer((socket) => {
      connections += 1;
      lastSocket = socket;
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
            args?: Record<string, unknown>;
          };
          buf = buf.subarray(4 + len);
          seen.push({ op: req.op, args: req.args });
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: advertisedOps.map((name) => ({ name, versions: [1] })),
                },
              })
            );
            continue;
          }
          if (loseLogReply && req.op === "graph.logs") {
            socket.destroy();
            return;
          }
          if (forceLeaseFallback && req.args?.report_lease_wait === true) {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: false,
                error: {
                  code: "E_LEASE_WAIT_FALLBACK",
                  message:
                    "Contended lease requires direct CLI wait reporting.",
                  admitted: false,
                },
              })
            );
            continue;
          }
          socket.write(
            encodeFrame({
              id: req.id,
              ok: true,
              result: {
                ok: true,
                value: { op: req.op, args: req.args },
              },
            })
          );
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    const runtime = { binary, home };
    const runId = "b".repeat(32);
    const hash = "c".repeat(64);
    const noopLeaseWait = () => {};
    try {
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "setup", "inspect", "--json", "--quiescence"],
        })
      ).toEqual({ op: "runtime.setup_inspect", args: { quiescence: true } });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "check-project-share",
            "--project-share",
            home,
            "--unfiltered-source",
            "--bridge-demand",
            JSON.stringify({ ports: 1 }),
            "--json",
          ],
        })
      ).toEqual({
        op: "runtime.check_project_share",
        args: {
          project_share: home,
          unfiltered_source: true,
          bridge_demand: { ports: 1 },
        },
      });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "managed-hostname-authority", "--json"],
        })
      ).toEqual({ op: "runtime.managed_hostname_authority", args: {} });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "inspect", "--run-id", runId, "--json"],
        })
      ).toEqual({ op: "graph.inspect", args: { run_id: runId } });

      const logs = [
        "graph",
        "logs",
        "--run-id",
        runId,
        "--service",
        "web",
        "--tail",
        "50",
        "--json",
      ];
      for (const tail of [1, 50, 1000]) {
        const args = logs.with(7, String(tail));
        expect(await invokeNativeRuntime({ runtime, cwd: home, args })).toEqual(
          {
            op: "graph.logs",
            args: { run_id: runId, service: "web", tail },
          }
        );
      }
      for (const args of [
        logs.with(1, "logs-follow"),
        logs.with(3, "bad"),
        logs.with(5, "../web"),
        logs.with(7, "0"),
        logs.with(7, "1001"),
        logs.with(7, "1.0"),
        logs.slice(0, -1),
        [...logs, "--follow"],
      ]) {
        expect(await invokeNativeRuntime({ runtime, cwd: home, args })).toEqual(
          {
            via: "cli",
          }
        );
      }
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: logs,
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({ via: "cli" });
      expect(seen.filter((entry) => entry.op === "graph.logs")).toHaveLength(3);

      // `--startup-wait` routes over `graph.inspect` with `startup_wait: true`,
      // and passes `report_lease_wait: true` when `onLeaseWait` is set.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "graph",
            "inspect",
            "--run-id",
            runId,
            "--startup-wait",
            "--json",
          ],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({
        op: "graph.inspect",
        args: {
          run_id: runId,
          startup_wait: true,
          report_lease_wait: true,
        },
      });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "retained-preflight", "--run-id", runId, "--json"],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({
        op: "graph.retained_preflight",
        args: { run_id: runId, report_lease_wait: true },
      });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "restore-selection", "--run-id", runId, "--json"],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({
        op: "graph.restore_selection",
        args: { run_id: runId, report_lease_wait: true },
      });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "graph",
            "source-compatibility",
            "--project",
            home,
            "--file",
            ".hack/docker-compose.yml",
            "--branch",
            "feat",
            "--profile",
            "dev",
            "--normalized-file",
            join(home, "norm.json"),
            "--expect-original",
            hash,
            "--expect-namespace",
            hash,
            "--expect-plan",
            hash,
            "--run-id",
            runId,
            "--json",
          ],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({
        op: "graph.source_compatibility",
        args: {
          run_id: runId,
          project: home,
          file: ".hack/docker-compose.yml",
          branch: "feat",
          profiles: ["dev"],
          normalized_file: join(home, "norm.json"),
          expect_original: hash,
          expect_namespace: hash,
          expect_plan: hash,
          report_lease_wait: true,
        },
      });

      // Ops without lease-wait support still stay on CLI when `onLeaseWait` is passed.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "managed-hostname-authority", "--json"],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({ via: "cli" });

      // `E_LEASE_WAIT_FALLBACK` falls back to CLI while keeping the pooled session open.
      forceLeaseFallback = true;
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "graph",
            "inspect",
            "--run-id",
            runId,
            "--startup-wait",
            "--json",
          ],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({ via: "cli" });
      forceLeaseFallback = false;

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "foreground-owner", "--run-id", runId, "--json"],
        })
      ).toEqual({ op: "graph.foreground_owner", args: { run_id: runId } });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "sleep", "--run-id", runId, "--json"],
        })
      ).toEqual({ op: "graph.sleep", args: { run_id: runId } });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "wake", "--run-id", runId, "--json"],
        })
      ).toEqual({ op: "graph.wake", args: { run_id: runId } });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "cleanup", "--run-id", runId, "--json"],
        })
      ).toEqual({ op: "graph.cleanup", args: { run_id: runId } });

      // Cleanup variants with extra flags or lease-wait reporting stay on direct CLI.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "graph",
            "cleanup",
            "--run-id",
            runId,
            "--remove-data",
            "--json",
          ],
        })
      ).toEqual({ via: "cli" });
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "graph",
            "cleanup",
            "--run-id",
            runId,
            "--cancel-append",
            "--json",
          ],
        })
      ).toEqual({ via: "cli" });
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "cleanup", "--run-id", runId, "--json"],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({ via: "cli" });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "project",
            "plan",
            "--project",
            home,
            "--file",
            ".hack/docker-compose.yml",
            "--branch",
            "feat",
            "--profile",
            "dev",
            "--start-managed-service",
            "web",
            "--normalized-file",
            join(home, "norm.json"),
            "--expect-original",
            hash,
            "--expect-namespace",
            hash,
            "--json",
          ],
        })
      ).toEqual({
        op: "project.plan",
        args: {
          project: home,
          file: ".hack/docker-compose.yml",
          branch: "feat",
          profiles: ["dev"],
          start_managed_services: ["web"],
          normalized_file: join(home, "norm.json"),
          expect_original: hash,
          expect_namespace: hash,
        },
      });

      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["project", "source-size", "--project", home, "--json"],
        })
      ).toEqual({ op: "project.source_size", args: { project: home } });

      expect(connections).toBe(1);
      expect(seen.filter((entry) => entry.op === "hello")).toHaveLength(1);

      // Simulate server dropping the idle connection; client evicts and reconnects transparently.
      lastSocket?.destroy();
      await new Promise((resolve) => setTimeout(resolve, 25));
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "managed-hostname-authority", "--json"],
        })
      ).toEqual({ op: "runtime.managed_hostname_authority", args: {} });
      expect(connections).toBe(2);
      expect(seen.filter((entry) => entry.op === "hello")).toHaveLength(2);

      // Once sent, do not silently select another container after a lost reply.
      loseLogReply = true;
      const failure = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: logs,
      }).catch((error: unknown) => error);
      expect(failure).toBeInstanceOf(NativeRuntimeRequestError);
      expect((failure as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      expect(seen.filter((entry) => entry.op === "graph.logs")).toHaveLength(4);

      // A service from the previous build does not advertise this operation.
      advertisedOps.splice(advertisedOps.indexOf("graph.logs"), 1);
      expect(
        await invokeNativeRuntime({ runtime, cwd: home, args: logs })
      ).toEqual({ via: "cli" });
      expect(seen.filter((entry) => entry.op === "graph.logs")).toHaveLength(4);
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service on-demand auto-start connects via notify-fd 3 and falls back cleanly on refusal",
  async () => {
    const { mkdir, writeFile } = await import("node:fs/promises");
    const home = await mkdtemp(join("/tmp", "hsvc-auto-"));
    roots.push(home);
    await mkdir(join(home, ".hack-local", "run"), {
      recursive: true,
      mode: 0o700,
    });

    const pidFile = join(home, "server.pid");
    const statsFile = join(home, "stats.json");
    const mockScript = join(home, "mock-service.ts");
    await writeFile(
      mockScript,
      `
import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";

const args = process.argv.slice(2);
const rootIdx = args.indexOf("--candidate-root");
const home = rootIdx >= 0 ? args[rootIdx + 1] : process.cwd();
const isServe = args.includes("service") && args.includes("serve");
if (!isServe) {
  process.stdout.write(JSON.stringify({ via: "cli-fallback" }) + "\\n");
  process.exit(0);
}
if (process.env.MOCK_REFUSE === "1") {
  writeFileSync(3, JSON.stringify({ refused: { code: "service_io" } }) + "\\n");
  process.exit(1);
}
const serviceDir = join(home, ".hack-local", "run", "service");
mkdirSync(serviceDir, { recursive: true, mode: 0o700 });
chmodSync(serviceDir, 0o700);
const sock = join(serviceDir, "hack-runtime.sock");
const stats = { connections: 0, hellos: 0, calls: 0 };
const saveStats = () => writeFileSync(${JSON.stringify(statsFile)}, JSON.stringify(stats));
const encodeFrame = (payload: unknown): Buffer => {
  const body = Buffer.from(JSON.stringify(payload), "utf8");
  const frame = Buffer.alloc(4 + body.byteLength);
  frame.writeUInt32BE(body.byteLength, 0);
  body.copy(frame, 4);
  return frame;
};
const server = createServer((socket) => {
  stats.connections += 1;
  saveStats();
  let buf = Buffer.alloc(0);
  socket.on("data", (chunk: Buffer) => {
    buf = Buffer.concat([buf, chunk]);
    while (buf.byteLength >= 4) {
      const len = buf.readUInt32BE(0);
      if (buf.byteLength < 4 + len) return;
      const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as { id: string; op: string };
      buf = buf.subarray(4 + len);
      if (req.op === "hello") {
        stats.hellos += 1;
        saveStats();
        socket.write(encodeFrame({
          id: req.id,
          ok: true,
          result: {
            service: { build_id: ${JSON.stringify(TEST_SERVICE_BUILD_ID)} },
            ops: [{ name: "hello", versions: [1] }, { name: "runtime.status", versions: [1] }],
          },
        }));
      } else {
        stats.calls += 1;
        saveStats();
        socket.write(encodeFrame({
          id: req.id,
          ok: true,
          result: { ok: true, value: { phase: "running", via: "autostart-service" } },
        }));
      }
    }
  });
});
server.listen(sock, () => {
  chmodSync(sock, 0o600);
  writeFileSync(${JSON.stringify(pidFile)}, String(process.pid));
  writeFileSync(3, JSON.stringify({ listening: { pid: process.pid } }) + "\\n");
});
setTimeout(() => process.exit(0), 5000).unref();
`,
      { mode: 0o700 }
    );
    const binary = join(home, "mock-hack-native.sh");
    await writeFile(
      binary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nexec "${process.execPath}" "${mockScript}" "$@"\n`,
      { mode: 0o700 }
    );
    await chmod(binary, 0o700);

    const previousMode = process.env.HACK_NATIVE_RUNTIME_SERVICE;
    process.env.HACK_NATIVE_RUNTIME_SERVICE = "1";
    const runtime = { binary, home };
    try {
      const first = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["runtime", "status", "--json"],
      });
      const second = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["runtime", "status", "--json"],
      });
      expect(first).toEqual({ phase: "running", via: "autostart-service" });
      expect(second).toEqual({ phase: "running", via: "autostart-service" });

      const stats = JSON.parse(await readFile(statsFile, "utf8")) as {
        connections: number;
        hellos: number;
        calls: number;
      };
      expect(stats).toEqual({ connections: 1, hellos: 1, calls: 2 });

      // Refusal on notify-fd 3 falls back immediately to one-shot CLI without hanging.
      const refusedHome = await mkdtemp(join("/tmp", "hsvc-ref-"));
      roots.push(refusedHome);
      await mkdir(join(refusedHome, ".hack-local", "run"), {
        recursive: true,
        mode: 0o700,
      });
      const refuseBinary = join(refusedHome, "refuse-hack-native.sh");
      await writeFile(
        refuseBinary,
        `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nMOCK_REFUSE=1 exec "${process.execPath}" "${mockScript}" "$@"\n`,
        { mode: 0o700 }
      );
      await chmod(refuseBinary, 0o700);
      expect(
        await invokeNativeRuntime({
          runtime: { binary: refuseBinary, home: refusedHome },
          cwd: refusedHome,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "cli-fallback" });
    } finally {
      closeNativeServicePool();
      if (previousMode === undefined) {
        Reflect.deleteProperty(process.env, "HACK_NATIVE_RUNTIME_SERVICE");
      } else {
        process.env.HACK_NATIVE_RUNTIME_SERVICE = previousMode;
      }
      try {
        const pid = Number.parseInt(await readFile(pidFile, "utf8"), 10);
        if (Number.isInteger(pid) && pid > 0) {
          process.kill(pid, "SIGTERM");
        }
      } catch {
        // Already exited.
      }
    }
  }
);

bunTest(
  "hack-runtime-service routes runtime.up_warm and image.ensure_warm with session-preserving fallback",
  async () => {
    const { mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-warm-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const seen: { op: string; args: unknown }[] = [];
    let connections = 0;
    let forceFullUp = false;
    let forceFullImageEnsure = false;

    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };

    const server = createServer((socket) => {
      connections += 1;
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
            args?: unknown;
          };
          buf = buf.subarray(4 + len);
          seen.push({ op: req.op, args: req.args });
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: [
                    { name: "hello", versions: [1] },
                    { name: "runtime.up_warm", versions: [1] },
                    { name: "image.ensure_warm", versions: [1] },
                    { name: "runtime.status", versions: [1] },
                    { name: "graph.status", versions: [1] },
                  ],
                },
              })
            );
            continue;
          }
          if (req.op === "runtime.up_warm" && forceFullUp) {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: false,
                error: {
                  code: "E_NEEDS_FULL_UP",
                  message: "Runtime requires full startup.",
                  admitted: false,
                },
              })
            );
            continue;
          }
          if (req.op === "image.ensure_warm" && forceFullImageEnsure) {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: false,
                error: {
                  code: "E_NEEDS_FULL_IMAGE_ENSURE",
                  message: "Image requires full ensure.",
                  admitted: false,
                },
              })
            );
            continue;
          }
          socket.write(
            encodeFrame({
              id: req.id,
              ok: true,
              result: {
                ok: true,
                value: { op: req.op, args: req.args },
              },
            })
          );
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);

    const cliFallback = join(home, "fake-cli.sh");
    // The fallback drains stdin like the real CLI. A child that exits 0 without
    // reading the private input fails delivery by design (EPIPE is rethrown), so a
    // fake that ignores stdin makes the fallback steps race.
    await writeFile(
      cliFallback,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\ncat >/dev/null\nif [ -n "$HACK_NATIVE_VMM" ]; then printf '{"via":"cli","vmm":"%s"}\\n' "$HACK_NATIVE_VMM"; else echo '{"via":"cli"}'; fi\n`,
      {
        mode: 0o700,
      }
    );
    await chmod(cliFallback, 0o700);

    const runtime = { binary: cliFallback, home };
    const noopLeaseWait = () => {};
    const noopImageWait = () => {};
    try {
      // 1. Warm runtime up with onLeaseWait routes to runtime.up_warm.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "up",
            "--profile",
            "development",
            "--project-share",
            home,
            "--unfiltered-source",
            "--minimum-bridge-sockets",
            "2",
            "--internet",
            "--json",
          ],
          onLeaseWait: noopLeaseWait,
        })
      ).toEqual({
        op: "runtime.up_warm",
        args: {
          profile: "development",
          project_share: home,
          unfiltered_source: true,
          minimum_bridges: 2,
          internet: true,
          report_lease_wait: true,
        },
      });

      // 2. E_NEEDS_FULL_UP falls back to CLI while keeping the pooled session open.
      forceFullUp = true;
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "up", "--profile", "development", "--json"],
        })
      ).toEqual({ via: "cli" });
      forceFullUp = false;

      // 3. Batch ensure-images with onImageWait routes to image.ensure_warm.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "ensure-images",
            "--json",
            "--image-tag-mode",
            "normal",
          ],
          privateInput: new TextEncoder().encode(
            JSON.stringify([["alpine:3.20", "native"]])
          ),
          onImageWait: noopImageWait,
        })
      ).toEqual({
        op: "image.ensure_warm",
        args: {
          jobs: [["alpine:3.20", "native"]],
          policy_flags: ["--image-tag-mode", "normal"],
        },
      });

      // 4. Single ensure-image with emulation and onImageWait routes to image.ensure_warm.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "ensure-image",
            "--reference",
            "alpine:3.20",
            "--emulation",
            "prefer-native",
            "--json",
          ],
          onImageWait: noopImageWait,
        })
      ).toEqual({
        op: "image.ensure_warm",
        args: {
          jobs: [["alpine:3.20", "prefer-native"]],
          policy_flags: [],
          single: true,
        },
      });

      // 4b. Single ensure-image with --report-download (HACK-3032) strips only
      // a single leading --report-download for image.ensure_warm (warm hits do
      // not download), while preserving any trailing or duplicate flag so
      // image_policy refuses it identically to CLI.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "ensure-image",
            "--reference",
            "alpine:3.20",
            "--json",
            "--report-download",
          ],
          onImageWait: noopImageWait,
        })
      ).toEqual({
        op: "image.ensure_warm",
        args: {
          jobs: [["alpine:3.20", "native"]],
          policy_flags: [],
          single: true,
        },
      });
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "ensure-image",
            "--reference",
            "alpine:3.20",
            "--emulation",
            "prefer-native",
            "--json",
            "--report-download",
            "--image-tag-mode",
            "offline",
          ],
          onImageWait: noopImageWait,
        })
      ).toEqual({
        op: "image.ensure_warm",
        args: {
          jobs: [["alpine:3.20", "prefer-native"]],
          policy_flags: ["--image-tag-mode", "offline"],
          single: true,
        },
      });
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "ensure-image",
            "--reference",
            "alpine:3.20",
            "--json",
            "--report-download",
            "--report-download",
          ],
          onImageWait: noopImageWait,
        })
      ).toEqual({
        op: "image.ensure_warm",
        args: {
          jobs: [["alpine:3.20", "native"]],
          policy_flags: ["--report-download"],
          single: true,
        },
      });

      // 5. E_NEEDS_FULL_IMAGE_ENSURE falls back to CLI while keeping the pooled session open.
      forceFullImageEnsure = true;
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "ensure-images", "--json"],
          privateInput: new TextEncoder().encode(
            JSON.stringify([["alpine:3.20", "native"]])
          ),
          onImageWait: noopImageWait,
        })
      ).toEqual({ via: "cli" });
      forceFullImageEnsure = false;

      // 6. --image-tag-mode refresh bypasses image.ensure_warm and runs CLI directly.
      const seenBeforeRefresh = seen.length;
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "runtime",
            "ensure-images",
            "--json",
            "--image-tag-mode",
            "refresh",
          ],
          privateInput: new TextEncoder().encode(
            JSON.stringify([["alpine:3.20", "native"]])
          ),
          onImageWait: noopImageWait,
        })
      ).toEqual({ via: "cli" });
      expect(seen.length).toBe(seenBeforeRefresh);

      const graphRun = "a".repeat(32);
      const graph = {
        runtime,
        cwd: home,
        args: ["graph", "status", "--run-id", graphRun, "--json"],
      };
      expect(await invokeNativeRuntime(graph)).toEqual({
        op: "graph.status",
        args: { run_id: graphRun },
      });

      // Explicit HACK_NATIVE_VMM bypasses runtime.up_warm so one-shot CLI
      // receives the explicit VMM env override directly.
      const seenBeforeVmm = seen.length;
      const previousVmm = process.env.HACK_NATIVE_VMM;
      process.env.HACK_NATIVE_VMM = "hack-vmm";
      try {
        expect(
          await invokeNativeRuntime({
            runtime,
            cwd: home,
            args: ["runtime", "up", "--profile", "development", "--json"],
          })
        ).toEqual({ via: "cli", vmm: "hack-vmm" });
        expect(await invokeNativeRuntime(graph)).toEqual({
          via: "cli",
          vmm: "hack-vmm",
        });
      } finally {
        if (previousVmm === undefined) {
          Reflect.deleteProperty(process.env, "HACK_NATIVE_VMM");
        } else {
          process.env.HACK_NATIVE_VMM = previousVmm;
        }
      }
      expect(seen.length).toBe(seenBeforeVmm);

      // 7. Subsequent status call reuses the exact same single pooled connection.
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ op: "runtime.status", args: {} });
      expect(connections).toBe(1);
      expect(seen.filter((entry) => entry.op === "hello")).toHaveLength(1);
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service refuses fallback when warm RPC reply is lost or unproven (RuntimeService Disconnect->Fallback guard)",
  async () => {
    const { access, mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-unc-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const cliInvokedMarker = join(home, "cli-invoked");
    const cliBinary = join(home, "cli-marker.sh");
    // Drains stdin like the real CLI so a private-input fallback cannot race EPIPE.
    await writeFile(
      cliBinary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\ntouch "${cliInvokedMarker}"\ncat >/dev/null\necho '{"via":"cli"}'\n`,
      { mode: 0o700 }
    );
    await chmod(cliBinary, 0o700);

    type Mode = "eof" | "missing_admitted_false" | "pre_effect_refusal";
    let mode: Mode = "eof";
    let connections = 0;
    const seenOps: string[] = [];

    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };

    const server = createServer((socket) => {
      connections += 1;
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
          };
          buf = buf.subarray(4 + len);
          seenOps.push(req.op);
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: [
                    { name: "hello", versions: [1] },
                    { name: "runtime.up_warm", versions: [1] },
                    { name: "image.ensure_warm", versions: [1] },
                  ],
                },
              })
            );
            continue;
          }
          if (mode === "eof") {
            socket.destroy();
            return;
          }
          if (mode === "missing_admitted_false") {
            // Error reply without `admitted: false` cannot prove no effect occurred.
            socket.write(
              encodeFrame({
                id: req.id,
                ok: false,
                error: {
                  code: "E_NEEDS_FULL_IMAGE_ENSURE",
                  message: "ambiguous refusal",
                },
              })
            );
            continue;
          }
          socket.write(
            encodeFrame({
              id: req.id,
              ok: false,
              error: {
                code: "E_NEEDS_FULL_IMAGE_ENSURE",
                message: "Second batch image requires full ensure.",
                admitted: false,
              },
            })
          );
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    const runtime = { binary: cliBinary, home };
    try {
      // 1. Peer closes socket after receiving image.ensure_warm batch: MUST fail uncertain without retry or CLI fallback.
      mode = "eof";
      const err1 = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["runtime", "ensure-images", "--json"],
        privateInput: new TextEncoder().encode(
          JSON.stringify([
            ["alpine:3.20", "native"],
            ["nginx:1.27", "native"],
          ])
        ),
      }).catch((error: unknown) => error);
      expect(err1).toBeInstanceOf(NativeRuntimeRequestError);
      expect((err1 as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      expect(connections).toBe(1);
      expect(seenOps).toEqual(["hello", "image.ensure_warm"]);
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 2. Peer closes socket after receiving runtime.up_warm: MUST fail uncertain without retry or CLI fallback.
      const err2 = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["runtime", "up", "--profile", "development", "--json"],
      }).catch((error: unknown) => error);
      expect(err2).toBeInstanceOf(NativeRuntimeRequestError);
      expect((err2 as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      expect(connections).toBe(2);
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 3. Reply missing `admitted: false` is treated as uncertain (no fallback).
      mode = "missing_admitted_false";
      const err3 = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["runtime", "ensure-images", "--json"],
        privateInput: new TextEncoder().encode(
          JSON.stringify([
            ["alpine:3.20", "native"],
            ["nginx:1.27", "native"],
          ])
        ),
      }).catch((error: unknown) => error);
      expect(err3).toBeInstanceOf(NativeRuntimeRequestError);
      expect((err3 as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 4. Proven pre-effect refusal (`admitted: false`) falls back cleanly to one-shot CLI.
      mode = "pre_effect_refusal";
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "ensure-images", "--json"],
          privateInput: new TextEncoder().encode(
            JSON.stringify([
              ["alpine:3.20", "native"],
              ["nginx:1.27", "native"],
            ])
          ),
        })
      ).toEqual({ via: "cli" });
      await expect(access(cliInvokedMarker)).resolves.toBeNull();
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service enforces build_id SameBuild across A->B upgrade and B->A rollback at one home",
  async () => {
    const { mkdir, rename, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-skew-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const buildA = "aa".repeat(32);
    const buildB = "bb".repeat(32);

    const binaryA = join(home, "hack-local-a.sh");
    const binaryB = join(home, "hack-local-b.sh");
    const installedBinary = join(home, "hack-local-installed.sh");
    const makeBinScript = (buildId: string, label: string) =>
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${buildId}\nprintf '{"via":"oneshot-${label}"}\\n'\n`;
    await writeFile(binaryA, makeBinScript(buildA, "A"), { mode: 0o700 });
    await chmod(binaryA, 0o700);
    await writeFile(binaryB, makeBinScript(buildB, "B"), { mode: 0o700 });
    await chmod(binaryB, 0o700);
    await writeFile(installedBinary, makeBinScript(buildA, "A"), {
      mode: 0o700,
    });
    await chmod(installedBinary, 0o700);

    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };

    const startMockService = async (buildId: string, label: string) => {
      const nonHelloOps: string[] = [];
      const srv = createServer((socket) => {
        let buf = Buffer.alloc(0);
        socket.on("data", (chunk: Buffer) => {
          buf = Buffer.concat([buf, chunk]);
          while (buf.byteLength >= 4) {
            const len = buf.readUInt32BE(0);
            if (buf.byteLength < 4 + len) {
              return;
            }
            const req = JSON.parse(
              buf.subarray(4, 4 + len).toString("utf8")
            ) as { id: string; op: string };
            buf = buf.subarray(4 + len);
            if (req.op === "hello") {
              socket.write(
                encodeFrame({
                  id: req.id,
                  ok: true,
                  result: {
                    service: { build_id: buildId },
                    ops: [
                      { name: "hello", versions: [1] },
                      { name: "runtime.status", versions: [1] },
                      { name: "runtime.up_warm", versions: [1] },
                    ],
                  },
                })
              );
              continue;
            }
            nonHelloOps.push(req.op);
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: { ok: true, value: { via: `service-${label}` } },
              })
            );
          }
        });
      });
      await new Promise<void>((resolve) => srv.listen(socketPath, resolve));
      await chmod(socketPath, 0o600);
      return { srv, nonHelloOps };
    };

    // Phase 1: Build A service is live; build A warms the pooled session.
    const svcA = await startMockService(buildA, "A");
    try {
      expect(
        await invokeNativeRuntime({
          runtime: { binary: installedBinary, home },
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "service-A" });
      expect(svcA.nonHelloOps).toEqual(["runtime.status"]);

      // Upgrade A -> B (both distinct binary path AND in-place replacement at same path)
      // while build A's socket stays live: ZERO cross-build ops reach service A!
      expect(
        await invokeNativeRuntime({
          runtime: { binary: binaryB, home },
          cwd: home,
          args: ["runtime", "up", "--profile", "development", "--json"],
        })
      ).toEqual({ via: "oneshot-B" });
      expect(svcA.nonHelloOps).toEqual(["runtime.status"]);

      // Re-warm pool for installedBinary (still build A), then replace it in-place with build B.
      expect(
        await invokeNativeRuntime({
          runtime: { binary: installedBinary, home },
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "service-A" });
      const stagedB = join(home, "hack-local-staged-b.sh");
      await writeFile(stagedB, makeBinScript(buildB, "B-inplace"), {
        mode: 0o700,
      });
      await chmod(stagedB, 0o700);
      await rename(stagedB, installedBinary);
      expect(
        await invokeNativeRuntime({
          runtime: { binary: installedBinary, home },
          cwd: home,
          args: ["runtime", "up", "--profile", "development", "--json"],
        })
      ).toEqual({ via: "oneshot-B-inplace" });
      expect(svcA.nonHelloOps).toEqual(["runtime.status", "runtime.status"]);
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => svcA.srv.close(() => resolve()));
    }

    // Phase 2: Rollback B -> A at the same home while build B's service is live.
    const svcB = await startMockService(buildB, "B");
    try {
      // Build B warms pooled session on B's service.
      expect(
        await invokeNativeRuntime({
          runtime: { binary: binaryB, home },
          cwd: home,
          args: ["runtime", "status", "--json"],
        })
      ).toEqual({ via: "service-B" });
      expect(svcB.nonHelloOps).toEqual(["runtime.status"]);

      // Rollback to build A while build B's socket stays live: ZERO ops reach service B!
      expect(
        await invokeNativeRuntime({
          runtime: { binary: binaryA, home },
          cwd: home,
          args: ["runtime", "up", "--profile", "development", "--json"],
        })
      ).toEqual({ via: "oneshot-A" });
      expect(svcB.nonHelloOps).toEqual(["runtime.status"]);
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => svcB.srv.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service auto-start keeps clean env, preserves lease-wait reporting on first & second clients, and honors abort before one-shot spawn",
  async () => {
    const { access, mkdir, writeFile } = await import("node:fs/promises");
    const home = await mkdtemp(join("/tmp", "hsvc-env-"));
    roots.push(home);
    await mkdir(join(home, ".hack-local", "run"), {
      recursive: true,
      mode: 0o700,
    });

    const pidFile = join(home, "server.pid");
    const envReportFile = join(home, "serve-env.json");
    const mockScript = join(home, "mock-autostart-env.ts");
    await writeFile(
      mockScript,
      `
import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";

const args = process.argv.slice(2);
const rootIdx = args.indexOf("--candidate-root");
const home = rootIdx >= 0 ? args[rootIdx + 1] : process.cwd();
const isServe = args.includes("service") && args.includes("serve");
if (!isServe) {
  if (process.env.HACK_INTERNAL_REPORT_LEASE_WAIT === "1") {
    process.stderr.write("hack.lease-wait:begin project-stop\\nhack.lease-wait:end\\n");
  }
  process.stdout.write(JSON.stringify({ via: "cli-fallback", reported: process.env.HACK_INTERNAL_REPORT_LEASE_WAIT ?? null }) + "\\n");
  process.exit(0);
}
writeFileSync(
  ${JSON.stringify(envReportFile)},
  JSON.stringify({
    reportLeaseWait: process.env.HACK_INTERNAL_REPORT_LEASE_WAIT ?? null,
    reportImageWait: process.env.HACK_INTERNAL_REPORT_IMAGE_WAIT ?? null,
  })
);
const serviceDir = join(home, ".hack-local", "run", "service");
mkdirSync(serviceDir, { recursive: true, mode: 0o700 });
chmodSync(serviceDir, 0o700);
const sock = join(serviceDir, "hack-runtime.sock");
const encodeFrame = (payload: unknown): Buffer => {
  const body = Buffer.from(JSON.stringify(payload), "utf8");
  const frame = Buffer.alloc(4 + body.byteLength);
  frame.writeUInt32BE(body.byteLength, 0);
  body.copy(frame, 4);
  return frame;
};
const server = createServer((socket) => {
  let buf = Buffer.alloc(0);
  socket.on("data", (chunk: Buffer) => {
    buf = Buffer.concat([buf, chunk]);
    while (buf.byteLength >= 4) {
      const len = buf.readUInt32BE(0);
      if (buf.byteLength < 4 + len) return;
      const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
        id: string;
        op: string;
        args?: Record<string, unknown>;
      };
      buf = buf.subarray(4 + len);
      if (req.op === "hello") {
        socket.write(encodeFrame({
          id: req.id,
          ok: true,
          result: {
            service: { build_id: ${JSON.stringify(TEST_SERVICE_BUILD_ID)} },
            ops: [
              { name: "hello", versions: [1] },
              { name: "graph.inspect", versions: [1] },
            ],
          },
        }));
      } else if (req.args?.report_lease_wait === true) {
        socket.write(encodeFrame({
          id: req.id,
          ok: false,
          error: {
            code: "E_LEASE_WAIT_FALLBACK",
            message: "Lease held by project-stop.",
            admitted: false,
          },
        }));
      }
    }
  });
});
server.listen(sock, () => {
  chmodSync(sock, 0o600);
  writeFileSync(${JSON.stringify(pidFile)}, String(process.pid));
  writeFileSync(3, JSON.stringify({ listening: { pid: process.pid } }) + "\\n");
});
setTimeout(() => process.exit(0), 5000).unref();
`,
      { mode: 0o700 }
    );
    const binary = join(home, "mock-autostart-env.sh");
    await writeFile(
      binary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nexec "${process.execPath}" "${mockScript}" "$@"\n`,
      { mode: 0o700 }
    );
    await chmod(binary, 0o700);

    const previousMode = process.env.HACK_NATIVE_RUNTIME_SERVICE;
    process.env.HACK_NATIVE_RUNTIME_SERVICE = "1";
    const runId = "d".repeat(32);
    try {
      // First client triggers auto-start with onLeaseWait set: service must NOT inherit HACK_INTERNAL_REPORT_LEASE_WAIT.
      const holders1: string[] = [];
      const res1 = await invokeNativeRuntime({
        runtime: { binary, home },
        cwd: home,
        args: [
          "graph",
          "inspect",
          "--run-id",
          runId,
          "--startup-wait",
          "--json",
        ],
        onLeaseWait: (holder) => holders1.push(holder),
      });
      expect(res1).toEqual({ via: "cli-fallback", reported: "1" });
      expect(holders1).toEqual(["project-stop"]);

      const serveEnv = JSON.parse(await readFile(envReportFile, "utf8")) as {
        reportLeaseWait: string | null;
        reportImageWait: string | null;
      };
      expect(serveEnv).toEqual({
        reportLeaseWait: null,
        reportImageWait: null,
      });

      // Second client (fresh session after closing pool) also receives E_LEASE_WAIT_FALLBACK and reports lease wait.
      closeNativeServicePool(home);
      const holders2: string[] = [];
      const res2 = await invokeNativeRuntime({
        runtime: { binary, home },
        cwd: home,
        args: [
          "graph",
          "inspect",
          "--run-id",
          runId,
          "--startup-wait",
          "--json",
        ],
        onLeaseWait: (holder) => holders2.push(holder),
      });
      expect(res2).toEqual({ via: "cli-fallback", reported: "1" });
      expect(holders2).toEqual(["project-stop"]);

      // Abort arriving during auto-start MUST fail canceled-before-admission and NEVER spawn the one-shot CLI.
      const abortHome = await mkdtemp(join("/tmp", "hsvc-abrt-"));
      roots.push(abortHome);
      await mkdir(join(abortHome, ".hack-local", "run"), {
        recursive: true,
        mode: 0o700,
      });
      const spawnedMarker = join(abortHome, "oneshot-spawned");
      const slowStartBin = join(abortHome, "slow-autostart.sh");
      await writeFile(
        slowStartBin,
        `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nfor arg in "$@"; do\n  if [ "$arg" = "serve" ]; then\n    sleep 2\n    exit 0\n  fi\ndone\ntouch "${spawnedMarker}"\necho '{"via":"unexpected-oneshot"}'\n`,
        { mode: 0o700 }
      );
      await chmod(slowStartBin, 0o700);
      const controller = new AbortController();
      const abortTimer = setTimeout(() => controller.abort(), 50);
      try {
        await expect(
          invokeNativeRuntime({
            runtime: { binary: slowStartBin, home: abortHome },
            cwd: abortHome,
            args: ["runtime", "status", "--json"],
            signal: controller.signal,
          })
        ).rejects.toThrow("canceled before admission");
      } finally {
        clearTimeout(abortTimer);
      }
      await expect(access(spawnedMarker)).rejects.toThrow();
    } finally {
      closeNativeServicePool();
      if (previousMode === undefined) {
        Reflect.deleteProperty(process.env, "HACK_NATIVE_RUNTIME_SERVICE");
      } else {
        process.env.HACK_NATIVE_RUNTIME_SERVICE = previousMode;
      }
      try {
        const pid = Number.parseInt(await readFile(pidFile, "utf8"), 10);
        if (Number.isInteger(pid) && pid > 0) {
          process.kill(pid, "SIGTERM");
        }
      } catch {
        // Already exited.
      }
    }
  }
);

bunTest(
  "memory_return_uncertain prints an actionable home-scoped pool-stop and retry instruction on CLI and warm-service paths",
  async () => {
    const { mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");

    // 1. Direct message formatting with and without runtime context.
    const runtime = {
      binary: "/opt/hack/bin/hack-native",
      home: "/tmp/hack native home",
    };
    const expectedStop = nativePoolStopCommand(runtime);
    const withRuntime = nativeFailureMessage(
      { code: "memory_return_uncertain" },
      ["graph", "up"],
      runtime
    );
    expect(withRuntime).toContain("memory_return_uncertain");
    expect(withRuntime).toContain(expectedStop);
    expect(withRuntime).toContain("native recover if the VM already exited");
    expect(withRuntime).toContain("retry");
    expect(withRuntime).not.toContain("inspect owned state before retrying");

    const withoutRuntime = nativeFailureMessage(
      { code: "memory_return_uncertain" },
      ["graph", "up"]
    );
    expect(withoutRuntime).toContain("doctor");
    expect(withoutRuntime).toContain("pool-stop command");
    expect(withoutRuntime).not.toContain("inspect owned state before retrying");

    // 2. One-shot CLI path threads opts.runtime into the error message and the reported
    //    command executes `runtime down --json` against the same home.
    const cliHome = await mkdtemp(join("/tmp", "hmem-cli-"));
    roots.push(cliHome);
    const cliBin = join(cliHome, "fake-runtime.sh");
    const downLog = join(cliHome, "down.args");
    await writeFile(
      cliBin,
      [
        "#!/bin/sh",
        'if [ "$3" = "runtime" ] && [ "$4" = "down" ] && [ "$5" = "--json" ]; then',
        `  printf '%s\\n' "$@" > "${downLog}"`,
        '  printf \'{"phase":"stopped"}\\n\'',
        "  exit 0",
        "fi",
        'printf \'{"code":"memory_return_uncertain","message":"fenced"}\\n\' >&2',
        "exit 1",
        "",
      ].join("\n"),
      { mode: 0o700 }
    );
    await chmod(cliBin, 0o700);
    const cliRuntime = { binary: cliBin, home: cliHome };
    const cliError = await invokeNativeRuntime({
      runtime: cliRuntime,
      cwd: cliHome,
      args: ["runtime", "status", "--json"],
    }).catch((err: unknown) => err);
    expect(cliError).toBeInstanceOf(NativeRuntimeRequestError);
    const cliMsg = (cliError as NativeRuntimeRequestError).message;
    const reportedStop = nativePoolStopCommand(cliRuntime);
    expect(cliMsg).toContain(reportedStop);
    expect((cliError as NativeRuntimeRequestError).nativeCode).toBe(
      "memory_return_uncertain"
    );

    // Run the exact reported stop command in a subshell and verify it targets this home's
    // `runtime down --json` recovery path.
    const stopProc = Bun.spawnSync(["/bin/sh", "-c", reportedStop], {
      stdout: "pipe",
      stderr: "pipe",
      timeout: 5000,
    });
    expect(stopProc.exitCode).toBe(0);
    expect(JSON.parse(stopProc.stdout.toString("utf8"))).toEqual({
      phase: "stopped",
    });
    expect((await readFile(downLog, "utf8")).trim().split("\n")).toEqual([
      "--candidate-root",
      cliHome,
      "runtime",
      "down",
      "--json",
    ]);

    // 3. Warm runtime-service Unix socket path also formats the home-scoped stop command.
    const svcHome = await mkdtemp(join("/tmp", "hmem-svc-"));
    roots.push(svcHome);
    const serviceDir = join(svcHome, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");
    const svcBin = join(svcHome, "svc-bin.sh");
    await writeFile(
      svcBin,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\nexit 1\n`,
      { mode: 0o700 }
    );
    await chmod(svcBin, 0o700);

    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };
    const server = createServer((socket) => {
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const body = buf.subarray(4, 4 + len).toString("utf8");
          buf = buf.subarray(4 + len);
          const req = JSON.parse(body) as { id: string; op: string };
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  schema: "hack.runtime.service.hello.v1",
                  frame: 1,
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: [
                    { name: "hello", versions: [1] },
                    { name: "runtime.status", versions: [1] },
                  ],
                },
              })
            );
          } else {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  ok: false,
                  error: {
                    code: "memory_return_uncertain",
                    message: "fenced",
                  },
                },
              })
            );
          }
        }
      });
    });
    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    try {
      const svcRuntime = { binary: svcBin, home: svcHome };
      const svcError = await invokeNativeRuntime({
        runtime: svcRuntime,
        cwd: svcHome,
        args: ["runtime", "status", "--json"],
      }).catch((err: unknown) => err);
      expect(svcError).toBeInstanceOf(NativeRuntimeRequestError);
      expect((svcError as NativeRuntimeRequestError).nativeCode).toBe(
        "memory_return_uncertain"
      );
      expect((svcError as NativeRuntimeRequestError).message).toContain(
        nativePoolStopCommand(svcRuntime)
      );
    } finally {
      closeNativeServicePool();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "graph.sleep, graph.wake, and graph.cleanup never replay after post-write disconnect, inspect selected run, and preserve concurrent wake",
  async () => {
    const { access, mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-grph-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const cliInvokedMarker = join(home, "cli-invoked");
    const cliBinary = join(home, "cli-marker.sh");
    await writeFile(
      cliBinary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\ntouch "${cliInvokedMarker}"\necho '{"via":"cli","phase":"sleeping"}'\n`,
      { mode: 0o700 }
    );
    await chmod(cliBinary, 0o700);

    const runId = "a".repeat(32);
    let currentPhase = "ready-observed";
    let mode: "drop_after_effect" | "pre_effect_refusal" = "drop_after_effect";
    const opCounts: Record<string, number> = {};

    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };

    const server = createServer((socket) => {
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
          };
          buf = buf.subarray(4 + len);
          opCounts[req.op] = (opCounts[req.op] ?? 0) + 1;
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: [
                    { name: "hello", versions: [1] },
                    { name: "graph.status", versions: [1] },
                    { name: "graph.sleep", versions: [1] },
                    { name: "graph.wake", versions: [1] },
                    { name: "graph.cleanup", versions: [1] },
                  ],
                },
              })
            );
            continue;
          }
          if (req.op === "graph.status") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  ok: true,
                  value: {
                    receipt: {
                      run: runId,
                      phase: currentPhase,
                    },
                  },
                },
              })
            );
            continue;
          }
          if (mode === "pre_effect_refusal") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: false,
                error: {
                  code: "E_PRE_EFFECT_REFUSED",
                  message: "Refused before admission.",
                  admitted: false,
                },
              })
            );
            continue;
          }
          // Apply the requested mutation, then drop the frame without replying.
          if (req.op === "graph.sleep") {
            // Peer commits sleep, then a concurrent wake wins BEFORE the caller can reconnect.
            currentPhase = "sleeping";
            currentPhase = "ready-observed";
            socket.destroy();
            return;
          }
          if (req.op === "graph.cleanup") {
            currentPhase = "stopped-data-retained";
            socket.destroy();
            return;
          }
          if (req.op === "graph.wake") {
            currentPhase = "ready-observed";
            socket.destroy();
            return;
          }
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    const runtime = { binary: cliBinary, home };
    try {
      // 1. Peer applies graph.sleep, concurrent wake wins, peer drops reply:
      //    MUST NOT replay graph.sleep or call CLI; MUST inspect selected run and preserve wake.
      const sleepErr = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["graph", "sleep", "--run-id", runId, "--json"],
      }).catch((error: unknown) => error);
      expect(sleepErr).toBeInstanceOf(NativeRuntimeRequestError);
      expect((sleepErr as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      expect((sleepErr as NativeRuntimeRequestError).message).toContain(
        "graph.sleep"
      );
      expect((sleepErr as NativeRuntimeRequestError).message).toContain(runId);
      expect((sleepErr as NativeRuntimeRequestError).message).toContain(
        "observed phase: ready-observed"
      );
      expect(opCounts["graph.sleep"]).toBe(1);
      expect(opCounts["graph.status"]).toBe(1);
      expect(currentPhase).toBe("ready-observed");
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 2. Peer applies graph.cleanup and drops reply: MUST NOT replay or call CLI.
      const cleanupErr = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["graph", "cleanup", "--run-id", runId, "--json"],
      }).catch((error: unknown) => error);
      expect(cleanupErr).toBeInstanceOf(NativeRuntimeRequestError);
      expect((cleanupErr as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      expect((cleanupErr as NativeRuntimeRequestError).message).toContain(
        "graph.cleanup"
      );
      expect((cleanupErr as NativeRuntimeRequestError).message).toContain(
        "observed phase: stopped-data-retained"
      );
      expect(opCounts["graph.cleanup"]).toBe(1);
      expect(opCounts["graph.status"]).toBe(2);
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 3. Peer applies graph.wake and drops reply: MUST NOT replay or call CLI.
      const wakeErr = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["graph", "wake", "--run-id", runId, "--json"],
      }).catch((error: unknown) => error);
      expect(wakeErr).toBeInstanceOf(NativeRuntimeRequestError);
      expect((wakeErr as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      expect((wakeErr as NativeRuntimeRequestError).message).toContain(
        "graph.wake"
      );
      expect((wakeErr as NativeRuntimeRequestError).message).toContain(
        "observed phase: ready-observed"
      );
      expect(opCounts["graph.wake"]).toBe(1);
      expect(opCounts["graph.status"]).toBe(3);
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 4. Proven pre-effect refusal (`admitted: false`) falls back cleanly to CLI.
      mode = "pre_effect_refusal";
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "sleep", "--run-id", runId, "--json"],
        })
      ).toEqual({ via: "cli", phase: "sleeping" });
      await expect(access(cliInvokedMarker)).resolves.toBeNull();
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service routes runtime.probe, graph.refresh_dependencies, graph.run_selection, graph.exec (including >128 KiB replies and processGroup=own), keeps >16 KiB argv on direct CLI, and refuses replay on disconnect",
  async () => {
    const { access, mkdir, rm, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-exdn-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const cliInvokedMarker = join(home, "cli-invoked");
    const cliBinary = join(home, "hack-local-cli.sh");
    await writeFile(
      cliBinary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\ntouch "${cliInvokedMarker}"\ncase " $* " in\n  *" graph exec "*) printf '{"exit_code":0,"stdout_base64":"Y2xp","stderr_base64":"","truncated":false}\\n' ;;\n  *) printf '{"via":"cli"}\\n' ;;\nesac\n`,
      { mode: 0o700 }
    );
    await chmod(cliBinary, 0o700);

    const runId = "e".repeat(32);
    const planId = "1".repeat(64);
    const containerId = "2".repeat(64);
    const generation = "3".repeat(64);
    const largeStdout = Buffer.alloc(160 * 1024, "a").toString("base64");

    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };

    const recorded: { op: string; args: Record<string, unknown> }[] = [];
    let disconnectOp: string | null = null;
    const server = createServer((socket) => {
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
            args?: Record<string, unknown>;
          };
          buf = buf.subarray(4 + len);
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: [
                    { name: "hello", versions: [1] },
                    { name: "runtime.probe", versions: [1] },
                    { name: "graph.inspect", versions: [1] },
                    { name: "graph.refresh_dependencies", versions: [1] },
                    { name: "graph.run_selection", versions: [1] },
                    { name: "graph.exec", versions: [1] },
                  ],
                },
              })
            );
            continue;
          }
          recorded.push({ op: req.op, args: req.args ?? {} });
          if (disconnectOp === req.op) {
            socket.destroy();
            return;
          }
          if (req.op === "graph.exec") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  ok: true,
                  value: {
                    exit_code: 7,
                    stdout_base64: largeStdout,
                    stderr_base64: "",
                    truncated: false,
                  },
                },
              })
            );
            continue;
          }
          socket.write(
            encodeFrame({
              id: req.id,
              ok: true,
              result: {
                ok: true,
                value: { via: "service", op: req.op, args: req.args ?? {} },
              },
            })
          );
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    const runtime = { binary: cliBinary, home };
    try {
      // 1. runtime.probe (default and explicit profile)
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "probe", "--json"],
        })
      ).toEqual({ via: "service", op: "runtime.probe", args: {} });
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["runtime", "probe", "--profile", "development", "--json"],
        })
      ).toEqual({
        via: "service",
        op: "runtime.probe",
        args: { profile: "development" },
      });

      // 2. processGroup: "own" routes over the already-detached service
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          processGroup: "own",
          args: ["graph", "inspect", "--run-id", runId, "--json"],
        })
      ).toEqual({
        via: "service",
        op: "graph.inspect",
        args: { run_id: runId },
      });

      // 3. graph.run_selection routes over service
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: [
            "graph",
            "run-selection",
            "--run-id",
            runId,
            "--service",
            "api",
            "--json",
          ],
        })
      ).toEqual({
        via: "service",
        op: "graph.run_selection",
        args: { run_id: runId, service: "api" },
      });

      // 4. graph.exec with >128 KiB reply, nonzero exit code, and serviceExecResponse=true
      const execReply = (await invokeNativeRuntime({
        runtime,
        cwd: home,
        serviceExecResponse: true,
        onLeaseWait: () => undefined,
        args: [
          "graph",
          "exec",
          "--run-id",
          runId,
          "--service",
          "api",
          "--timeout-seconds",
          "30",
          "--json",
          "--expect-plan",
          planId,
          "--expect-container",
          containerId,
          "--expect-generation",
          generation,
          "--workdir",
          "/app",
          "--",
          "sh",
          "-c",
          "exit 7",
        ],
      })) as {
        exit_code: number;
        stdout_base64: string;
        stderr_base64: string;
        truncated: boolean;
      };
      expect(execReply.exit_code).toBe(7);
      expect(execReply.stdout_base64).toBe(largeStdout);
      expect(execReply.truncated).toBe(false);
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 5. Post-write disconnect on graph.exec NEVER replays.
      disconnectOp = "graph.exec";
      const beforeCount = recorded.filter(
        (entry) => entry.op === "graph.exec"
      ).length;
      const err = await invokeNativeRuntime({
        runtime,
        cwd: home,
        serviceExecResponse: true,
        args: [
          "graph",
          "exec",
          "--run-id",
          runId,
          "--service",
          "api",
          "--timeout-seconds",
          "30",
          "--json",
          "--expect-plan",
          planId,
          "--expect-container",
          containerId,
          "--expect-generation",
          generation,
          "--",
          "true",
        ],
      }).catch((failure: unknown) => failure);
      expect(err).toBeInstanceOf(NativeRuntimeRequestError);
      expect((err as NativeRuntimeRequestError).nativeCode).toBe(
        "service_reply_uncertain"
      );
      expect(recorded.filter((entry) => entry.op === "graph.exec").length).toBe(
        beforeCount + 1
      );
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 6. graph refresh-dependencies routes through hack-runtime-service with
      //    report_lease_wait and refuses replay on post-write disconnect.
      disconnectOp = null;
      const recordedBeforeRefresh = recorded.length;
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          args: ["graph", "refresh-dependencies", "--run-id", runId, "--json"],
          onLeaseWait: () => undefined,
        })
      ).toEqual({
        via: "service",
        op: "graph.refresh_dependencies",
        args: { run_id: runId, report_lease_wait: true },
      });
      await expect(access(cliInvokedMarker)).rejects.toThrow();
      expect(recorded.length).toBe(recordedBeforeRefresh + 1);
      expect(recorded.at(-1)).toEqual({
        op: "graph.refresh_dependencies",
        args: { run_id: runId, report_lease_wait: true },
      });

      disconnectOp = "graph.refresh_dependencies";
      const refreshDisconnectErr = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["graph", "refresh-dependencies", "--run-id", runId, "--json"],
        onLeaseWait: () => undefined,
      }).catch((failure: unknown) => failure);
      expect(refreshDisconnectErr).toBeInstanceOf(NativeRuntimeRequestError);
      expect(
        (refreshDisconnectErr as NativeRuntimeRequestError).nativeCode
      ).toBe("service_reply_uncertain");
      await expect(access(cliInvokedMarker)).rejects.toThrow();
      expect(recorded.length).toBe(recordedBeforeRefresh + 2);

      // 7. graph exec with a single argv item >16 KiB stays on direct CLI
      //    (aligned with Rust's 16 KiB per-arg limit).
      disconnectOp = null;
      const recordedBeforeDirect = recorded.length;
      await rm(cliInvokedMarker, { force: true });
      expect(
        await invokeNativeRuntime({
          runtime,
          cwd: home,
          serviceExecResponse: true,
          args: [
            "graph",
            "exec",
            "--run-id",
            runId,
            "--service",
            "api",
            "--timeout-seconds",
            "30",
            "--json",
            "--expect-plan",
            planId,
            "--expect-container",
            containerId,
            "--expect-generation",
            generation,
            "--",
            "a".repeat(16 * 1024 + 1),
          ],
        })
      ).toEqual({
        exit_code: 0,
        stdout_base64: "Y2xp",
        stderr_base64: "",
        truncated: false,
      });
      await expect(access(cliInvokedMarker)).resolves.toBeNull();
      expect(recorded.length).toBe(recordedBeforeDirect);
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hack-runtime-service accepts >128 KiB graph.exec reply then rejects oversized control reply on the same reused socket session",
  async () => {
    const { access, mkdir, writeFile } = await import("node:fs/promises");
    const { createServer } = await import("node:net");
    const home = await mkdtemp(join("/tmp", "hsvc-reuse-"));
    roots.push(home);
    const serviceDir = join(home, ".hack-local", "run", "service");
    await mkdir(serviceDir, { recursive: true, mode: 0o700 });
    await chmod(serviceDir, 0o700);
    const socketPath = join(serviceDir, "hack-runtime.sock");

    const cliInvokedMarker = join(home, "cli-invoked");
    const cliBinary = join(home, "hack-local-cli.sh");
    await writeFile(
      cliBinary,
      `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${TEST_SERVICE_BUILD_ID}\ntouch "${cliInvokedMarker}"\nprintf '{"via":"cli"}\\n'\n`,
      { mode: 0o700 }
    );
    await chmod(cliBinary, 0o700);

    const runId = "f".repeat(32);
    const planId = "1".repeat(64);
    const containerId = "2".repeat(64);
    const generation = "3".repeat(64);
    const largeStdout = Buffer.alloc(160 * 1024, "x").toString("base64");
    const oversizedControlBlob = "y".repeat(160 * 1024);

    const encodeFrame = (payload: unknown): Buffer => {
      const body = Buffer.from(JSON.stringify(payload), "utf8");
      const frame = Buffer.alloc(4 + body.byteLength);
      frame.writeUInt32BE(body.byteLength, 0);
      body.copy(frame, 4);
      return frame;
    };

    let connectionCount = 0;
    const seenOnSession: { conn: number; op: string }[] = [];
    const server = createServer((socket) => {
      connectionCount += 1;
      const connId = connectionCount;
      let buf = Buffer.alloc(0);
      socket.on("data", (chunk: Buffer) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.byteLength >= 4) {
          const len = buf.readUInt32BE(0);
          if (buf.byteLength < 4 + len) {
            return;
          }
          const req = JSON.parse(buf.subarray(4, 4 + len).toString("utf8")) as {
            id: string;
            op: string;
          };
          buf = buf.subarray(4 + len);
          if (req.op === "hello") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  service: { build_id: TEST_SERVICE_BUILD_ID },
                  ops: [
                    { name: "hello", versions: [1] },
                    { name: "runtime.probe", versions: [1] },
                    { name: "graph.exec", versions: [1] },
                  ],
                },
              })
            );
            continue;
          }
          seenOnSession.push({ conn: connId, op: req.op });
          if (req.op === "graph.exec") {
            socket.write(
              encodeFrame({
                id: req.id,
                ok: true,
                result: {
                  ok: true,
                  value: {
                    exit_code: 0,
                    stdout_base64: largeStdout,
                    stderr_base64: "",
                    truncated: false,
                  },
                },
              })
            );
            continue;
          }
          // Return an oversized (>128 KiB) control reply on the SAME socket session.
          socket.write(
            encodeFrame({
              id: req.id,
              ok: true,
              result: {
                ok: true,
                value: { via: "service", blob: oversizedControlBlob },
              },
            })
          );
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    await chmod(socketPath, 0o600);
    const runtime = { binary: cliBinary, home };
    try {
      // 1. Accept >128 KiB graph.exec reply on connection #1.
      const execReply = (await invokeNativeRuntime({
        runtime,
        cwd: home,
        serviceExecResponse: true,
        args: [
          "graph",
          "exec",
          "--run-id",
          runId,
          "--service",
          "api",
          "--timeout-seconds",
          "30",
          "--json",
          "--expect-plan",
          planId,
          "--expect-container",
          containerId,
          "--expect-generation",
          generation,
          "--",
          "true",
        ],
      })) as { exit_code: number; stdout_base64: string };
      expect(execReply.exit_code).toBe(0);
      expect(execReply.stdout_base64).toBe(largeStdout);
      await expect(access(cliInvokedMarker)).rejects.toThrow();

      // 2. Immediately send a control op (runtime.probe) on that exact same
      //    reused socket session: its >128 KiB reply MUST be rejected (not
      //    accepted under the prior exec limit), falling back to CLI.
      const probeReply = await invokeNativeRuntime({
        runtime,
        cwd: home,
        args: ["runtime", "probe", "--json"],
      });
      expect(probeReply).toEqual({ via: "cli" });
      await expect(access(cliInvokedMarker)).resolves.toBeNull();
      // Connection #1 served >128 KiB graph.exec, then reused connection #1 for
      // runtime.probe and rejected its >128 KiB control reply (destroying #1),
      // then read-only pooled retry tried fresh connection #2 which also rejected
      // the >128 KiB control reply before falling back to CLI.
      expect(connectionCount).toBe(2);
      expect(seenOnSession).toEqual([
        { conn: 1, op: "graph.exec" },
        { conn: 1, op: "runtime.probe" },
        { conn: 2, op: "runtime.probe" },
      ]);
    } finally {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  }
);

bunTest(
  "hasInitializedNativePool detects run/smolvm/owner.json and run/service while ignoring setup_only run/smolvm",
  async () => {
    const root = await mkdtemp(join(tmpdir(), "hack-native-pool-init-"));
    roots.push(root);
    const runDir = join(root, "run");
    await mkdir(join(runDir, "smolvm"), { recursive: true, mode: 0o700 });
    expect(hasInitializedNativePool(runDir)).toBe(false);

    // Stale run/vmm/owner.json does not match the runtime-core state directory.
    await mkdir(join(runDir, "vmm"), { recursive: true, mode: 0o700 });
    await writeFile(join(runDir, "vmm", "owner.json"), "{}\n", { mode: 0o600 });
    expect(hasInitializedNativePool(runDir)).toBe(false);

    // Real runtime-core pool receipt at run/smolvm/owner.json enables auto-start.
    await writeFile(join(runDir, "smolvm", "owner.json"), "{}\n", {
      mode: 0o600,
    });
    expect(hasInitializedNativePool(runDir)).toBe(true);

    // Removing owner.json falls back to checking run/service directory.
    await rm(join(runDir, "smolvm", "owner.json"));
    expect(hasInitializedNativePool(runDir)).toBe(false);
    await mkdir(join(runDir, "service"), { mode: 0o700 });
    expect(hasInitializedNativePool(runDir)).toBe(true);
  }
);
