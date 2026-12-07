import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { createHash } from "node:crypto";
import * as files from "node:fs/promises";
import {
  chmod,
  copyFile,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rename,
  rm,
  unlink,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { parseNativeAuthoredReceipt } from "../src/backends/native-authored-graph-protocol.ts";
import * as incarnation from "../src/backends/native-authored-process-incarnation.ts";
import { nativeAuthoredProjectPs } from "../src/backends/native-authored-project-observe.ts";
import {
  nativeAuthoredRecoveryPending,
  recoverNativeAuthoredProject,
} from "../src/backends/native-authored-project-recovery.ts";
import {
  loadNativeAuthoredProjectRun,
  nativeAuthoredProjectNamespace,
  nativeAuthoredProjectNothingToRecover,
  withNativeAuthoredProjectAdmission,
} from "../src/backends/native-authored-project-run.ts";
import { NativeAuthoredReservedStartError } from "../src/backends/native-authored-stop-errors.ts";
import { retireNativeAuthoredUnreservedStart } from "../src/backends/native-authored-unreserved-start.ts";
import { createNativeProcessCensusDiagnostics } from "../src/backends/native-process-census-diagnostics.ts";
import {
  type invokeNativeRuntime,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { tryNativeAuthoredCommand } from "../src/lib/native-authored-command.ts";
import { installFixtureProcessCensus } from "./helpers/fixture-process-census.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { waitForFileContent } from "./helpers/wait-for-file-content.ts";

let activeOriginalCases = 0;
let originalLifetimeUnknown = false;
const censusPids = new Set<number>([process.pid]);
beforeEach(() => {
  if (originalLifetimeUnknown) {
    throw new Error("Original-owner fixture lifetime unknown; retained.");
  }
});
function originalCase(name: string, body: () => Promise<void>) {
  test(name, async () => {
    activeOriginalCases++;
    const restoreCensus = installFixtureProcessCensus(() => [...censusPids]);
    try {
      await body();
    } finally {
      activeOriginalCases--;
      restoreCensus();
      censusPids.clear();
      censusPids.add(process.pid);
    }
  }, 30_000);
}
const fixtures: Array<{
  root: string;
  child: ReturnType<typeof Bun.spawn>;
  finish?: () => Promise<void>;
}> = [];
afterEach(async () => {
  if (activeOriginalCases !== 0) {
    originalLifetimeUnknown = true;
  }
  if (originalLifetimeUnknown) {
    return;
  }
  const retained = fixtures.splice(0);
  for (const current of retained) {
    if (current.finish) {
      await current.finish();
    } else if (current.child.exitCode === null) {
      current.child.kill("SIGKILL");
    }
    await current.child.exited;
  }
  for (const root of new Set(retained.map((item) => item.root))) {
    await rm(root, { recursive: true, force: true });
  }
});
function receipt(namespace = "b".repeat(64)) {
  const run = "a".repeat(32);
  const provenance = {
    version: 1,
    kind: "native",
    namespace,
    run,
    input: {
      semantic_hash: "c".repeat(64),
      local_resolution_hash: "d".repeat(64),
      environment_policy_hash: "e".repeat(64),
      selected_profiles: [],
    },
  };
  return parseNativeAuthoredReceipt({
    version: 2,
    kind: "native-graph-runtime",
    owner: "f".repeat(32),
    boot: "00000000-0000-0000-0000-000000000001",
    review: {
      provenance,
      review_id: createHash("sha256")
        .update("hack.native-graph-review/v1\0")
        .update(JSON.stringify(provenance))
        .digest("hex"),
    },
    phase: "ready-observed",
    readiness: { web: "healthy" },
    resources: {
      "network:default": {
        kind: "network",
        key: "default",
        name: `hkn-${run}-network-0`,
        id: "1".repeat(64),
        image: null,
        phase: "created",
        outbound: true,
      },
      "container:web": {
        kind: "container",
        key: "web",
        name: `hkn-${run}-container-0`,
        id: "2".repeat(64),
        image: `sha256:${"3".repeat(64)}`,
        phase: "started",
        networks: ["default"],
      },
    },
  });
}
function removed(original = receipt()) {
  return parseNativeAuthoredReceipt({
    ...original,
    phase: "removed",
    resources: Object.fromEntries(
      Object.entries(original.resources).map(([key, value]) => [
        key,
        { ...value, phase: "removed" },
      ])
    ),
  });
}
async function fixture(
  { bootSession = false, projectNamespace = false } = {},
  liveStop = false,
  preReady?: "interrupted" | "released",
  /**
   * HACK-2715 review round 2: the owner records its original's settlement (as
   * the frontend does once its graph owner exits) before it ends as a crash
   * would, the shape a live-stop owner leaves when its pool boot ended.
   */
  settledBeforeExit = false,
  /**
   * HACK-2775: the frontend is killed and its graph owner outlives it. The
   * frontend exits at once and leaves the original running; the test ends it.
   */
  orphanOriginal = false
) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-frontend-recovery-"))
  );
  await chmod(root, 0o700);
  const scope = {
    projectRoot: root,
    projectDir: join(root, ".hack"),
    nativeHome: join(root, "candidate"),
    branch: "qa",
  };
  await mkdir(scope.projectDir, { mode: 0o700 });
  await mkdir(scope.nativeHome, { mode: 0o700 });
  const selectedReceipt = receipt(
    projectNamespace ? nativeAuthoredProjectNamespace(scope) : undefined
  );
  const program = [
    `import { withNativeAuthoredProjectAdmission } from ${JSON.stringify(join(import.meta.dir, "../src/backends/native-authored-project-run.ts"))};`,
    `const scope = ${JSON.stringify(scope)}; const receipt = ${JSON.stringify(selectedReceipt)};`,
    ...(liveStop ? ["let native, phase='admission'; try {"] : []),
    "await withNativeAuthoredProjectAdmission(scope, async admission => {",
    ...(liveStop ? ["phase='source';"] : []),
    "const source=await admission.prepareSource({run:receipt.review.provenance.run,metadata:{metadata_version:1,overlay:null,overlay_exists:true,workloads:{web:{TOKEN:{scope:'global',secret:true}}},inactive_scopes:[]}});",
    ...(liveStop ? ["phase='reserve';"] : []),
    "const start = await admission.reserve({review:receipt.review});",
    ...(liveStop ? ["phase='publish';"] : []),
    ...(preReady
      ? []
      : [
          "const ready=await admission.publish({expectedStart:start,record:{version:2,kind:'native-authored-project-run',receipt}});",
        ]),
    ...(liveStop
      ? [
          `const {captureNativeAuthoredProcessIncarnation}=await import(${JSON.stringify(join(import.meta.dir, "../src/backends/native-authored-process-incarnation.ts"))});`,
          "phase='spawn';native=Bun.spawn(['/bin/sleep','120'],{detached:true,stdin:'ignore',stdout:'ignore',stderr:'ignore'});",
          `const {installFixtureProcessCensus}=await import(${JSON.stringify(join(import.meta.dir, "helpers/fixture-process-census.ts"))});`,
          "installFixtureProcessCensus(()=>[process.pid,native.pid]);",
          "await Bun.write(scope.projectRoot+'/native-pid',String(native.pid));",
          "phase='capture';const original=await captureNativeAuthoredProcessIncarnation({pid:native.pid,selected:'/bin/sleep',remaining:()=>30000});",
          "phase='endpoint';const live=await admission.publishLiveStop({expectedStart:start,expectedRun:ready,source,original,assertFresh:async()=>undefined,stop:async()=>false});",
          orphanOriginal
            ? "void (async()=>{while(!(await Bun.file(scope.projectRoot+'/stop-original').exists()))await Bun.sleep(10);await Bun.write(scope.projectRoot+'/native-settled','yes');process.exit(77)})();"
            : `void (async()=>{while(!(await Bun.file(scope.projectRoot+'/stop-original').exists()))await Bun.sleep(10);if(native.exitCode===null)native.kill('SIGKILL');await native.exited;${settledBeforeExit ? "await live.settled(()=>30000);" : ""}await Bun.write(scope.projectRoot+'/native-settled','yes');process.exit(77)})();`,
        ]
      : []),
    ...(preReady === "released"
      ? ["}); await Bun.write(scope.projectRoot+'/witness','ready');"]
      : [
          "await Bun.write(scope.projectRoot+'/witness','ready');",
          "await new Promise(resolve=>setTimeout(resolve,120000)); });",
        ]),
    ...(liveStop
      ? [
          "} catch {await Bun.write(scope.projectRoot+'/setup-failure',phase);throw new Error('Original fixture setup refused; values omitted.')} finally {if(native){if(native.exitCode===null)native.kill('SIGKILL');await native.exited;await Bun.write(scope.projectRoot+'/native-settled','yes');}}",
        ]
      : []),
  ].join("\n");
  const child = Bun.spawn([process.execPath, "--eval", program], {
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
    env: privateCliEnv({ root }),
  });
  const finish = liveStop
    ? async () => {
        if (child.exitCode === null) {
          await Bun.write(join(root, "stop-original"), "yes");
        }
        const complete = child.exited.then(() => true);
        let timer: ReturnType<typeof setTimeout> | undefined;
        const known = await Promise.race([
          complete,
          new Promise<false>((resolve) => {
            timer = setTimeout(() => resolve(false), 2000);
          }),
        ]);
        clearTimeout(timer);
        if (
          !(known && (await Bun.file(join(root, "native-settled")).exists()))
        ) {
          originalLifetimeUnknown = true;
          throw new Error("Original fixture settlement is unknown; retained.");
        }
      }
    : undefined;
  fixtures.push({ root, child, finish });
  const deadline = performance.now() + 5000;
  while (!(await Bun.file(join(root, "witness")).exists())) {
    if (child.exitCode !== null || performance.now() >= deadline) {
      const captured =
        liveStop && (await Bun.file(join(root, "setup-failure")).exists())
          ? await Bun.file(join(root, "setup-failure")).text()
          : "unknown";
      const phase = [
        "admission",
        "source",
        "reserve",
        "publish",
        "spawn",
        "capture",
        "endpoint",
      ].includes(captured)
        ? captured
        : "unknown";
      throw new Error(
        `Owned frontend did not publish Ready (${phase}); values omitted.`
      );
    }
    await Bun.sleep(10);
  }
  if (liveStop) {
    censusPids.add(Number(await Bun.file(join(root, "native-pid")).text()));
    censusPids.add(child.pid);
  }
  if (preReady === "released") {
    expect(await child.exited).toBe(0);
  }
  const dir = join(scope.projectDir, ".internal", "native-authored-runs");
  const key = createHash("sha256")
    .update(JSON.stringify(scope.branch))
    .digest("hex");
  const paths = {
    dir,
    ready: join(dir, `${key}.json`),
    start: join(dir, `${key}.start.json`),
    source: join(dir, `${"a".repeat(32)}.source.json`),
    admission: join(dir, `${key}.admission.lock`),
    recovery: join(dir, `${key}.admission.recovery`),
    intent: join(dir, `${key}.json.recovery.json`),
  };
  const calls: string[][] = [];
  let cleanupCalls = 0;
  const selection = {
    version: bootSession ? 2 : 1,
    kind: "native-graph-recovery-selection",
    run: "a".repeat(32),
    receipt: selectedReceipt,
    receipt_sha256: "4".repeat(64),
    owner_sha256: "5".repeat(64),
    ...(bootSession
      ? { host_boot_uuid: "12345678-abcd-abcd-abcd-123456789abc" }
      : { host_boot_micros: 1_791_000_000_000_000 }),
  };
  const result = {
    version: 1,
    kind: "native-graph-live-owner-recovered",
    run: selection.run,
    same_boot: true,
    publication_retired: true,
    receipt: removed(selectedReceipt),
  };
  const request: typeof invokeNativeRuntime = (opts) => {
    expect(opts.privateInput).toBeUndefined();
    expect(opts.cwd).toBe(root);
    calls.push([...opts.args]);
    if (opts.args[2] === "recovery-selection") {
      expect(opts.args).toEqual([
        "graph",
        "native",
        "recovery-selection",
        "--run-id",
        selection.run,
        "--json",
      ]);
      expect(opts.boundNativeAuthoredRecoveryDrain).toBe("selection");
      return Promise.resolve(structuredClone(selection));
    }
    if (opts.args[2] === "recover-live-owner") {
      expect(opts.args).toEqual([
        "graph",
        "native",
        "recover-live-owner",
        "--run-id",
        selection.run,
        "--expect-receipt",
        selection.receipt_sha256,
        "--expect-owner",
        selection.owner_sha256,
        "--json",
      ]);
      expect(opts.boundNativeAuthoredRecoveryDrain).toBe("cleanup");
      cleanupCalls++;
      return Promise.resolve(structuredClone(result));
    }
    expect(opts.args).toEqual([
      "graph",
      "native",
      "inspect",
      "--run-id",
      selection.run,
      "--json",
    ]);
    expect(opts.boundNativeAuthoredReadDrain).toBe(true);
    return Promise.resolve({
      receipt: removed(selectedReceipt),
      observations: { web: null },
    });
  };
  const options = {
    scope,
    runtime: {
      binary: liveStop ? "/bin/sleep" : join(root, "native-request-seam"),
      home: scope.nativeHome,
    },
    timeoutMs: 30_000,
    request,
  };
  return {
    root,
    child,
    scope,
    paths,
    calls,
    request,
    options,
    selection,
    result,
    cleanupCalls: () => cleanupCalls,
    async kill() {
      if (liveStop) {
        await Bun.write(join(root, "stop-original"), "yes");
      } else {
        child.kill("SIGKILL");
      }
      expect(await child.exited).toBe(liveStop ? 77 : 137);
    },
  };
}

