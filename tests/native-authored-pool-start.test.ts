import { expect, test } from "bun:test";
import {
  NATIVE_AUTHORED_NEW_POOL_BRIDGE_SOCKETS,
  NATIVE_AUTHORED_NEW_POOL_DEPENDENCY_SOCKETS,
  NATIVE_AUTHORED_POOL_CREATE_NOTICE,
  NATIVE_AUTHORED_POOL_START_NOTICE,
  NativeAuthoredPoolSettingsUnknownError,
  nativeAuthoredPlanMountsSource,
  nativeAuthoredPoolCreateArgs,
  nativeAuthoredPoolStartReport,
  startNativePoolForAuthoredStart,
} from "../src/backends/native-authored-pool-start.ts";
import {
  type invokeNativeRuntime,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { NATIVE_EXITED_RUNTIME_NOTICE } from "../src/backends/native-runtime-preflight.ts";

const runtime = { binary: "/fixture/native", home: "/fixture/home" };
const projectRoot = "/fixture/project";
const plain = { sharedSource: false, allowedHosts: [] } as const;
/** The socket capacity every VM a native-format start creates asks for. */
const sockets = [
  "--minimum-bridge-sockets",
  String(NATIVE_AUTHORED_NEW_POOL_BRIDGE_SOCKETS),
  "--minimum-dependency-sockets",
  String(NATIVE_AUTHORED_NEW_POOL_DEPENDENCY_SOCKETS),
];

type Request = Parameters<typeof invokeNativeRuntime>[0];
type Reply = (request: Request) => unknown;

/** Run the pool start against scripted replies, keyed by the request's verb. */
async function start(opts: {
  readonly status: Reply;
  readonly up?: Reply;
  readonly recover?: Reply;
  readonly needs?: { readonly source: boolean; readonly route: boolean };
  readonly settings?: Parameters<
    typeof startNativePoolForAuthoredStart
  >[0]["settings"];
  /** The machine's choices could not be looked up: no settings at all. */
  readonly settingsUnknown?: boolean;
  readonly signal?: AbortSignal;
}) {
  const requests: Request[] = [];
  const events: string[] = [];
  const result = await startNativePoolForAuthoredStart({
    runtime,
    projectRoot,
    needs: opts.needs ?? { source: false, route: false },
    settings: opts.settingsUnknown ? undefined : (opts.settings ?? plain),
    signal: opts.signal ?? new AbortController().signal,
    starting: (created) => events.push(`starting:${created}`),
    started: () => events.push("started"),
    notice: (line) => events.push(line),
    onLeaseWait: () => undefined,
    invoke: (async (request: Request) => {
      requests.push(request);
      events.push(request.args.slice(0, 2).join(" "));
      const reply = { status: opts.status, up: opts.up, recover: opts.recover }[
        request.args[1] as "status" | "up" | "recover"
      ];
      if (!reply) {
        throw new Error(`unexpected request ${request.args.join(" ")}`);
      }
      return await reply(request);
    }) as typeof invokeNativeRuntime,
  }).catch((error: unknown) => error);
  return { result, requests, events, args: requests.map((item) => item.args) };
}

/** Replies that start nothing, with what each proves about the runtime. */
const quietReplies: readonly (readonly [
  string,
  "running" | "unknown",
  Reply,
])[] = [
  [
    "a running runtime",
    "running",
    () => ({ phase: "running", process_alive: true }),
  ],
  // A reply that does not say whether the provider lives is still `running`.
  ["a running phase alone", "running", () => ({ phase: "running" })],
  ["a reply without a phase", "unknown", () => ({})],
  ["a null reply", "unknown", () => null],
  [
    "a refused status request",
    "unknown",
    () => {
      throw new NativeRuntimeRequestError({
        message: "Native runtime request failed (engine_protocol).",
        nativeCode: "engine_protocol",
      });
    },
  ],
  [
    "a status request that could not be made",
    "unknown",
    () => {
      throw new Error("spawn failed");
    },
  ],
];

test.each(
  quietReplies
)("%s starts nothing and is reported as %s", async (_name, state, status) => {
  const { result, args, events } = await start({ status });
  expect(result).toBe(state);
  expect(args).toEqual([["runtime", "status", "--json", "--start-hold"]]);
  expect(events).toEqual(["runtime status"]);
});

test("the status check is read-only, bounded and cancelable", async () => {
  const controller = new AbortController();
  const { requests } = await start({
    status: () => ({ phase: "running", process_alive: true }),
    signal: controller.signal,
  });
  expect(requests[0]?.timeoutMs).toBe(5000);
  expect(requests[0]?.signal).toBe(controller.signal);
  expect(requests[0]?.cwd).toBe(projectRoot);
});

test("a home with no VM creates one for the project and says so first", async () => {
  const { result, args, events, requests } = await start({
    status: () => ({ phase: "uninitialized", process_alive: false }),
    up: () => ({ phase: "running", process_alive: true }),
  });
  expect(result).toBe("started");
  expect(args).toEqual([
    ["runtime", "status", "--json", "--start-hold"],
    [
      "runtime",
      "up",
      "--profile",
      "development",
      ...sockets,
      "--internet",
      "--json",
    ],
  ]);
  expect(events).toEqual([
    "runtime status",
    "starting:true",
    NATIVE_AUTHORED_POOL_CREATE_NOTICE,
    "runtime up",
    "started",
  ]);
  // The start request has no bound of its own; the start's cancellation ends it.
  expect(requests[1]?.timeoutMs).toBeUndefined();
  expect(requests[1]?.onLeaseWait).toBeDefined();
});

test("HACK-3007 review: a home with no VM and no machine settings creates none", async () => {
  const { result, args, events } = await start({
    status: () => ({ phase: "uninitialized", process_alive: false }),
    up: () => ({ phase: "running", process_alive: true }),
    needs: { source: true, route: true },
    settingsUnknown: true,
  });
  // No request that can change the runtime, and no line that says a VM is
  // being created: a VM made without the machine's choices would get
  // unrestricted outbound access.
  expect(result).toBeInstanceOf(NativeAuthoredPoolSettingsUnknownError);
  expect(args).toEqual([["runtime", "status", "--json", "--start-hold"]]);
  expect(events).toEqual(["runtime status", "starting:true"]);
  const report = nativeAuthoredPoolStartReport(result);
  expect(report).toStartWith(
    "The native runtime has no VM yet, and the machine's settings for a new one (source sharing, approved outbound hosts and the prepared base) could not be looked up because this project's name could not be read. No VM was created, so this project was not started. Run "
  );
  expect(report).toEndWith(
    "config validate in this project, then run this command again."
  );
  expect(report).not.toContain("\n");
});

test("HACK-3007 review: an existing VM starts as its record describes without machine settings", async () => {
  const { result, args } = await start({
    status: () => ({ phase: "stopped", process_alive: false }),
    up: () => ({ phase: "running", process_alive: true }),
    settingsUnknown: true,
  });
  expect(result).toBe("started");
  expect(args).toEqual([
    ["runtime", "status", "--json", "--start-hold"],
    ["runtime", "up", "--json"],
  ]);
});

test.each([
  "stopped",
  "stopped-before-engine",
  "stopped-after-engine-failure",
  "recovered-unclean",
  "failed-boot-stopped",
  "initializing",
  "booting",
  "stopping",
])("an existing VM in phase %s is started as its record describes", async (phase) => {
  const { result, args, events } = await start({
    status: () => ({ phase, process_alive: false }),
    up: () => ({ phase: "running", process_alive: true }),
    // What the project needs is not asked of an existing VM.
    needs: { source: true, route: true },
    settings: { sharedSource: true, allowedHosts: ["example.test"] },
  });
  expect(result).toBe("started");
  expect(args).toEqual([
    ["runtime", "status", "--json", "--start-hold"],
    ["runtime", "up", "--json"],
  ]);
  expect(events).toEqual([
    "runtime status",
    "starting:false",
    NATIVE_AUTHORED_POOL_START_NOTICE,
    "runtime up",
    "started",
  ]);
});

test("a record that says running over a dead provider is not running", async () => {
  const { result, args } = await start({
    status: () => ({ phase: "running", process_alive: false }),
    up: () => ({ phase: "running", process_alive: true }),
  });
  expect(result).toBe("started");
  expect(args[1]).toEqual(["runtime", "up", "--json"]);
});

test("an exited provider is recovered before the VM is started", async () => {
  const { result, args, events } = await start({
    status: () => ({ phase: "process-exited", process_alive: false }),
    recover: () => ({ phase: "recovered-unclean", process_alive: false }),
    up: () => ({ phase: "running", process_alive: true }),
  });
  expect(result).toBe("started");
  expect(args).toEqual([
    ["runtime", "status", "--json", "--start-hold"],
    ["runtime", "status", "--json"],
    ["runtime", "recover", "--json"],
    ["runtime", "up", "--json"],
  ]);
  expect(events).toEqual([
    "runtime status",
    "starting:false",
    NATIVE_AUTHORED_POOL_START_NOTICE,
    "runtime status",
    "runtime recover",
    NATIVE_EXITED_RUNTIME_NOTICE,
    "runtime up",
    "started",
  ]);
});

test("a refused recovery starts nothing and keeps the runtime's refusal", async () => {
  const refusal = new NativeRuntimeRequestError({
    message: "Native runtime request failed (process_identity_mismatch).",
    nativeCode: "process_identity_mismatch",
  });
  const { result, args, events } = await start({
    status: () => ({ phase: "process-exited", process_alive: false }),
    recover: () => {
      throw refusal;
    },
  });
  expect(result).toBe(refusal);
  expect(args.at(-1)).toEqual(["runtime", "recover", "--json"]);
  expect(events).not.toContain("started");
});

test("a refused start keeps the runtime's refusal and reports no start", async () => {
  const refusal = new NativeRuntimeRequestError({
    message: "Native runtime request failed (admission_rejected).",
    nativeCode: "admission_rejected",
  });
  const { result, events } = await start({
    status: () => ({ phase: "stopped", process_alive: false }),
    up: () => {
      throw refusal;
    },
  });
  expect(result).toBe(refusal);
  expect(events).toEqual([
    "runtime status",
    "starting:false",
    NATIVE_AUTHORED_POOL_START_NOTICE,
    "runtime up",
  ]);
});

test("a start canceled during the status check changes nothing", async () => {
  const controller = new AbortController();
  const { result, args, events } = await start({
    status: () => {
      controller.abort();
      return { phase: "stopped", process_alive: false };
    },
    signal: controller.signal,
  });
  expect(result).toBe("unknown");
  expect(args).toEqual([["runtime", "status", "--json", "--start-hold"]]);
  expect(events).toEqual(["runtime status"]);
});

test("a start canceled while a running runtime answered proves nothing", async () => {
  const controller = new AbortController();
  const { result } = await start({
    status: () => {
      controller.abort();
      return { phase: "running", process_alive: true };
    },
    signal: controller.signal,
  });
  expect(result).toBe("unknown");
});

test("a start canceled during recovery does not start the VM", async () => {
  const controller = new AbortController();
  const { result, args } = await start({
    status: () => ({ phase: "process-exited", process_alive: false }),
    recover: () => {
      controller.abort();
      return { phase: "recovered-unclean", process_alive: false };
    },
    signal: controller.signal,
  });
  expect(result).toBeInstanceOf(NativeRuntimeRequestError);
  expect(args.at(-1)).toEqual(["runtime", "recover", "--json"]);
});

test("a new VM is sized and shared for what the project needs", () => {
  const args = (
    needs: { source: boolean; route: boolean },
    settings: Parameters<typeof nativeAuthoredPoolCreateArgs>[0]["settings"]
  ) => nativeAuthoredPoolCreateArgs({ projectRoot, needs, settings });
  const head = ["runtime", "up", "--profile", "development"];
  // Every new VM gets the socket capacity a Compose-format project's new VM
  // has, so a first project with no route does not leave a home in which no
  // later project can publish one (a VM is never resized).
  expect(sockets).toEqual([
    "--minimum-bridge-sockets",
    "16",
    "--minimum-dependency-sockets",
    "8",
  ]);
  expect(args({ source: false, route: false }, plain)).toEqual([
    ...head,
    ...sockets,
    "--internet",
    "--json",
  ]);
  // A published route uses one of those bridge sockets.
  expect(args({ source: false, route: true }, plain)).toEqual([
    ...head,
    ...sockets,
    "--internet",
    "--json",
  ]);
  // Project source is shared only when a workload mounts it and the machine grants it.
  expect(
    args({ source: true, route: false }, { ...plain, sharedSource: true })
  ).toEqual([
    ...head,
    "--project-share",
    projectRoot,
    "--unfiltered-source",
    ...sockets,
    "--internet",
    "--json",
  ]);
  expect(args({ source: true, route: false }, plain)).toEqual([
    ...head,
    ...sockets,
    "--internet",
    "--json",
  ]);
  expect(
    args({ source: false, route: false }, { ...plain, sharedSource: true })
  ).toEqual([...head, ...sockets, "--internet", "--json"]);
  // Approved hosts replace plain internet access.
  expect(
    args(
      { source: false, route: true },
      {
        sharedSource: false,
        allowedHosts: ["a.example.test", "b.example.test"],
      }
    )
  ).toEqual([
    ...head,
    ...sockets,
    "--allow-host",
    "a.example.test",
    "--allow-host",
    "b.example.test",
    "--json",
  ]);
});

test("a plan mounts source when any service or job mount names one", () => {
  const plan = (mounts: unknown, group = "services") => ({
    services: {},
    jobs: {},
    [group]: { web: { mounts } },
  });
  expect(
    nativeAuthoredPlanMountsSource(plan([{ source: ".", target: "/app" }]))
  ).toBe(true);
  expect(
    nativeAuthoredPlanMountsSource(
      plan([{ source: "src", target: "/app" }], "jobs")
    )
  ).toBe(true);
  expect(
    nativeAuthoredPlanMountsSource(
      plan([{ storage: "data", target: "/var/lib/data" }])
    )
  ).toBe(false);
  expect(nativeAuthoredPlanMountsSource(plan([]))).toBe(false);
  expect(nativeAuthoredPlanMountsSource(plan(undefined))).toBe(false);
  expect(nativeAuthoredPlanMountsSource({})).toBe(false);
  expect(nativeAuthoredPlanMountsSource(null)).toBe(false);
});

test("HACK-3001: a start the runtime refused before booting the VM is reported with its numbers", () => {
  const gib = 1024 ** 3;
  const refused = nativeAuthoredPoolStartReport(
    new NativeRuntimeRequestError({
      message: "Native runtime request failed (admission_rejected).",
      nativeCode: "admission_rejected",
      nativeAdmission: {
        reasons: [
          {
            kind: "disk",
            freeBytes: 56.5 * gib,
            requiredBytes: 58 * gib,
            basis: "new-pool-storage-overlay-host-reserve",
            existingPoolRequiredBytes: 16 * gib,
          },
        ],
      },
    })
  );
  // The sentence of a Compose-format start, both numbers included.
  expect(refused).toBe(
    "Native start refused (admission_rejected): the native VM was not started. Free disk is 56.5 GiB; the first native start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk space, then run the command again."
  );
  expect(refused).not.toContain("could not be started");

  // A runtime from another release: refused all the same, reasons unread.
  const unread = nativeAuthoredPoolStartReport(
    new NativeRuntimeRequestError({
      message: "Native runtime request failed (admission_rejected).",
      nativeCode: "admission_rejected",
    })
  );
  expect(unread).toStartWith(
    "Native start refused (admission_rejected): the native VM was not started. The runtime did not name its reasons in a form this version reads. Run "
  );
  expect(unread).toEndWith("doctor for the native start capacity check.");
});

test("the report names the runtime's code, that nothing started and the next command", () => {
  const withCode = nativeAuthoredPoolStartReport(
    new NativeRuntimeRequestError({
      message: "Native runtime request failed (recovery_required).",
      nativeCode: "recovery_required",
      nativeCauseCode: "owner_phase",
    })
  );
  expect(withCode).toStartWith(
    "The native runtime could not be started (recovery_required: owner_phase), so this project was not started."
  );
  expect(withCode).toEndWith(
    "doctor for the native runtime's state, then run this command again."
  );
  expect(withCode).not.toContain("\n");

  const pin = nativeAuthoredPoolStartReport(
    new NativeRuntimeRequestError({
      message: "Native runtime request failed (provider_pin_changed).",
      nativeCode: "provider_pin_changed",
    })
  );
  expect(pin).toStartWith(
    "The native runtime could not be started (provider_pin_changed), so this project was not started."
  );

  for (const error of [
    new Error("spawn /private/path failed"),
    new NativeRuntimeRequestError({ message: "no code" }),
    new NativeRuntimeRequestError({
      message: "bad code",
      nativeCode: "Not A Code\n",
    }),
    undefined,
  ]) {
    const plainReport = nativeAuthoredPoolStartReport(error);
    expect(plainReport).toStartWith(
      "The native runtime could not be started, so this project was not started. Run "
    );
    expect(plainReport).not.toContain("/private/path");
    expect(plainReport).not.toContain("Not A Code");
  }
});
