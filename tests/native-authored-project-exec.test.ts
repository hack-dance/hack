import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rename,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseNativeAuthoredReceipt } from "../src/backends/native-authored-graph-protocol.ts";
import {
  NATIVE_AUTHORED_EXEC_REQUEST_TIMEOUT_MS,
  nativeAuthoredProjectExec,
  parseNativeAuthoredExec,
} from "../src/backends/native-authored-project-exec.ts";
import {
  nativeAuthoredProjectNamespace,
  saveNativeAuthoredProjectRun,
  withNativeAuthoredProjectAdmission,
  withNativeAuthoredProjectStatus,
} from "../src/backends/native-authored-project-run.ts";
import { NativeAuthoredProjectNotStartedError } from "../src/backends/native-authored-runtime-binary.ts";
import {
  isNativeCommandNotRun,
  NATIVE_OWNER_AUTHORED_EXEC_LEASE_BUSY,
  nativeCommandLeaseWaitReporter,
} from "../src/backends/native-command-lease.ts";
import { NATIVE_EXEC_SELECTION_REFUSAL } from "../src/backends/native-project-one-off.ts";
import {
  invokeNativeRuntime,
  NATIVE_EXIT_DRAIN_BOUND_MS,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { NATIVE_EXIT_CONFIRMED_ENV } from "../src/lib/background-command/native-exit.ts";
import {
  nativeAuthoredCommandFailure,
  tryNativeAuthoredCommand,
} from "../src/lib/native-authored-command.ts";
import { nativeCommandTruncatedMessage } from "../src/lib/native-command-output.ts";
import type { NativeComposeCommandOptions } from "../src/lib/native-compose-command.ts";
import { captureCompletedJobFixtureCommand } from "./e2e/scenarios/native-compose-adoption-job-worktrees.ts";
import { restoreEnv } from "./helpers/env.ts";
import { unsupportedEverywhere } from "./helpers/native-authored-platform.ts";
import {
  awaitPidFile,
  createNativeAuthoredSettlement,
} from "./helpers/native-authored-settlement.ts";

/** Fixture-owner rule: a case that spawns children passes its own budget. */
let interactiveEnvironment: string | undefined;
beforeEach(() => {
  interactiveEnvironment = process.env.HACK_NO_INTERACTIVE;
  process.env.HACK_NO_INTERACTIVE = "1";
});
afterEach(() => restoreEnv("HACK_NO_INTERACTIVE", interactiveEnvironment));

const DEFAULT_BUDGET_MS = 4000;
/** The cancelled request child sleeps this long after writing its identity. */
const REQUEST_SLEEP_MS = 3000;
/** An inherited-stream keeper its case never releases still retires after this cap. */
const KEEPER_HOLD_CAP_MS = 60_000;
/** Explicit keeper join allowance on top of its own lifetime. */
const KEEPER_JOIN_MS = 3000;

const roots: string[] = [];
const settlement = createNativeAuthoredSettlement();
let uncertain = false;
let active = 0;
let caseDeadline = 0;
/** The case currently holding the fixture; named by poisoning from inside its body. */
let current: { readonly name: string; readonly startedAt: number } | undefined;
let poisoned:
  | {
      readonly name: string;
      readonly elapsedMs: number;
      readonly reason: string;
    }
  | undefined;
/** Poison the suite once; the first poisoned case stays named for every later refusal. */
function poison(name: string, startedAt: number, reason: string): void {
  uncertain = true;
  poisoned ??= {
    name,
    elapsedMs: Math.round(performance.now() - startedAt),
    reason,
  };
}
/** Poison from inside a case body; the case holding the fixture stays named. */
function poisonCurrent(reason: string): void {
  poison(
    current?.name ?? "(no active case)",
    current?.startedAt ?? performance.now(),
    reason
  );
}
function unconfirmed(prefix: string): Error {
  const detail = poisoned
    ? ` (first poisoned case ${JSON.stringify(poisoned.name)}: ${poisoned.reason} after ${poisoned.elapsedMs} ms)`
    : "";
  return new Error(`${prefix}${detail}; evidence retained.`);
}
function caseAdmission() {
  if (uncertain || !active || performance.now() >= caseDeadline) {
    uncertain = true;
    throw unconfirmed(
      "Synthetic exec case expired/unknown; refuse child spawn"
    );
  }
}
afterEach(async () => {
  if (active) {
    uncertain = true;
  }
  if (!uncertain) {
    await Promise.all(
      roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
    );
  }
});
async function owned(
  name: string,
  body: () => Promise<void>,
  budgetMs = DEFAULT_BUDGET_MS
) {
  const started = performance.now();
  if (uncertain || active) {
    poison(name, started, "entered while a prior lifetime was unconfirmed");
    throw unconfirmed("Prior exec lifetime is unconfirmed");
  }
  const deadline = started + budgetMs;
  caseDeadline = deadline;
  current = { name, startedAt: started };
  active++;
  try {
    await body();
    // Captured children must be absent before the next case may spawn.
    await settlement.settle({
      budgetMs: Math.max(0, deadline - performance.now()),
    });
  } catch (error: unknown) {
    poison(name, started, "case failed");
    throw error;
  } finally {
    if (performance.now() >= deadline) {
      poison(name, started, `exceeded its ${budgetMs} ms budget`);
    }
    if (!uncertain) {
      active--;
    }
  }
}
async function fixture(saved = true) {
  if (uncertain) {
    throw unconfirmed("Prior synthetic lifetime is unconfirmed");
  }
  const projectRoot = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-exec-"))
  );
  roots.push(projectRoot);
  const projectDir = join(projectRoot, ".hack"),
    nativeHome = join(projectRoot, "candidate");
  await mkdir(projectDir, { mode: 0o700 });
  await mkdir(nativeHome, { mode: 0o700 });
  const scope = { projectRoot, projectDir, nativeHome, branch: null };
  const provenance = {
    version: 1,
    kind: "native",
    namespace: nativeAuthoredProjectNamespace(scope),
    run: "a".repeat(32),
    input: {
      semantic_hash: "b".repeat(64),
      local_resolution_hash: "c".repeat(64),
      environment_policy_hash: "d".repeat(64),
      selected_profiles: [],
    },
  };
  const review = {
    provenance,
    review_id: createHash("sha256")
      .update("hack.native-graph-review/v1\0")
      .update(JSON.stringify(provenance))
      .digest("hex"),
  };
  const receipt = parseNativeAuthoredReceipt({
    version: 2,
    kind: "native-graph-runtime",
    owner: "e".repeat(32),
    boot: "00000000-0000-0000-0000-000000000001",
    review,
    phase: "ready-observed",
    readiness: { web: "healthy" },
    resources: {
      "network:default": {
        kind: "network",
        key: "default",
        name: `hkn-${provenance.run}-network-0`,
        id: "1".repeat(64),
        image: null,
        phase: "created",
        outbound: true,
      },
      "container:web": {
        kind: "container",
        key: "web",
        name: `hkn-${provenance.run}-container-0`,
        id: "2".repeat(64),
        image: `sha256:${"3".repeat(64)}`,
        phase: "started",
        networks: ["default"],
      },
    },
  });
  if (saved) {
    await saveNativeAuthoredProjectRun({
      ...scope,
      record: { version: 2, kind: "native-authored-project-run", receipt },
    });
  }
  const reply = {
    version: 2,
    kind: "native-graph-control-reply",
    run: provenance.run,
    review: review.review_id,
    result: {
      outcome: "exec",
      exec: {
        receipt,
        service: "web",
        container: "2".repeat(64),
        exit_code: 17,
        stdout_base64: Buffer.from([0, 255, 65]).toString("base64"),
        stderr_base64: Buffer.from("literal stderr\n").toString("base64"),
        truncated: true,
      },
    },
  };
  if (uncertain) {
    throw unconfirmed(
      "Prior exec lifetime is unconfirmed; refuse fixture setup"
    );
  }
  const runtime = { binary: join(nativeHome, "native"), home: nativeHome };
  // Cases that capture a child identity write it here; absence is settled before the next case.
  for (const [name, file] of [
    ["exec request child", "request.pid"],
    ["exec finite keeper", "keeper.pid"],
  ] as const) {
    settlement.record({
      kind: "pid-file",
      name,
      path: join(nativeHome, file),
      group: false,
    });
  }
  await Bun.write(
    runtime.binary,
    `#!${process.execPath}\nconsole.log(${JSON.stringify(JSON.stringify(reply))});\n`
  );
  await chmod(runtime.binary, 0o700);
  const mapping = join(
    projectDir,
    ".internal/native-authored-runs",
    `${createHash("sha256").update("null").digest("hex")}.json`
  );
  const args = [
    "graph",
    "native",
    "exec",
    "--run-id",
    provenance.run,
    "--service",
    "web",
    "--workdir",
    "/app",
    "--json",
    "--",
    "/bin/tool",
    "$literal; space",
    "",
  ];
  return { scope, runtime, receipt, reply, mapping, args };
}