for (const admission of ["interrupted", "released"] as const) {
  test(`pre-Ready recovery with ${admission} admission retains its origin and retires without replay`, async () => {
    const current = await fixture({ bootSession: true }, false, admission);
    if (admission === "interrupted") {
      await expect(
        recoverNativeAuthoredProject(current.options)
      ).rejects.toThrow();
      expect(current.calls).toEqual([]);
      await current.kill();
    }
    current.selection.receipt = parseNativeAuthoredReceipt({
      ...receipt(),
      phase: "failed-retained",
    });
    let startupEntered = false;
    const result = await recoverNativeAuthoredProject({
      ...current.options,
      request: async (opts) => {
        await expect(
          withNativeAuthoredProjectAdmission(current.scope, async () => {
            startupEntered = true;
          })
        ).rejects.toThrow();
        return await current.request(opts);
      },
    });
    expect(result.receipt.phase).toBe("removed");
    expect(startupEntered).toBe(false);
    expect(current.cleanupCalls()).toBe(1);
    const intent = JSON.parse(await Bun.file(current.paths.intent).text());
    expect(intent.record.version).toBe(3);
    expect(intent.record.ready).toBeNull();
    expect(intent.record.admission_held).toBe(admission === "released");
    expect(intent.record.admission_releasing).toBe(admission === "released");
    expect(intent.record.phase).toBe("complete");
    expect((await readdir(current.paths.dir)).sort()).toEqual(
      [".gitignore", basename(current.paths.intent)].sort()
    );
    await recoverNativeAuthoredProject(current.options);
    expect(current.cleanupCalls()).toBe(1);
    await withNativeAuthoredProjectAdmission(current.scope, async () => {
      startupEntered = true;
    });
    expect(startupEntered).toBe(true);
  });
}

test("pre-Ready selection accepts runtime Ready and cleanup origins but refuses preparing and pending effects before cleanup", async () => {
  for (const phase of [
    "ready-observed",
    "stop-intent",
    "stopped",
    "removal-intent",
    "removed",
    "preparing",
  ] as const) {
    const current = await fixture({ bootSession: true }, false, "interrupted");
    await current.kill();
    current.selection.receipt = parseNativeAuthoredReceipt({
      ...(phase === "removed" ? removed() : receipt()),
      phase,
    });
    if (phase === "preparing") {
      await expect(
        recoverNativeAuthoredProject(current.options)
      ).rejects.toThrow();
      expect(current.cleanupCalls()).toBe(0);
      expect(await Bun.file(current.paths.start).exists()).toBe(true);
    } else {
      await recoverNativeAuthoredProject(current.options);
      expect(current.cleanupCalls()).toBe(1);
    }
  }
}, 30_000);

test("an interrupted network removal routes from refused inspection only through an exact settled journal selection", async () => {
  for (const eligible of [true, false]) {
    const current = await fixture({ bootSession: true }, false, "released");
    current.selection.receipt = parseNativeAuthoredReceipt({
      ...receipt(),
      phase: eligible ? "removal-intent" : "preparing",
      resources: Object.fromEntries(
        Object.entries(receipt().resources).map(([name, resource]) => [
          name,
          {
            ...resource,
            phase: resource.kind === "network" ? "remove-intent" : "removed",
          },
        ])
      ),
    });
    const calls: string[] = [];
    const failure = await retireNativeAuthoredUnreservedStart({
      ...current.options,
      request: async (opts) => {
        calls.push(opts.args[2] ?? "");
        if (opts.args[2] === "inspect") {
          throw new NativeRuntimeRequestError({
            message: "synthetic missing network",
            nativeCode: "native_graph_admission",
          });
        }
        expect(opts.args[2]).toBe("recovery-selection");
        return current.selection;
      },
    }).catch((error: unknown) => error);
    expect(calls).toEqual(["inspect", "recovery-selection"]);
    expect(await Bun.file(current.paths.start).exists()).toBe(true);
    expect(current.cleanupCalls()).toBe(0);
    if (eligible) {
      expect(failure).toBeInstanceOf(NativeAuthoredReservedStartError);
      await recoverNativeAuthoredProject(current.options);
      expect(current.cleanupCalls()).toBe(1);
    } else {
      expect(failure).toBeInstanceOf(Error);
      expect(failure).not.toBeInstanceOf(NativeAuthoredReservedStartError);
    }
  }
});

test("explicit frontend recovery refuses a live admission before any native request", async () => {
  const current = await fixture();
  await expect(recoverNativeAuthoredProject(current.options)).rejects.toThrow();
  expect(current.calls).toEqual([]);
  expect(
    (await loadNativeAuthoredProjectRun(current.scope))?.record.receipt
  ).toEqual(receipt());
  expect(await Bun.file(current.paths.intent).exists()).toBe(false);
});

test("unreserved probing preserves files on malformed, failed, cancelled or unrelated inspection refusals", async () => {
  for (const scenario of [
    "malformed",
    "failed",
    "cancelled",
    "busy",
  ] as const) {
    const current = await fixture({ bootSession: true }, false, "released");
    const controller = new AbortController();
    const calls: string[] = [];
    const failure = await retireNativeAuthoredUnreservedStart({
      ...current.options,
      signal: controller.signal,
      request: async (opts) => {
        calls.push(opts.args[2] ?? "");
        if (opts.args[2] === "inspect") {
          throw new NativeRuntimeRequestError({
            message: "synthetic inspection refusal",
            nativeCode:
              scenario === "busy"
                ? "native_runtime_busy"
                : "native_graph_admission",
          });
        }
        if (scenario === "cancelled") {
          controller.abort(130);
        }
        if (scenario !== "malformed") {
          throw new Error("synthetic probe failure");
        }
        return { invalid: true };
      },
    }).catch((error: unknown) => error);
    expect(calls).toEqual(
      scenario === "busy" ? ["inspect"] : ["inspect", "recovery-selection"]
    );
    expect(failure).toBeInstanceOf(Error);
    expect(failure).not.toBeInstanceOf(NativeAuthoredReservedStartError);
    expect(await Bun.file(current.paths.start).exists()).toBe(true);
    expect(await Bun.file(current.paths.intent).exists()).toBe(false);
    expect(current.cleanupCalls()).toBe(0);
  }
});

test("successful inspection preserves the reserved-start routing signal through real admission storage", async () => {
  const current = await fixture({ bootSession: true }, false, "released");
  const failure = await retireNativeAuthoredUnreservedStart({
    ...current.options,
    request: async () => current.selection.receipt,
  }).catch((error: unknown) => error);
  expect(failure).toBeInstanceOf(NativeAuthoredReservedStartError);
  expect(await Bun.file(current.paths.start).exists()).toBe(true);
  expect(current.cleanupCalls()).toBe(0);
});

