import { afterEach, expect, spyOn, test } from "bun:test";
import { mkdir, mkdtemp, readdir, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import type { loadNativeAuthoredProjectRun } from "../src/backends/native-authored-project-run.ts";
import { NativeAuthoredStopUnavailableError } from "../src/backends/native-authored-stop-errors.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import {
  nativeAuthoredTakeoverDownAfterFailed,
  tryNativeAuthoredCommand,
} from "../src/lib/native-authored-command.ts";
import {
  NATIVE_AUTHORED_DOWN_NOTES,
  nativeAuthoredDownData,
  nativeAuthoredRunningServices,
} from "../src/lib/native-authored-down-result.ts";
import { logger, setLoggerBackendOverride } from "../src/ui/logger.ts";

/**
 * HACK-3003: `hack down --json` and `hack down --recover --json` for a
 * native-format project on the native engine. The dispatch cases run the real
 * command with its stop, recovery and saved-run seams and with
 * `process.platform` reading as macOS, so they run on every host.
 */

const roots: string[] = [];
afterEach(async () => {
  setLoggerBackendOverride({ backend: null });
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

type Seams = Omit<
  Parameters<typeof tryNativeAuthoredCommand>[0],
  "options" | "selected" | "env"
>;
type SavedRun = Awaited<ReturnType<typeof loadNativeAuthoredProjectRun>>;

/** A saved ready run with these services; only its readiness is read. */
function savedRun(readiness: Record<string, string>): SavedRun {
  return { record: { receipt: { readiness } } } as unknown as SavedRun;
}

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

type Reply = {
  readonly ok: boolean;
  readonly data: ReturnType<typeof nativeAuthoredDownData>;
};

/**
 * Runs `hack down` for a fresh native-format project root with `seams`, and
 * returns its exit code (or the error it threw), what it wrote to stdout and
 * the lines it logged.
 */
async function down(opts: {
  readonly json?: boolean;
  readonly recover?: boolean;
  readonly instance?: string;
  readonly seams: Seams;
}) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-down-json-"))
  );
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o700 });
  await mkdir(join(root, "candidate"), { mode: 0o700 });
  const stdout: string[] = [];
  const write = spyOn(process.stdout, "write").mockImplementation(((
    chunk: string | Uint8Array
  ) => {
    stdout.push(
      typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk)
    );
    return true;
  }) as typeof process.stdout.write);
  const notes: string[] = [];
  const info = spyOn(logger, "info").mockImplementation((input) => {
    notes.push(input.message);
  });
  try {
    const result = await onDarwin(() =>
      tryNativeAuthoredCommand({
        selected: { kind: "native" as const, projectRoot: root },
        options: {
          cwd: root,
          operation: "down",
          ...(opts.json === false ? {} : { json: true }),
          ...(opts.recover ? { recover: true } : {}),
          ...(opts.instance ? { instance: opts.instance } : {}),
        },
        env: {
          HACK_RUNTIME_BACKEND: "native",
          HACK_NATIVE_BINARY: join(root, "explicit-native"),
          HACK_NATIVE_HOME: join(root, "candidate"),
          HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500",
        },
        serve: () => {
          throw new Error("A stop cannot invoke startup.");
        },
        ...opts.seams,
      }).catch((error: unknown) => error)
    );
    return {
      root,
      result,
      stdout: stdout.join(""),
      notes,
      reply: () => JSON.parse(stdout.join("")) as Reply,
      // The fixture has no configuration, so the name is the folder's.
      project: basename(root),
    };
  } finally {
    write.mockRestore();
    info.mockRestore();
  }
}

const neverCalled = (name: string) => () => {
  throw new Error(`${name} must not be called`);
};

/** The seams of a plain stop whose owner is gone: it falls to the recovery. */
const ownerGone = {
  stoppedPoolRun: () => Promise.resolve("none" as const),
  stop: () => Promise.reject(new NativeAuthoredStopUnavailableError()),
  unreservedSelected: () => Promise.resolve(false),
} satisfies Seams;

test("the result has the Compose engine's stop fields and the outcome", () => {
  expect(
    nativeAuthoredDownData({
      projectName: "shop",
      branch: null,
      outcome: "stopped",
      running: ["web", "db"],
      durationMs: 1234.6,
    })
  ).toEqual({
    action: "down",
    project: "shop",
    branch: null,
    composeProject: "shop",
    services: {
      started: [],
      completed: [],
      stopped: ["db", "web"],
      failed: [],
    },
    outcome: "stopped",
    durationMs: 1235,
  });
  // A branch instance is named as `up --json` names it.
  expect(
    nativeAuthoredDownData({
      projectName: "shop",
      branch: "feature-x",
      outcome: "recovered",
      running: ["web"],
      durationMs: 1,
    })
  ).toMatchObject({
    branch: "feature-x",
    composeProject: "shop--feature-x",
    services: { stopped: ["web"] },
    outcome: "recovered",
  });
  // Only an ended run names services: the other outcomes stopped nothing.
  for (const outcome of [
    "start_retired",
    "lease_released",
    "nothing_retained",
  ] as const) {
    expect(
      nativeAuthoredDownData({
        projectName: "shop",
        branch: null,
        outcome,
        running: ["web"],
        durationMs: 0,
      }).services.stopped
    ).toEqual([]);
  }
});