const command = ["/bin/tool", "$literal; space", ""] as const;
test.each<Partial<NativeComposeCommandOptions>>([
  { command: [] },
  { command: [""] },
  { command: ["true", "bad\0arg"] },
  { command: ["x".repeat(16 * 1024 + 1)] },
  { workdir: "relative" },
  { profiles: [] },
  { overlay: null },
  { services: [] },
  { json: true },
  { follow: false },
  { recover: true },
  { unsupportedOptions: true },
])("unsupported exec %j refuses before selected input or runtime", async (extra) => {
  let calls = 0;
  await expect(
    tryNativeAuthoredCommand({
      selected: { kind: "native", projectRoot: "/must-not-read" },
      options: {
        cwd: "/must-not-read",
        operation: "exec",
        service: "web",
        command,
        ...extra,
      },
      env: { HACK_RUNTIME_BACKEND: "native" },
      exec: async () => {
        calls++;
        throw new Error("Must not invoke");
      },
    })
  ).rejects.toMatchObject({
    // HACK-2950: refused by macOS's form checks too, not only the platform gate.
    code: unsupportedEverywhere({
      operation: "exec",
      service: "web",
      command,
      ...extra,
    }),
  });
  expect(calls).toBe(0);
});
test("finite authored exec preserves literal argv, binary streams and nonzero exit through the saved owner", async () =>
  owned("finite authored exec", async () => {
    const f = await fixture();
    let calls = 0;
    const result = await nativeAuthoredProjectExec({
      ...f,
      service: "web",
      command,
      workdir: "/app",
      invoke: async (input) => {
        calls++;
        expect(input.args).toEqual(f.args);
        expect(input.privateInput).toBeUndefined();
        expect(input.boundNativeAuthoredExecDrain).toBe(true);
        // HACK-2739: the requester's 35 s lease wait, 5 s send, 40 s read, margin.
        expect(input.timeoutMs).toBe(NATIVE_AUTHORED_EXEC_REQUEST_TIMEOUT_MS);
        expect(input.timeoutMs).toBe(85_000);
        // The requesting process reports a lease wait for the progress line.
        expect(input.onLeaseWait).toBeFunction();
        return f.reply;
      },
    });
    expect(calls).toBe(1);
    expect(result.exitCode).toBe(17);
    expect(result.stdout).toEqual(new Uint8Array([0, 255, 65]));
    expect(new TextDecoder().decode(result.stderr)).toBe("literal stderr\n");
    expect(result.truncated).toBe(true);
    caseAdmission();
    expect(
      await nativeAuthoredProjectExec({
        ...f,
        service: "web",
        command,
        workdir: "/app",
      })
    ).toEqual(result);
  }));