test("fresh pre-Ready admission survives crashes around durable release and retains a failed release exactly", async () => {
  for (const stage of ["prepared", "armed", "released", "error"] as const) {
    const current = await fixture({ bootSession: true }, false, "released");
    current.selection.receipt = parseNativeAuthoredReceipt({
      ...receipt(),
      phase: "failed-retained",
    });
    const witness = join(current.root, "recovery-crash");
    const effects = join(current.root, "cleanup-calls");
    const program = [
      "import {spyOn} from 'bun:test'; import * as files from 'node:fs/promises';",
      `import {recoverNativeAuthoredProject} from ${JSON.stringify(join(import.meta.dir, "../src/backends/native-authored-project-recovery.ts"))};`,
      `const paths=${JSON.stringify(current.paths)},stage=${JSON.stringify(stage)},witness=${JSON.stringify(witness)};`,
      "const pause=async()=>{await Bun.write(witness,stage);await new Promise(resolve=>setTimeout(resolve,120000));};",
      "const rename=files.rename,rmdir=files.rmdir,unlink=files.unlink;",
      "spyOn(files,'unlink').mockImplementation(async(path)=>{await unlink(path);if(stage==='prepared'&&path===paths.intent+'.pending')await pause();});",
      "spyOn(files,'rename').mockImplementation(async(from,to)=>{await rename(from,to);if(to===paths.intent){const {record}=await Bun.file(to).json();if((stage==='prepared'&&record.phase==='prepared')||(stage==='armed'&&record.admission_releasing)){await pause();}}});",
      "spyOn(files,'rmdir').mockImplementation(async(path,...args)=>{await rmdir(path,...args);if(stage==='released'&&path===paths.admission)await pause();});",
      `const selection=${JSON.stringify(current.selection)},result=${JSON.stringify(current.result)};`,
      `try {await recoverNativeAuthoredProject({scope:${JSON.stringify(current.scope)},runtime:${JSON.stringify(current.options.runtime)},timeoutMs:30000,request:async opts=>{`,
      "if(opts.args[2]==='recovery-selection')return selection;",
      `if(opts.args[2]==='recover-live-owner'){await files.appendFile(${JSON.stringify(effects)},'cleanup'+String.fromCharCode(10));return result;}`,
      "if(stage==='error')throw new Error('inspection unavailable');return {receipt:result.receipt,observations:{web:null}};}});throw new Error('unexpected completion');}catch{if(stage!=='error')throw new Error('unexpected refusal');await Bun.write(witness,stage);process.exitCode=77;}",
    ].join("\n");
    const child = Bun.spawn([process.execPath, "--eval", program], {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
      env: privateCliEnv({ root: current.root }),
    });
    fixtures.push({ root: current.root, child });
    await waitForFileContent({
      path: witness,
      what: "pre-Ready recovery crash",
      budgetMs: 5000,
      complete: (text) => (text === stage ? text : undefined),
    });
    if (stage === "error") {
      expect(await child.exited).toBe(77);
    } else {
      child.kill("SIGKILL");
      expect(await child.exited).toBe(137);
    }
    const saved = JSON.parse(
      await Bun.file(current.paths.intent).text()
    ).record;
    expect(saved.version).toBe(3);
    expect(saved.admission_held).toBe(true);
    if (stage === "released") {
      expect(await lstat(current.paths.admission).catch(() => null)).toBeNull();
      let entered = false;
      await expect(
        withNativeAuthoredProjectAdmission(current.scope, async () => {
          entered = true;
        })
      ).rejects.toThrow();
      expect(entered).toBe(false);
      expect(await nativeAuthoredProjectNothingToRecover(current.scope)).toBe(
        false
      );
      // An absent lock is insufficient: the exact intent must have authorized
      // its release. Preserve the original bytes to resume the legitimate case.
      const bytes = await Bun.file(current.paths.intent).text();
      const unarmed = JSON.parse(bytes);
      unarmed.record.admission_releasing = false;
      await Bun.write(current.paths.intent, JSON.stringify(unarmed));
      await expect(
        recoverNativeAuthoredProject(current.options)
      ).rejects.toThrow();
      expect(current.cleanupCalls()).toBe(0);
      await Bun.write(current.paths.intent, bytes);
    } else {
      expect((await lstat(current.paths.admission)).ino).toBe(
        saved.admission.directory.ino
      );
      expect((await lstat(join(current.paths.admission, "owner"))).ino).toBe(
        saved.admission.file.ino
      );
    }
    await recoverNativeAuthoredProject(current.options);
    const prior = (
      await Bun.file(effects)
        .text()
        .catch(() => "")
    ).trim()
      ? 1
      : 0;
    expect(prior + current.cleanupCalls()).toBe(1);
    expect(
      JSON.parse(await Bun.file(current.paths.intent).text()).record.phase
    ).toBe("complete");
  }
}, 30_000);

test("ps reports a stopped pool with an interrupted recovery and preserves its selection", async () => {
  const f = await fixture({ projectNamespace: true });
  await f.kill();
  await expect(
    recoverNativeAuthoredProject({
      ...f.options,
      request: (opts) =>
        opts.args[2] === "recover-live-owner"
          ? Promise.reject(new Error("interrupted"))
          : f.request(opts),
    })
  ).rejects.toThrow();
  const bytes = await Bun.file(f.paths.intent).text();
  const names = (await readdir(f.paths.dir)).sort();
  const inode = (await lstat(f.paths.intent)).ino;
  const binary = f.options.runtime.binary;
  const attempts = join(f.root, "ps-requests");
  const reply = join(f.root, "pool-status");
  await files.writeFile(
    binary,
    `#!/bin/sh
shift 2
echo "$*" >> "${attempts}"
[ "$*" = 'runtime status --json' ] || exit 1
cat "${reply}"
`,
    { mode: 0o700 }
  );
  const observe = () =>
    nativeAuthoredProjectPs({ scope: f.scope, runtime: f.options.runtime });
  for (const status of [
    { phase: "stopped", process_alive: null },
    { phase: "process-exited", process_alive: false },
  ]) {
    await Bun.write(reply, JSON.stringify(status));
    expect(await observe()).toEqual({
      backend: "native",
      status: "runtime_not_running",
      recovery_pending: true,
      run: f.selection.run,
      phase: null,
      items: [],
    });
  }
  for (const status of [
    { phase: "running", process_alive: true },
    { phase: "quiescing", process_alive: false },
    { phase: "stopped", process_alive: true },
    {},
  ]) {
    await Bun.write(reply, JSON.stringify(status));
    await expect(observe()).rejects.toThrow();
  }
  expect((await Bun.file(attempts).text()).trim().split("\n")).toEqual(
    new Array(6).fill("runtime status --json")
  );
  expect(await Bun.file(f.paths.intent).text()).toBe(bytes);
  expect((await lstat(f.paths.intent)).ino).toBe(inode);
  expect((await readdir(f.paths.dir)).sort()).toEqual(names);
  if (process.platform === "darwin" && process.arch === "arm64") {
    await Bun.write(
      join(f.scope.projectDir, "hack.project.json"),
      "intentionally unparseable"
    );
    await Bun.write(
      reply,
      JSON.stringify({ phase: "stopped", process_alive: null })
    );
    for (const json of [false, true]) {
      const proc = Bun.spawn(
        [
          process.execPath,
          join(import.meta.dir, "../index.ts"),
          "ps",
          "--path",
          f.root,
          "--branch",
          "qa",
          ...(json ? ["--json"] : []),
        ],
        {
          cwd: f.root,
          env: privateCliEnv({
            root: f.root,
            env: {
              HACK_RUNTIME_BACKEND: "native",
              HACK_NATIVE_BINARY: binary,
              HACK_NATIVE_HOME: f.scope.nativeHome,
              HACK_LOGGER: "console",
            },
          }),
          stdout: "pipe",
          stderr: "pipe",
          timeout: 15_000,
        }
      );
      const [stdout, stderr, code] = await Promise.all([
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
        proc.exited,
      ]);
      expect(code, stdout + stderr).toBe(0);
      if (json) {
        expect(JSON.parse(stdout)).toMatchObject({
          ok: true,
          data: {
            status: "runtime_not_running",
            recovery_pending: true,
            run: f.selection.run,
            phase: null,
            items: [],
          },
        });
      } else {
        expect(stdout + stderr).toContain("pending recovery");
        expect(stdout + stderr).toContain(
          `hack down --path=${f.root} --branch=qa --recover`
        );
      }
    }
  }
  // Even the same bytes published to a new inode during status invalidate the observation.
  await expect(
    nativeAuthoredProjectPs({
      scope: f.scope,
      runtime: f.options.runtime,
      invoke: async () => {
        await files.writeFile(`${f.paths.intent}.replacement`, bytes, {
          mode: 0o600,
        });
        await rename(`${f.paths.intent}.replacement`, f.paths.intent);
        return { phase: "stopped", process_alive: null };
      },
    })
  ).rejects.toThrow();
  await recoverNativeAuthoredProject(f.options);
  expect(f.cleanupCalls()).toBe(1);
}, 30_000);

test("a pending recovery from another graph namespace cannot report this project's pool stopped", async () => {
  const f = await fixture();
  await f.kill();
  await expect(
    recoverNativeAuthoredProject({
      ...f.options,
      request: (opts) =>
        opts.args[2] === "recover-live-owner"
          ? Promise.reject(new Error("interrupted"))
          : f.request(opts),
    })
  ).rejects.toThrow();
  await files.writeFile(f.options.runtime.binary, "#!/bin/sh\nexit 1\n", {
    mode: 0o700,
  });
  let requests = 0;
  await expect(
    nativeAuthoredProjectPs({
      scope: f.scope,
      runtime: f.options.runtime,
      invoke: async () => {
        requests++;
        return { phase: "stopped", process_alive: null };
      },
    })
  ).rejects.toThrow();
  expect(requests).toBe(0);
});
test("dead frontend recovery binds the stored run, holds startup, retires only after Removed/null and archives completed history", async () => {
  const current = await fixture();
  await current.kill();
  let ordinaryAction = false;
  expect(await nativeAuthoredProjectNothingToRecover(current.scope)).toBe(
    false
  );
  const request: typeof invokeNativeRuntime = async (opts) => {
    await expect(
      withNativeAuthoredProjectAdmission(current.scope, async () => {
        ordinaryAction = true;
      })
    ).rejects.toThrow();
    return await current.request(opts);
  };
  const result = await recoverNativeAuthoredProject({
    ...current.options,
    request,
  });
  expect(result.receipt.phase).toBe("removed");
  expect(ordinaryAction).toBe(false);
  expect(current.cleanupCalls()).toBe(1);
  expect((await readdir(current.paths.dir)).sort()).toEqual(
    [".gitignore", basename(current.paths.intent)].sort()
  );
  const saved = JSON.parse(await Bun.file(current.paths.intent).text());
  expect(saved.record.phase).toBe("complete");
  expect(saved.record.lease_releasing).toBe(true);
  const completedHistory = await Bun.file(current.paths.intent).text();
  const completedFiles = await readdir(current.paths.dir);
  const calls = current.calls.length;
  expect(await nativeAuthoredProjectNothingToRecover(current.scope)).toBe(true);
  // HACK-2823: completed history is not a pending recovery, so a stopped pool is
  // not started for it and the stop refusal does not name `down --recover`.
  expect(await nativeAuthoredRecoveryPending(current.scope)).toBe(false);
  // HACK-2619: ps reads completed recovery history as not started, invoking
  // nothing and changing nothing, as the reference says.
  const ps = () =>
    nativeAuthoredProjectPs({
      runtime: current.options.runtime,
      scope: current.scope,
      invoke: () => Promise.reject(new Error("ps must not invoke the runtime")),
    });
  expect(await ps()).toEqual({
    backend: "native",
    status: "not_started",
    run: null,
    phase: null,
    items: [],
  });
  if (process.platform === "darwin") {
    const stdout: string[] = [];
    const write = spyOn(process.stdout, "write").mockImplementation(
      (chunk: string | Uint8Array) => {
        stdout.push(String(chunk));
        return true;
      }
    );
    let code: number | null;
    try {
      code = await tryNativeAuthoredCommand({
        selected: { kind: "native", projectRoot: current.root },
        options: {
          cwd: current.root,
          operation: "ps",
          json: true,
          instance: current.scope.branch ?? undefined,
        },
        env: {
          HACK_RUNTIME_BACKEND: "native",
          HACK_NATIVE_BINARY: current.options.runtime.binary,
          HACK_NATIVE_HOME: current.scope.nativeHome,
        },
      });
    } finally {
      write.mockRestore();
    }
    expect(code).toBe(0);
    expect(JSON.parse(stdout.join(""))).toMatchObject({
      ok: true,
      data: { status: "not_started", run: null, items: [] },
    });
  }
  expect(current.calls.length).toBe(calls);
  expect(await Bun.file(current.paths.intent).text()).toBe(completedHistory);
  expect(await readdir(current.paths.dir)).toEqual(completedFiles);
  for (const phase of ["prepared", "admission-retirement"]) {
    await files.writeFile(
      current.paths.intent,
      JSON.stringify({ ...saved, record: { ...saved.record, phase } })
    );
    expect(await nativeAuthoredProjectNothingToRecover(current.scope)).toBe(
      false
    );
    expect(await nativeAuthoredRecoveryPending(current.scope)).toBe(true);
    // Recovery that is not complete stays a refusal, not a false "not started".
    await expect(ps()).rejects.toThrow();
  }
  await files.writeFile(current.paths.intent, completedHistory);
  expect(await nativeAuthoredProjectNothingToRecover(current.scope)).toBe(true);
  await recoverNativeAuthoredProject(current.options);
  expect(current.cleanupCalls()).toBe(1);
  await withNativeAuthoredProjectAdmission(current.scope, async () => {
    ordinaryAction = true;
  });
  expect(ordinaryAction).toBe(true);
  expect((await readdir(current.paths.dir)).sort()).toEqual([
    ".gitignore",
    `${current.selection.run}.frontend-recovered.json`,
  ]);
  expect(
    (
      await lstat(
        join(
          current.paths.dir,
          `${current.selection.run}.frontend-recovered.json`
        )
      )
    ).nlink
  ).toBe(1);
});

