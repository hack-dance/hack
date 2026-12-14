import { afterEach, expect, spyOn, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  nativeAuthoredPoolCreateArgs,
  nativeAuthoredPoolStartReport,
} from "../src/backends/native-authored-pool-start.ts";
import type { recoverNativeAuthoredProject } from "../src/backends/native-authored-project-recovery.ts";
import type { stopNativeAuthoredProject } from "../src/backends/native-authored-project-run.ts";
import {
  NATIVE_AUTHORED_ENDED_AFTER_READY,
  NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT,
  NATIVE_AUTHORED_HTTPS_OWNER_ENDED,
  NativeAuthoredEndedAfterReadyError,
  NativeAuthoredHttpsOwnerEndedError,
  NativeAuthoredProjectStartError,
  type serveNativeAuthoredProject,
} from "../src/backends/native-authored-project-start.ts";
import { NativeAuthoredProjectNotStartedError } from "../src/backends/native-authored-runtime-binary.ts";
import {
  NativeAuthoredReservedStartError,
  NativeAuthoredStopUnavailableError,
} from "../src/backends/native-authored-stop-errors.ts";
import {
  resolveNativeHostSettings,
  resolveNativeHttpsSelection,
  resolveNativePoolStartSettings,
} from "../src/backends/native-project-settings.ts";
import { NativeRuntimeRequestError } from "../src/backends/native-runtime-client.ts";
import { CliUsageError } from "../src/cli/command.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import {
  NATIVE_AUTHORED_CANCELED_IMAGES_NOTE,
  NATIVE_AUTHORED_COMMAND_ENV_KEYS,
  nativeAuthoredCanceledRuntimeStartNote,
  nativeAuthoredCommandEnvironment,
  nativeAuthoredCommandFailure,
  nativeAuthoredEndedAfterReadyExit,
  nativeAuthoredHttpsOwnerEndedExit,
  nativeAuthoredStartFailureExit,
  nativeAuthoredStartRefusal,
  tryNativeAuthoredCommand,
} from "../src/lib/native-authored-command.ts";
import { NativeAuthoredImageError } from "../src/lib/native-authored-image-references.ts";
import type { NativeComposeCommandOptions } from "../src/lib/native-compose-command.ts";
import { NativeEnvironmentNameError } from "../src/lib/native-environment-name-error.ts";
import { refuseUnsupportedNativeUpOptions } from "../src/lib/native-up-refusals.ts";
import {
  authoredFormRefusalCode,
  NATIVE_AUTHORED_UNSUPPORTED,
  refusedOnMacosAs,
  unsupportedEverywhere,
} from "./helpers/native-authored-platform.ts";
import { withOwnedProcessListeners } from "./helpers/owned-process-listeners.ts";

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});
type Startup = Parameters<typeof serveNativeAuthoredProject>[0];
type Recovery = Parameters<typeof recoverNativeAuthoredProject>[0];
async function fixture() {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-command-"))
  );
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o700 });
  const nativeHome = join(root, "candidate");
  await mkdir(nativeHome, { mode: 0o700 });
  return {
    root,
    selected: { kind: "native" as const, projectRoot: root },
    options: { cwd: root, operation: "up" as const },
    setup: () => Promise.resolve(0),
    env: {
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_BINARY: join(root, "explicit-native"),
      HACK_NATIVE_HOME: nativeHome,
      HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500",
    },
  };
}

test.each([
  undefined,
  "compose",
  "smol",
  "",
])("backend %s stays with the existing dispatch owner", async (backend) => {
  const selected = await fixture();
  let calls = 0;
  expect(
    await tryNativeAuthoredCommand({
      ...selected,
      env: { ...selected.env, HACK_RUNTIME_BACKEND: backend },
      serve: () => {
        calls++;
        return Promise.resolve(19);
      },
    })
  ).toBeNull();
  expect(calls).toBe(0);
  expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
});

const unsupported: readonly Partial<NativeComposeCommandOptions>[] = [
  { operation: "restart", services: ["web"] },
  { operation: "restart", detach: true },
  // `restart --json` is supported on macOS (HACK-2927); see its own case below.
  { operation: "restart", recover: true },
  { operation: "restart", unsupportedOptions: true },
  { operation: "restart", service: "web" },
  { operation: "restart", command: [] },
  { operation: "restart", workdir: "/app" },
  { operation: "restart", follow: false },
  { operation: "restart", tail: 0 },
  { operation: "restart", logFormat: "plain" },
  { operation: "down", services: [] },
  { operation: "ps", profiles: [] },
  { operation: "ps", overlay: null },
  { operation: "ps", services: [] },
  { operation: "ps", service: "web" },
  { operation: "ps", recover: true },
  { operation: "ps", detach: true },
  { operation: "ps", command: [] },
  { operation: "ps", unsupportedOptions: true },
  { operation: "logs" },
  { operation: "exec" },
  { operation: "run", service: "web" },
  { operation: "run", service: "web", command: [] },
  { operation: "run", service: "web", command: ["true"], json: true },
  { operation: "run", service: "web", command: ["true"], detach: true },
  { operation: "run", service: "web", command: ["true"], profiles: [] },
  { operation: "run", service: "web", command: ["true"], overlay: null },
  { operation: "run", service: "web", command: ["true"], services: [] },
  { operation: "run", service: "web", command: ["true"], follow: false },
  { operation: "run", service: "web", command: ["true"], tail: 10 },
  { operation: "run", service: "web", command: ["true"], logFormat: "json" },
  { operation: "run", service: "web", command: ["true"], recover: true },
  { operation: "run", service: "web", command: ["true"], workdir: "app" },
  {
    operation: "run",
    service: "web",
    command: ["true"],
    unsupportedOptions: true,
  },
  { detach: true },
  { json: true },
  { recover: true },
  { unsupportedOptions: true },
  { services: ["web"] },
  { service: "web" },
  { command: [] },
  { workdir: "/app" },
  { follow: false },
  { tail: 0 },
  { logFormat: "plain" },
];
test.each([
  ...unsupported,
])("unsupported native request %j refuses before input selection or delegation", async (options) => {
  const selected = await fixture();
  let calls = 0;
  const result = await tryNativeAuthoredCommand({
    ...selected,
    selected: {
      ...selected.selected,
      projectRoot: join(selected.root, "absent"),
    },
    options: { ...selected.options, ...options },
    // Invalid pins must not supersede the unsupported-request refusal.
    env: { HACK_RUNTIME_BACKEND: "native" },
    serve: () => {
      calls++;
      return Promise.resolve(0);
    },
    stop: () => {
      calls++;
      return Promise.resolve();
    },
  }).catch((error: unknown) => error);
  // Where authored foreground starts are supported, a detached start gets the
  // image project's one-line E_USAGE refusal instead of the generic one.
  // HACK-2950: both helpers check the row against macOS's form checks too.
  const detachedStart =
    options.detach === true &&
    ["up", "restart"].includes(options.operation ?? "up");
  expect(result).toBeInstanceOf(HackCliError);
  expect(result).toHaveProperty(
    "code",
    detachedStart
      ? refusedOnMacosAs(options, "E_USAGE")
      : unsupportedEverywhere(options)
  );
  expect(calls).toBe(0);
  expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
});

/**
 * Runs `body` with `process.platform` reading as `platform`, so the
 * dispatch's own platform gates can be exercised from either host. Only the
 * form checks run before the first await in these cases.
 */
async function onPlatform<T>(
  platform: NodeJS.Platform,
  body: () => Promise<T>
): Promise<T> {
  const original = Object.getOwnPropertyDescriptor(process, "platform");
  if (!original) {
    throw new Error("process.platform has no property descriptor");
  }
  Object.defineProperty(process, "platform", {
    ...original,
    value: platform,
  });
  try {
    return await body();
  } finally {
    Object.defineProperty(process, "platform", original);
  }
}