const PROJECT_STOP =
  "Provider lease acquisition refused; recorded holder: project stop; no operation was admitted.";

test("HACK-2739: an authored exec that waits for the lock prints exactly one progress line", async () =>
  owned("authored exec lease wait line", async () => {
    const f = await fixture();
    const lines: string[] = [];
    const result = await nativeAuthoredProjectExec({
      ...f,
      service: "web",
      command,
      workdir: "/app",
      onLeaseWait: nativeCommandLeaseWaitReporter({
        write: (line) => lines.push(line),
      }),
      invoke: async (input) => {
        // The runtime reports its wait on stderr; the client calls this per line.
        input.onLeaseWait?.("project-stop");
        input.onLeaseWait?.("project-stop");
        return f.reply;
      },
    });
    expect(result.exitCode).toBe(17);
    expect(lines).toEqual([
      "Waiting for the native runtime lock, held by a project stop. This command continues once it is released (up to 35 s).",
    ]);
  }));

test("HACK-2742: an owner check that ended the exec's wait (a pending signal or hack down) says nothing ran", async () =>
  owned("authored exec owner not started", async () => {
    const f = await fixture();
    const refused = await nativeAuthoredProjectExec({
      ...f,
      service: "web",
      command,
      invoke: async () => {
        throw new NativeRuntimeRequestError({
          message: "refused",
          nativeCode: "native_graph_foreground",
          nativeCauseCode: "graph_authored_command_not_started",
        });
      },
    }).catch((value: unknown) => value);
    expect(isNativeCommandNotRun(refused)).toBe(true);
    const failure = nativeAuthoredCommandFailure({
      error: refused,
      operation: "exec",
    });
    expect(failure.message.split("\n")).toEqual([
      "hack exec did not start: the project's owner stopped or changed before the command was sent or started (graph_authored_command_not_started); nothing ran.",
      "Check hack ps, then retry hack exec once the project is up.",
    ]);
    expect(failure.detail).toEqual({
      status: "not_run",
      nativeCode: "native_graph_foreground",
      nativeCauseCode: "graph_authored_command_not_started",
    });
  }));