// HACK-2797 (seen on a real VM at load 110 to 370): every step of a recovery
// completed, yet together they outran its fixed budget and a healthy
// `hack down` refused. The budget now bounds a stall: each completed native
// request starts it again. A step that stalls past it still refuses.
test("HACK-2797: a slow but progressing recovery completes; a stalled step still refuses and retains its state", async () => {
  const slow = await fixture();
  await slow.kill();
  // The first three native requests take 2.5 s each: 7.5 s in all, beyond
  // the 6 s budget, while each one fits it.
  let requests = 0;
  const result = await recoverNativeAuthoredProject({
    ...slow.options,
    timeoutMs: 6000,
    request: async (opts) => {
      requests++;
      if (requests <= 3) {
        expect(opts.timeoutMs).toBeGreaterThan(2500);
        await Bun.sleep(2500);
      }
      return await slow.request(opts);
    },
  });
  expect(result.receipt.phase).toBe("removed");
  expect(requests).toBeGreaterThanOrEqual(3);
  expect(slow.cleanupCalls()).toBe(1);

  const stalled = await fixture();
  await stalled.kill();
  const before = (await readdir(stalled.paths.dir)).sort();
  await expect(
    recoverNativeAuthoredProject({
      ...stalled.options,
      timeoutMs: 2000,
      // A request outlasting its timeout fails, as the runtime client's does.
      request: async (opts) => {
        const timeoutMs = opts.timeoutMs ?? 0;
        await Bun.sleep(Math.min(2500, timeoutMs));
        if (timeoutMs < 2500) {
          throw new Error("Native request timed out; values omitted.");
        }
        return await stalled.request(opts);
      },
    })
  ).rejects.toThrow();
  // Nothing was removed; the next run of the same command recovers it.
  expect(stalled.cleanupCalls()).toBe(0);
  expect((await readdir(stalled.paths.dir)).length).toBeGreaterThanOrEqual(
    before.length
  );
  const again = await recoverNativeAuthoredProject(stalled.options);
  expect(again.receipt.phase).toBe("removed");
}, 60_000);

test("frontend recovery preserves UUID selection through complete retry without changing Ready or control versions", async () => {
  const current = await fixture({ bootSession: true });
  await current.kill();
  await recoverNativeAuthoredProject(current.options);
  const saved = JSON.parse(await Bun.file(current.paths.intent).text());
  expect(saved.record.native.version).toBe(2);
  expect(saved.record.native.host_boot_uuid).toBe(
    "12345678-abcd-abcd-abcd-123456789abc"
  );
  expect(saved.record.native).not.toHaveProperty("host_boot_micros");
  expect(saved.record.native.receipt.version).toBe(2);
  await recoverNativeAuthoredProject(current.options);
  expect(current.cleanupCalls()).toBe(1);
});

test("recovery refuses foreign Removed membership or nonnull current observations and retains frontend authority", async () => {
  for (const attack of ["id", "observation"]) {
    const current = await fixture();
    await current.kill();
    const request: typeof invokeNativeRuntime = async (opts) => {
      const value = await current.request(opts);
      if (opts.args[2] === "inspect") {
        if (attack === "id") {
          const receipt = removed();
          return {
            receipt: {
              ...receipt,
              resources: {
                ...receipt.resources,
                "container:web": {
                  ...receipt.resources["container:web"],
                  id: "9".repeat(64),
                },
              },
            },
            observations: { web: null },
          };
        }
        return {
          receipt: removed(),
          observations: { web: { state: "running", health: "healthy" } },
        };
      }
      return value;
    };
    await expect(
      recoverNativeAuthoredProject({ ...current.options, request })
    ).rejects.toThrow();
    expect(current.cleanupCalls()).toBe(1);
    for (const path of [
      current.paths.ready,
      current.paths.start,
      current.paths.source,
      current.paths.admission,
    ]) {
      expect(await lstat(path)).toBeDefined();
    }
    expect(
      JSON.parse(await Bun.file(current.paths.intent).text()).record.phase
    ).toBe("native-removed");
  }
});

test("same-byte source replacement after cleanup cannot authorize frontend retirement", async () => {
  const current = await fixture();
  await current.kill();
  const original = (await lstat(current.paths.source)).ino;
  const request: typeof invokeNativeRuntime = async (opts) => {
    const value = await current.request(opts);
    if (opts.args[2] === "recover-live-owner") {
      await copyFile(current.paths.source, join(current.root, "replacement"));
      await chmod(join(current.root, "replacement"), 0o600);
      await rename(join(current.root, "replacement"), current.paths.source);
    }
    return value;
  };
  await expect(
    recoverNativeAuthoredProject({ ...current.options, request })
  ).rejects.toThrow();
  expect((await lstat(current.paths.source)).ino).not.toBe(original);
  expect(await Bun.file(current.paths.ready).exists()).toBe(true);
  expect(
    JSON.parse(await Bun.file(current.paths.intent).text()).record.phase
  ).toBe("prepared");
});

test("retirement intent authorizes only its exact file absence after interrupted unlink", async () => {
  const current = await fixture();
  await current.kill();
  const originalUnlink = files.unlink;
  let interrupted = false;
  const spy = spyOn(files, "unlink").mockImplementation(async (path) => {
    await originalUnlink(path);
    if (path === current.paths.ready && !interrupted) {
      interrupted = true;
      throw new Error("Exact unlink completed before interrupted phase save.");
    }
  });
  try {
    await expect(
      recoverNativeAuthoredProject(current.options)
    ).rejects.toThrow();
  } finally {
    spy.mockRestore();
  }
  expect(interrupted).toBe(true);
  expect(await Bun.file(current.paths.ready).exists()).toBe(false);
  expect(
    JSON.parse(await Bun.file(current.paths.intent).text()).record.phase
  ).toBe("ready-retirement");
  await recoverNativeAuthoredProject(current.options);
  expect(current.cleanupCalls()).toBe(1);
  expect(
    JSON.parse(await Bun.file(current.paths.intent).text()).record.phase
  ).toBe("complete");
});

test("unexpected ready absence and pending intent never become retry or ordinary startup authority", async () => {
  const current = await fixture();
  await current.kill();
  const request: typeof invokeNativeRuntime = async (opts) => {
    const value = await current.request(opts);
    if (opts.args[2] === "inspect") {
      throw new Error("Inspection retained.");
    }
    return value;
  };
  await expect(
    recoverNativeAuthoredProject({ ...current.options, request })
  ).rejects.toThrow();
  expect(
    JSON.parse(await Bun.file(current.paths.intent).text()).record.phase
  ).toBe("native-removed");
  await unlink(current.paths.ready);
  const before = current.calls.length;
  await expect(recoverNativeAuthoredProject(current.options)).rejects.toThrow();
  expect(current.calls.length).toBe(before);
  await Bun.write(`${current.paths.intent}.pending`, "retained");
  await chmod(`${current.paths.intent}.pending`, 0o600);
  await expect(recoverNativeAuthoredProject(current.options)).rejects.toThrow();
  let called = false;
  await expect(
    withNativeAuthoredProjectAdmission(current.scope, async () => {
      called = true;
    })
  ).rejects.toThrow();
  expect(called).toBe(false);
});

async function interruptTakeover(
  current: Awaited<ReturnType<typeof fixture>>,
  stage: "reserved" | "promoted" | "released-owner" | "unreserved",
  kill = true
) {
  const witness = join(current.root, `takeover-${stage}`);
  const program = [
    "import {spyOn} from 'bun:test'; import * as files from 'node:fs/promises';",
    `import {recoverNativeAuthoredProject} from ${JSON.stringify(join(import.meta.dir, "../src/backends/native-authored-project-recovery.ts"))};`,
    `const paths=${JSON.stringify(current.paths)}; const stage=${JSON.stringify(stage)}; const witness=${JSON.stringify(witness)};`,
    "const pause=async()=>{await Bun.write(witness,stage);await new Promise(resolve=>setTimeout(resolve,120000));};",
    "const rename=files.rename, unlink=files.unlink, open=files.open;",
    "spyOn(files,'rename').mockImplementation(async(from,to)=>{",
    "if(stage==='reserved'&&from===paths.recovery+'/owner.pending'&&to===paths.recovery+'/owner'){await pause();}",
    "await rename(from,to);",
    "if(stage==='promoted'&&from===paths.recovery+'/owner.pending'&&to===paths.recovery+'/owner'){await pause();}",
    "});",
    "spyOn(files,'unlink').mockImplementation(async(path)=>{await unlink(path);if(stage==='released-owner'&&path===paths.recovery+'/owner'){await pause();}});",
    "spyOn(files,'open').mockImplementation(async(...args)=>{if(stage==='unreserved'&&args[0]===paths.intent+'.pending'){await pause();}return Reflect.apply(open,files,args);});",
    `const selection=${JSON.stringify(current.selection)};const result=${JSON.stringify(current.result)};`,
    `await recoverNativeAuthoredProject({scope:${JSON.stringify(current.scope)},runtime:${JSON.stringify(current.options.runtime)},timeoutMs:30000,request:async opts=>{`,
    "if(opts.args[2]!=='inspect'){throw new Error('Already removed retry must not replay cleanup.');}",
    "return {receipt:result.receipt,observations:{web:null}};}});",
    "await Bun.write(witness,'unexpected-completion');",
  ].join("\n");
  const child = Bun.spawn([process.execPath, "--eval", program], {
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
    env: { PATH: process.env.PATH, TMPDIR: process.env.TMPDIR },
  });
  fixtures.push({ root: current.root, child });
  const observed = await waitForFileContent({
    path: witness,
    what: "owned takeover interruption",
    budgetMs: 5000,
    complete: (text) => {
      if (text === stage) {
        return text;
      }
      if (!stage.startsWith(text) || child.exitCode !== null) {
        throw new Error("Owned takeover did not reach the named interruption.");
      }
      return undefined;
    },
  });
  expect(observed).toBe(stage);
  if (kill) {
    child.kill("SIGKILL");
    expect(await child.exited).toBe(137);
  }
  return child;
}