test("HACK-2950: restart --json passes macOS's form checks; only the platform gate refuses it elsewhere", async () => {
  const form = { operation: "restart", json: true } as const;
  expect(authoredFormRefusalCode(form, "darwin")).toBeNull();
  expect(authoredFormRefusalCode(form, "linux")).toBe(
    NATIVE_AUTHORED_UNSUPPORTED
  );
  for (const platform of ["darwin", "linux"] as const) {
    const selected = await fixture();
    const absent = join(selected.root, "absent");
    const result = await onPlatform(platform, () =>
      tryNativeAuthoredCommand({
        ...selected,
        // The detached restart resolves this root first, so on "darwin" the
        // request stops there, past the form checks and before any launch.
        selected: { ...selected.selected, projectRoot: absent },
        options: { ...selected.options, ...form },
        serve: () => Promise.reject(new Error("Must not start")),
        stop: () => Promise.reject(new Error("Must not stop")),
      }).catch((error: unknown) => error)
    );
    if (platform === "darwin") {
      expect(result).not.toBeInstanceOf(HackCliError);
      expect(result).toHaveProperty("code", "ENOENT");
    } else {
      expect(result).toHaveProperty("code", NATIVE_AUTHORED_UNSUPPORTED);
    }
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
});

test.each([
  ...unsupported,
])("HACK-2950: dispatch on darwin refuses %j exactly as its form checks do", async (options) => {
  const selected = await fixture();
  const result = await onPlatform("darwin", () =>
    tryNativeAuthoredCommand({
      ...selected,
      selected: {
        ...selected.selected,
        projectRoot: join(selected.root, "absent"),
      },
      options: { ...selected.options, ...options },
      env: { HACK_RUNTIME_BACKEND: "native" },
      serve: () => Promise.reject(new Error("Must not start")),
      stop: () => Promise.reject(new Error("Must not stop")),
    }).catch((error: unknown) => error)
  );
  expect(result).toBeInstanceOf(HackCliError);
  expect(result).toHaveProperty(
    "code",
    authoredFormRefusalCode(options, "darwin")
  );
  expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
});

const macTest = process.platform === "darwin" ? test : test.skip;
/**
 * A case that reaches the start through its `serve` seam only: it passes the
 * platform gate with `process.platform` reading as macOS, so it runs on every
 * host.
 */
function onDarwinTest(name: string, body: () => Promise<void>): void {
  test(name, () => onPlatform("darwin", body));
}
macTest(
  "public ps suppresses success after its completed status owner is canceled",
  async () => {
    const selected = await fixture();
    const before = process.listenerCount("SIGINT");
    let calls = 0;
    const result = await tryNativeAuthoredCommand({
      ...selected,
      options: { ...selected.options, operation: "ps", json: true },
      env: {
        ...selected.env,
        HACK_COMPOSE_STARTUP_TIMEOUT_MS: "not-a-startup-budget",
      },
      serve: () => {
        throw new Error("No startup");
      },
      recover: () => {
        throw new Error("No cleanup");
      },
      observe: async ({ signal }) => {
        calls++;
        process.emit("SIGINT");
        expect(signal?.aborted).toBe(true);
        return {
          backend: "native",
          status: "not_started",
          run: null,
          phase: null,
          items: [],
        };
      },
    });
    expect(result).toBe(130);
    expect(calls).toBe(1);
    expect(process.listenerCount("SIGINT")).toBe(before);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);
macTest(
  "explicit down recovery captures saved scope and never delegates to startup",
  async () => {
    const selected = await fixture();
    const options = {
      ...selected.options,
      operation: "down" as const,
      recover: true,
      instance: "feature/$exact",
    };
    let calls = 0;
    let recovery: Recovery | undefined;
    const pending = tryNativeAuthoredCommand({
      ...selected,
      options,
      serve: () => {
        throw new Error("Recovery cannot invoke startup.");
      },
      nothingToRecover: () => Promise.resolve(false),
      recover: (value) => {
        calls++;
        recovery = value;
        return Promise.reject(new Error("Private diagnostic must not escape."));
      },
    }).catch((error: unknown) => error);
    options.instance = "replacement";
    selected.env.HACK_NATIVE_HOME = "/replacement";
    const result = await pending;
    expect(calls).toBe(1);
    expect(recovery?.scope).toEqual({
      projectRoot: selected.root,
      projectDir: join(selected.root, ".hack"),
      nativeHome: join(selected.root, "candidate"),
      branch: "feature/$exact",
    });
    expect(recovery?.timeoutMs).toBe(1500);
    expect(result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    expect(String(result)).not.toContain("Private diagnostic");
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "HACK-2715: down --recover starts a stopped pool before the recovery and names an ended-boot run it cannot recover",
  async () => {
    const selected = await fixture();
    const options = {
      ...selected.options,
      operation: "down" as const,
      recover: true,
    };
    const order: string[] = [];
    const run = (recover: () => Promise<unknown>) =>
      tryNativeAuthoredCommand({
        ...selected,
        options,
        serve: () => {
          throw new Error("Recovery cannot invoke startup.");
        },
        unreservedSelected: () => Promise.resolve(false),
        nothingToRecover: () => Promise.resolve(false),
        startStoppedPool: (value) => {
          order.push(`pool:${value.projectRoot}`);
          return Promise.resolve(true);
        },
        recover: () => {
          order.push("recover");
          return recover() as ReturnType<typeof recoverNativeAuthoredProject>;
        },
      }).catch((error: unknown) => error);
    expect(await run(() => Promise.resolve({}))).toBe(0);
    expect(order).toEqual([`pool:${selected.root}`, "recover"]);
    order.length = 0;
    const refused = await run(() =>
      Promise.reject(
        new NativeRuntimeRequestError({
          message: "refused",
          nativeCode: "native_graph_ended_boot_unsupported",
        })
      )
    );
    expect(order).toEqual([`pool:${selected.root}`, "recover"]);
    expect(refused).toBeInstanceOf(HackCliError);
    expect(refused).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    expect(String((refused as HackCliError).message)).toContain(
      "recovery from an ended pool boot does not support"
    );
    // Nothing to recover never starts the pool.
    order.length = 0;
    expect(
      await tryNativeAuthoredCommand({
        ...selected,
        options,
        unreservedSelected: () => Promise.resolve(false),
        nothingToRecover: () => Promise.resolve(true),
        startStoppedPool: () => {
          order.push("pool");
          return Promise.resolve(true);
        },
      })
    ).toBe(0);
    expect(order).toEqual([]);
    // HACK-2959: with nothing else retained, a recorded HTTPS lease of an
    // earlier run is released here; a refusal keeps it and fails the command.
    expect(
      await tryNativeAuthoredCommand({
        ...selected,
        options,
        unreservedSelected: () => Promise.resolve(false),
        nothingToRecover: () => Promise.resolve(true),
        leaseRecordsPending: () => Promise.resolve(true),
        releaseLeaseRecords: () => {
          order.push("release-leases");
          return Promise.resolve();
        },
      })
    ).toBe(0);
    expect(order).toEqual(["release-leases"]);
    const kept = await tryNativeAuthoredCommand({
      ...selected,
      options,
      unreservedSelected: () => Promise.resolve(false),
      nothingToRecover: () => Promise.resolve(true),
      leaseRecordsPending: () => Promise.resolve(true),
      releaseLeaseRecords: () => Promise.reject(new Error("owner refused")),
    }).catch((error: unknown) => error);
    expect(kept).toBeInstanceOf(HackCliError);
    expect(String((kept as HackCliError).message)).toContain(
      "could not be released"
    );
  }
);

macTest(
  "HACK-2715 review round 2: plain down on a stopped pool asks the live owner to stop first, then settles the run by recovery in the same command",
  async () => {
    const selected = await fixture();
    const options = { ...selected.options, operation: "down" as const };
    const { logger } = await import("../src/ui/logger.ts");
    const { nativeRecoveryRuntimeStartedNote } = await import(
      "../src/backends/native-project-runtime-up.ts"
    );
    const { NativeAuthoredStopOwnerExitedError } = await import(
      "../src/backends/native-authored-stop-errors.ts"
    );
    const order: string[] = [];
    const run = (opts: {
      readonly found: "none" | "recoverable";
      readonly stop: () => Promise<void>;
      readonly recover?: () => Promise<unknown>;
    }) =>
      tryNativeAuthoredCommand({
        ...selected,
        options,
        serve: () => {
          throw new Error("A stop cannot invoke startup.");
        },
        unreservedSelected: () => Promise.resolve(false),
        nothingToRecover: () => Promise.resolve(false),
        stoppedPoolRun: (value) => {
          order.push(`found:${value.projectRoot}`);
          return Promise.resolve(opts.found);
        },
        startPool: () => {
          order.push("pool");
          return Promise.resolve();
        },
        startStoppedPool: () => {
          throw new Error("plain down does not check the pool twice (L4)");
        },
        endedBootRefusal: () => {
          order.push("check");
          return Promise.resolve(undefined);
        },
        stop: () => {
          order.push("stop");
          return opts.stop();
        },
        recover: () => {
          order.push("recover");
          return (opts.recover ?? (() => Promise.resolve({})))() as ReturnType<
            typeof recoverNativeAuthoredProject
          >;
        },
      }).catch((error: unknown) => error);
    const info = spyOn(logger, "info");
    try {
      const notes = () =>
        info.mock.calls.filter(
          ([input]) => input.message === nativeRecoveryRuntimeStartedNote()
        ).length;
      const found = `found:${selected.root}`;
      // Seen on a real VM: the live owner outlives a forced stop. Its stop is
      // sent on the stopped pool (it needs none); its cleanup refuses and the
      // owner exits. The same command then starts the pool and recovers the
      // run, so a later `up -d` is not refused.
      expect(
        await run({
          found: "recoverable",
          stop: () => Promise.reject(new NativeAuthoredStopOwnerExitedError()),
        })
      ).toBe(0);
      expect(order).toEqual([found, "stop", "pool", "recover"]);
      expect(notes()).toBe(0);
      // An owner whose stop removed the run needs nothing more.
      order.length = 0;
      expect(
        await run({ found: "recoverable", stop: () => Promise.resolve() })
      ).toBe(0);
      expect(order).toEqual([found, "stop"]);
      // An owner that is gone goes straight to the recovery, which reports
      // the pool it started when it fails.
      order.length = 0;
      const failed = await run({
        found: "recoverable",
        stop: () => Promise.reject(new NativeAuthoredStopUnavailableError()),
        recover: () => Promise.reject(new Error("refused")),
      });
      expect(failed).toBeInstanceOf(HackCliError);
      expect(order).toEqual([found, "stop", "pool", "recover"]);
      expect(notes()).toBe(1);
      // An owner that neither removed its run nor exited is reported as an
      // unconfirmed stop, and no pool is started under it.
      order.length = 0;
      const unconfirmed = await run({
        found: "recoverable",
        stop: () => Promise.reject(new Error("refused")),
      });
      expect(String((unconfirmed as HackCliError).message)).toContain(
        "stop is unconfirmed"
      );
      // A hook owner (no recorded original to wait for) may still be exiting;
      // a recovery cut off earlier is finished by `down --recover` (HACK-2823).
      expect(String((unconfirmed as HackCliError).message)).toMatch(
        /run hack down again; if a recovery of this project was cut off, run hack down --recover\.$/
      );
      expect(order).toEqual([found, "stop"]);
      expect(notes()).toBe(1);
      // On a running pool an owner that exited without removing its run is
      // recovered without any pool start.
      order.length = 0;
      expect(
        await run({
          found: "none",
          stop: () => Promise.reject(new NativeAuthoredStopOwnerExitedError()),
        })
      ).toBe(0);
      expect(order).toEqual([found, "stop", "recover"]);
      // Any other failed stop there is checked once for a boot-bound run.
      order.length = 0;
      await run({
        found: "none",
        stop: () => Promise.reject(new Error("refused")),
      });
      expect(order).toEqual([found, "stop", "check"]);
      expect(notes()).toBe(1);
    } finally {
      info.mockRestore();
    }
  }
);

macTest(
  "HACK-2715 review round 2: a boot-bound run's live owner is asked to stop on a stopped pool, then the refusal is named and no pool starts",
  async () => {
    const selected = await fixture();
    const options = { ...selected.options, operation: "down" as const };
    const RUN = "c".repeat(32);
    const {
      startStoppedPoolForAuthoredRecovery,
      nativeAuthoredEndedBootRefusal,
      nativeAuthoredStoppedPoolRun,
    } = await import("../src/backends/native-authored-stopped-pool.ts");
    const { NativeAuthoredStopOwnerExitedError } = await import(
      "../src/backends/native-authored-stop-errors.ts"
    );
    const { logger } = await import("../src/ui/logger.ts");
    const { nativeRecoveryRuntimeStartedNote } = await import(
      "../src/backends/native-project-runtime-up.ts"
    );
    const check = {
      version: 1,
      kind: "native-graph-boot",
      run: RUN,
      phase: "ready-observed",
      ended_boot: true,
      ended_boot_recoverable: false,
    };
    const run = (opts: {
      readonly pool: "stopped" | "running";
      readonly stop: () => Promise<void>;
    }) => {
      const calls: string[] = [];
      const invoke = ((request: { readonly args: readonly string[] }) => {
        calls.push(request.args.slice(0, 3).join(" "));
        if (request.args[1] === "status") {
          return Promise.resolve(
            opts.pool === "stopped"
              ? { phase: "stopped", process_alive: false }
              : { phase: "running", process_alive: true }
          );
        }
        if (request.args[2] === "boot") {
          return Promise.resolve(check);
        }
        return Promise.reject(new Error("no other runtime call"));
      }) as Parameters<typeof startStoppedPoolForAuthoredRecovery>[0]["invoke"];
      const result = tryNativeAuthoredCommand({
        ...selected,
        options,
        serve: () => {
          throw new Error("A stop cannot invoke startup.");
        },
        unreservedSelected: () => Promise.resolve(false),
        nothingToRecover: () => Promise.resolve(false),
        stoppedPoolRun: (value) =>
          nativeAuthoredStoppedPoolRun({
            ...value,
            run: () => Promise.resolve(RUN),
            invoke,
          }),
        startPool: () => {
          calls.push("runtime up");
          return Promise.resolve();
        },
        startStoppedPool: (value) =>
          startStoppedPoolForAuthoredRecovery({
            ...value,
            run: () => Promise.resolve(RUN),
            invoke,
            notice: () => calls.push("notice"),
          }),
        endedBootRefusal: (value) =>
          nativeAuthoredEndedBootRefusal({
            ...value,
            run: () => Promise.resolve(RUN),
            invoke,
          }),
        stop: () => {
          calls.push("stop");
          return opts.stop();
        },
        recover: () => {
          calls.push("recover");
          return Promise.resolve({}) as ReturnType<
            typeof recoverNativeAuthoredProject
          >;
        },
      }).catch((error: unknown) => error);
      return { calls, result };
    };
    const named = (error: unknown) => {
      expect(error).toBeInstanceOf(HackCliError);
      expect(error).toHaveProperty("code", "E_LIFECYCLE_FAILED");
      expect((error as HackCliError).detail).toEqual({
        nativeCode: "native_graph_ended_boot_unsupported",
      });
      const message = String((error as HackCliError).message);
      expect(message).toContain(
        "recovery from an ended pool boot does not support"
      );
      expect(message).toContain("was asked to stop first");
      expect(message).toContain("nothing was removed");
    };
    const info = spyOn(logger, "info");
    try {
      // The live owner's cleanup refuses without an effect and the owner exits:
      // the stop is sent on the stopped pool, the refusal is named after it,
      // and no `runtime up` is sent.
      const alive = run({
        pool: "stopped",
        stop: () =>
          Promise.reject(
            new Error(
              "Native stop outcome is retained or unavailable; values omitted."
            )
          ),
      });
      named(await alive.result);
      expect(alive.calls).toEqual([
        "runtime status --json",
        "graph native boot",
        "stop",
      ]);
      // An owner confirmed gone after its stop gets the same refusal, and no
      // recovery or pool start.
      const exited = run({
        pool: "stopped",
        stop: () => Promise.reject(new NativeAuthoredStopOwnerExitedError()),
      });
      named(await exited.result);
      expect(exited.calls).toEqual([
        "runtime status --json",
        "graph native boot",
        "stop",
      ]);
      // With no owner left to ask, the same refusal, without the recovery.
      const gone = run({
        pool: "stopped",
        stop: () => Promise.reject(new NativeAuthoredStopUnavailableError()),
      });
      named(await gone.result);
      expect(gone.calls).toEqual([
        "runtime status --json",
        "graph native boot",
        "stop",
      ]);
      // On a running pool the stop is sent as before, and the failed stop
      // names the same refusal.
      const running = run({
        pool: "running",
        stop: () => Promise.reject(new Error("refused")),
      });
      named(await running.result);
      expect(running.calls).toEqual([
        "runtime status --json",
        "stop",
        "graph native boot",
      ]);
      expect(
        info.mock.calls.filter(
          ([input]) => input.message === nativeRecoveryRuntimeStartedNote()
        )
      ).toEqual([]);
    } finally {
      info.mockRestore();
    }
  }
);

macTest(
  "HACK-2715 review round 2 (Codex P2): plain down and down --recover after a provider crash recover the pool record first and settle the run in one command",
  async () => {
    const selected = await fixture();
    const RUN = "e".repeat(32);
    const {
      nativeAuthoredStoppedPoolRun,
      startStoppedPoolForAuthoredRecovery,
    } = await import("../src/backends/native-authored-stopped-pool.ts");
    const { NativeAuthoredStopOwnerExitedError } = await import(
      "../src/backends/native-authored-stop-errors.ts"
    );
    const run = (recover: boolean) => {
      const calls: string[] = [];
      // The provider died: its record still says running until `runtime recover`.
      let recovered = false;
      const invoke = ((request: { readonly args: readonly string[] }) => {
        calls.push(request.args.slice(0, 3).join(" "));
        if (request.args[1] === "status") {
          return Promise.resolve(
            recovered
              ? { phase: "recovered-unclean", process_alive: false }
              : { phase: "process-exited", process_alive: false }
          );
        }
        if (request.args[1] === "recover") {
          recovered = true;
          return Promise.resolve({ phase: "recovered-unclean" });
        }
        if (request.args[2] === "boot") {
          // Before the recovery the record names the receipt's boot as running.
          return Promise.resolve({
            version: 1,
            kind: "native-graph-boot",
            run: RUN,
            phase: "ready-observed",
            ended_boot: recovered,
            ended_boot_recoverable: recovered,
          });
        }
        return Promise.resolve({ phase: "running" });
      }) as Parameters<typeof nativeAuthoredStoppedPoolRun>[0]["invoke"];
      const seam = <T extends { readonly projectRoot: string }>(value: T) => ({
        ...value,
        run: () => Promise.resolve(RUN),
        invoke,
        notice: () => calls.push("notice"),
      });
      const result = tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation: "down" as const, recover },
        serve: () => {
          throw new Error("A stop cannot invoke startup.");
        },
        unreservedSelected: () => Promise.resolve(false),
        nothingToRecover: () => Promise.resolve(false),
        stoppedPoolRun: (value) => nativeAuthoredStoppedPoolRun(seam(value)),
        startStoppedPool: (value) =>
          startStoppedPoolForAuthoredRecovery(seam(value)),
        startPool: () => {
          calls.push("runtime up");
          return Promise.resolve();
        },
        stop: () => {
          calls.push("stop");
          return Promise.reject(new NativeAuthoredStopOwnerExitedError());
        },
        recover: () => {
          calls.push("recover-run");
          return Promise.resolve({}) as ReturnType<
            typeof recoverNativeAuthoredProject
          >;
        },
      }).catch((error: unknown) => error);
      return { calls, result };
    };
    const plain = run(false);
    expect(await plain.result).toBe(0);
    expect(plain.calls).toEqual([
      "runtime status --json",
      "runtime status --json",
      "runtime recover --json",
      "notice",
      "graph native boot",
      "stop",
      "runtime up",
      "recover-run",
    ]);
    const explicit = run(true);
    expect(await explicit.result).toBe(0);
    expect(explicit.calls).toEqual([
      "runtime status --json",
      "runtime status --json",
      "runtime recover --json",
      "notice",
      "graph native boot",
      "notice",
      "runtime up --json",
      "recover-run",
    ]);
  }
);

macTest(
  "HACK-1272: down --recover retires a pending unreserved start without the generation owner",
  async () => {
    const selected = await fixture();
    const options = {
      ...selected.options,
      operation: "down" as const,
      recover: true,
      instance: "alpha",
    };
    const scope = {
      projectRoot: selected.root,
      projectDir: join(selected.root, ".hack"),
      nativeHome: join(selected.root, "candidate"),
      branch: "alpha",
    };
    const retired: unknown[] = [];
    const outcome = (retire: () => Promise<{ readonly run: string }>) =>
      tryNativeAuthoredCommand({
        ...selected,
        options,
        serve: () => {
          throw new Error("Recovery cannot invoke startup.");
        },
        recover: () => {
          throw new Error("A pending start has no stored generation.");
        },
        unreservedSelected: (value) => {
          expect(value).toEqual(scope);
          return Promise.resolve(true);
        },
        retireUnreserved: (value) => {
          retired.push(value);
          return retire();
        },
      }).catch((error: unknown) => error);
    expect(await outcome(() => Promise.resolve({ run: "a".repeat(32) }))).toBe(
      0
    );
    expect(retired).toHaveLength(1);
    expect(retired[0]).toMatchObject({ scope, timeoutMs: 1500 });
    const refused = await outcome(() =>
      Promise.reject(new Error("Private retained detail."))
    );
    expect(refused).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    expect(String(refused)).not.toContain("Private retained detail");
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "HACK-1272: a canceled unreserved startup exits 130 like confirmed removal",
  async () => {
    const selected = await fixture();
    for (const [outcome, expected] of [
      ["unreserved", 130],
      ["retained", "E_STARTUP_INCOMPLETE"],
    ] as const) {
      const result = await tryNativeAuthoredCommand({
        ...selected,
        serve: () =>
          Promise.reject(
            new NativeAuthoredProjectStartError({
              outcome,
              canceled: true,
              stage: "runtime",
              nativeCode: "native_graph_canceled",
            })
          ),
      }).catch((error: unknown) => error);
      if (typeof expected === "number") {
        expect(result).toBe(expected);
      } else {
        expect(result).toHaveProperty("code", expected);
      }
    }
  }
);

macTest(
  "HACK-2219: a refused authored variable name reports E_CONFIG_INVALID with the name",
  async () => {
    const selected = await fixture();
    const result = await tryNativeAuthoredCommand({
      ...selected,
      serve: () =>
        Promise.reject(
          new NativeAuthoredProjectStartError({
            outcome: "not-started",
            canceled: false,
            stage: "selection",
            environmentName: NativeEnvironmentNameError.forHostCommand({
              invocation: "tunnel",
              variable: "FOO%%",
            }),
          })
        ),
    }).catch((error: unknown) => error);
    expect(result).toHaveProperty("code", "E_CONFIG_INVALID");
    expect(String(result)).toContain('environment variable "FOO%%"');
  }
);

macTest(
  "recovery refuses env/profile/effect overrides before runtime pin or stored owner selection",
  async () => {
    for (const extra of [
      { overlay: null },
      { overlay: "qa" },
      { profiles: [] },
      { profiles: ["dev"] },
      { services: [] },
      { detach: true },
      { unsupportedOptions: true },
    ]) {
      const selected = await fixture();
      let calls = 0;
      const result = await tryNativeAuthoredCommand({
        ...selected,
        options: {
          ...selected.options,
          operation: "down",
          recover: true,
          ...extra,
        },
        env: { HACK_RUNTIME_BACKEND: "native" },
        recover: () => {
          calls++;
          throw new Error("Owner must not run.");
        },
      }).catch((error: unknown) => error);
      expect(result).toHaveProperty("code", "E_NATIVE_PROJECT_UNSUPPORTED");
      expect(calls).toBe(0);
      expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
    }
  }
);

macTest.each([
  { signal: "SIGINT", code: 130 },
  { signal: "SIGTERM", code: 143 },
  { signal: "SIGHUP", code: 129 },
] as const)(
  "recovery $signal cancellation preserves exit $code and restores command signal listeners",
  async ({ signal, code }) =>
    withOwnedProcessListeners(signal, async () => {
      const selected = await fixture();
      const before = [
        process.listenerCount("SIGINT"),
        process.listenerCount("SIGTERM"),
        process.listenerCount("SIGHUP"),
      ];
      const entered = Promise.withResolvers<void>();
      let aborted = false;
      const pending = tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation: "down", recover: true },
        nothingToRecover: () => Promise.resolve(false),
        recover: (value) =>
          new Promise((_, reject) => {
            value.signal?.addEventListener(
              "abort",
              () => {
                aborted = true;
                reject(new Error("Retained selected recovery."));
              },
              { once: true }
            );
            entered.resolve();
          }),
      }).catch((error: unknown) => error);
      await entered.promise;
      process.emit(signal);
      expect(await pending).toBe(code);
      expect(aborted).toBe(true);
      expect([
        process.listenerCount("SIGINT"),
        process.listenerCount("SIGTERM"),
        process.listenerCount("SIGHUP"),
      ]).toEqual(before);
    })
);