test("the stopped services are the run's services that are not finished jobs", () => {
  expect(
    nativeAuthoredRunningServices({
      web: "healthy",
      migrate: "completed",
      db: "started",
    })
  ).toEqual(["db", "web"]);
  expect(nativeAuthoredRunningServices({})).toEqual([]);
});

test("down --json on a running project stops it through its owner and names the stopped services", async () => {
  const order: string[] = [];
  const run = await down({
    seams: {
      savedRun: (scope) => {
        order.push(`saved:${scope.projectRoot}`);
        return Promise.resolve(
          savedRun({ web: "healthy", db: "started", migrate: "completed" })
        );
      },
      stoppedPoolRun: () => Promise.resolve("none" as const),
      stop: () => {
        order.push("stop");
        return Promise.resolve();
      },
      recover: neverCalled("recover"),
      nothingToRecover: neverCalled("nothingToRecover"),
    },
  });
  expect(run.result).toBe(0);
  // The services are read before anything is stopped.
  expect(order).toEqual([`saved:${run.root}`, "stop"]);
  const reply = run.reply();
  expect(reply.ok).toBe(true);
  expect({ ...reply.data, durationMs: 0 }).toEqual({
    action: "down",
    project: run.project,
    branch: null,
    composeProject: run.project,
    services: {
      started: [],
      completed: [],
      stopped: ["db", "web"],
      failed: [],
    },
    outcome: "stopped",
    durationMs: 0,
  });
  expect(Number.isSafeInteger(reply.data.durationMs)).toBe(true);
  // Stdout is that one value: no closing line beside it.
  expect(run.stdout.trim().startsWith("{")).toBe(true);
  expect(run.stdout.trim().endsWith("}")).toBe(true);
  expect(run.notes).toEqual([]);
  expect(await readdir(join(run.root, ".hack"))).toEqual([]);
});

test("down --json on a stopped project exits 0 with nothing stopped and says nothing is retained", async () => {
  const run = await down({
    seams: {
      ...ownerGone,
      // The project ran before; its saved run is gone with its stop.
      savedRun: () => Promise.resolve(null),
      nothingToRecover: () => Promise.resolve(true),
      leaseRecordsPending: () => Promise.resolve(false),
      recover: neverCalled("recover"),
      startPool: neverCalled("startPool"),
    },
  });
  expect(run.result).toBe(0);
  expect(run.reply()).toMatchObject({
    ok: true,
    data: {
      action: "down",
      project: run.project,
      services: { started: [], completed: [], stopped: [], failed: [] },
      outcome: "nothing_retained",
    },
  });
  // The sentence a text `down` prints goes to the log (stderr), not stdout.
  expect(run.notes).toEqual([NATIVE_AUTHORED_DOWN_NOTES.nothing_retained]);
  expect(run.stdout).not.toContain("Nothing to recover");
});

test("down --json on a never-started project reads nothing but the project's own state and reports nothing retained", async () => {
  // No seam but the pool check: the real stop, selection and lease reads run
  // against a project root that has no native state.
  const run = await down({
    seams: {
      stoppedPoolRun: () => Promise.resolve("none" as const),
      recover: neverCalled("recover"),
      startPool: neverCalled("startPool"),
    },
  });
  expect(run.result).toBe(0);
  expect(run.reply()).toMatchObject({
    ok: true,
    data: {
      action: "down",
      services: { stopped: [] },
      outcome: "nothing_retained",
    },
  });
  expect(await readdir(join(run.root, ".hack"))).toEqual([]);
});

test("down --json that ends a run whose owner is gone reports it as recovered, with its services", async () => {
  const run = await down({
    instance: "feature-x",
    seams: {
      ...ownerGone,
      savedRun: () => Promise.resolve(savedRun({ web: "started" })),
      nothingToRecover: () => Promise.resolve(false),
      recover: () => Promise.resolve({}) as never,
    },
  });
  expect(run.result).toBe(0);
  expect(run.reply().data).toMatchObject({
    branch: "feature-x",
    composeProject: `${run.project}--feature-x`,
    services: { stopped: ["web"] },
    outcome: "recovered",
  });
  expect(run.notes).toEqual([NATIVE_AUTHORED_DOWN_NOTES.recovered]);
});