test("durably reserved takeover survives exact abrupt exits before promotion, after promotion and during final release", async () => {
  for (const stage of ["reserved", "promoted", "released-owner"] as const) {
    const current = await fixture();
    await current.kill();
    const request: typeof invokeNativeRuntime = async (opts) => {
      const value = await current.request(opts);
      if (opts.args[2] === "inspect") {
        throw new Error("Retain native-removed for the next exact attempt.");
      }
      return value;
    };
    await expect(
      recoverNativeAuthoredProject({ ...current.options, request })
    ).rejects.toThrow();
    const original = JSON.parse(
      await Bun.file(current.paths.intent).text()
    ).record;
    expect(original.phase).toBe("native-removed");
    await interruptTakeover(current, stage);
    const interrupted = JSON.parse(
      await Bun.file(current.paths.intent).text()
    ).record;
    for (const key of ["ready", "start", "source", "admission", "native"]) {
      expect(interrupted[key]).toEqual(original[key]);
    }
    if (stage === "released-owner") {
      expect(interrupted.lease_releasing).toBe(true);
      expect(interrupted.next_lease).toBeNull();
      expect(await readdir(current.paths.recovery)).toEqual([]);
    } else {
      expect(interrupted.next_lease).not.toBeNull();
      expect(
        (
          await lstat(
            join(
              current.paths.recovery,
              stage === "reserved" ? "owner.pending" : "owner"
            )
          )
        ).ino
      ).toBe(interrupted.next_lease.file.ino);
    }
    expect(
      (await recoverNativeAuthoredProject(current.options)).receipt.phase
    ).toBe("removed");
    expect(current.cleanupCalls()).toBe(1);
    expect(
      JSON.parse(await Bun.file(current.paths.intent).text()).record.phase
    ).toBe("complete");
  }
}, 30_000);

test("an abrupt exit before candidate reservation retains unknown pending publication without runtime replay", async () => {
  const current = await fixture();
  await current.kill();
  const request: typeof invokeNativeRuntime = async (opts) => {
    const value = await current.request(opts);
    if (opts.args[2] === "inspect") {
      throw new Error("Retain native-removed.");
    }
    return value;
  };
  await expect(
    recoverNativeAuthoredProject({ ...current.options, request })
  ).rejects.toThrow();
  await interruptTakeover(current, "unreserved");
  const record = JSON.parse(await Bun.file(current.paths.intent).text()).record;
  expect(record.next_lease).toBeNull();
  expect(await readdir(current.paths.recovery)).toEqual(["owner.pending"]);
  const before = current.calls.length;
  await expect(recoverNativeAuthoredProject(current.options)).rejects.toThrow();
  expect(current.calls.length).toBe(before);
  expect(await readdir(current.paths.recovery)).toEqual(["owner.pending"]);
});

test("reserved takeover refuses live candidates and same-byte replaced pending inodes before requests", async () => {
  for (const attack of ["live", "replacement"] as const) {
    const current = await fixture();
    await current.kill();
    const request: typeof invokeNativeRuntime = async (opts) => {
      const value = await current.request(opts);
      if (opts.args[2] === "inspect") {
        throw new Error("Retain native-removed.");
      }
      return value;
    };
    await expect(
      recoverNativeAuthoredProject({ ...current.options, request })
    ).rejects.toThrow();
    const child = await interruptTakeover(
      current,
      "reserved",
      attack !== "live"
    );
    const pending = join(current.paths.recovery, "owner.pending");
    const original = await lstat(pending);
    if (attack === "replacement") {
      const replacement = join(current.root, "replacement-owner");
      await Bun.write(replacement, await Bun.file(pending).text());
      await chmod(replacement, 0o600);
      await rename(replacement, pending);
      expect((await lstat(pending)).ino).not.toBe(original.ino);
    }
    const before = current.calls.length;
    await expect(
      recoverNativeAuthoredProject(current.options)
    ).rejects.toThrow();
    expect(current.calls.length).toBe(before);
    expect(await Bun.file(current.paths.ready).exists()).toBe(true);
    if (attack === "live") {
      expect(child.exitCode).toBeNull();
      expect((await lstat(pending)).ino).toBe(original.ino);
      child.kill("SIGKILL");
      expect(await child.exited).toBe(137);
      await recoverNativeAuthoredProject(current.options);
      expect(current.cleanupCalls()).toBe(1);
    } else {
      expect((await lstat(pending)).ino).not.toBe(original.ino);
    }
  }
}, 30_000);

test("fresh recovery release failure retains each exact owner until a dead-owner retry", async () => {
  for (const guard of ["mutation", "lease"] as const) {
    const current = await fixture();
    await current.kill();
    const witness = join(current.root, `fresh-release-${guard}`);
    const program = [
      "import {spyOn} from 'bun:test'; import * as files from 'node:fs/promises';",
      `import {recoverNativeAuthoredProject} from ${JSON.stringify(join(import.meta.dir, "../src/backends/native-authored-project-recovery.ts"))};`,
      `const paths=${JSON.stringify(current.paths)}, guard=${JSON.stringify(guard)}, witness=${JSON.stringify(witness)};`,
      "const open=files.open;let rejected=false,cleanupCalls=0;",
      "spyOn(files,'open').mockImplementation(async(...args)=>{",
      "if(!rejected&&args[0]===paths.intent+'.pending'&&await Bun.file(paths.intent).exists()){",
      "const record=(await Bun.file(paths.intent).json()).record;",
      "if(record.phase==='complete'&&record.mutation_releasing===(guard==='lease')){rejected=true;throw new Error('Fixed release publication refusal.');}",
      "}return Reflect.apply(open,files,args);});",
      `const selection=${JSON.stringify(current.selection)},result=${JSON.stringify(current.result)};`,
      `try{await recoverNativeAuthoredProject({scope:${JSON.stringify(current.scope)},runtime:${JSON.stringify(current.options.runtime)},timeoutMs:30000,request:async opts=>{`,
      "if(opts.args[2]==='recovery-selection'){return selection;}if(opts.args[2]==='recover-live-owner'){cleanupCalls++;return result;}",
      "return {receipt:result.receipt,observations:{web:null}};}});throw new Error('Unexpected recovery success.');}",
      "catch{if(!rejected){throw new Error('Release boundary not observed.');}}",
      "await Bun.write(witness,JSON.stringify({rejected,cleanupCalls}));",
    ].join("\n");
    const child = Bun.spawn([process.execPath, "--eval", program], {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
      env: { PATH: process.env.PATH, TMPDIR: process.env.TMPDIR },
    });
    fixtures.push({ root: current.root, child });
    const deadline = performance.now() + 5000;
    while (!(await Bun.file(witness).exists())) {
      if (child.exitCode !== null || performance.now() >= deadline) {
        throw new Error("Owned fresh recovery did not reach release refusal.");
      }
      await Bun.sleep(10);
    }
    expect(await child.exited).toBe(0);
    expect(await Bun.file(witness).json()).toEqual({
      rejected: true,
      cleanupCalls: 1,
    });
    const record = JSON.parse(
      await Bun.file(current.paths.intent).text()
    ).record;
    expect(record.phase).toBe("complete");
    expect(
      record[guard === "lease" ? "lease_releasing" : "mutation_releasing"]
    ).toBe(false);
    const owner =
      guard === "lease"
        ? join(current.paths.recovery, "owner")
        : join(
            current.paths.dir,
            `${basename(current.paths.ready, ".json")}.lock`,
            "owner"
          );
    expect((await lstat(owner)).ino).toBe(record[guard].file.ino);
    expect(
      (await recoverNativeAuthoredProject(current.options)).receipt.phase
    ).toBe("removed");
    expect(current.cleanupCalls()).toBe(0);
    expect(await Bun.file(owner).exists()).toBe(false);
  }
}, 30_000);

originalCase(
  "new no-host death uses fixture-scoped read-only quiescence facts and retires only its exact bound record",
  async () => {
    const current = await fixture({ bootSession: true }, true);
    await expect(
      recoverNativeAuthoredProject(current.options)
    ).rejects.toThrow();
    expect(current.calls).toEqual([]);
    await current.kill();
    let observedFailure: unknown;
    const observe = incarnation.assertNativeAuthoredProcessQuiescent;
    const diagnostics = createNativeProcessCensusDiagnostics();
    const observer = spyOn(
      incarnation,
      "assertNativeAuthoredProcessQuiescent"
    ).mockImplementation(async (...args) => {
      try {
        return await observe(args[0], args[1], { diagnostics });
      } catch (error) {
        console.error(JSON.stringify({ censusPhases: diagnostics.snapshot() }));
        observedFailure = error;
        throw error;
      }
    });
    try {
      if (process.platform === "darwin") {
        let actualFailure: unknown;
        const publicResult = tryNativeAuthoredCommand({
          selected: { kind: "native", projectRoot: current.root },
          options: {
            cwd: current.root,
            operation: "down",
            recover: true,
            instance: "qa",
          },
          env: {
            HACK_RUNTIME_BACKEND: "native",
            HACK_NATIVE_BINARY: "/bin/sleep",
            HACK_NATIVE_HOME: current.scope.nativeHome,
            HACK_COMPOSE_STARTUP_TIMEOUT_MS: "30000",
          },
          recover: async (options) => {
            try {
              return await recoverNativeAuthoredProject({
                ...options,
                request: current.request,
              });
            } catch (error) {
              actualFailure = error;
              throw error;
            }
          },
          serve: () => {
            throw new Error("Recovery must not start a generation.");
          },
        });
        try {
          expect(await publicResult).toBe(0);
        } catch (error) {
          throw observedFailure ?? actualFailure ?? error;
        }
      } else {
        expect(
          (await recoverNativeAuthoredProject(current.options)).receipt.phase
        ).toBe("removed");
      }
    } finally {
      if (!originalLifetimeUnknown) {
        observer.mockRestore();
      }
    }
    expect(current.cleanupCalls()).toBe(1);
    expect((await readdir(current.paths.dir)).sort()).toEqual(
      [".gitignore", basename(current.paths.intent)].sort()
    );
    const saved = JSON.parse(await Bun.file(current.paths.intent).text());
    expect(saved.record.version).toBe(2);
    expect(saved.record.live_stop_retired).toBe(true);
    expect(saved.record.live_stop.original.parent).toBe(current.child.pid);
  }
);
for (const attack of [
  "legacy",
  "foreign",
  "replaced",
  "occupied",
  "last-await",
] as const) {
  originalCase(
    `new no-host recovery retains original bindings on ${attack}`,
    async () => {
      const current = await fixture({ bootSession: true }, true);
      await current.kill();
      const endpoint = (await readdir(current.paths.dir)).find((name) =>
        name.endsWith(".live-stop.json")
      );
      if (!endpoint) {
        throw new Error("Missing owned endpoint");
      }
      const path = join(current.paths.dir, endpoint);
      const text = await Bun.file(path).text();
      const value = JSON.parse(text);
      if (attack === "legacy") {
        value.version = 1;
        value.original = undefined;
        await files.writeFile(path, JSON.stringify(value));
      }
      if (attack === "foreign") {
        value.original.parent++;
        await files.writeFile(path, JSON.stringify(value));
      }
      if (attack === "replaced") {
        await rename(path, `${path}.old`);
        await files.writeFile(path, text, { mode: 0o600 });
      }
      if (attack === "occupied") {
        value.original.pid = process.pid;
        value.original.group = process.pid;
        value.original.session = String(process.pid);
        await files.writeFile(path, JSON.stringify(value));
      }
      const request: typeof invokeNativeRuntime = async (opts) => {
        const reply = await current.request(opts);
        if (attack === "last-await" && opts.args[2] === "recover-live-owner") {
          await files.writeFile(path, `${text} `);
        }
        return reply;
      };
      // Rebirth before the first selection is not historical authority; pinning is
      // performed under the recovery lease, so replace during the selected await.
      if (attack === "replaced") {
        const atSelection: typeof invokeNativeRuntime = async (opts) => {
          const reply = await request(opts);
          if (opts.args[2] === "recovery-selection") {
            await rename(path, `${path}.again`);
            await files.writeFile(path, text, { mode: 0o600 });
          }
          return reply;
        };
        await expect(
          recoverNativeAuthoredProject({
            ...current.options,
            request: atSelection,
          })
        ).rejects.toThrow();
      } else {
        await expect(
          recoverNativeAuthoredProject({ ...current.options, request })
        ).rejects.toThrow();
      }
      expect(await Bun.file(current.paths.ready).exists()).toBe(true);
      expect(await Bun.file(current.paths.start).exists()).toBe(true);
      expect(await Bun.file(current.paths.source).exists()).toBe(true);
      expect(await Bun.file(path).exists()).toBe(true);
      expect(current.cleanupCalls()).toBe(attack === "last-await" ? 1 : 0);
    }
  );
}