test.each([
  {
    name: "the requester's own expired wait",
    error: () =>
      new NativeRuntimeRequestError({
        message: "busy",
        nativeCode: "provider_busy",
        nativeMessage: PROJECT_STOP,
      }),
    holder: [
      "Holder: project stop.",
      "Retry hack exec once that project stop finishes.",
    ],
    detail: { status: "not_run", nativeCode: "provider_busy" },
  },
  {
    name: "the owner's own expired wait",
    error: () =>
      new NativeRuntimeRequestError({
        message: "refused",
        nativeCode: "native_graph_foreground",
        nativeCauseCode: NATIVE_OWNER_AUTHORED_EXEC_LEASE_BUSY,
      }),
    holder: [
      "Holder: unavailable.",
      "Retry hack exec once the holder finishes.",
    ],
    // The wire code and cause as they arrived, not a synthesized provider_busy.
    detail: {
      status: "not_run",
      nativeCode: "native_graph_foreground",
      nativeCauseCode: NATIVE_OWNER_AUTHORED_EXEC_LEASE_BUSY,
    },
  },
])("HACK-2739: $name is an honest refusal that nothing ran, not unconfirmed, and releases the slot", async ({
  name,
  error,
  holder,
  detail,
}) =>
  owned(`authored exec lease refusal ${name}`, async () => {
    const f = await fixture();
    const confirmed = join(f.scope.projectRoot, "exit-confirmed");
    const previous = process.env[NATIVE_EXIT_CONFIRMED_ENV];
    process.env[NATIVE_EXIT_CONFIRMED_ENV] = confirmed;
    try {
      const refused = await nativeAuthoredProjectExec({
        ...f,
        service: "web",
        command,
        invoke: async () => {
          throw error();
        },
      }).catch((value: unknown) => value);
      expect(isNativeCommandNotRun(refused)).toBe(true);
      const failure = nativeAuthoredCommandFailure({
        error: refused,
        operation: "exec",
      });
      expect(failure.code).toBe("E_LIFECYCLE_FAILED");
      expect(failure.message.split("\n")).toEqual([
        "hack exec could not acquire the native runtime lock (provider_busy); nothing ran.",
        ...holder,
      ]);
      expect(failure.message).not.toContain("unconfirmed");
      expect(failure.message).not.toContain("may have occurred");
      expect(failure.detail).toEqual(detail);
      // No guest process exists, so a background command's slot is released.
      expect(await Bun.file(confirmed).exists()).toBe(true);
    } finally {
      restoreEnv(NATIVE_EXIT_CONFIRMED_ENV, previous);
    }
  }));

test.each([
  ["native_graph_foreground", "provider_busy"],
  ["native_graph_foreground", undefined],
  ["provider_busy", "provider_state"],
  ["engine_protocol", undefined],
] as const)("HACK-2739: any other failure (%s caused by %s) stays unconfirmed and holds the slot", async (nativeCode, nativeCauseCode) =>
  owned(
    `authored exec other failure ${nativeCode} ${nativeCauseCode}`,
    async () => {
      const f = await fixture();
      const confirmed = join(f.scope.projectRoot, "exit-confirmed");
      const previous = process.env[NATIVE_EXIT_CONFIRMED_ENV];
      process.env[NATIVE_EXIT_CONFIRMED_ENV] = confirmed;
      try {
        const refused = await nativeAuthoredProjectExec({
          ...f,
          service: "web",
          command,
          invoke: async () => {
            throw new NativeRuntimeRequestError({
              message: "x",
              nativeCode,
              nativeCauseCode,
              nativeMessage: PROJECT_STOP,
            });
          },
        }).catch((value: unknown) => value);
        expect(isNativeCommandNotRun(refused)).toBe(false);
        expect(
          nativeAuthoredCommandFailure({ error: refused, operation: "exec" })
            .message
        ).toContain("completion is unconfirmed");
        expect(await Bun.file(confirmed).exists()).toBe(false);
      } finally {
        restoreEnv(NATIVE_EXIT_CONFIRMED_ENV, previous);
      }
    }
  ));

test.each([
  false,
  true,
])("HACK-1312: exec without a Ready generation (pending %p) is a closed not-started refusal with zero runtime calls", async (pending) =>
  owned(`exec never-started ${pending}`, async () => {
    const f = await fixture(false);
    if (pending) {
      // A startup intent retained without reaching Ready.
      await withNativeAuthoredProjectAdmission(f.scope, async (admission) => {
        await admission.reserve({ review: f.receipt.review });
        throw new Error("synthetic preparation failure");
      }).catch(() => undefined);
    }
    let calls = 0;
    const error = await nativeAuthoredProjectExec({
      ...f,
      service: "web",
      command,
      invoke: async () => {
        calls++;
        return f.reply;
      },
    }).catch((value: unknown) => value);
    expect(error).toBeInstanceOf(NativeAuthoredProjectNotStartedError);
    expect(error).toHaveProperty("pending", pending);
    expect(calls).toBe(0);
  }));

test.each([
  "absent",
  "foreign",
  "cancelled",
])("exec %s admission makes zero runtime calls", async (kind) =>
  owned(`exec ${kind} admission`, async () => {
    const f = await fixture(kind !== "absent"),
      controller = new AbortController();
    if (kind === "cancelled") {
      controller.abort();
    }
    let calls = 0;
    await expect(
      nativeAuthoredProjectExec({
        ...f,
        service: kind === "foreign" ? "other" : "web",
        command,
        signal: controller.signal,
        invoke: async () => {
          calls++;
          return f.reply;
        },
      })
    ).rejects.toThrow();
    expect(calls).toBe(0);
  }));

