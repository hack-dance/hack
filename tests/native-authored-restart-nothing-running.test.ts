import { afterEach, expect, spyOn, test } from "bun:test";
import { mkdir, mkdtemp, readdir, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  NativeAuthoredProjectStartError,
  type serveNativeAuthoredProject,
} from "../src/backends/native-authored-project-start.ts";
import { NativeAuthoredStopUnavailableError } from "../src/backends/native-authored-stop-errors.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import {
  NATIVE_AUTHORED_RESTART_NOTHING_RUNNING,
  tryNativeAuthoredCommand,
} from "../src/lib/native-authored-command.ts";
import { logger } from "../src/ui/logger.ts";

/**
 * HACK-3004: `hack restart` of a native-format project on the native engine
 * that has nothing running and nothing retained starts the project, as
 * `restart` of a stopped project does on the Compose engine. It used to fail
 * with "could not prove the current generation stopped", a state that did not
 * exist.
 *
 * The cases run the real command with `process.platform` reading as macOS, so
 * they run on every host. The start itself is the `serve` seam.
 */

const STOPPED_NOTE =
  "Selected native project stopped; persistent data is retained. Starting a fresh foreground generation.";

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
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
type Seams = Omit<
  Parameters<typeof tryNativeAuthoredCommand>[0],
  "options" | "selected" | "env"
>;

/**
 * Runs `hack restart` (or `hack up`) for a fresh native-format project root
 * with `seams`. Returns the exit code or the error it threw, the starts it
 * delegated and the lines it logged.
 */
async function run(opts: {
  readonly operation?: "restart" | "up";
  readonly seams?: Seams;
  readonly serve?: (startup: Startup) => Promise<number>;
}) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-restart-idle-"))
  );
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o700 });
  await mkdir(join(root, "candidate"), { mode: 0o700 });
  const starts: Startup[] = [];
  const notes: string[] = [];
  const info = spyOn(logger, "info").mockImplementation((input) => {
    notes.push(input.message);
  });
  try {
    const result = await onDarwin(() =>
      tryNativeAuthoredCommand({
        selected: { kind: "native" as const, projectRoot: root },
        options: { cwd: root, operation: opts.operation ?? "restart" },
        env: {
          HACK_RUNTIME_BACKEND: "native",
          HACK_NATIVE_BINARY: join(root, "explicit-native"),
          HACK_NATIVE_HOME: join(root, "candidate"),
          HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500",
        },
        setup: () => Promise.resolve(0),
        recover: () => {
          throw new Error("A restart must not recover.");
        },
        serve: (startup) => {
          starts.push(startup);
          return opts.serve ? opts.serve(startup) : Promise.resolve(19);
        },
        ...opts.seams,
      }).catch((error: unknown) => error)
    );
    return { root, result, starts, notes };
  } finally {
    info.mockRestore();
  }
}

/** A stop that found no owner to ask: no stop request was dispatched. */
const noOwner = () => Promise.reject(new NativeAuthoredStopUnavailableError());