originalCase(
  "unknown original session census retains every binding before native selection",
  async () => {
    const current = await fixture({ bootSession: true }, true);
    await current.kill();
    const spy = spyOn(
      incarnation,
      "assertNativeAuthoredProcessQuiescent"
    ).mockRejectedValue(
      new Error("Unknown complete session census; values omitted.")
    );
    try {
      await expect(
        recoverNativeAuthoredProject(current.options)
      ).rejects.toThrow();
      expect(current.calls).toEqual([]);
      for (const path of [
        current.paths.ready,
        current.paths.start,
        current.paths.source,
      ]) {
        expect(await Bun.file(path).exists()).toBe(true);
      }
      expect(await Bun.file(current.paths.intent).exists()).toBe(false);
    } finally {
      if (!originalLifetimeUnknown) {
        spy.mockRestore();
      }
    }
  }
);

// HACK-2715 review round 2 (seen on a real VM at 3c88966f, rows 1 and 3): a ready
// live-stop owner whose pool boot ended records its original's settlement and
// ends as a crash would, keeping its admission lock and every record. Plain
// `hack down` then finds no owner to ask and settles the run through the
// dead-owner recovery in the same command; nothing is left that refuses `up -d`.
originalCase(
  "a live-stop owner that ended as a crash would after its pool boot ended is cleared by plain hack down",
  async () => {
    const current = await fixture({ bootSession: true }, true, undefined, true);
    await current.kill();
    const settled = (await readdir(current.paths.dir)).filter((name) =>
      name.endsWith(".live-stop.json.settled")
    );
    expect(settled).toHaveLength(1);
    expect(
      (await readdir(current.paths.dir)).some((name) =>
        name.endsWith(".admission.lock")
      )
    ).toBe(true);
    if (process.platform === "darwin") {
      expect(
        await tryNativeAuthoredCommand({
          selected: { kind: "native", projectRoot: current.root },
          options: { cwd: current.root, operation: "down", instance: "qa" },
          env: {
            HACK_RUNTIME_BACKEND: "native",
            HACK_NATIVE_BINARY: "/bin/sleep",
            HACK_NATIVE_HOME: current.scope.nativeHome,
            HACK_COMPOSE_STARTUP_TIMEOUT_MS: "30000",
          },
          stoppedPoolRun: () => Promise.resolve("none"),
          recover: (options) =>
            recoverNativeAuthoredProject({
              ...options,
              request: current.request,
            }),
          serve: () => {
            throw new Error("Recovery must not start a generation.");
          },
        })
      ).toBe(0);
    } else {
      expect(
        (await recoverNativeAuthoredProject(current.options)).receipt.phase
      ).toBe("removed");
    }
    expect(current.cleanupCalls()).toBe(1);
    // Only the completed recovery history is left, so a new start is admitted.
    expect((await readdir(current.paths.dir)).sort()).toEqual(
      [".gitignore", basename(current.paths.intent)].sort()
    );
    const saved = JSON.parse(await Bun.file(current.paths.intent).text());
    expect(saved.record.live_stop_retired).toBe(true);
    expect(saved.record.live_stop.settled).not.toBeNull();
    // The recovery selected the dead owner's own leftover admission lock (review
    // round 4): its committed intent names that owner, and the lock is gone.
    expect(saved.record.admission.kind).toBe("native-private-interrupted-lock");
    expect(saved.record.admission.owner.pid).toBe(current.child.pid);
    expect(saved.record.live_stop.original.parent).toBe(current.child.pid);
  }
);

// HACK-2775 (seen on a real VM): the foreground `hack up` is killed and its
// graph owner outlives it. Since the fix the owner stops the run with data
// retained by itself, keeps its publication and exits. The recovery waits for
// that exit before any lock or native request, then selects the run Removed
// and retires the dead frontend's records.
originalCase(
  "HACK-2775: a lost frontend's owner that is still stopping is awaited, then its removed run is recovered",
  async () => {
    const current = await fixture(
      { bootSession: true },
      true,
      undefined,
      false,
      true
    );
    const native = Number(
      await Bun.file(join(current.root, "native-pid")).text()
    );
    const { NativeAuthoredStopOwnerStillStoppingError } = await import(
      "../src/backends/native-authored-stop-errors.ts"
    );
    const { waitForNativeAuthoredLostFrontendOwner } = await import(
      "../src/backends/native-authored-live-stop.ts"
    );
    try {
      // The frontend is killed; its owner still runs its own stop.
      await current.kill();
      const before = (await readdir(current.paths.dir)).sort();
      let announced = 0;
      await expect(
        recoverNativeAuthoredProject({
          ...current.options,
          onOwnerStopping: () => announced++,
          awaitLostFrontendOwner: (opts) =>
            waitForNativeAuthoredLostFrontendOwner({ ...opts, waitMs: 300 }),
        })
      ).rejects.toBeInstanceOf(NativeAuthoredStopOwnerStillStoppingError);
      expect(announced).toBe(1);
      // Nothing was asked of the runtime and nothing was changed.
      expect(current.calls).toEqual([]);
      expect((await readdir(current.paths.dir)).sort()).toEqual(before);
      // The owner removed its run, then exits while the next command waits.
      current.selection.receipt = removed();
      setTimeout(() => process.kill(native, "SIGKILL"), 300);
      let bound: number | undefined;
      const result = await recoverNativeAuthoredProject({
        ...current.options,
        onOwnerStopping: () => announced++,
        // HACK-2797: the wait is as long as the recovery's own budget.
        awaitLostFrontendOwner: (opts) => {
          bound = opts.waitMs;
          return waitForNativeAuthoredLostFrontendOwner(opts);
        },
      });
      expect(bound).toBe(current.options.timeoutMs);
      expect(announced).toBe(2);
      expect(result.receipt.phase).toBe("removed");
      expect(current.cleanupCalls()).toBe(1);
      expect((await readdir(current.paths.dir)).sort()).toEqual(
        [".gitignore", basename(current.paths.intent)].sort()
      );
      const saved = JSON.parse(await Bun.file(current.paths.intent).text());
      expect(saved.record.version).toBe(2);
      expect(saved.record.live_stop_retired).toBe(true);
      expect(saved.record.native.receipt.phase).toBe("removed");
    } finally {
      try {
        process.kill(native, "SIGKILL");
      } catch {
        // Already gone.
      }
    }
  }
);

// HACK-2780 (HACK-2781 case 2): an owner that never stops itself after its
// frontend was lost (one started by an earlier release) is taken over by
// plain `hack down` once the wait ends: the owner answers its own
// authenticated cleanup, retires its publication and exits, and the recovery
// retires the lost frontend's records from that removed receipt without a
// runtime recovery selection. `hack down --recover` never takes over.
originalCase(
  "HACK-2780: plain down takes over an owner that never stops itself; down --recover refuses with the command that does",
  async () => {
    const current = await fixture(
      { bootSession: true },
      true,
      undefined,
      false,
      true
    );
    const native = Number(
      await Bun.file(join(current.root, "native-pid")).text()
    );
    const { NativeAuthoredStopOwnerStillStoppingError } = await import(
      "../src/backends/native-authored-stop-errors.ts"
    );
    const { waitForNativeAuthoredLostFrontendOwner } = await import(
      "../src/backends/native-authored-live-stop.ts"
    );
    const short = (
      opts: Parameters<typeof waitForNativeAuthoredLostFrontendOwner>[0]
    ) => waitForNativeAuthoredLostFrontendOwner({ ...opts, waitMs: 300 });
    try {
      await current.kill();
      const before = (await readdir(current.paths.dir)).sort();
      // Without a takeover the wait ends with the owner still running.
      await expect(
        recoverNativeAuthoredProject({
          ...current.options,
          awaitLostFrontendOwner: short,
        })
      ).rejects.toBeInstanceOf(NativeAuthoredStopOwnerStillStoppingError);
      expect(current.calls).toEqual([]);
      expect((await readdir(current.paths.dir)).sort()).toEqual(before);
      const notes: string[] = [];
      const result = await recoverNativeAuthoredProject({
        ...current.options,
        awaitLostFrontendOwner: short,
        request: async (opts) => {
          if (opts.args[2] === "control") {
            expect(opts.boundNativeStatusDrain).toBeUndefined();
            current.calls.push([...opts.args]);
            expect(opts.args).toEqual([
              "graph",
              "native",
              "control",
              "--run-id",
              "a".repeat(32),
              "--action",
              "cleanup",
              "--json",
            ]);
            // The live owner stops the run, retires its publication, exits.
            process.kill(native, "SIGKILL");
            return {
              version: 2,
              kind: "native-graph-control-reply",
              run: "a".repeat(32),
              review: receipt().review.review_id,
              result: { outcome: "cleaned", receipt: removed() },
            };
          }
          return await current.request(opts);
        },
        takeover: {
          prepareHook: () => {
            throw new Error("A project without hooks runs no hook.");
          },
          onTakeover: (kind) => notes.push(kind),
        },
      });
      expect(notes).toEqual(["stop"]);
      expect(result.receipt.phase).toBe("removed");
      // No runtime recovery selection or live-owner recovery was needed.
      expect(current.cleanupCalls()).toBe(0);
      expect(
        current.calls.filter((args) => args[2] === "recovery-selection")
      ).toEqual([]);
      expect((await readdir(current.paths.dir)).sort()).toEqual(
        [".gitignore", basename(current.paths.intent)].sort()
      );
      const saved = JSON.parse(await Bun.file(current.paths.intent).text());
      expect(saved.record.native.kind).toBe("native-authored-takeover-removal");
      expect(saved.record.version).toBe(2);
      expect(saved.record.live_stop_retired).toBe(true);
      expect(saved.record.phase).toBe("complete");
    } finally {
      try {
        process.kill(native, "SIGKILL");
      } catch {
        // Already gone.
      }
    }
  }
);

/** The shared HTTPS lease identity a routed hook fixture's frontend recorded. */
function routedLease() {
  return {
    version: 1 as const,
    ownerGeneration: "1".repeat(32),
    leaseId: "2".repeat(32),
    owner: "f".repeat(32),
    run: "a".repeat(32),
    attempt: "3".repeat(32),
    namespace: "b".repeat(64),
    planId: receipt().review.review_id,
  };
}
/** The routed hook fixture's lease records still present in its run store. */
async function leaseRecords(dir: string): Promise<string[]> {
  return (await readdir(dir)).filter((name) =>
    name.endsWith(".https-lease.json")
  );
}