test.each([
  "mapping",
  "executable",
])("exec %s incarnation replacement after dispatch withholds output without replay", async (kind) =>
  owned(`exec ${kind} incarnation replacement`, async () => {
    const f = await fixture();
    let calls = 0;
    await expect(
      nativeAuthoredProjectExec({
        ...f,
        service: "web",
        command,
        invoke: async () => {
          calls++;
          const path = kind === "mapping" ? f.mapping : f.runtime.binary,
            bytes = await readFile(path);
          await rename(path, `${path}.old`);
          await Bun.write(path, bytes);
          if (kind === "executable") {
            await chmod(path, 0o700);
          }
          return f.reply;
        },
      })
    ).rejects.toThrow();
    expect(calls).toBe(1);
  }));

test("exec cancellation after the real held owner closes admits no output", async () =>
  owned("exec cancellation after held owner closes", async () => {
    const f = await fixture(),
      controller = new AbortController();
    let closed = false;
    await expect(
      nativeAuthoredProjectExec({
        ...f,
        service: "web",
        command,
        signal: controller.signal,
        invoke: async () => f.reply,
        withStatus: async (scope, action) => {
          const value = await withNativeAuthoredProjectStatus(scope, action);
          closed = true;
          controller.abort();
          return value;
        },
      })
    ).rejects.toThrow();
    expect(closed).toBe(true);
  }));

test("runtime replacement during the last saved-owner assertion refuses before dispatch", async () =>
  owned("runtime replacement during last assertion", async () => {
    const f = await fixture();
    let invokes = 0,
      assertions = 0;
    await expect(
      nativeAuthoredProjectExec({
        ...f,
        service: "web",
        command,
        withStatus: (scope, action) =>
          withNativeAuthoredProjectStatus(scope, (saved) =>
            action({
              ...saved,
              assertFresh: async () => {
                await saved.assertFresh();
                assertions++;
                const bytes = await readFile(f.runtime.binary);
                await rename(f.runtime.binary, `${f.runtime.binary}.old`);
                await Bun.write(f.runtime.binary, bytes);
                await chmod(f.runtime.binary, 0o700);
              },
            })
          ),
        invoke: async () => {
          invokes++;
          return f.reply;
        },
      })
    ).rejects.toThrow();
    expect(assertions).toBe(1);
    expect(invokes).toBe(0);
  }));

test.each([
  "container",
  "service",
  "owner",
  "run",
  "review",
  "extra",
  "base64",
  "overflow",
  "exit",
  "phase",
  "dropped-untruncated",
  "dropped-fraction",
  "dropped-zero",
  "dropped-unknown",
])("exec reply %s cannot replace authority or completion", async (kind) =>
  owned(`exec reply ${kind}`, async () => {
    const f = await fixture(),
      value = structuredClone(f.reply);
    if (kind === "container") {
      value.result.exec.container = "f".repeat(64);
    }
    if (kind === "service") {
      value.result.exec.service = "foreign";
    }
    if (kind === "owner") {
      value.result.exec.receipt = {
        ...value.result.exec.receipt,
        owner: "f".repeat(32),
      };
    }
    if (kind === "run") {
      value.run = "f".repeat(32);
    }
    if (kind === "review") {
      value.review = "f".repeat(64);
    }
    if (kind === "base64") {
      value.result.exec.stdout_base64 = "AA";
    }
    if (kind === "overflow") {
      value.result.exec.stdout_base64 = Buffer.alloc(1024 * 1024 + 1).toString(
        "base64"
      );
    }
    if (kind === "exit") {
      value.result.exec.exit_code = 256;
    }
    if (kind === "phase") {
      value.result.exec.receipt = {
        ...value.result.exec.receipt,
        phase: "removed",
      };
    }
    // HACK-2759: dropped counts imply truncation, are whole and nonzero, and
    // are the only optional keys.
    const exec: Record<string, unknown> = value.result.exec;
    if (kind === "dropped-untruncated") {
      exec.truncated = false;
      exec.stdout_dropped = 5;
    }
    if (kind === "dropped-fraction") {
      exec.stdout_dropped = 1.5;
    }
    if (kind === "dropped-zero") {
      exec.stderr_dropped = 0;
    }
    if (kind === "dropped-unknown") {
      exec.stdin_dropped = 1;
    }
    expect(() =>
      parseNativeAuthoredExec(
        kind === "extra" ? { ...value, private: "must-not-render" } : value,
        f.receipt,
        "web"
      )
    ).toThrow();
  }));

test("HACK-2759: exec reply carries the owner's dropped counts, absent from an older owner", async () =>
  owned("exec reply dropped counts", async () => {
    const f = await fixture();
    const value = structuredClone(f.reply);
    Object.assign(value.result.exec, {
      stdout_dropped: 302_304,
      stderr_dropped: 17,
    });
    expect(parseNativeAuthoredExec(value, f.receipt, "web").dropped).toEqual({
      stdout: 302_304,
      stderr: 17,
    });
    // An owner that predates the counts sends `truncated` alone.
    expect(parseNativeAuthoredExec(f.reply, f.receipt, "web").dropped).toEqual({
      stdout: 0,
      stderr: 0,
    });
  }));