// HACK-2775: closing the terminal of a foreground `hack up` sends SIGHUP to its
// group. It killed the frontend and left the graph owner running. Like Compose
// `hack up`, it now asks for the same retaining stop as Ctrl-C, waits for the
// owner's confirmed result and exits 129.
macTest(
  "HACK-2775: a closed terminal (SIGHUP) stops a foreground up like Ctrl-C and exits 129",
  async () =>
    withOwnedProcessListeners("SIGHUP", async () => {
      const selected = await fixture();
      const before = process.listenerCount("SIGHUP");
      const entered = Promise.withResolvers<void>();
      let reason: unknown;
      const result = tryNativeAuthoredCommand({
        ...selected,
        serve: (startup) =>
          new Promise((_, reject) => {
            startup.signal?.addEventListener(
              "abort",
              () => {
                reason = startup.signal?.reason;
                reject(
                  new NativeAuthoredProjectStartError({
                    outcome: "removed",
                    canceled: true,
                  })
                );
              },
              { once: true }
            );
            entered.resolve();
          }),
      }).catch((error: unknown) => error);
      await entered.promise;
      expect(process.listenerCount("SIGHUP")).toBe(before + 1);
      process.emit("SIGHUP");
      expect(await result).toBe(129);
      // The first SIGHUP is the graceful stop, never the forced one.
      expect(reason).toBe(129);
      expect(process.listenerCount("SIGHUP")).toBe(before);
    })
);