/**
 * HACK-2780: a ready hook project whose frontend is killed. The frontend ran
 * up.before and up.after through its hook journal, recorded its graph owner's
 * exact incarnation (version 2 graph child) and published Ready, then exits
 * without stopping the owner, which keeps serving.
 */
async function hookFixture(
  /**
   * HACK-2947: the hook project also has a published route. Its execution
   * source carries the route fields under its hook permit, and its frontend
   * recorded the shared HTTPS lease identity before it published Ready.
   */
  { routed = false } = {}
) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-hook-takeover-"))
  );
  await chmod(root, 0o700);
  const scope = {
    projectRoot: root,
    projectDir: join(root, ".hack"),
    nativeHome: join(root, "candidate"),
    branch: "qa",
  };
  await mkdir(scope.projectDir, { mode: 0o700 });
  await mkdir(scope.nativeHome, { mode: 0o700 });
  const ok =
    "async()=>async()=>({outcome:'complete',exitCode:0,timedOut:false,canceled:false})";
  const program = [
    `import { withNativeAuthoredProjectAdmission } from ${JSON.stringify(join(import.meta.dir, "../src/backends/native-authored-project-run.ts"))};`,
    `const {captureNativeAuthoredProcessIncarnation}=await import(${JSON.stringify(join(import.meta.dir, "../src/backends/native-authored-process-incarnation.ts"))});`,
    `const {installFixtureProcessCensus}=await import(${JSON.stringify(join(import.meta.dir, "helpers/fixture-process-census.ts"))});`,
    `const scope = ${JSON.stringify(scope)}; const receipt = ${JSON.stringify(receipt())};`,
    "let native;",
    "await withNativeAuthoredProjectAdmission(scope, async admission => {",
    "const owner=await admission.createHooks({run:receipt.review.provenance.run,selectionHash:'b'.repeat(64)});",
    `await owner.phase({phase:'up.before',assertFresh:admission.assertHeld,beforeSpawn:()=>undefined,prepare:${ok}});`,
    "await owner.graphEntered();",
    "native=Bun.spawn(['/bin/sleep','120'],{detached:true,stdin:'ignore',stdout:'ignore',stderr:'ignore'});",
    "installFixtureProcessCensus(()=>[process.pid,native.pid]);",
    "await Bun.write(scope.projectRoot+'/native-pid',String(native.pid));",
    "const original=await captureNativeAuthoredProcessIncarnation({pid:native.pid,selected:'/bin/sleep',remaining:()=>30000});",
    "await owner.graphChild(native.pid, original);",
    `await owner.phase({phase:'up.after',assertFresh:admission.assertHeld,beforeSpawn:()=>undefined,prepare:${ok}});`,
    routed
      ? "const source=await admission.prepareSource({run:receipt.review.provenance.run,metadata:{metadata_version:1,overlay:null,overlay_exists:true,workloads:{web:{TOKEN:{scope:'global',secret:true}}},inactive_scopes:[]},publishRoute:true,globalDomain:'dev.test',hookPermit:await owner.permit({role:'execution',semanticHash:'c'.repeat(64)})});"
      : "const source=await admission.prepareSource({run:receipt.review.provenance.run,metadata:{metadata_version:1,overlay:null,overlay_exists:true,workloads:{web:{TOKEN:{scope:'global',secret:true}}},inactive_scopes:[]}});",
    "const start = await admission.reserve({review:receipt.review});",
    ...(routed
      ? [
          `await admission.httpsLease.record(receipt.review.provenance.run, ${JSON.stringify(routedLease())});`,
        ]
      : []),
    "await admission.publish({expectedStart:start,record:{version:2,kind:'native-authored-project-run',receipt}});",
    "await owner.publishStop({port:9,token:'c'.repeat(64)});",
    "await Bun.write(scope.projectRoot+'/witness','ready');",
    "while(!(await Bun.file(scope.projectRoot+'/stop-original').exists()))await Bun.sleep(10);",
    "process.exit(77);",
    "});",
  ].join("\n");
  const child = Bun.spawn([process.execPath, "--eval", program], {
    stdin: "ignore",
    stdout: "ignore",
    stderr: "inherit",
    env: privateCliEnv({ root }),
  });
  fixtures.push({ root, child });
  const deadline = performance.now() + 15_000;
  while (!(await Bun.file(join(root, "witness")).exists())) {
    if (child.exitCode !== null || performance.now() >= deadline) {
      throw new Error("Owned hook frontend did not publish Ready.");
    }
    await Bun.sleep(10);
  }
  const native = Number(await Bun.file(join(root, "native-pid")).text());
  censusPids.add(native);
  censusPids.add(child.pid);
  await Bun.write(join(root, "stop-original"), "yes");
  expect(await child.exited).toBe(77);
  const dir = join(scope.projectDir, ".internal", "native-authored-runs");
  return { root, scope, native, dir };
}

originalCase(
  "HACK-2780: plain down takes over a lost hook project's stop in the frontend's order; down --recover refuses with the command that does",
  async () => {
    const current = await hookFixture();
    const {
      NativeAuthoredTakeoverRequiredError,
      NativeAuthoredDownBeforeFailedError,
    } = await import("../src/backends/native-authored-stop-errors.ts");
    const order: string[] = [];
    const calls: string[][] = [];
    const options = {
      scope: current.scope,
      runtime: { binary: "/bin/sleep", home: current.scope.nativeHome },
      timeoutMs: 30_000,
    };
    const request: typeof invokeNativeRuntime = async (opts) => {
      calls.push([...opts.args]);
      if (opts.args[2] === "control" && opts.args[6] === "cleanup") {
        expect(opts.boundNativeStatusDrain).toBeUndefined();
        order.push("cleanup");
        process.kill(current.native, "SIGKILL");
        return {
          version: 2,
          kind: "native-graph-control-reply",
          run: "a".repeat(32),
          review: receipt().review.review_id,
          result: { outcome: "cleaned", receipt: removed() },
        };
      }
      if (opts.args[2] === "inspect") {
        return { receipt: removed(), observations: { web: null } };
      }
      throw new Error(`unexpected native request ${opts.args.join(" ")}`);
    };
    const takeover = (before: number) => ({
      prepareHook: async (input: { readonly phase: string }) => {
        order.push(`prepare ${input.phase}`);
        return () => {
          order.push(input.phase);
          return Promise.resolve({
            outcome: "complete" as const,
            exitCode: input.phase === "down.before" ? before : 0,
            timedOut: false,
            canceled: false,
          });
        };
      },
      onTakeover: (kind: string) => order.push(`takeover ${kind}`),
    });
    try {
      // `down --recover` never takes over a live owner; nothing is asked.
      await expect(
        recoverNativeAuthoredProject({ ...options, request })
      ).rejects.toBeInstanceOf(NativeAuthoredTakeoverRequiredError);
      expect(calls).toEqual([]);
      // A failing down.before vetoes the stop: the owner was never asked.
      await expect(
        recoverNativeAuthoredProject({
          ...options,
          request,
          takeover: takeover(3),
        })
      ).rejects.toBeInstanceOf(NativeAuthoredDownBeforeFailedError);
      expect(order).toEqual([
        "takeover hooks",
        "prepare down.before",
        "down.before",
      ]);
      expect(calls).toEqual([]);
      process.kill(current.native, 0);
      // The next plain down stops it without its down hooks.
      order.length = 0;
      const forced = await recoverNativeAuthoredProject({
        ...options,
        request,
        takeover: takeover(0),
      });
      expect(forced.receipt.phase).toBe("removed");
      expect(order).toEqual(["takeover forced", "cleanup"]);
      expect(
        calls.filter((args) =>
          ["recovery-selection", "recover-live-owner"].includes(args[2] ?? "")
        )
      ).toEqual([]);
      const left = (await readdir(current.dir)).filter(
        (name) =>
          name.endsWith(".json") &&
          !name.includes(".hook-") &&
          !name.endsWith(".recovery.json")
      );
      expect(left).toEqual([]);
    } finally {
      try {
        process.kill(current.native, "SIGKILL");
      } catch {
        // Already gone.
      }
    }
  }
);

originalCase(
  "HACK-2780: a successful down.before is followed by the owner's cleanup and down.after, once each",
  async () => {
    const current = await hookFixture();
    const order: string[] = [];
    const request: typeof invokeNativeRuntime = async (opts) => {
      if (opts.args[2] === "control" && opts.args[6] === "cleanup") {
        expect(opts.boundNativeStatusDrain).toBeUndefined();
        order.push("cleanup");
        process.kill(current.native, "SIGKILL");
        return {
          version: 2,
          kind: "native-graph-control-reply",
          run: "a".repeat(32),
          review: receipt().review.review_id,
          result: { outcome: "cleaned", receipt: removed() },
        };
      }
      if (opts.args[2] === "inspect") {
        return { receipt: removed(), observations: { web: null } };
      }
      throw new Error(`unexpected native request ${opts.args.join(" ")}`);
    };
    try {
      const result = await recoverNativeAuthoredProject({
        scope: current.scope,
        runtime: { binary: "/bin/sleep", home: current.scope.nativeHome },
        timeoutMs: 30_000,
        request,
        takeover: {
          prepareHook: async (input) => () => {
            order.push(input.phase);
            return Promise.resolve({
              outcome: "complete" as const,
              exitCode: 0,
              timedOut: false,
              canceled: false,
            });
          },
        },
      });
      expect(result.receipt.phase).toBe("removed");
      expect(order).toEqual(["down.before", "cleanup", "down.after"]);
      expect(
        await Bun.file(
          join(current.dir, `${"a".repeat(32)}.takeover.json`)
        ).exists()
      ).toBe(false);
    } finally {
      try {
        process.kill(current.native, "SIGKILL");
      } catch {
        // Already gone.
      }
    }
  }
);

/** A fake runtime for a hook takeover: the owner answers its cleanup once. */
function takeoverRuntime(
  current: Awaited<ReturnType<typeof hookFixture>>,
  order: string[],
  opts: { readonly refuseCleanup?: boolean } = {}
): typeof invokeNativeRuntime {
  return async (request) => {
    if (request.args[2] === "control" && request.args[6] === "cleanup") {
      // The real client refuses a cleanup under the status drain before
      // anything is sent (HACK-2780, seen on a real VM).
      expect(request.boundNativeStatusDrain).toBeUndefined();
      order.push("cleanup");
      if (opts.refuseCleanup) {
        throw new NativeRuntimeRequestError({
          message: "Native cleanup refused; values omitted.",
          nativeCode: "engine_stop_failed",
        });
      }
      process.kill(current.native, "SIGKILL");
      return {
        version: 2,
        kind: "native-graph-control-reply",
        run: "a".repeat(32),
        review: receipt().review.review_id,
        result: { outcome: "cleaned", receipt: removed() },
      };
    }
    if (request.args[2] === "inspect") {
      return { receipt: removed(), observations: { web: null } };
    }
    if (request.args[2] === "recovery-selection") {
      order.push("recovery-selection");
      // The owner retired its publication: no recovery selection exists.
      throw new NativeRuntimeRequestError({
        message: "Native recovery selection refused; values omitted.",
        nativeCode: "graph_owner_absent",
      });
    }
    throw new Error(`unexpected native request ${request.args.join(" ")}`);
  };
}
function hookResult(
  exitCode = 0,
  outcome: "complete" | "uncertain" = "complete"
) {
  return { outcome, exitCode, timedOut: false, canceled: false } as const;
}
function killed(pid: number) {
  try {
    process.kill(pid, "SIGKILL");
  } catch {
    // Already gone.
  }
}

