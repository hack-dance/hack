import { afterEach, expect, spyOn, test } from "bun:test";
import { chmod, mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  NativeAuthoredProjectStartError,
  nativeAuthoredStartCanceled,
  type serveNativeAuthoredProject,
} from "../src/backends/native-authored-project-start.ts";
import {
  invokeNativeRuntime,
  isNativeRuntimeStopError,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import {
  NATIVE_AUTHORED_CANCELED_IMAGES_NOTE,
  nativeAuthoredCanceledRuntimeStartNote,
  tryNativeAuthoredCommand,
} from "../src/lib/native-authored-command.ts";
import { logger } from "../src/ui/logger.ts";

/**
 * HACK-3046: Ctrl-C reaches a foreground `hack up` and the runtime request it
 * is waiting for together. When the request ended first, a native-format start
 * read "not canceled" from its own signal, which its handler had not aborted
 * yet, and reported a failed startup (exit 1) instead of the cancel (exit 130).
 *
 * These cases force that order without timing: the request is ended by the
 * signal and the command never receives one. They run on every host. The same
 * order through the real start, with the stand-in runtime, is in
 * `native-authored-project-start.test.ts` (macOS only).
 */

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

async function scratch(prefix: string): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), prefix)));
  roots.push(root);
  return root;
}

function stopped(signal: "SIGINT" | "SIGTERM"): NativeRuntimeRequestError {
  return new NativeRuntimeRequestError({
    message:
      "Native runtime request was interrupted; its outcome may be uncertain. No request was replayed.",
    stopSignal: signal,
  });
}

test("a start whose request was ended by the stop signal is canceled, whether or not its own signal was aborted yet", () => {
  const idle = new AbortController().signal;
  const aborted = AbortSignal.abort(130);
  const refused = new NativeRuntimeRequestError({
    message: "Native runtime request failed (registry_image_not_found).",
    nativeCode: "registry_image_not_found",
  });
  const cases: readonly (readonly [
    AbortSignal | undefined,
    unknown,
    boolean,
  ])[] = [
    // The request child ended first: the handler has not aborted the signal.
    [idle, stopped("SIGINT"), true],
    [idle, stopped("SIGTERM"), true],
    [undefined, stopped("SIGINT"), true],
    // The handler ran first: any failure of the start is the cancel.
    [aborted, refused, true],
    [aborted, new Error("Native startup expired or canceled."), true],
    // No stop at all: a refusal or any other failure stays a failure.
    [idle, refused, false],
    [idle, new Error("Native startup expired or canceled."), false],
    [undefined, undefined, false],
  ];
  for (const [signal, error, canceled] of cases) {
    expect(nativeAuthoredStartCanceled({ signal, error })).toBe(canceled);
  }
});

test.each([
  ["INT", "SIGINT"],
  ["TERM", "SIGTERM"],
] as const)("a runtime request ended by SIG%s while the command's signal is idle is a canceled start", async (name, stopSignal) => {
  const home = await scratch("native-authored-interrupt-");
  const binary = join(home, "native");
  // The request ends itself by the signal; this process receives none.
  await Bun.write(
    binary,
    `#!/bin/sh\nkill -s ${name} "$$"\nsleep 5\nexit 99\n`
  );
  await chmod(binary, 0o700);
  const controller = new AbortController();
  const error = await invokeNativeRuntime({
    runtime: { binary, home },
    cwd: home,
    args: ["runtime", "ensure-image", "--reference", "busybox:1.37.0"],
    signal: controller.signal,
  }).catch((failure: unknown) => failure);
  expect(error).toBeInstanceOf(NativeRuntimeRequestError);
  expect(isNativeRuntimeStopError(error)).toBe(true);
  expect(error).toHaveProperty("stopSignal", stopSignal);
  expect(controller.signal.aborted).toBe(false);
  expect(
    nativeAuthoredStartCanceled({ signal: controller.signal, error })
  ).toBe(true);
});

async function onDarwin<T>(body: () => Promise<T>): Promise<T> {
  const original = Object.getOwnPropertyDescriptor(process, "platform");
  if (!original) {
    throw new Error("process.platform has no property descriptor");
  }
  Object.defineProperty(process, "platform", { ...original, value: "darwin" });
  try {
    return await body();
  } finally {
    Object.defineProperty(process, "platform", original);
  }
}

type Startup = Parameters<typeof serveNativeAuthoredProject>[0];

/**
 * Runs the real `hack up` of a native-format project with the start as the
 * `serve` seam. Returns its exit code or the error it threw, the lines it
 * logged, and whether the command's own signal was aborted when the start
 * failed.
 */
async function up(fail: (startup: Startup) => unknown) {
  const root = await scratch("native-authored-interrupt-up-");
  await mkdir(join(root, ".hack"), { mode: 0o700 });
  await mkdir(join(root, "candidate"), { mode: 0o700 });
  const notes: string[] = [];
  const info = spyOn(logger, "info").mockImplementation((input) => {
    notes.push(input.message);
  });
  let abortedAtFailure: boolean | undefined;
  try {
    const result = await onDarwin(() =>
      tryNativeAuthoredCommand({
        selected: { kind: "native" as const, projectRoot: root },
        options: { cwd: root, operation: "up" },
        env: {
          HACK_RUNTIME_BACKEND: "native",
          HACK_NATIVE_BINARY: join(root, "explicit-native"),
          HACK_NATIVE_HOME: join(root, "candidate"),
          HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500",
        },
        serve: (startup) => {
          abortedAtFailure = startup.signal?.aborted === true;
          return Promise.reject(fail(startup));
        },
      }).catch((error: unknown) => error)
    );
    return { result, notes, abortedAtFailure };
  } finally {
    info.mockRestore();
  }
}

/** The report the start makes of a failure before anything was reserved. */
function report(
  startup: Startup,
  stage: "images" | "runtime-start" | "native-plan",
  error: unknown
): NativeAuthoredProjectStartError {
  return new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: nativeAuthoredStartCanceled({ signal: startup.signal, error }),
    stage,
  });
}

test.each([
  ["images", "SIGINT", NATIVE_AUTHORED_CANCELED_IMAGES_NOTE],
  ["images", "SIGTERM", NATIVE_AUTHORED_CANCELED_IMAGES_NOTE],
  ["runtime-start", "SIGINT", nativeAuthoredCanceledRuntimeStartNote()],
  [
    "native-plan",
    "SIGINT",
    "Native project start was canceled; nothing was started and no startup intent was reserved.",
  ],
] as const)("hack up whose %s request was ended by %s before the command saw the signal exits 130 with the canceled note", async (stage, stopSignal, note) => {
  const { result, notes, abortedAtFailure } = await up((startup) =>
    report(startup, stage, stopped(stopSignal))
  );
  // The command's handler never ran: only the request was ended.
  expect(abortedAtFailure).toBe(false);
  expect(result).toBe(130);
  expect(notes).toContain(note);
  expect(notes.join("\n")).not.toContain("failed");
});

test("hack up whose request failed without a stop still fails", async () => {
  const { result, notes, abortedAtFailure } = await up((startup) =>
    report(
      startup,
      "images",
      new NativeRuntimeRequestError({
        message: "Native runtime request failed (registry_unreachable).",
        nativeCode: "registry_unreachable",
      })
    )
  );
  expect(abortedAtFailure).toBe(false);
  expect(result).toBeInstanceOf(HackCliError);
  expect(result).toHaveProperty("code", "E_STARTUP_INCOMPLETE");
  expect(notes.join("\n")).not.toContain("canceled");
});