macTest(
  "HACK-2775: an owner still stopping after its frontend was lost is named with the command that then works",
  async () => {
    const selected = await fixture();
    const { NativeAuthoredStopOwnerStillStoppingError } = await import(
      "../src/backends/native-authored-stop-errors.ts"
    );
    const { NATIVE_AUTHORED_LOST_FRONTEND_OWNER_WAIT } = await import(
      "../src/lib/native-authored-command.ts"
    );
    const { logger } = await import("../src/ui/logger.ts");
    const info = spyOn(logger, "info");
    try {
      for (const recover of [false, true]) {
        const order: string[] = [];
        const failed = await tryNativeAuthoredCommand({
          ...selected,
          options: {
            ...selected.options,
            operation: "down",
            ...(recover ? { recover: true } : {}),
          },
          serve: () => {
            throw new Error("A stop cannot invoke startup.");
          },
          unreservedSelected: () => Promise.resolve(false),
          nothingToRecover: () => Promise.resolve(false),
          stoppedPoolRun: () => Promise.resolve("none"),
          startStoppedPool: () => Promise.resolve(false),
          // The frontend's endpoint no longer answers: it was killed.
          stop: () => {
            order.push("stop");
            return Promise.reject(new NativeAuthoredStopUnavailableError());
          },
          recover: (value) => {
            order.push("recover");
            value.onOwnerStopping?.();
            return Promise.reject(
              new NativeAuthoredStopOwnerStillStoppingError()
            );
          },
        }).catch((error: unknown) => error);
        expect(order).toEqual(recover ? ["recover"] : ["stop", "recover"]);
        expect(failed).toBeInstanceOf(HackCliError);
        expect(failed).toHaveProperty("code", "E_LIFECYCLE_FAILED");
        const message = String((failed as HackCliError).message);
        // HACK-2780: `down --recover` never takes over a live owner, so it
        // names plain `hack down`, which does (an owner that never stops by
        // itself included); plain `down` was itself the takeover.
        if (recover) {
          expect(message).toContain("its graph owner still runs");
          expect(message).toMatch(
            /Run hack down, which stops it with data retained\.$/
          );
        } else {
          expect(message).toContain("still stopping the project");
          expect(message).toMatch(/run hack down again\.$/);
        }
      }
      expect(
        info.mock.calls.filter(
          ([input]) =>
            input.message === NATIVE_AUTHORED_LOST_FRONTEND_OWNER_WAIT
        ).length
      ).toBe(2);
    } finally {
      info.mockRestore();
    }
  }
);
macTest(
  "foreground dispatch captures exact selection and delegates to the lifetime owner",
  async () => {
    const selected = await fixture();
    const options = {
      ...selected.options,
      instance: "feature/$exact",
      profiles: ["b", "a"],
      overlay: "dev",
      imageTagMode: "offline" as const,
    };
    const original = { ...selected.env };
    const observed: Startup[] = [];
    const result = tryNativeAuthoredCommand({
      ...selected,
      options,
      serve: (startup) => {
        observed.push(startup);
        return Promise.resolve(19);
      },
    });
    selected.selected.projectRoot = join(selected.root, "replacement");
    selected.env.HACK_NATIVE_BINARY = "/replacement";
    selected.env.HACK_NATIVE_HOME = "/replacement";
    selected.env.HACK_COMPOSE_STARTUP_TIMEOUT_MS = "99999";
    options.instance = "replacement";
    options.profiles.push("replacement");
    options.overlay = "replacement";
    expect(await result).toBe(19);
    expect(observed).toHaveLength(1);
    const startup = observed[0];
    if (!startup) {
      throw new Error("fixture requires the delegated startup");
    }
    expect(startup.runtime).toEqual({
      binary: original.HACK_NATIVE_BINARY,
      home: original.HACK_NATIVE_HOME,
    });
    expect(startup.scope).toEqual({
      projectRoot: selected.root,
      projectDir: join(selected.root, ".hack"),
      nativeHome: original.HACK_NATIVE_HOME,
      branch: "feature/$exact",
    });
    expect(startup.profiles).toEqual(["b", "a"]);
    expect(startup.overlay).toBe("dev");
    // HACK-3008: `up --offline` reaches the step that resolves images.
    expect(startup.images?.tagMode).toBe("offline");
    expect(startup.startupTimeoutMs).toBe(1500);
    expect(startup.run).toMatch(/^[a-f0-9]{32}$/);
    expect(startup.signal?.aborted).toBe(false);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "native.startTimeoutSeconds is the start budget unless HACK_COMPOSE_STARTUP_TIMEOUT_MS is set, and over 300 s refuses before the owner",
  async () => {
    const budget = async (
      seconds: number,
      env: Readonly<Record<string, string | undefined>>
    ) => {
      const selected = await fixture();
      await writeFile(
        join(selected.root, ".hack/hack.project.json"),
        JSON.stringify({
          schema_version: 1,
          name: "fixture",
          native: { startTimeoutSeconds: seconds },
          services: { web: { image: `sha256:${"a".repeat(64)}` } },
        })
      );
      let observed: number | undefined;
      await tryNativeAuthoredCommand({
        ...selected,
        env: { ...selected.env, ...env },
        serve: (startup) => {
          observed = startup.startupTimeoutMs;
          return Promise.resolve(0);
        },
      });
      return observed;
    };
    expect(
      await budget(120, { HACK_COMPOSE_STARTUP_TIMEOUT_MS: undefined })
    ).toBe(120_000);
    expect(await budget(450, { HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500" })).toBe(
      1500
    );
    await expect(
      budget(450, { HACK_COMPOSE_STARTUP_TIMEOUT_MS: undefined })
    ).rejects.toThrow("supports at most 300 seconds");
  }
);

macTest("unscoped command does not infer a Git branch", async () => {
  const selected = await fixture();
  expect(
    await tryNativeAuthoredCommand({
      ...selected,
      serve: (startup) => {
        expect(startup.scope.branch).toBeNull();
        expect(startup.profiles).toBeUndefined();
        expect(startup.overlay).toBeUndefined();
        return Promise.resolve(0);
      },
    })
  ).toBe(0);
});

macTest(
  "invalid explicit pins and over-budget startup refuse before the owner",
  async () => {
    const selected = await fixture();
    for (const env of [
      { ...selected.env, HACK_NATIVE_BINARY: "relative" },
      { ...selected.env, HACK_NATIVE_HOME: "relative" },
      { ...selected.env, HACK_COMPOSE_STARTUP_TIMEOUT_MS: "300001" },
    ]) {
      let calls = 0;
      await expect(
        tryNativeAuthoredCommand({
          ...selected,
          env,
          serve: () => {
            calls++;
            return Promise.resolve(0);
          },
        })
      ).rejects.toThrow();
      expect(calls).toBe(0);
    }
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "signals await the exact owner result and remove command listeners",
  async () => {
    const selected = await fixture();
    for (const outcome of [
      "not-started",
      "removed",
      "unreserved",
      "retained",
    ] as const) {
      const before = [
        process.listenerCount("SIGINT"),
        process.listenerCount("SIGTERM"),
      ];
      const entered = Promise.withResolvers<void>();
      const result = tryNativeAuthoredCommand({
        ...selected,
        serve: (startup) =>
          new Promise((_, reject) => {
            startup.signal?.addEventListener(
              "abort",
              () =>
                reject(
                  new NativeAuthoredProjectStartError({
                    outcome,
                    canceled: true,
                  })
                ),
              { once: true }
            );
            entered.resolve();
          }),
      }).catch((error: unknown) => error);
      await entered.promise;
      process.emit("SIGINT");
      const value = await result;
      if (outcome !== "retained") {
        // A cancellation that retained nothing, including one in preflight
        // (`not-started`), is a cancel rather than a startup failure.
        expect(value).toBe(130);
      } else {
        expect(value).toBeInstanceOf(HackCliError);
        expect(value).toHaveProperty("code", "E_STARTUP_INCOMPLETE");
        expect(value).toHaveProperty("detail.outcome", "retained");
      }
      expect([
        process.listenerCount("SIGINT"),
        process.listenerCount("SIGTERM"),
      ]).toEqual(before);
    }
  }
);

macTest(
  "command retains only closed startup stage and compiler code",
  async () => {
    const selected = await fixture();
    const value = await tryNativeAuthoredCommand({
      ...selected,
      serve: () =>
        Promise.reject(
          new NativeAuthoredProjectStartError({
            outcome: "not-started",
            canceled: false,
            stage: "inputs",
            compilerCode: "E_COMPILER_RESPONSE",
          })
        ),
    }).catch((error: unknown) => error);
    expect(value).toBeInstanceOf(HackCliError);
    expect(value).toHaveProperty("code", "E_STARTUP_INCOMPLETE");
    expect(value).toHaveProperty("detail.stage", "inputs");
    expect(value).toHaveProperty("detail.compilerCode", "E_COMPILER_RESPONSE");
    expect(value).toHaveProperty("detail.outcome", "not-started");
  }
);

macTest(
  "command reports fixed owner outcomes and omits arbitrary failure details",
  async () => {
    const selected = await fixture();
    const privateDetail = "synthetic-private-command-detail";
    for (const error of [
      new Error(privateDetail),
      new NativeAuthoredProjectStartError({
        outcome: "not-started",
        canceled: false,
        nativeCode: "native_graph_subset",
      }),
    ]) {
      const value = await tryNativeAuthoredCommand({
        ...selected,
        serve: () => Promise.reject(error),
      }).catch((caught: unknown) => caught);
      expect(value).toBeInstanceOf(HackCliError);
      expect(String(value)).not.toContain(privateDetail);
      expect(JSON.stringify(value)).not.toContain(privateDetail);
      expect(value).toHaveProperty(
        "code",
        error instanceof NativeAuthoredProjectStartError
          ? "E_NATIVE_PROJECT_UNSUPPORTED"
          : "E_CONFIG_INVALID"
      );
    }
  }
);

macTest.each([
  {
    setting: "routes" as const,
    reason:
      "its branch instance comes from this linked worktree, not from hack up --branch, and only an instance named with --branch is served with a route yet",
  },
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
])(
  "HACK-2963: up and restart report the cause of a subset refusal in the error detail: $reason",
  async (refusal) => {
    const selected = await fixture();
    for (const operation of ["up", "restart"] as const) {
      const value = await tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation },
        stop: () => Promise.resolve(),
        serve: () =>
          Promise.reject(
            new NativeAuthoredProjectStartError({
              outcome: "not-started",
              canceled: false,
              stage: "native-plan",
              nativeCode: "native_graph_subset",
              subsetRefusals: [refusal],
            })
          ),
      }).catch((error: unknown) => error);
      expect(value).toBeInstanceOf(HackCliError);
      expect(value).toHaveProperty("code", "E_NATIVE_PROJECT_UNSUPPORTED");
      expect(value).toHaveProperty("detail.nativeCode", "native_graph_subset");
      expect(value).toHaveProperty("detail.unsupported", [refusal.setting]);
      expect(value).toHaveProperty("detail.reasons", [refusal.reason]);
      expect(String(value)).toContain(refusal.reason);
    }
  }
);

macTest.each([
  {
    outcome: "not-started" as const,
    stage: "reservation" as const,
    nativeCode: "runtime_not_running",
    // HACK-3007: a start boots a runtime that is not running, so this is one
    // that stopped under the start; the next command is the same one.
    text: "Native runtime is not running; nothing was started. Run this command again: it starts the native runtime.",
  },
  {
    outcome: "retained" as const,
    stage: "reservation" as const,
    nativeCode: "runtime_not_running",
    text: "so `hack ps` reports it as pending",
  },
  {
    // Authored foreground control wraps a runtime that stopped during serve.
    outcome: "retained" as const,
    stage: "runtime" as const,
    nativeCode: "native_graph_foreground",
    nativeCauseCode: "runtime_not_running",
    text: "so `hack ps` reports it as pending",
  },
  {
    // HACK-1272: the consumer refused before reserving a journal, so startup
    // retired its intent; the stopped runtime is still the reported cause.
    outcome: "unreserved" as const,
    stage: "runtime" as const,
    nativeCode: "runtime_not_running",
    text: "its startup intent was retired, so `hack ps` reports not_started",
  },
])(
  "a start refused by a stopped runtime ($outcome, $nativeCode) reports the runtime, not incomplete startup",
  async ({ outcome, stage, nativeCode, nativeCauseCode, text }) => {
    const selected = await fixture();
    const value = await tryNativeAuthoredCommand({
      ...selected,
      serve: () =>
        Promise.reject(
          new NativeAuthoredProjectStartError({
            outcome,
            canceled: false,
            nativeCode,
            nativeCauseCode,
            stage,
          })
        ),
    }).catch((caught: unknown) => caught);
    expect(value).toBeInstanceOf(HackCliError);
    expect(value).toHaveProperty("code", "E_DOCKER_UNAVAILABLE");
    expect(value).toHaveProperty("message", expect.stringContaining(text));
    expect(value).toHaveProperty("detail", {
      outcome,
      canceled: false,
      stage,
      nativeCode: "runtime_not_running",
    });
  }
);

/** A start whose native VM could not be started, as the start module reports it. */
function poolStartFailure(
  refusal: NativeRuntimeRequestError,
  opts: { readonly canceled?: boolean } = {}
): NativeAuthoredProjectStartError {
  return new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: opts.canceled ?? false,
    stage: "runtime-start",
    nativeCode: refusal.nativeCode,
    nativeCauseCode: refusal.nativeCauseCode,
    runtimeStart: nativeAuthoredPoolStartReport(refusal),
    admission: refusal.nativeAdmission,
  });
}

const GIB = 1024 ** 3;
/** A first start refused for free disk, as the runtime's diagnostic reads. */
const diskAdmission = {
  reasons: [
    {
      kind: "disk",
      freeBytes: 56.5 * GIB,
      requiredBytes: 58 * GIB,
      basis: "new-pool-storage-overlay-host-reserve",
      existingPoolRequiredBytes: 16 * GIB,
    },
  ],
} as const;
const diskAdmissionSentence =
  "Native start refused (admission_rejected): the native VM was not started. Free disk is 56.5 GiB; the first native start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk space, then run the command again.";

function admissionRefused(): NativeRuntimeRequestError {
  return new NativeRuntimeRequestError({
    message: "Native runtime request failed (admission_rejected).",
    nativeCode: "admission_rejected",
    nativeAdmission: diskAdmission,
  });
}

test("HACK-3001: a native-format start the runtime refused for free disk prints the refusal with both numbers", () => {
  const error = poolStartFailure(admissionRefused());
  expect(error.admission).toEqual(diskAdmission);
  const cli = nativeAuthoredStartRefusal(error);
  expect(cli.code).toBe("E_STARTUP_INCOMPLETE");
  expect(cli.message).toBe(diskAdmissionSentence);
  expect(cli.message).not.toContain("Native runtime is not running");
  expect(cli.detail).toEqual({
    outcome: "not-started",
    canceled: false,
    stage: "runtime-start",
    nativeCode: "admission_rejected",
    admission: diskAdmission,
  });

  // Only a checked refusal is kept, and only beside the runtime-start report.
  const unchecked = new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: false,
    stage: "runtime-start",
    nativeCode: "admission_rejected",
    runtimeStart: diskAdmissionSentence,
    admission: { reasons: [{ kind: "disk", freeBytes: "56" }] },
  });
  expect(unchecked.admission).toBeUndefined();
  const elsewhere = new NativeAuthoredProjectStartError({
    outcome: "not-started",
    canceled: false,
    stage: "reservation",
    nativeCode: "admission_rejected",
    admission: diskAdmission,
  });
  expect(elsewhere.admission).toBeUndefined();
});