test("exec drain refuses unrelated action, private input and malformed selection before spawn", async () => {
  const args = [
    "graph",
    "native",
    "exec",
    "--run-id",
    "a".repeat(32),
    "--service",
    "web",
    "--json",
    "--",
    "true",
  ];
  for (const changed of [
    args.slice(0, -1),
    args.map((v) => (v === "exec" ? "cleanup" : v)),
    [...args.slice(0, 7), "--workdir", "relative", ...args.slice(7)],
  ]) {
    await expect(
      invokeNativeRuntime({
        runtime: { binary: "/absent-native", home: "/absent-home" },
        cwd: "/absent-home",
        args: changed,
        boundNativeAuthoredExecDrain: true,
      })
    ).rejects.toThrow("budget");
  }
  await expect(
    invokeNativeRuntime({
      runtime: { binary: "/absent-native", home: "/absent-home" },
      cwd: "/absent-home",
      args,
      privateInput: new Uint8Array([1]),
      boundNativeAuthoredExecDrain: true,
    })
  ).rejects.toThrow("budget");
});

test(
  "exec cancellation joins the runtime request child and never admits captured bytes",
  async () =>
    owned(
      "exec cancellation joins request child",
      async () => {
        const f = await fixture(),
          controller = new AbortController(),
          marker = join(f.runtime.home, "request.pid");
        await Bun.write(
          f.runtime.binary,
          `#!${process.execPath}\nawait Bun.write(${JSON.stringify(marker)},String(process.pid));console.log('private-command-output');await Bun.sleep(${REQUEST_SLEEP_MS});\n`
        );
        caseAdmission();
        // Cancel once the child has published its identity, not after a fixed delay:
        // under load the child may not have started within a small timer.
        let identityFailure: unknown;
        const cancel = awaitPidFile(marker, {
          budgetMs: REQUEST_SLEEP_MS,
        }).then(
          () => controller.abort(),
          (error: unknown) => {
            identityFailure = error;
            controller.abort();
          }
        );
        await expect(
          invokeNativeRuntime({
            runtime: f.runtime,
            cwd: f.scope.projectRoot,
            args: f.args,
            signal: controller.signal,
            boundNativeAuthoredExecDrain: true,
          })
        ).rejects.toThrow("canceled");
        await cancel;
        expect(identityFailure).toBeUndefined();
        const pid = Number(await readFile(marker, "utf8"));
        expect(Number.isSafeInteger(pid) && pid > 0).toBe(true);
        let absent = false;
        try {
          process.kill(pid, 0);
        } catch (error: unknown) {
          absent = (error as NodeJS.ErrnoException).code === "ESRCH";
        }
        expect(absent).toBe(true);
      },
      REQUEST_SLEEP_MS + DEFAULT_BUDGET_MS
    ),
  10_000
);