originalCase(
  "HACK-2780: a takeover interrupted after the owner answered resumes from its mark; an unmarked exited owner keeps its refusal",
  async () => {
    const current = await hookFixture();
    const order: string[] = [];
    const options = {
      scope: current.scope,
      runtime: { binary: "/bin/sleep", home: current.scope.nativeHome },
      timeoutMs: 30_000,
      request: takeoverRuntime(current, order),
    };
    try {
      // The command dies while preparing down.after, after the cleanup.
      await expect(
        recoverNativeAuthoredProject({
          ...options,
          takeover: {
            prepareHook: async (input) => {
              if (input.phase === "down.after") {
                throw new Error("interrupted");
              }
              return () => {
                order.push(input.phase);
                return Promise.resolve(hookResult());
              };
            },
          },
        })
      ).rejects.toThrow();
      expect(order).toEqual(["down.before", "cleanup"]);
      const mark = join(current.dir, `${"a".repeat(32)}.takeover.json`);
      expect(await Bun.file(mark).exists()).toBe(true);
      order.length = 0;
      const result = await recoverNativeAuthoredProject({
        ...options,
        takeover: {
          prepareHook: async (input) => () => {
            order.push(input.phase);
            return Promise.resolve(hookResult());
          },
        },
      });
      expect(result.receipt.phase).toBe("removed");
      // No second cleanup and no second down.before: only the owed after.
      expect(order).toEqual(["recovery-selection", "down.after"]);
      expect(await Bun.file(mark).exists()).toBe(false);
    } finally {
      killed(current.native);
    }
    // Without the mark, an exited owner's refusal is kept and nothing runs.
    const other = await hookFixture();
    const seen: string[] = [];
    try {
      killed(other.native);
      await Bun.sleep(100);
      await expect(
        recoverNativeAuthoredProject({
          scope: other.scope,
          runtime: { binary: "/bin/sleep", home: other.scope.nativeHome },
          timeoutMs: 30_000,
          request: takeoverRuntime(other, seen),
          takeover: {
            prepareHook: () => {
              throw new Error("No hook may run.");
            },
          },
        })
      ).rejects.toThrow();
      expect(seen).toEqual(["recovery-selection"]);
    } finally {
      killed(other.native);
    }
  }
);

originalCase(
  "HACK-2780: changed hooks veto like a failure, an uncertain hook blocks by name, and a live owner's refused cleanup stays unconfirmed",
  async () => {
    const {
      NativeAuthoredHookChangedError,
      NativeAuthoredHookUnknownError,
      NativeAuthoredDownBeforeFailedError,
      NativeAuthoredStopOwnerStillStoppingError,
    } = await import("../src/backends/native-authored-stop-errors.ts");
    const scopeOf = (current: Awaited<ReturnType<typeof hookFixture>>) => ({
      scope: current.scope,
      runtime: { binary: "/bin/sleep", home: current.scope.nativeHome },
      timeoutMs: 30_000,
    });
    // Changed hooks: journaled as not run, so the next down forces the stop.
    const changed = await hookFixture();
    const order: string[] = [];
    try {
      await expect(
        recoverNativeAuthoredProject({
          ...scopeOf(changed),
          request: takeoverRuntime(changed, order),
          takeover: {
            prepareHook: () => {
              throw new NativeAuthoredHookChangedError();
            },
          },
        })
      ).rejects.toBeInstanceOf(NativeAuthoredHookChangedError);
      expect(order).toEqual([]);
      const kinds: string[] = [];
      await recoverNativeAuthoredProject({
        ...scopeOf(changed),
        request: takeoverRuntime(changed, order),
        takeover: {
          prepareHook: () => {
            throw new Error("A forced stop runs no hook.");
          },
          onTakeover: (kind) => kinds.push(kind),
        },
      });
      expect(kinds).toEqual(["forced"]);
      expect(order).toEqual(["cleanup"]);
    } finally {
      killed(changed.native);
    }
    // An uncertain down.before: its outcome is never inferred.
    const uncertain = await hookFixture();
    try {
      await expect(
        recoverNativeAuthoredProject({
          ...scopeOf(uncertain),
          request: takeoverRuntime(uncertain, []),
          takeover: {
            prepareHook: async () => () =>
              Promise.resolve(hookResult(0, "uncertain")),
          },
        })
      ).rejects.toBeInstanceOf(NativeAuthoredDownBeforeFailedError);
      await expect(
        recoverNativeAuthoredProject({
          ...scopeOf(uncertain),
          request: takeoverRuntime(uncertain, []),
          takeover: {
            prepareHook: () => {
              throw new Error("No hook may run.");
            },
          },
        })
      ).rejects.toBeInstanceOf(NativeAuthoredHookUnknownError);
      process.kill(uncertain.native, 0);
    } finally {
      killed(uncertain.native);
    }
    // A live owner that refuses its cleanup: unconfirmed, not "still stopping".
    const refusing = await hookFixture();
    try {
      const failure = await recoverNativeAuthoredProject({
        ...scopeOf(refusing),
        request: takeoverRuntime(refusing, [], { refuseCleanup: true }),
        takeover: {
          prepareHook: async () => () => Promise.resolve(hookResult()),
        },
      }).catch((error: unknown) => error);
      expect(failure).toBeInstanceOf(Error);
      expect(failure).not.toBeInstanceOf(
        NativeAuthoredStopOwnerStillStoppingError
      );
      process.kill(refusing.native, 0);
      expect(
        await Bun.file(
          join(refusing.dir, `${"a".repeat(32)}.takeover.json`)
        ).exists()
      ).toBe(false);
    } finally {
      killed(refusing.native);
    }
  }
);

// HACK-2947: a project with lifecycle hooks publishes its route like one
// without. Its frontend holds the shared HTTPS lease, so both ways a stop can
// reach a run whose frontend is gone must release that lease, and only after
// the run is proven removed.
originalCase(
  "HACK-2947: a takeover of a lost routed hook project releases its HTTPS lease after down.after; a refused release keeps the record and the next down resumes there",
  async () => {
    const current = await hookFixture({ routed: true });
    const order: string[] = [];
    const released: unknown[] = [];
    let refuse = true;
    const options = {
      scope: current.scope,
      runtime: { binary: "/bin/sleep", home: current.scope.nativeHome },
      timeoutMs: 30_000,
      request: takeoverRuntime(current, order),
      recoverHttps: (opts: {
        readonly identity: unknown;
        readonly archivePreviousBoot?: true;
        readonly releasedIsFinal?: boolean;
      }) => {
        order.push("lease");
        released.push(opts.identity);
        expect(opts.archivePreviousBoot).toBe(true);
        expect(opts.releasedIsFinal).toBe(true);
        return refuse
          ? Promise.reject(
              new Error("Native HTTPS owner refused; values omitted.")
            )
          : Promise.resolve();
      },
      takeover: {
        prepareHook: (input: { readonly phase: string }) =>
          Promise.resolve(() => {
            order.push(input.phase);
            return Promise.resolve(hookResult());
          }),
      },
    };
    try {
      expect(await leaseRecords(current.dir)).toHaveLength(1);
      // The owner stopped the run and both down hooks ran; the release then
      // refuses, so the record and the recovery stay for the next command.
      await expect(recoverNativeAuthoredProject(options)).rejects.toThrow();
      expect(order).toEqual(["down.before", "cleanup", "down.after", "lease"]);
      expect(await leaseRecords(current.dir)).toHaveLength(1);
      // The next down resumes at the release: no hook and no cleanup again.
      refuse = false;
      order.length = 0;
      const result = await recoverNativeAuthoredProject(options);
      expect(result.receipt.phase).toBe("removed");
      expect(order).toEqual(["lease"]);
      expect(released).toEqual([routedLease(), routedLease()]);
      expect(await leaseRecords(current.dir)).toEqual([]);
      const left = (await readdir(current.dir)).filter(
        (name) =>
          name.endsWith(".json") &&
          !name.includes(".hook-") &&
          !name.endsWith(".recovery.json")
      );
      expect(left).toEqual([]);
    } finally {
      killed(current.native);
    }
  }
);

originalCase(
  "HACK-2947: down --recover of a routed hook project whose graph owner was killed stops the run, runs no down hook, and releases its HTTPS lease",
  async () => {
    const current = await hookFixture({ routed: true });
    // The graph owner was killed: it stopped nothing and removed nothing.
    killed(current.native);
    const order: string[] = [];
    const selection = {
      version: 1,
      kind: "native-graph-recovery-selection",
      run: "a".repeat(32),
      receipt: receipt(),
      receipt_sha256: "4".repeat(64),
      owner_sha256: "5".repeat(64),
      host_boot_micros: 1_791_000_000_000_000,
    };
    let cleaned = false;
    const request: typeof invokeNativeRuntime = (opts) => {
      const action = opts.args[2] ?? "";
      if (action === "recovery-selection") {
        order.push(action);
        return Promise.resolve(structuredClone(selection));
      }
      if (action === "recover-live-owner") {
        order.push(action);
        cleaned = true;
        return Promise.resolve({
          version: 1,
          kind: "native-graph-live-owner-recovered",
          run: selection.run,
          same_boot: true,
          publication_retired: true,
          receipt: removed(),
        });
      }
      if (action === "inspect") {
        // Before the dead-owner cleanup the run is still up.
        return Promise.resolve(
          cleaned
            ? { receipt: removed(), observations: { web: null } }
            : {
                receipt: receipt(),
                observations: { web: { state: "running", health: "none" } },
              }
        );
      }
      return Promise.reject(
        new Error(`unexpected native request ${opts.args.join(" ")}`)
      );
    };
    try {
      expect(await leaseRecords(current.dir)).toHaveLength(1);
      const result = await recoverNativeAuthoredProject({
        scope: current.scope,
        runtime: { binary: "/bin/sleep", home: current.scope.nativeHome },
        timeoutMs: 30_000,
        request,
        // `hack down --recover`: no takeover, so no hook can run.
        recoverHttps: (opts) => {
          // Only after the runtime's own recovery removed the run.
          expect(cleaned).toBe(true);
          expect(opts.identity).toEqual(routedLease());
          expect(opts.archivePreviousBoot).toBe(true);
          expect(opts.releasedIsFinal).toBe(true);
          order.push("lease");
          return Promise.resolve();
        },
      });
      expect(result.receipt.phase).toBe("removed");
      expect(order).toEqual([
        "recovery-selection",
        "recover-live-owner",
        "lease",
      ]);
      expect(await leaseRecords(current.dir)).toEqual([]);
      // The hook owner record, the routed source and the ready and start
      // records are retired; the run's hook phase files stay as history, as
      // after a takeover, beside the completed recovery.
      const left = (await readdir(current.dir)).filter(
        (name) =>
          name.endsWith(".json") &&
          !name.includes(".hook-") &&
          !name.endsWith(".recovery.json")
      );
      expect(left).toEqual([]);
    } finally {
      killed(current.native);
    }
  }
);