test("HACK-3007: a native VM that could not be started is reported with the runtime's code and the next command", () => {
  const refusal = new NativeRuntimeRequestError({
    message: "Native runtime request failed (recovery_required).",
    nativeCode: "recovery_required",
  });
  const error = poolStartFailure(refusal);
  expect(error.runtimeStart).toBe(nativeAuthoredPoolStartReport(refusal));
  expect(error.message).toBe(
    "Native authored startup failed (recovery_required); stage runtime-start; the native runtime could not be started, so no native consumer was started. Values omitted."
  );
  const cli = nativeAuthoredStartRefusal(error);
  expect(cli.code).toBe("E_STARTUP_INCOMPLETE");
  expect(cli.message).toStartWith(
    "The native runtime could not be started (recovery_required), so this project was not started."
  );
  expect(cli.message).toEndWith(
    "doctor for the native runtime's state, then run this command again."
  );
  expect(cli.message).not.toContain("Native runtime is not running");
  expect(cli.detail).toEqual({
    outcome: "not-started",
    canceled: false,
    stage: "runtime-start",
    nativeCode: "recovery_required",
  });
});

test("HACK-3007: the report is kept only for a start that started nothing at the runtime-start stage", () => {
  const report =
    "The native runtime could not be started, so this project was not started.";
  for (const [stage, outcome] of [
    ["reservation", "not-started"],
    ["runtime-start", "retained"],
    ["runtime", "removed"],
  ] as const) {
    const error = new NativeAuthoredProjectStartError({
      outcome,
      canceled: false,
      stage,
      runtimeStart: report,
    });
    expect(error.runtimeStart).toBeUndefined();
    expect(error.message).not.toContain("could not be started");
  }
});

test("HACK-3007: a start canceled while the native VM was starting says the runtime may be running", () => {
  const note = nativeAuthoredCanceledRuntimeStartNote();
  expect(note).toStartWith(
    "Native project start was canceled while the native runtime was starting; no project service was started and no startup intent was reserved. The native runtime may be running: run "
  );
  expect(note).toEndWith("doctor for its state.");
});

/** A start that ended while resolving its image references, as the start module reports it. */
function imageFailure(
  images: unknown,
  opts: {
    readonly outcome?: NativeAuthoredProjectStartError["outcome"];
    readonly stage?: NativeAuthoredProjectStartError["stage"];
  } = {}
): NativeAuthoredProjectStartError {
  return new NativeAuthoredProjectStartError({
    outcome: opts.outcome ?? "not-started",
    canceled: false,
    stage: opts.stage ?? "images",
    nativeCode:
      images instanceof NativeAuthoredImageError
        ? images.refusals[0]?.code
        : undefined,
    images,
  });
}

test("HACK-3008: an image that could not be pulled is reported by service, reference and cause", () => {
  const refusals = [
    {
      workloads: ["api", "web"],
      reference: "busybox:9.99",
      code: "registry_image_not_found",
      reason: "was not found in its registry; check the name and the tag",
    },
  ];
  const error = imageFailure(new NativeAuthoredImageError(refusals, false));
  const cli = nativeAuthoredStartRefusal(error);
  expect(cli.code).toBe("E_STARTUP_INCOMPLETE");
  expect(cli.message).toBe(
    "Services api, web: image busybox:9.99 was not found in its registry; check the name and the tag (registry_image_not_found).\nNo service of this project was started and nothing is retained."
  );
  expect(cli.message).not.toContain("native_graph_admission");
  expect(cli.message).not.toContain("Values omitted");
  expect(cli.detail).toEqual({
    outcome: "not-started",
    canceled: false,
    stage: "images",
    nativeCode: "registry_image_not_found",
    images: refusals,
  });
});

test("HACK-3008: a refused reference form is an unsupported project, named the same way", () => {
  const refusals = [
    {
      workloads: ["web"],
      reference: "Bad/Name:1",
      code: "native_image_reference",
      reason:
        "is not an image reference the native engine can pull; use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID> (a local registry needs HACK_NATIVE_LOCAL_REGISTRIES)",
    },
    {
      workloads: ["db"],
      code: "native_image_reference",
      reason:
        "is not an image reference the native engine accepts; use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID>",
    },
  ];
  const error = imageFailure(new NativeAuthoredImageError(refusals, true));
  const cli = nativeAuthoredStartRefusal(error);
  expect(cli.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
  expect(cli.message).toBe(
    `Service web: image Bad/Name:1 ${refusals[0]?.reason} (native_image_reference).\nService db: its image ${refusals[1]?.reason} (native_image_reference).\nNothing was started. Correct the project's configuration; hack config validate checks it before hack up.`
  );
  expect(cli.detail).toEqual({
    outcome: "not-started",
    canceled: false,
    stage: "images",
    nativeCode: "native_image_reference",
    images: refusals,
  });
});

test("HACK-3008: a pull_policy is refused by service with its own code before anything starts", () => {
  const refusals = [
    {
      workloads: ["api", "web"],
      code: "native_image_pull_policy",
      reason:
        "has a pull_policy, which the native engine does not apply; remove the field (a missing image is pulled, a present one is used as it is)",
    },
  ];
  const error = imageFailure(new NativeAuthoredImageError(refusals, true));
  const cli = nativeAuthoredStartRefusal(error);
  expect(cli.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
  expect(cli.message).toBe(
    `Services api, web: the image of each ${refusals[0]?.reason} (native_image_pull_policy).\nNothing was started. Correct the project's configuration; hack config validate checks it before hack up.`
  );
  expect(cli.message).not.toContain("native_graph_subset");
  expect(cli.detail).toMatchObject({
    stage: "images",
    nativeCode: "native_image_pull_policy",
    images: refusals,
  });
});

test("HACK-3008: the image report is kept only for a genuine image refusal of a start that started nothing", () => {
  const refusal = new NativeAuthoredImageError(
    [
      {
        workloads: ["web"],
        reference: "busybox:1",
        code: "x",
        reason: "is refused",
      },
    ],
    true
  );
  for (const error of [
    imageFailure(refusal, { outcome: "retained" }),
    imageFailure(refusal, { outcome: "removed", stage: "runtime" }),
    imageFailure(new Error("Service web: image busybox:1 is refused (x).")),
    imageFailure({ refusals: refusal.refusals, unsupported: true }),
  ]) {
    expect(error.imageReport).toBeUndefined();
    expect(error.imageRefusals).toBeUndefined();
    expect(error.imageUnsupported).toBeUndefined();
    expect(nativeAuthoredStartRefusal(error).detail).not.toHaveProperty(
      "images"
    );
    expect(nativeAuthoredStartRefusal(error).message).not.toContain("busybox");
  }
});

test("HACK-3008: a start canceled while resolving images says what stays", () => {
  expect(NATIVE_AUTHORED_CANCELED_IMAGES_NOTE).toStartWith(
    "Native project start was canceled while its images were being resolved; no project service was started and no startup intent was reserved."
  );
});

onDarwinTest(
  "HACK-3007: up and restart report a native VM that could not be started, and never as a runtime that is not running",
  async () => {
    const selected = await fixture();
    for (const nativeCode of ["recovery_required", "runtime_not_running"]) {
      for (const operation of ["up", "restart"] as const) {
        const value = await tryNativeAuthoredCommand({
          ...selected,
          options: { ...selected.options, operation },
          stop: () => Promise.resolve(),
          serve: () =>
            Promise.reject(
              poolStartFailure(
                new NativeRuntimeRequestError({
                  message: `Native runtime request failed (${nativeCode}).`,
                  nativeCode,
                })
              )
            ),
        }).catch((error: unknown) => error);
        expect(value).toBeInstanceOf(HackCliError);
        expect(value).toHaveProperty("code", "E_STARTUP_INCOMPLETE");
        expect(value).toHaveProperty(
          "message",
          expect.stringContaining(
            `The native runtime could not be started (${nativeCode}), so this project was not started.`
          )
        );
        expect(value).toHaveProperty("detail.stage", "runtime-start");
        expect(value).toHaveProperty("startBlocker", undefined);
      }
    }
  }
);

onDarwinTest(
  "HACK-3001: up and restart of a native-format project print the admission refusal, not a runtime that is not running",
  async () => {
    const selected = await fixture();
    for (const operation of ["up", "restart"] as const) {
      const value = await tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation },
        stop: () => Promise.resolve(),
        serve: () => Promise.reject(poolStartFailure(admissionRefused())),
      }).catch((error: unknown) => error);
      expect(value).toBeInstanceOf(HackCliError);
      expect(value).toHaveProperty("code", "E_STARTUP_INCOMPLETE");
      expect(value).toHaveProperty("message", diskAdmissionSentence);
      expect(value).toHaveProperty("detail.admission", diskAdmission);
      expect(value).toHaveProperty("detail.nativeCode", "admission_rejected");
      expect(value).toHaveProperty("startBlocker", undefined);
    }
  }
);

onDarwinTest(
  "HACK-3007: a start canceled while the native VM was starting exits 130",
  async () => {
    const selected = await fixture();
    expect(
      await tryNativeAuthoredCommand({
        ...selected,
        serve: () =>
          Promise.reject(
            poolStartFailure(
              new NativeRuntimeRequestError({ message: "canceled" }),
              { canceled: true }
            )
          ),
      })
    ).toBe(130);
  }
);

/** Gives the fixture project a name, so its machine settings can be looked up. */
async function named(root: string, name: string): Promise<void> {
  await writeFile(
    join(root, ".hack/hack.config.json"),
    JSON.stringify({
      schema_version: 1,
      name,
      services: { web: { image: `sha256:${"a".repeat(64)}` } },
    })
  );
}

onDarwinTest(
  "HACK-3007: a start hands over the machine's choices for a native VM it creates",
  async () => {
    const selected = await fixture();
    await named(selected.root, "pool-fixture");
    const seen: Startup["pool"][] = [];
    // A home of its own, with no machine record: never the contributor's.
    const home = join(selected.root, "home");
    const run = (env: Record<string, string>) =>
      tryNativeAuthoredCommand({
        ...selected,
        env: { ...selected.env, HOME: home, ...env },
        serve: (startup) => {
          seen.push(startup.pool);
          return Promise.resolve(0);
        },
      });
    expect(await run({})).toBe(0);
    expect(seen[0]?.settings).toEqual({
      sharedSource: false,
      allowedHosts: [],
    });
    expect(seen[0]?.starting).toBeFunction();
    expect(seen[0]?.started).toBeFunction();
    expect(seen[0]?.notice).toBeFunction();
    expect(seen[0]?.onLeaseWait).toBeFunction();
    expect(
      await run({
        HACK_NATIVE_SHARED_SOURCE: "1",
        HACK_NATIVE_ALLOW_HOSTS: "a.example.test,b.example.test",
      })
    ).toBe(0);
    expect(seen[1]?.settings).toEqual({
      sharedSource: true,
      allowedHosts: ["a.example.test", "b.example.test"],
    });
    // A value that cannot be used refuses before the start, as for a
    // Compose-format project.
    let calls = 0;
    const refused = await tryNativeAuthoredCommand({
      ...selected,
      env: {
        ...selected.env,
        HOME: home,
        HACK_NATIVE_ALLOW_HOSTS: "not a host",
      },
      serve: () => {
        calls++;
        return Promise.resolve(0);
      },
    }).catch((error: unknown) => error);
    expect(refused).toBeInstanceOf(Error);
    expect(calls).toBe(0);
  }
);