test.each([
  {
    name: "nothing retained",
    outcome: "nothing_retained" as const,
    seams: {
      unreservedSelected: () => Promise.resolve(false),
      nothingToRecover: () => Promise.resolve(true),
      leaseRecordsPending: () => Promise.resolve(false),
    } satisfies Seams,
  },
  {
    name: "a recorded HTTPS lease",
    outcome: "lease_released" as const,
    seams: {
      unreservedSelected: () => Promise.resolve(false),
      nothingToRecover: () => Promise.resolve(true),
      leaseRecordsPending: () => Promise.resolve(true),
      releaseLeaseRecords: () => Promise.resolve(),
    } satisfies Seams,
  },
  {
    name: "a start that reserved nothing",
    outcome: "start_retired" as const,
    seams: {
      unreservedSelected: () => Promise.resolve(true),
      retireUnreserved: () => Promise.resolve() as never,
    } satisfies Seams,
  },
  {
    name: "a retained run",
    outcome: "recovered" as const,
    seams: {
      unreservedSelected: () => Promise.resolve(false),
      nothingToRecover: () => Promise.resolve(false),
      startStoppedPool: () => Promise.resolve(false),
      recover: () => Promise.resolve({}) as never,
    } satisfies Seams,
  },
])("down --recover --json reports $name as $outcome", async ({
  outcome,
  seams,
}) => {
  const run = await down({
    recover: true,
    seams: {
      savedRun: () => Promise.resolve(savedRun({ web: "healthy" })),
      stop: neverCalled("stop"),
      ...seams,
    },
  });
  expect(run.result).toBe(0);
  const reply = run.reply();
  expect(reply.ok).toBe(true);
  expect(reply.data.action).toBe("down");
  expect(reply.data.outcome).toBe(outcome);
  expect(reply.data.services.stopped).toEqual(
    outcome === "recovered" ? ["web"] : []
  );
  expect(run.notes).toEqual([NATIVE_AUTHORED_DOWN_NOTES[outcome]]);
});

test("a stop that fails prints no result on stdout: the refusal is the command's error", async () => {
  const run = await down({
    seams: {
      savedRun: () => Promise.resolve(savedRun({ web: "healthy" })),
      stoppedPoolRun: () => Promise.resolve("none" as const),
      stop: () => Promise.reject(new Error("Private diagnostic.")),
      endedBootRefusal: () => Promise.resolve(undefined),
      recover: neverCalled("recover"),
    },
  });
  expect(run.result).toBeInstanceOf(HackCliError);
  expect(run.result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
  expect(String(run.result)).not.toContain("Private diagnostic");
  expect(run.stdout).toBe("");
});

test("a takeover whose down.after hook failed prints no ok result", async () => {
  const run = await down({
    seams: {
      ...ownerGone,
      savedRun: () => Promise.resolve(savedRun({ web: "healthy" })),
      nothingToRecover: () => Promise.resolve(false),
      recover: (input) => {
        input.takeover?.onDownAfterFailed?.();
        return Promise.resolve({}) as never;
      },
    },
  });
  expect(run.result).toBeInstanceOf(HackCliError);
  expect(run.result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
  // HACK-3035: the error is the sentence written for this case, not the
  // generic "stop is unconfirmed" refusal that sends the user to recovery.
  expect(run.result).toHaveProperty(
    "message",
    nativeAuthoredTakeoverDownAfterFailed()
  );
  expect(String(run.result)).toContain(
    "The project is stopped and its data is kept, but its down.after hook failed."
  );
  expect(String(run.result)).not.toContain("unconfirmed");
  expect(run.stdout).toBe("");
  // As before, the recovery's own line is logged first.
  expect(run.notes).toEqual([NATIVE_AUTHORED_DOWN_NOTES.recovered]);
});

test("a text takeover whose down.after hook failed throws the same sentence", async () => {
  const run = await down({
    json: false,
    seams: {
      ...ownerGone,
      nothingToRecover: () => Promise.resolve(false),
      recover: (input) => {
        input.takeover?.onDownAfterFailed?.();
        return Promise.resolve({}) as never;
      },
    },
  });
  expect(run.result).toBeInstanceOf(HackCliError);
  expect(run.result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
  expect(run.result).toHaveProperty(
    "message",
    nativeAuthoredTakeoverDownAfterFailed()
  );
  expect(run.notes).toEqual([NATIVE_AUTHORED_DOWN_NOTES.recovered]);
});

test("a text down prints no JSON and does not read the saved run", async () => {
  const run = await down({
    json: false,
    seams: {
      ...ownerGone,
      savedRun: neverCalled("savedRun"),
      nothingToRecover: () => Promise.resolve(true),
      leaseRecordsPending: () => Promise.resolve(false),
    },
  });
  expect(run.result).toBe(0);
  expect(run.stdout).toBe("");
  expect(run.notes).toEqual([NATIVE_AUTHORED_DOWN_NOTES.nothing_retained]);
});