function expectStopRefusal(result: unknown): void {
  expect(result).toBeInstanceOf(HackCliError);
  expect(result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
  expect(String(result)).toContain(
    "could not prove the current generation stopped"
  );
  expect(String(result)).toContain("nothing was restarted");
}

test("restart of a never-started project starts it, with the real stop and the real retained-state check", async () => {
  // No seam for the stop or the check: the project folder holds nothing, so
  // the real stop owner finds no one to ask and the real check finds nothing.
  const { root, result, starts, notes } = await run({});
  expect(result).toBe(19);
  expect(starts).toHaveLength(1);
  const startup = starts[0];
  expect(startup?.scope).toEqual({
    projectRoot: root,
    projectDir: join(root, ".hack"),
    nativeHome: join(root, "candidate"),
    branch: null,
  });
  expect(startup?.run).toMatch(/^[a-f0-9]{32}$/);
  expect(startup?.startupTimeoutMs).toBe(1500);
  expect(notes).toContain(NATIVE_AUTHORED_RESTART_NOTHING_RUNNING);
  expect(notes).not.toContain(STOPPED_NOTE);
  // The stop half and the check wrote nothing to the project.
  expect(await readdir(join(root, ".hack"))).toEqual([]);
});

test("restart of a project that was stopped earlier starts it: no owner to ask and nothing retained", async () => {
  const checked: unknown[] = [];
  const { root, result, starts, notes } = await run({
    seams: {
      stop: noOwner,
      nothingToRecover: (scope) => {
        checked.push(scope);
        return Promise.resolve(true);
      },
    },
  });
  expect(result).toBe(19);
  expect(starts).toHaveLength(1);
  // The check ran for this project's own selection, once.
  expect(checked).toEqual([
    {
      projectRoot: root,
      projectDir: join(root, ".hack"),
      nativeHome: join(root, "candidate"),
      branch: null,
    },
  ]);
  expect(notes).toContain(NATIVE_AUTHORED_RESTART_NOTHING_RUNNING);
  expect(notes).not.toContain(STOPPED_NOTE);
});

test("restart of a running project still stops it first and says so; the retained-state check is not asked", async () => {
  const events: string[] = [];
  const { result, notes } = await run({
    seams: {
      stop: () => {
        events.push("stop");
        return Promise.resolve();
      },
      nothingToRecover: () => {
        throw new Error("A proven stop needs no retained-state check.");
      },
    },
    serve: () => {
      events.push("serve");
      return Promise.resolve(0);
    },
  });
  expect(result).toBe(0);
  expect(events).toEqual(["stop", "serve"]);
  expect(notes).toContain(STOPPED_NOTE);
  expect(notes).not.toContain(NATIVE_AUTHORED_RESTART_NOTHING_RUNNING);
});

test("restart keeps its refusal when no owner answers and state is retained", async () => {
  const { result, starts, notes } = await run({
    seams: { stop: noOwner, nothingToRecover: () => Promise.resolve(false) },
  });
  expectStopRefusal(result);
  expect(starts).toHaveLength(0);
  expect(notes).not.toContain(NATIVE_AUTHORED_RESTART_NOTHING_RUNNING);
});

test("restart keeps its refusal when the retained-state check itself fails", async () => {
  const { result, starts } = await run({
    seams: {
      stop: noOwner,
      nothingToRecover: () => Promise.reject(new Error("check failed")),
    },
  });
  expectStopRefusal(result);
  expect(starts).toHaveLength(0);
});

test.each([
  "pending",
  "unreadable",
] as const)("a %s shared HTTPS lease keeps the restart from starting", async (state) => {
  const { result, starts } = await run({
    seams: {
      stop: noOwner,
      leaseRecordsPending: () =>
        state === "pending"
          ? Promise.resolve(true)
          : Promise.reject(new Error("unreadable lease")),
    },
  });
  expectStopRefusal(result);
  expect(starts).toHaveLength(0);
});

test("any other stop refusal keeps the generation: nothing retained is not asked and nothing starts", async () => {
  let asked = 0;
  const { result, starts } = await run({
    seams: {
      stop: () => Promise.reject(new Error("stop unconfirmed")),
      nothingToRecover: () => {
        asked++;
        return Promise.resolve(true);
      },
    },
  });
  expectStopRefusal(result);
  expect(starts).toHaveLength(0);
  expect(asked).toBe(0);
});

test("a start that fails after nothing was found to stop reports as hack up reports it", async () => {
  const refusal = () =>
    new NativeAuthoredProjectStartError({
      outcome: "not-started",
      canceled: false,
      nativeCode: "native_graph_subset",
    });
  const up = await run({
    operation: "up",
    serve: () => Promise.reject(refusal()),
  });
  const restart = await run({
    seams: { stop: noOwner, nothingToRecover: () => Promise.resolve(true) },
    serve: () => Promise.reject(refusal()),
  });
  expect(up.result).toBeInstanceOf(HackCliError);
  expect(restart.result).toBeInstanceOf(HackCliError);
  expect(restart.result).toHaveProperty(
    "code",
    (up.result as HackCliError).code
  );
  expect(restart.result).toHaveProperty(
    "message",
    (up.result as HackCliError).message
  );
  expect(String(restart.result)).not.toContain("nothing was restarted");
});