onDarwinTest(
  "HACK-3007 review: machine settings under a custom XDG_CONFIG_HOME reach the VM a start creates",
  async () => {
    const selected = await fixture();
    await named(selected.root, "xdg-fixture");
    // The machine record lives outside $HOME/.config and outside the project.
    const base = await realpath(
      await mkdtemp(join(tmpdir(), "native-authored-command-xdg-"))
    );
    roots.push(base);
    const home = join(base, "home");
    const config = join(base, "config");
    const directory = join(config, "hack", "native", "xdg-fixture");
    await mkdir(home, { mode: 0o700 });
    await mkdir(directory, { recursive: true, mode: 0o700 });
    await chmod(directory, 0o700);
    const file = join(directory, "settings.json");
    await writeFile(
      file,
      JSON.stringify({
        version: 1,
        projectRoots: [selected.root],
        allowHosts: ["registry.example.com", "mirror.example.org"],
      }),
      { mode: 0o600 }
    );
    await chmod(file, 0o600);
    const env = { ...selected.env, HOME: home, XDG_CONFIG_HOME: config };
    let pool: Startup["pool"];
    expect(
      await tryNativeAuthoredCommand({
        ...selected,
        env,
        serve: (startup) => {
          pool = startup.pool;
          return Promise.resolve(0);
        },
      })
    ).toBe(0);
    const settings = pool?.settings;
    const restarts: Startup[] = [];
    expect(
      await tryNativeAuthoredCommand({
        ...selected,
        env,
        options: { cwd: selected.root, operation: "restart" },
        serve: (startup) => {
          restarts.push(startup);
          return Promise.resolve(0);
        },
      })
    ).toBe(0);
    expect(restarts).toHaveLength(1);
    const restart = restarts[0];
    expect(restart?.pool?.settings).toEqual(settings);
    expect(restart?.pool?.starting).toBeFunction();
    expect(restart?.pool?.started).toBeFunction();
    expect(restart?.pool?.onLeaseWait).toBeFunction();
    expect(restart?.images?.env?.XDG_CONFIG_HOME).toBe(config);
    expect(restart?.images?.starting).toBeFunction();
    expect(restart?.images?.resolved).toBeFunction();
    expect(restart?.images?.onWait).toBeFunction();
    // Approved hosts are kept sorted, as for a Compose-format start.
    expect(settings).toEqual({
      sharedSource: false,
      allowedHosts: ["mirror.example.org", "registry.example.com"],
    });
    if (settings === undefined) {
      throw new Error("the start handed over no machine settings");
    }
    // The VM is created with the approved hosts only, never open access.
    const args = nativeAuthoredPoolCreateArgs({
      projectRoot: selected.root,
      needs: { source: false, route: false },
      settings,
    });
    expect(args).toEqual([
      "runtime",
      "up",
      "--profile",
      "development",
      "--minimum-bridge-sockets",
      "16",
      "--minimum-dependency-sockets",
      "8",
      "--allow-host",
      "mirror.example.org",
      "--allow-host",
      "registry.example.com",
      "--json",
    ]);
    expect(args).not.toContain("--internet");
    // A Compose-format start of the same project resolves the same choices
    // from the same record.
    const host = await resolveNativeHostSettings({
      env,
      projectName: "xdg-fixture",
      projectRoot: selected.root,
    });
    expect(host.machineFile).toBe(file);
    expect(settings).toEqual({
      sharedSource: host.sharedSource,
      allowedHosts: host.allowedHosts,
    });
  }
);

onDarwinTest(
  "HACK-3007 review: a start that cannot read the project's name hands over no settings for a new VM",
  async () => {
    // No project document: the name the machine record is kept under is
    // unknown, so the start must not create a VM from the environment alone.
    const selected = await fixture();
    let pool: Startup["pool"];
    expect(
      await tryNativeAuthoredCommand({
        ...selected,
        env: {
          ...selected.env,
          HACK_NATIVE_ALLOW_HOSTS: "registry.example.com",
        },
        serve: (startup) => {
          pool = startup.pool;
          return Promise.resolve(0);
        },
      })
    ).toBe(0);
    expect(pool).toBeDefined();
    expect(pool?.settings).toBeUndefined();
  }
);

test("HACK-3007 review: every variable the machine settings lookup reads reaches a native-format command", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-command-env-"))
  );
  roots.push(root);
  const read = new Set<string>();
  const env = new Proxy<Record<string, string | undefined>>(
    { HOME: join(root, "home") },
    {
      get: (target, key) => {
        if (typeof key === "string") {
          read.add(key);
          return target[key];
        }
        return;
      },
      has: (target, key) => {
        if (typeof key === "string") {
          read.add(key);
        }
        return key in target;
      },
    }
  );
  const lookup = { env, projectName: "env-fixture", projectRoot: root };
  await resolveNativePoolStartSettings(lookup);
  await resolveNativeHttpsSelection(lookup);
  expect(read.has("XDG_CONFIG_HOME")).toBe(true);
  const forwarded = new Set<string>(NATIVE_AUTHORED_COMMAND_ENV_KEYS);
  expect([...read].filter((key) => !forwarded.has(key))).toEqual([]);
  // The command keeps each of them from the environment it is given.
  const given = Object.fromEntries(
    NATIVE_AUTHORED_COMMAND_ENV_KEYS.map((key) => [key, `value of ${key}`])
  );
  const kept: Readonly<Record<string, string | undefined>> =
    nativeAuthoredCommandEnvironment({
      ...given,
      HACK_RUNTIME_BACKEND: "native",
      UNRELATED: "dropped",
    });
  expect(kept).toEqual({ ...given, HACK_RUNTIME_BACKEND: "native" });
});

// HACK-2972 (seen on a real VM): the shared HTTPS owner was killed under a
// ready foreground run. `hack up` stopped the run, then reported a failed
// startup as a coded error, which `HACK_DEBUG=1` repeats with its stack.
test("HACK-2972: a ready run stopped for a lost HTTPS owner prints one line and throws no coded error", () => {
  const written: string[] = [];
  const write = (line: string) => written.push(line);
  expect(
    nativeAuthoredHttpsOwnerEndedExit(
      new NativeAuthoredHttpsOwnerEndedError(),
      write
    )
  ).toBe(1);
  expect(written).toEqual([`${NATIVE_AUTHORED_HTTPS_OWNER_ENDED}\n`]);
  const text = written.join("");
  expect(text.trimEnd()).not.toContain("\n");
  // No error code, no error class name and no stack frame.
  expect(text).not.toMatch(/E_[A-Z_]+|HackCliError|startup failed|^\s+at /m);
  // Every other start failure is left to its coded report.
  for (const other of [
    new NativeAuthoredProjectStartError({
      outcome: "removed",
      canceled: false,
      stage: "runtime",
    }),
    new Error(NATIVE_AUTHORED_HTTPS_OWNER_ENDED),
  ]) {
    expect(nativeAuthoredHttpsOwnerEndedExit(other, write)).toBeUndefined();
  }
  expect(written).toHaveLength(1);
});

macTest(
  "HACK-2972: native up exits 1 with one stderr line when the shared HTTPS owner ends under its ready run",
  async () => {
    const selected = await fixture();
    const stderr = spyOn(process.stderr, "write").mockImplementation(
      () => true
    );
    try {
      // The command resolves: no coded error reaches the top-level printer,
      // the only place that prints an error a second time or with its stack.
      expect(
        await tryNativeAuthoredCommand({
          ...selected,
          serve: () => Promise.reject(new NativeAuthoredHttpsOwnerEndedError()),
        })
      ).toBe(1);
      const lines = stderr.mock.calls.map(([chunk]) => String(chunk));
      expect(
        lines.filter((line) => line.includes("shared HTTPS owner"))
      ).toEqual([`${NATIVE_AUTHORED_HTTPS_OWNER_ENDED}\n`]);
      expect(lines.join("")).not.toMatch(
        /E_STARTUP_INCOMPLETE|HackCliError|startup failed|^\s+at /m
      );
    } finally {
      stderr.mockRestore();
    }
  }
);

// HACK-2978: any other failure after "Project is ready" was reported as
// `E_STARTUP_INCOMPLETE: Native authored startup failed`, a coded error. The
// project had started, so the command line prints one line instead.
test("HACK-2978: a run that failed after ready prints one line and throws no coded error", () => {
  const written: string[] = [];
  const write = (line: string) => written.push(line);
  const removed = new NativeAuthoredEndedAfterReadyError({
    outcome: "removed",
    canceled: false,
    nativeCode: "native_graph_foreground",
  });
  const kept = new NativeAuthoredEndedAfterReadyError({
    outcome: "retained",
    canceled: false,
  });
  expect(nativeAuthoredEndedAfterReadyExit(removed, write)).toBe(1);
  expect(nativeAuthoredEndedAfterReadyExit(kept, write)).toBe(1);
  expect(written).toEqual([
    `${NATIVE_AUTHORED_ENDED_AFTER_READY} Reported cause: native_graph_foreground.\n`,
    `${NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT}\n`,
  ]);
  for (const text of written) {
    expect(text.trimEnd()).not.toContain("\n");
    // No error code, no error class name and no stack frame.
    expect(text).not.toMatch(/E_[A-Z_]+|HackCliError|startup failed|^\s+at /m);
  }
  // A failure before ready, and any other error, keeps its own report.
  for (const other of [
    new NativeAuthoredProjectStartError({
      outcome: "removed",
      canceled: false,
      stage: "runtime",
    }),
    new NativeAuthoredHttpsOwnerEndedError(),
    new Error(NATIVE_AUTHORED_ENDED_AFTER_READY),
  ]) {
    expect(nativeAuthoredEndedAfterReadyExit(other, write)).toBeUndefined();
  }
  expect(written).toHaveLength(2);
});

macTest.each([
  ["removed", NATIVE_AUTHORED_ENDED_AFTER_READY],
  ["retained", NATIVE_AUTHORED_ENDED_AFTER_READY_KEPT],
] as const)(
  "HACK-2978: native up exits 1 with one stderr line when its ready run failed (%s)",
  async (outcome, line) => {
    const selected = await fixture();
    const stderr = spyOn(process.stderr, "write").mockImplementation(
      () => true
    );
    try {
      // The command resolves: no coded error reaches the top-level printer.
      expect(
        await tryNativeAuthoredCommand({
          ...selected,
          serve: () =>
            Promise.reject(
              new NativeAuthoredEndedAfterReadyError({
                outcome,
                canceled: false,
              })
            ),
        })
      ).toBe(1);
      const lines = stderr.mock.calls.map(([chunk]) => String(chunk));
      expect(
        lines.filter((text) => text.includes("had started and was ready"))
      ).toEqual([`${line}\n`]);
      expect(lines.join("")).not.toMatch(
        /E_STARTUP_INCOMPLETE|HackCliError|startup failed|^\s+at /m
      );
    } finally {
      stderr.mockRestore();
    }
  }
);

macTest(
  "HACK-2978: a Ctrl-C that stopped a ready run keeps its canceled note and exit 130",
  async () => {
    const selected = await fixture();
    const stderr = spyOn(process.stderr, "write").mockImplementation(
      () => true
    );
    try {
      expect(
        await tryNativeAuthoredCommand({
          ...selected,
          serve: () =>
            Promise.reject(
              new NativeAuthoredEndedAfterReadyError({
                outcome: "removed",
                canceled: true,
              })
            ),
        })
      ).toBe(130);
      expect(
        stderr.mock.calls
          .map(([chunk]) => String(chunk))
          .filter((text) => text.includes("had started and was ready"))
      ).toEqual([]);
    } finally {
      stderr.mockRestore();
    }
  }
);

macTest.each(["up", "restart"] as const)(
  "a detached native %s gives the image project's one-line E_USAGE refusal",
  async (operation) => {
    const selected = await fixture();
    const value = await tryNativeAuthoredCommand({
      ...selected,
      options: { ...selected.options, operation, detach: true },
    }).catch((caught: unknown) => caught);
    // The image path refuses the same request before project discovery.
    let image: unknown;
    try {
      refuseUnsupportedNativeUpOptions({
        restart: operation === "restart",
        detach: true,
      });
    } catch (caught: unknown) {
      image = caught;
    }
    expect(image).toBeInstanceOf(HackCliError);
    expect(value).toBeInstanceOf(HackCliError);
    expect(value).toHaveProperty("code", "E_USAGE");
    expect(value).toHaveProperty("code", (image as HackCliError).code);
    expect(value).toHaveProperty("message", (image as HackCliError).message);
    const message = (value as HackCliError).message;
    // The foreground-only hint stands on its own, not after the generic sentence.
    expect(message).toStartWith(
      `Native \`hack ${operation}\` runs in the foreground only, so --detach is not supported. Run \`hack ${operation}\` without --detach in its own terminal and keep it open;`
    );
    expect(message).not.toContain("Native authored execution requires");
    expect(message).not.toContain("\n");
  }
);

if (process.platform !== "darwin") {
  test("unsupported host refuses native foreground startup before input or pins", async () => {
    const selected = await fixture();
    await expect(
      tryNativeAuthoredCommand({
        ...selected,
        env: { HACK_RUNTIME_BACKEND: "native" },
      })
    ).rejects.toThrow(
      "hack up: a native-format project runs on the native engine on macOS only. This request ran no input or runtime operation."
    );
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  });
}

macTest(
  "ordinary down delegates only to the live finite hook owner without reselecting input",
  async () => {
    const selected = await fixture();
    let calls = 0;
    const code = await tryNativeAuthoredCommand({
      ...selected,
      options: { ...selected.options, operation: "down" },
      serve: () => {
        throw new Error("Must not start");
      },
      recover: () => {
        throw new Error("Must not recover");
      },
      stop: async (opts) => {
        calls++;
        expect(opts.scope.projectRoot).toBe(selected.root);
        expect(opts.timeoutMs).toBe(1500);
      },
    });
    expect(code).toBe(0);
    expect(calls).toBe(1);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "plain down and explicit recovery share proven pre-Ready cleanup without startup",
  async () => {
    for (const recover of [false, true]) {
      const selected = await fixture();
      const calls: string[] = [];
      const code = await tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation: "down", recover },
        stop: async () => {
          calls.push("stop");
          throw new NativeAuthoredStopUnavailableError();
        },
        unreservedSelected: async () => true,
        retireUnreserved: async () => {
          calls.push("unreserved");
          throw new NativeAuthoredReservedStartError();
        },
        nothingToRecover: async () => false,
        recover: async () => {
          calls.push("recover");
          return {} as Awaited<ReturnType<typeof recoverNativeAuthoredProject>>;
        },
        serve: async () => {
          throw new Error("Must not replay startup");
        },
      });
      expect(code).toBe(0);
      expect(calls).toEqual(
        recover ? ["unreserved", "recover"] : ["stop", "unreserved", "recover"]
      );
    }
  }
);