const macTest = process.platform === "darwin" ? test : test.skip;
test(
  "exited exec request with inherited streams refuses bytes and joins its exact finite keeper",
  async () =>
    owned(
      "exited exec request joins finite keeper",
      async () => {
        const f = await fixture(),
          marker = join(f.runtime.home, "keeper.pid"),
          release = join(f.runtime.home, "keeper.release");
        // The keeper holds the inherited streams until the test releases it
        // after the refusal, so the output cannot settle to EOF and the
        // exit-relative drain bound (NATIVE_EXIT_DRAIN_BOUND_MS) ends the drain.
        const keeper = `import {existsSync} from 'node:fs';const end=Date.now()+${KEEPER_HOLD_CAP_MS};while(!existsSync(${JSON.stringify(release)})&&Date.now()<end)await Bun.sleep(20);`;
        await Bun.write(
          f.runtime.binary,
          `#!${process.execPath}\nconst child=Bun.spawn([process.execPath,'--eval',${JSON.stringify(keeper)}],{stdin:'ignore',stdout:'inherit',stderr:'inherit'});await Bun.write(${JSON.stringify(marker)},String(child.pid));console.log('{}');process.exit(0);\n`
        );
        caseAdmission();
        try {
          await expect(
            invokeNativeRuntime({
              runtime: f.runtime,
              cwd: f.scope.projectRoot,
              args: f.args,
              boundNativeAuthoredExecDrain: true,
            })
          ).rejects.toThrow("did not settle");
        } finally {
          await Bun.write(release, "release");
          // The keeper identity was registered by the fixture; join it explicitly.
          await settlement.settle({ budgetMs: KEEPER_JOIN_MS });
        }
      },
      NATIVE_EXIT_DRAIN_BOUND_MS + KEEPER_JOIN_MS + DEFAULT_BUDGET_MS
    ),
  NATIVE_EXIT_DRAIN_BOUND_MS + KEEPER_JOIN_MS + DEFAULT_BUDGET_MS + 5000
);
// An empty selection is refused as E_USAGE before authored dispatch (HACK-1360);
// a non-empty selection reaches dispatch and is refused there.
const unsupportedSelection = "E_NATIVE_PROJECT_UNSUPPORTED";
macTest.each([
  { extra: [], code: 17, refusal: undefined },
  {
    extra: ["--profile", ""],
    code: 1,
    refusal: `ERROR: E_USAGE: ${NATIVE_EXEC_SELECTION_REFUSAL}`,
  },
  ...[
    ["--profile", "dev"],
    ["--env", "base"],
  ].map((extra) => ({ extra, code: 1, refusal: unsupportedSelection })),
])(
  "source CLI exec %j preserves omitted options and exact completion",
  async ({ extra, code, refusal }) =>
    owned(
      `source CLI exec ${JSON.stringify(extra)}`,
      async () => {
        const f = await fixture(),
          attempts = join(f.runtime.home, "exec-attempts");
        await Bun.write(
          join(f.scope.projectDir, "hack.project.json"),
          JSON.stringify({
            version: 1,
            services: { web: { image: "synthetic:test" } },
          })
        );
        f.reply.result.exec.stdout_base64 =
          Buffer.from("literal stdout\n").toString("base64");
        f.reply.result.exec.truncated = false;
        const expected = ["--candidate-root", f.runtime.home, ...f.args];
        await Bun.write(
          f.runtime.binary,
          `#!${process.execPath}\nimport {appendFileSync} from 'node:fs';if(JSON.stringify(process.argv.slice(2))!==${JSON.stringify(JSON.stringify(expected))})process.exit(97);appendFileSync(${JSON.stringify(attempts)},'exec\\n');console.log(${JSON.stringify(JSON.stringify(f.reply))});\n`
        );
        caseAdmission();
        const result = await captureCompletedJobFixtureCommand({
          argv: [
            process.execPath,
            "--no-env-file",
            resolve(import.meta.dir, "../index.ts"),
            "--path",
            f.scope.projectRoot,
            "exec",
            ...extra,
            "--workdir",
            "/app",
            "web",
            "--",
            ...command,
          ],
          cwd: f.scope.projectRoot,
          env: {
            PATH: "/usr/bin:/bin",
            HOME: f.scope.projectRoot,
            HACK_HOME: join(f.scope.projectRoot, "home"),
            HACK_RUNTIME_BACKEND: "native",
            HACK_NATIVE_BINARY: f.runtime.binary,
            HACK_NATIVE_HOME: f.runtime.home,
            HACK_CONFIG_COMPILER_BINARY:
              process.env.HACK_CONFIG_COMPILER_BINARY ??
              resolve(import.meta.dir, "../dist/hack-config-compiler"),
            HACK_LOGGER: "console",
            HACK_EXECUTION_MODE: "non_interactive",
            CI: "1",
          },
          captures: join(f.scope.projectRoot, "captures"),
          timeoutMs: 15_000,
          onUnconfirmed: () =>
            poisonCurrent("source CLI capture lifetime unconfirmed"),
        });
        expect({
          code: result.exitCode,
          output: result.combined,
        }).toMatchObject({
          code,
        });
        if (refusal !== undefined) {
          expect(result.combined).toContain(refusal);
          expect(await Bun.file(attempts).exists()).toBe(false);
        } else {
          expect(await Bun.file(attempts).text()).toBe("exec\n");
          expect(result.stdout).toBe("literal stdout\n");
          expect(result.stderr).toBe("literal stderr\n");
        }
      },
      19_000
    ),
  20_000
);

/**
 * HACK-2759, through the real CLI and a runtime that prints its reply: an
 * output past the 1 MiB cap writes the kept beginning, names the dropped bytes
 * on stderr and keeps the command's exit status 0; and a failure is
 * reported on stderr, never on the stdout that carries the command's output.
 * `HACK_LOGGER` is left unset, so the default logger is in play.
 */