macTest(
  "down preserves cancellation, uncertain dispatch and busy unreserved outcomes without recovery",
  async () => {
    for (const failure of ["SIGINT", "SIGTERM", "uncertain", "busy"] as const) {
      const selected = await fixture();
      let recoveries = 0;
      const result = tryNativeAuthoredCommand({
        ...selected,
        options: {
          ...selected.options,
          operation: "down",
          recover: failure === "busy",
        },
        stop: async () => {
          if (failure === "SIGINT" || failure === "SIGTERM") {
            process.emit(failure);
            throw new NativeAuthoredStopUnavailableError();
          }
          throw new Error("stop dispatched; outcome uncertain");
        },
        unreservedSelected: async () => true,
        retireUnreserved: async () => {
          throw new Error("admission busy");
        },
        nothingToRecover: async () => false,
        recover: async () => {
          recoveries++;
          throw new Error("must not recover");
        },
      });
      if (failure === "SIGINT" || failure === "SIGTERM") {
        expect(await result).toBe(failure === "SIGINT" ? 130 : 143);
      } else {
        await expect(result).rejects.toThrow(
          failure === "busy" ? "recovery is incomplete" : "stop is unconfirmed"
        );
      }
      expect(recoveries).toBe(0);
    }
  }
);

macTest(
  "foreground restart proves the owner-mediated stop before delegating a fresh startup with the exact selection",
  async () => {
    const selected = await fixture();
    const options = {
      ...selected.options,
      operation: "restart" as const,
      instance: "feature/$exact",
      profiles: ["b", "a"],
      overlay: "dev",
      services: [] as string[],
    };
    const events: string[] = [];
    const observed: Startup[] = [];
    let stop: Parameters<typeof stopNativeAuthoredProject>[0] | undefined;
    const result = tryNativeAuthoredCommand({
      ...selected,
      options,
      recover: () => {
        throw new Error("Must not recover");
      },
      stop: (value) => {
        events.push("stop");
        stop = value;
        return Promise.resolve();
      },
      serve: (startup) => {
        events.push("serve");
        observed.push(startup);
        return Promise.resolve(19);
      },
    });
    options.instance = "replacement";
    options.profiles.push("replacement");
    options.overlay = "replacement";
    expect(await result).toBe(19);
    expect(events).toEqual(["stop", "serve"]);
    const scope = {
      projectRoot: selected.root,
      projectDir: join(selected.root, ".hack"),
      nativeHome: join(selected.root, "candidate"),
      branch: "feature/$exact",
    };
    expect(stop?.scope).toEqual(scope);
    expect(stop?.timeoutMs).toBe(1500);
    const startup = observed[0];
    if (!startup) {
      throw new Error("fixture requires the delegated startup");
    }
    expect(startup.scope).toEqual(scope);
    expect(startup.runtime).toEqual({
      binary: selected.env.HACK_NATIVE_BINARY,
      home: selected.env.HACK_NATIVE_HOME,
    });
    expect(startup.profiles).toEqual(["b", "a"]);
    expect(startup.overlay).toBe("dev");
    expect(startup.startupTimeoutMs).toBe(1500);
    expect(startup.run).toMatch(/^[a-f0-9]{32}$/);
    expect(startup.signal?.aborted).toBe(false);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "restart after an unproven stop refuses with the fixed lifecycle contract and never starts",
  async () => {
    const selected = await fixture();
    const privateDetail = "private-restart-stop-canary";
    let calls = 0;
    const result = await tryNativeAuthoredCommand({
      ...selected,
      options: { ...selected.options, operation: "restart" },
      stop: () => Promise.reject(new Error(privateDetail)),
      serve: () => {
        calls++;
        return Promise.resolve(0);
      },
    }).catch((error: unknown) => error);
    expect(result).toBeInstanceOf(HackCliError);
    expect(result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    expect(String(result)).toContain("nothing was restarted");
    expect(String(result)).not.toContain(privateDetail);
    expect(JSON.stringify(result)).not.toContain(privateDetail);
    expect(calls).toBe(0);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "restart cancellation after the proven stop returns 130 without a fresh start",
  async () => {
    const selected = await fixture();
    const before = [
      process.listenerCount("SIGINT"),
      process.listenerCount("SIGTERM"),
    ];
    let calls = 0;
    const result = await tryNativeAuthoredCommand({
      ...selected,
      options: { ...selected.options, operation: "restart" },
      stop: ({ signal }) => {
        process.emit("SIGINT");
        expect(signal?.aborted).toBe(true);
        return Promise.resolve();
      },
      serve: () => {
        calls++;
        return Promise.resolve(0);
      },
    });
    expect(result).toBe(130);
    expect(calls).toBe(0);
    expect([
      process.listenerCount("SIGINT"),
      process.listenerCount("SIGTERM"),
    ]).toEqual(before);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "restart startup refusals after the proven stop keep the foreground up contract",
  async () => {
    const selected = await fixture();
    for (const startup of [
      new NativeAuthoredProjectStartError({
        outcome: "not-started",
        canceled: false,
        stage: "inputs",
        compilerCode: "E_COMPILER_RESPONSE",
      }),
      new NativeAuthoredProjectStartError({
        outcome: "not-started",
        canceled: false,
        nativeCode: "native_graph_subset",
      }),
      new NativeAuthoredProjectStartError({
        outcome: "removed",
        canceled: true,
      }),
    ]) {
      let stops = 0;
      const value = await tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation: "restart" },
        stop: () => {
          stops++;
          return Promise.resolve();
        },
        serve: () => Promise.reject(startup),
      }).catch((error: unknown) => error);
      expect(stops).toBe(1);
      if (startup.canceled) {
        expect(value).toBe(130);
        continue;
      }
      expect(value).toBeInstanceOf(HackCliError);
      expect(value).toHaveProperty(
        "code",
        startup.nativeCode === "native_graph_subset"
          ? "E_NATIVE_PROJECT_UNSUPPORTED"
          : "E_STARTUP_INCOMPLETE"
      );
      expect(value).toHaveProperty("detail.stage", startup.stage);
      expect(value).toHaveProperty("detail.outcome", "not-started");
    }
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "ordinary down preserves the fixed lifecycle failure contract",
  async () => {
    const selected = await fixture();
    const privateDetail = "private-stop-control-canary";
    const result = await tryNativeAuthoredCommand({
      ...selected,
      options: { ...selected.options, operation: "down" },
      stop: () => Promise.reject(new Error(privateDetail)),
    }).catch((error: unknown) => error);
    expect(result).toBeInstanceOf(HackCliError);
    expect(result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    expect(String(result)).not.toContain(privateDetail);
    expect(JSON.stringify(result)).not.toContain(privateDetail);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "foreground up and restart carry the selected native HTTPS port for runtime metadata",
  async () => {
    const selected = await fixture();
    const https = {
      HACK_NATIVE_CADDY_BINARY: "/opt/native/caddy",
      HACK_NATIVE_CADDY_SHA256: "a".repeat(64),
      HACK_NATIVE_HTTPS_PORT: "8443",
    };
    const ports: (number | null | undefined)[] = [];
    for (const [operation, env] of [
      ["up", { ...selected.env, ...https }],
      ["up", selected.env],
      ["restart", { ...selected.env, ...https }],
    ] as const) {
      expect(
        await tryNativeAuthoredCommand({
          ...selected,
          options: { ...selected.options, operation },
          env,
          serve: (startup) => {
            ports.push(startup.httpsPort);
            return Promise.resolve(0);
          },
          stop: () => Promise.resolve(),
        })
      ).toBe(0);
    }
    expect(ports).toEqual([8443, null, 8443]);
  }
);

macTest(
  "a partial native HTTPS selection refuses before input or owner work",
  async () => {
    const selected = await fixture();
    let calls = 0;
    const error: unknown = await tryNativeAuthoredCommand({
      ...selected,
      env: { ...selected.env, HACK_NATIVE_HTTPS_PORT: "8443" },
      serve: () => {
        calls++;
        return Promise.resolve(0);
      },
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(CliUsageError);
    expect(String(error)).not.toContain("8443");
    expect(calls).toBe(0);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

test.each([
  ["exec", false, "Native project has not been started; nothing was executed."],
  [
    "exec",
    true,
    "Native project startup is pending and has not reached Ready; nothing was executed.",
  ],
  ["run", false, "Native project has not been started; nothing was run."],
  [
    "run",
    true,
    "Native project startup is pending and has not reached Ready; nothing was run.",
  ],
] as const)("HACK-1312: %s without a Ready generation (pending %p) is a closed refusal, not an unknown outcome", (operation, pending, prefix) => {
  const refusal = nativeAuthoredCommandFailure({
    operation,
    error: new NativeAuthoredProjectNotStartedError({ pending }),
  });
  expect(refusal.code).toBe("E_LIFECYCLE_FAILED");
  expect(refusal.message).toStartWith(prefix);
  expect(refusal.message).not.toContain("unconfirmed");
  expect(refusal.message).not.toContain("may have occurred");
  expect(refusal.detail).toEqual({
    status: pending ? "pending" : "not_started",
  });
  // Any other failure keeps the unknown-outcome contract.
  const unknown = nativeAuthoredCommandFailure({
    operation,
    error: new Error("Private diagnostic must not escape."),
  });
  expect(unknown.message).toContain("completion is unconfirmed");
  expect(unknown.message).not.toContain("Private diagnostic");
});

macTest(
  "HACK-1312: public exec on a never-started selection reports not started without a request",
  async () => {
    const selected = await fixture();
    const result = await tryNativeAuthoredCommand({
      ...selected,
      options: {
        ...selected.options,
        operation: "exec",
        service: "web",
        command: ["true"],
      },
    }).catch((error: unknown) => error);
    expect(result).toBeInstanceOf(HackCliError);
    expect(result).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    expect((result as HackCliError).message).toStartWith(
      "Native project has not been started; nothing was executed."
    );
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

macTest(
  "HACK-1312: repeated down --recover with nothing retained is a no-op",
  async () => {
    const selected = await fixture();
    let calls = 0;
    const result = await tryNativeAuthoredCommand({
      ...selected,
      options: { ...selected.options, operation: "down", recover: true },
      serve: () => {
        throw new Error("Recovery cannot invoke startup.");
      },
      recover: () => {
        calls++;
        throw new Error("Nothing is retained to recover.");
      },
      retireUnreserved: () => {
        calls++;
        throw new Error("No startup intent is retained.");
      },
    });
    expect(result).toBe(0);
    expect(calls).toBe(0);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([]);
  }
);

// HACK-2780: a hook project's stop after a closed terminal completes
// normally (its frontend ran the down hooks), and still exits 129.
macTest(
  "HACK-2780: a foreground up whose stop after SIGHUP completes normally exits 129",
  async () =>
    withOwnedProcessListeners("SIGHUP", async () => {
      const selected = await fixture();
      const entered = Promise.withResolvers<void>();
      const result = tryNativeAuthoredCommand({
        ...selected,
        serve: (startup) =>
          new Promise((resolve) => {
            startup.signal?.addEventListener("abort", () => resolve(0), {
              once: true,
            });
            entered.resolve();
          }),
      }).catch((error: unknown) => error);
      await entered.promise;
      process.emit("SIGHUP");
      expect(await result).toBe(129);
    })
);

macTest(
  "HACK-2780: only plain down takes over a lost frontend's stop, and each refusal names the command that works",
  async () => {
    const selected = await fixture();
    const {
      NativeAuthoredDownBeforeFailedError,
      NativeAuthoredTakeoverRequiredError,
    } = await import("../src/backends/native-authored-stop-errors.ts");
    const takeovers: boolean[] = [];
    const run = (recover: boolean, failure: Error) =>
      tryNativeAuthoredCommand({
        ...selected,
        options: {
          ...selected.options,
          operation: "down",
          ...(recover ? { recover: true } : {}),
        },
        serve: () => {
          throw new Error("A stop cannot invoke startup.");
        },
        unreservedSelected: () => Promise.resolve(false),
        nothingToRecover: () => Promise.resolve(false),
        stoppedPoolRun: () => Promise.resolve("none"),
        startStoppedPool: () => Promise.resolve(false),
        stop: () => Promise.reject(new NativeAuthoredStopUnavailableError()),
        recover: (value) => {
          takeovers.push(value.takeover !== undefined);
          return Promise.reject(failure);
        },
      }).catch((error: unknown) => error);
    const required = await run(true, new NativeAuthoredTakeoverRequiredError());
    expect(required).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    expect(String((required as HackCliError).message)).toContain(
      "Run hack down (without --recover)"
    );
    const vetoed = await run(false, new NativeAuthoredDownBeforeFailedError());
    expect(vetoed).toHaveProperty("code", "E_LIFECYCLE_FAILED");
    const message = String((vetoed as HackCliError).message);
    expect(message).toContain("nothing was stopped");
    expect(message).toContain(
      "Run hack down again to stop it without its down hooks"
    );
    expect(takeovers).toEqual([false, true]);
  }
);

macTest(
  "HACK-2780: ps names a lost foreground with the line and field, and only for an observed run",
  async () => {
    const selected = await fixture();
    const { NATIVE_AUTHORED_FRONTEND_LOST_NOTE } = await import(
      "../src/lib/native-authored-command.ts"
    );
    const { logger } = await import("../src/ui/logger.ts");
    const observed = {
      backend: "native",
      status: "observed",
      run: "a".repeat(32),
      phase: "ready-observed",
      items: [],
    } as const;
    const info = spyOn(logger, "info");
    const written: string[] = [];
    const write = spyOn(process.stdout, "write").mockImplementation(
      (chunk: string | Uint8Array) => {
        written.push(String(chunk));
        return true;
      }
    );
    try {
      for (const [status, lost] of [
        ["observed", true],
        ["observed", false],
        ["not_started", true],
      ] as const) {
        written.length = 0;
        info.mockClear();
        const code = await tryNativeAuthoredCommand({
          ...selected,
          options: { ...selected.options, operation: "ps", json: true },
          observe: () =>
            Promise.resolve(
              status === "observed"
                ? observed
                : { ...observed, status, run: null, phase: null }
            ),
          frontendLost: () => Promise.resolve(lost),
        });
        expect(code).toBe(0);
        const data = JSON.parse(written.join("")).data;
        expect(data.frontend).toBe(
          status === "observed" && lost ? "lost" : undefined
        );
      }
      info.mockClear();
      await tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation: "ps" },
        observe: () => Promise.resolve(observed),
        frontendLost: () => Promise.resolve(true),
      });
      expect(
        info.mock.calls.some(
          ([input]) => input.message === NATIVE_AUTHORED_FRONTEND_LOST_NOTE
        )
      ).toBe(true);
    } finally {
      write.mockRestore();
      info.mockRestore();
    }
  }
);

macTest(
  "HACK-3013: ps asks with the machine's HTTPS port and shows a routed service's address in the table and in JSON",
  async () => {
    const selected = await fixture();
    const item = {
      container: "2".repeat(64),
      state: "running",
      health: "healthy",
      exitCode: null,
    } as const;
    const ports: unknown[] = [];
    const written: string[] = [];
    const write = spyOn(process.stdout, "write").mockImplementation(
      (chunk: string | Uint8Array) => {
        written.push(String(chunk));
        return true;
      }
    );
    const ps = (
      options: { readonly json?: true; readonly psWide?: boolean },
      httpsSelection: () => Promise<
        | {
            readonly caddyBinary: string;
            readonly caddySha256: string;
            readonly httpsPort: number;
          }
        | undefined
      >
    ) =>
      tryNativeAuthoredCommand({
        ...selected,
        options: { ...selected.options, operation: "ps", ...options },
        httpsSelection,
        observe: ({ httpsPort }) => {
          ports.push(httpsPort);
          return Promise.resolve({
            backend: "native",
            status: "observed",
            run: "a".repeat(32),
            phase: "ready-observed",
            items: [
              { ...item, service: "db" },
              {
                ...item,
                service: "web",
                ...(httpsPort === 8443
                  ? { address: "https://fixture.hack.local:8443" }
                  : {}),
              },
            ],
          });
        },
        frontendLost: () => Promise.resolve(false),
      });
    const selection = () =>
      Promise.resolve({
        caddyBinary: "/opt/caddy",
        caddySha256: "0".repeat(64),
        httpsPort: 8443,
      });
    try {
      expect(await ps({ psWide: false }, selection)).toBe(0);
      const table = written.join("");
      expect(table).toContain("https://fixture.hack.local:8443");
      // Only the service without a route has no address.
      expect(table.match(/no address/g)).toHaveLength(1);
      written.length = 0;
      expect(await ps({ json: true }, selection)).toBe(0);
      expect(
        JSON.parse(written.join("")).data.items.map(
          (entry: { readonly service: string; readonly address?: string }) => [
            entry.service,
            entry.address,
          ]
        )
      ).toEqual([
        ["db", undefined],
        ["web", "https://fixture.hack.local:8443"],
      ]);
      // No HTTPS selection, or one that cannot be read: ps still answers.
      written.length = 0;
      expect(
        await ps({ psWide: false }, () => Promise.resolve(undefined))
      ).toBe(0);
      expect(
        await ps({ psWide: false }, () =>
          Promise.reject(new Error("unreadable settings"))
        )
      ).toBe(0);
      expect(written.join("")).not.toContain("https://");
      expect(ports).toEqual([8443, 8443, undefined, undefined]);
    } finally {
      write.mockRestore();
    }
  }
);

// HACK-2823 (seen on a real VM at next.33): a `hack down` killed mid-recovery
// left the next one refusing once with "run hack down again", which did not
// work; `down --recover` did. The refusal names it, with the launcher in use.
test("HACK-2823: a stop refused over an interrupted recovery names down --recover with the launcher", async () => {
  const { stopOrRecoveryRefusal } = await import(
    "../src/lib/native-authored-command.ts"
  );
  const pending = stopOrRecoveryRefusal("stop", true);
  expect(pending).toContain("was cut off while it recovered this project");
  expect(pending).toMatch(/Run hack down --recover to finish it\./);
  expect(pending).not.toContain("run hack down again");
  expect(stopOrRecoveryRefusal("stop", false)).toMatch(
    /if a recovery of this project was cut off, run hack down --recover\.$/
  );
  expect(stopOrRecoveryRefusal("recovery")).toContain(
    "Run hack ps to inspect it"
  );
  const previous = process.env.HACK_CANDIDATE_ENTRYPOINT;
  process.env.HACK_CANDIDATE_ENTRYPOINT = "hack-next";
  try {
    const named = stopOrRecoveryRefusal("stop", true);
    expect(named).toMatch(/Run \S*hack-next down --recover to finish it\./);
  } finally {
    if (previous === undefined) {
      Reflect.deleteProperty(process.env, "HACK_CANDIDATE_ENTRYPOINT");
    } else {
      process.env.HACK_CANDIDATE_ENTRYPOINT = previous;
    }
  }
});

// `up -d` and `up --json` start through a detached owner, which sends its
// launcher the closed error thrown here. HACK-2909 sent it only for a start
// that reserved nothing and HACK-2946 added an unanswered route; HACK-3012
// sends it for every outcome, so there is no outcome left that reads
// "startup was not confirmed". tests/native-detached-up.test.ts runs the
// owner and the launcher.
test("HACK-3012: a failed start throws its closed refusal for every outcome, with the cause its owner named", () => {
  const cause = {
    code: "graph_image_not_loaded",
    service: "web",
    reason:
      "Service web: The image of this service is not loaded in the native VM; nothing of the service was created.",
  };
  const thrown = (
    outcome: NativeAuthoredProjectStartError["outcome"],
    ownerCause?: unknown
  ): HackCliError => {
    try {
      nativeAuthoredStartFailureExit(
        new NativeAuthoredProjectStartError({
          outcome,
          canceled: false,
          stage: "runtime",
          nativeCode: "graph_image_not_loaded",
          ownerCause,
        })
      );
    } catch (error) {
      if (error instanceof HackCliError) {
        return error;
      }
      throw error;
    }
    throw new Error("the failed start threw nothing");
  };
  const left = {
    "not-started": "no native consumer was started",
    removed: "exact native cleanup was confirmed",
    unreserved:
      "native runtime state was never reserved; the startup intent was retired and nothing is retained",
    retained:
      "startup evidence is retained; inspect owned state before retrying",
  } as const;
  for (const outcome of [
    "not-started",
    "removed",
    "unreserved",
    "retained",
  ] as const) {
    const error = thrown(outcome, cause);
    expect(error.code).toBe("E_STARTUP_INCOMPLETE");
    expect(error.message).toBe(
      `Native authored startup failed (graph_image_not_loaded); stage runtime; ${left[outcome]}. Values omitted.\n${cause.reason}`
    );
    expect(error.detail).toEqual({
      outcome,
      canceled: false,
      stage: "runtime",
      nativeCode: "graph_image_not_loaded",
      cause,
    });
    // An owner that named no cause adds no line and no detail.
    const bare = thrown(outcome);
    expect(bare.message).toBe(
      `Native authored startup failed (graph_image_not_loaded); stage runtime; ${left[outcome]}. Values omitted.`
    );
    expect(bare.detail).toEqual({
      outcome,
      canceled: false,
      stage: "runtime",
      nativeCode: "graph_image_not_loaded",
    });
    // Anything that is not the closed cause shape is dropped.
    expect(thrown(outcome, { ...cause, reason: "two\nlines" }).detail).toEqual(
      bare.detail
    );
    expect(thrown(outcome, { ...cause, extra: "x" }).detail).toEqual(
      bare.detail
    );
  }
});

test("HACK-3012: a canceled start and an unanswered route do not repeat the owner's cause", () => {
  const cause = {
    code: "native_graph_foreground",
    reason: "Runtime: The run ended before it was ready.",
  };
  const canceled = new NativeAuthoredProjectStartError({
    outcome: "removed",
    canceled: true,
    stage: "runtime",
    ownerCause: cause,
  });
  expect(canceled.ownerCause).toBeUndefined();
  expect(canceled.message).not.toContain(cause.reason);
  // A canceled start that retained nothing exits 130 and throws nothing.
  expect(nativeAuthoredStartFailureExit(canceled)).toBe(130);
  const unanswered = new NativeAuthoredProjectStartError({
    outcome: "removed",
    canceled: false,
    stage: "runtime",
    routeUnanswered: {
      hostname: "fixture.hack.local",
      port: 3000,
      service: "web",
      seen: "frontend",
      statusCode: 502,
      waitedMs: 30_000,
    },
    ownerCause: cause,
  });
  expect(unanswered.routeUnanswered).toBeDefined();
  expect(unanswered.ownerCause).toBeUndefined();
  expect(unanswered.message).not.toContain(cause.reason);
});

test("HACK-2946: an unanswered route is reported with the route and the port, in the message and in error.detail", () => {
  const route = {
    hostname: "fixture.hack.local",
    port: 3000,
    service: "web",
    seen: "frontend" as const,
    statusCode: 502,
    waitedMs: 30_000,
  };
  const failed = (
    outcome: NativeAuthoredProjectStartError["outcome"],
    canceled = false
  ) =>
    new NativeAuthoredProjectStartError({
      outcome,
      canceled,
      stage: "runtime",
      routeUnanswered: route,
    });
  const refusal = nativeAuthoredStartRefusal(failed("removed"));
  expect(refusal.code).toBe("E_STARTUP_INCOMPLETE");
  expect(refusal.message).toBe(
    "Native authored startup failed; stage runtime; exact native cleanup was confirmed. Values omitted.\nThe route https://fixture.hack.local did not answer within 30 s: the native HTTPS frontend answered with status 502 by itself, and no answer came from port 3000 of service web. Check that the service listens on port 3000, on an address other containers can reach (0.0.0.0, not only 127.0.0.1). A service that needs longer to start needs a health check."
  );
  expect(refusal.detail).toEqual({
    outcome: "removed",
    canceled: false,
    stage: "runtime",
    route,
  });
  // A start that named no route keeps the detail it had.
  expect(
    nativeAuthoredStartRefusal(
      new NativeAuthoredProjectStartError({
        outcome: "removed",
        canceled: false,
        stage: "runtime",
      })
    ).detail
  ).toEqual({ outcome: "removed", canceled: false, stage: "runtime" });

  // A canceled start blames no route.
  expect(failed("removed", true).routeUnanswered).toBeUndefined();
  expect(nativeAuthoredStartRefusal(failed("removed", true)).detail).toEqual({
    outcome: "removed",
    canceled: true,
    stage: "runtime",
  });
});