macTest.each([
  { case: "truncated", code: 0 },
  { case: "unconfirmed", code: 1 },
])(
  "source CLI exec $case keeps stdout for the command's output",
  async ({ case: outcome, code }) =>
    owned(
      `source CLI exec ${outcome}`,
      async () => {
        const f = await fixture();
        await Bun.write(
          join(f.scope.projectDir, "hack.project.json"),
          JSON.stringify({
            version: 1,
            services: { web: { image: "synthetic:test" } },
          })
        );
        f.reply.result.exec.exit_code = 0;
        f.reply.result.exec.stdout_base64 =
          Buffer.from("kept beginning\n").toString("base64");
        f.reply.result.exec.stderr_base64 = "";
        f.reply.result.exec.truncated = true;
        Object.assign(f.reply.result.exec, {
          stdout_dropped: 302_304,
          stderr_dropped: 17,
        });
        const reply =
          outcome === "truncated"
            ? `console.log(${JSON.stringify(JSON.stringify(f.reply))});`
            : "process.exit(3);";
        await Bun.write(f.runtime.binary, `#!${process.execPath}\n${reply}\n`);
        caseAdmission();
        const result = await captureCompletedJobFixtureCommand({
          argv: [
            process.execPath,
            "--no-env-file",
            resolve(import.meta.dir, "../index.ts"),
            "--path",
            f.scope.projectRoot,
            "exec",
            "--workdir",
            "/app",
            "web",
            "--",
            ...command,
          ],
          cwd: f.scope.projectRoot,
          env: {
            PATH: "/usr/bin:/bin",
            HOME: f.scope.projectRoot,
            HACK_HOME: join(f.scope.projectRoot, "home"),
            HACK_RUNTIME_BACKEND: "native",
            HACK_NATIVE_BINARY: f.runtime.binary,
            HACK_NATIVE_HOME: f.runtime.home,
            HACK_CONFIG_COMPILER_BINARY:
              process.env.HACK_CONFIG_COMPILER_BINARY ??
              resolve(import.meta.dir, "../dist/hack-config-compiler"),
            HACK_EXECUTION_MODE: "non_interactive",
            CI: "1",
          },
          captures: join(f.scope.projectRoot, "captures"),
          timeoutMs: 15_000,
          onUnconfirmed: () =>
            poisonCurrent("source CLI capture lifetime unconfirmed"),
        });
        expect(result.exitCode).toBe(code);
        if (outcome === "truncated") {
          expect(result.stdout).toBe("kept beginning\n");
          expect(result.stderr).toBe(
            "hack exec output is incomplete: only the first 1 MiB of each stream was written and 302304 bytes of stdout and 17 bytes of stderr were dropped.\n"
          );
        } else {
          expect(result.stdout).toBe("");
          expect(result.stderr).toContain("E_LIFECYCLE_FAILED");
          expect(result.stderr).toContain("unconfirmed");
        }
      },
      19_000
    ),
  20_000
);

macTest(
  "public cancellation after exec completion returns130 without rendering or replay",
  async () =>
    owned("public cancellation after exec completion", async () => {
      const f = await fixture(),
        write = spyOn(Bun, "write").mockResolvedValue(0);
      let calls = 0;
      try {
        expect(
          await tryNativeAuthoredCommand({
            selected: { kind: "native", projectRoot: f.scope.projectRoot },
            options: {
              cwd: f.scope.projectRoot,
              operation: "exec",
              service: "web",
              command,
            },
            env: {
              HACK_RUNTIME_BACKEND: "native",
              HACK_NATIVE_BINARY: f.runtime.binary,
              HACK_NATIVE_HOME: f.runtime.home,
            },
            exec: async () => {
              calls++;
              process.emit("SIGINT");
              return {
                backend: "native",
                run: "a".repeat(32),
                service: "web",
                container: "2".repeat(64),
                exitCode: 0,
                stdout: new Uint8Array([1]),
                stderr: new Uint8Array(),
                truncated: false,
              };
            },
          })
        ).toBe(130);
        expect(calls).toBe(1);
        expect(write).not.toHaveBeenCalled();
      } finally {
        write.mockRestore();
      }
    })
);

macTest.each([1, 2])(
  "cancellation during admitted local output write%d returns130 without later writes",
  async (cancelAt) =>
    owned(`cancellation during output write${cancelAt}`, async () => {
      const f = await fixture();
      let writes = 0;
      const writer = spyOn(Bun, "write").mockImplementation(async () => {
        writes++;
        if (writes === cancelAt) {
          process.emit("SIGINT");
        }
        return 1;
      });
      try {
        const result = await tryNativeAuthoredCommand({
          selected: { kind: "native", projectRoot: f.scope.projectRoot },
          options: {
            cwd: f.scope.projectRoot,
            operation: "exec",
            service: "web",
            command,
          },
          env: {
            HACK_RUNTIME_BACKEND: "native",
            HACK_NATIVE_BINARY: f.runtime.binary,
            HACK_NATIVE_HOME: f.runtime.home,
          },
          exec: async () => ({
            backend: "native",
            run: "a".repeat(32),
            service: "web",
            container: "2".repeat(64),
            exitCode: 17,
            stdout: new Uint8Array([1]),
            stderr: new Uint8Array([2]),
            truncated: false,
          }),
        });
        expect(result).toBe(130);
        expect(writes).toBe(cancelAt);
      } finally {
        writer.mockRestore();
      }
    })
);

/**
 * HACK-2759: without counts the notice says only what the runtime observed.
 * A large output whose end the engine connection lost past the kept range is
 * reported without counts, so the notice says "at most".
 */
test("the notice without counts claims at most the kept beginning", () => {
  expect(nativeCommandTruncatedMessage({ operation: "exec" })).toBe(
    "hack exec output is incomplete: at most the first 1 MiB of each stream was written and the rest was dropped.\n"
  );
  expect(
    nativeCommandTruncatedMessage({
      operation: "run",
      dropped: { stdout: 0, stderr: 0 },
    })
  ).toBe(
    "hack run output is incomplete: at most the first 1 MiB of each stream was written and the rest was dropped.\n"
  );
});
