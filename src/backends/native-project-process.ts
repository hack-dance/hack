import { isAbsolute } from "node:path";
import { childEnvironment } from "../lib/child-environment.ts";
import { ClosedCliError } from "../lib/cli-result.ts";
import { startupTimingSpawn } from "../lib/command-timings.ts";
import { isRecord } from "../lib/guards.ts";
import type { NativeProcessRefusal } from "../lib/native-process-wrappers.ts";
import {
  type NativeAuthoredReceipt,
  type NativeAuthoredReview,
  parseNativeAuthoredControl,
  parseNativeAuthoredReady,
  parseNativeAuthoredReceipt,
  parseNativeAuthoredReview,
} from "./native-authored-graph-protocol.ts";
import type { NativeAuthoredStorageTool } from "./native-authored-storage-tool.ts";
import { nativePostStartReclaimEnvironment } from "./native-memory-reclaim.ts";
import { nativePublisherExitNotice } from "./native-project-publications.ts";
import {
  invokeNativeRuntime,
  NATIVE_EXIT_DRAIN_BOUND_MS,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
  nativeFailureNote,
  readNativeStartupFailure,
  rethrowNativeInputFailure,
  writeNativePrivateInput,
} from "./native-runtime-client.ts";
import type { NativeStartupLogTail } from "./native-startup-logs.ts";

const RUN = /^[a-f0-9]{32}$/;
const MAX_OUTPUT = 16 * 1024 * 1024;
const MAX_INPUT = 256 * 1024;

export type NativeExitDiagnostic = {
  readonly exitCode: number;
  /** The first stop requested of a live child before it reported ready. */
  readonly startupInterrupt?: "deadline" | "signal";
  readonly nativeCode?: string;
  /** Bounded cause the runtime allows with `nativeCode`, such as a wrapped stopped runtime. */
  readonly nativeCauseCode?: string;
  /**
   * The runtime's fixed sentence or closed guidance for `nativeCode`, when it
   * gave one (HACK-3012). Value-free: only text the reply decoder admitted.
   */
  readonly nativeMessage?: string;
  /** The service the failure concerns, when the runtime named one. */
  readonly nativeService?: string;
  /** Every service and closed field a process wrapper refused; value-free. */
  readonly processRefusals?: readonly NativeProcessRefusal[];
};

type ProcessOptions = {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly run: string;
  readonly privateInput?: Uint8Array;
  readonly startupTimeoutMs: number;
  readonly signal?: AbortSignal;
  readonly onExitDiagnostic?: (diagnostic: NativeExitDiagnostic) => void;
  /** Value-free publication failure from this exact foreground owner's stream. */
  readonly onPublicationNotice?: (message: string) => void;
  /**
   * Failed services' bounded output from a startup failure reply, before the
   * failure is thrown. It may contain managed values: the callback must redact
   * them before retaining or printing anything and must never persist it.
   * Without a callback the output is discarded.
   */
  readonly onStartupLogs?: (logs: readonly NativeStartupLogTail[]) => void;
  /** Finite frontend hooks intercept the first stop; failed hooks retain the live owner. */
  readonly beforeStop?: () => Promise<boolean>;
  /** No-host frontend stop reuses this original foreground owner; no hook permit. */
  readonly liveStopOwner?: { readonly requested: () => boolean };
  /** Original owner only: emitted after captured exit/drain and group absence. */
  readonly onSettled?: () => undefined | Promise<undefined>;
  readonly forceSignal?: AbortSignal;
  /**
   * With `beforeStop` or `liveStopOwner`, settlement requires the owner's
   * detached group to be absent (default). The Compose-import foreground keeps
   * its final graph inspection as cleanup authority and passes false.
   */
  readonly requireGroupSettlement?: boolean;
  readonly onStopFailure?: () => void;
  /** Durable capture in the existing frontend owner, before private input delivery. */
  readonly onGroup?: (group: number) => Promise<void>;
  /**
   * Test seam: how long after the owned child's observed exit a pipe a
   * descendant still holds keeps being read. Production callers leave it at
   * {@link NATIVE_EXIT_DRAIN_BOUND_MS}; EOF ends the drain earlier.
   */
  readonly exitDrainBoundMs?: number;
};

/**
 * Keep the graph owner supervised by the calling CLI until owned shutdown completes.
 * Startup values travel over stdin only. Readiness is a handshake, not application
 * acceptance; the caller must inspect ownership before publishing a run mapping.
 * Aborted/failed attempts retain native recovery state and are never replayed.
 */
/** One of the owner's own JSON lines, for this run (and phase, when given). */
function ownerFrame(
  line: string,
  kind: string,
  run: string,
  phase?: string
): boolean {
  try {
    const value: unknown = JSON.parse(line);
    return (
      isRecord(value) &&
      value.kind === kind &&
      value.run === run &&
      (phase === undefined || value.phase === phase)
    );
  } catch {
    return false;
  }
}

const READY_SERVICE = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/;
/** The service of this run's `graph_foreground_service_ready` line, else null. */
function serviceReadyFrame(line: string, run: string): string | null {
  try {
    const value: unknown = JSON.parse(line);
    return isRecord(value) &&
      value.kind === "graph_foreground_service_ready" &&
      value.run === run &&
      typeof value.service === "string" &&
      READY_SERVICE.test(value.service)
      ? value.service
      : null;
  } catch {
    return null;
  }
}

export async function serveNativeProjectGraph(
  opts: ProcessOptions & {
    readonly args: readonly string[];
    readonly restore?: boolean;
    /**
     * Return when every service has started (`hack up` without `--wait`). The
     * owner then reports `graph_foreground_started` first: that frame, not the
     * ready one, is what `onReady` waits for, so the startup timer, the stop
     * rule and everything `onReady` does happen at started. The owner's later
     * `graph_foreground_ready` line calls `onAllReady`.
     */
    readonly returnAtStarted?: boolean;
    /**
     * Every service started, in both modes: the owner always reports it. Under
     * `--wait` this runs (awaited) before the ready frame, so the run mapping is
     * saved at started there too; otherwise `onReady` itself runs at started.
     */
    readonly onStarted?: () => Promise<void>;
    readonly onReady: () => Promise<void>;
    /** Every goal met and every route published, after a started return. */
    readonly onAllReady?: () => void;
    /** After a started return, each service that becomes ready, once, until all are. */
    readonly onServiceReady?: (service: string) => void;
    /** A targeted start committed additional route publications. */
    readonly onRoutesAdded?: () => void;
  }
): Promise<number> {
  const started = opts.returnAtStarted === true;
  let startedSeen = false;
  let allReadySeen = false;
  return await serveGraphProcess({
    ...opts,
    command: [
      "graph",
      opts.restore ? "serve-restore" : "serve",
      ...opts.args,
      "--report-started",
      // Only a start that really returns at started records a later failure as
      // "after up returned"; under --wait it is an ordinary startup failure.
      ...(started ? ["--returned-at-started"] : []),
      "--run-id",
      opts.run,
      "--json",
    ],
    readyLimit: 8192,
    strictReady: false,
    isolateOwner: true,
    // After a started return a later failure still reports its log tails.
    startupLogsAfterReady: started,
    ignoreBeforeReady: (line) =>
      nativePublisherExitNotice(line, opts.run) !== null,
    // Under --wait the started line comes first and is handled here.
    ...(started
      ? {}
      : {
          beforeReady: async (line: string) => {
            // Under --wait the per-service lines are not shown: output is as before.
            if (serviceReadyFrame(line, opts.run) !== null) {
              return true;
            }
            if (
              !ownerFrame(
                line,
                "graph_foreground_started",
                opts.run,
                "started-observed"
              ) ||
              startedSeen
            ) {
              return false;
            }
            startedSeen = true;
            await opts.onStarted?.();
            return true;
          },
        }),
    onEvent: (line) => {
      if (started && ownerFrame(line, "graph_foreground_ready", opts.run)) {
        allReadySeen = true;
        opts.onAllReady?.();
        return;
      }
      const ready = serviceReadyFrame(line, opts.run);
      if (ready !== null) {
        if (started && !allReadySeen) {
          opts.onServiceReady?.(ready);
        }
        return;
      }
      if (
        ownerFrame(
          line,
          "graph_foreground_routes_added",
          opts.run,
          "ready-observed"
        )
      ) {
        opts.onRoutesAdded?.();
        return;
      }
      const notice = nativePublisherExitNotice(line, opts.run);
      if (notice) {
        if (opts.onPublicationNotice) {
          opts.onPublicationNotice(notice);
        } else {
          process.stderr.write(`${notice}\n`);
        }
      }
    },
    onReady: async (value) => {
      if (
        !isRecord(value) ||
        value.kind !==
          (started ? "graph_foreground_started" : "graph_foreground_ready") ||
        value.run !== opts.run ||
        (started && value.phase !== "started-observed") ||
        // Under --wait the owner reports started first; ready alone is refused.
        !(started || startedSeen)
      ) {
        throw new ClosedCliError(
          "Native graph readiness identity is invalid or canceled."
        );
      }
      await opts.onReady();
    },
  });
}

/**
 * Native authored source has its own ready/control codec. Authenticate the owner
 * and admitted receipt before the caller can publish a mapping. The callback
 * must recheck its input and `assertRunning` immediately before publication.
 * Completion remains subject to exact native journal inspection by the caller.
 */
export async function serveNativeAuthoredProjectGraph(
  opts: ProcessOptions & {
    readonly sourceFile: string;
    readonly frontendHooks?: boolean;
    readonly storageTool?: NativeAuthoredStorageTool;
    readonly review: NativeAuthoredReview;
    /** Synchronous first-receipt observation before status; grants no publication authority. */
    readonly onReceipt?: (receipt: NativeAuthoredReceipt) => undefined;
    readonly onReady: (
      receipt: NativeAuthoredReceipt,
      assertRunning: () => void,
      refreshRunning: () => Promise<void>,
      publishReady: () => void
    ) => Promise<void>;
  }
): Promise<number> {
  const expected = parseNativeAuthoredReview(opts.review);
  const onReceipt = opts.onReceipt;
  const tool = opts.storageTool;
  const toolArgs = tool
    ? [
        "--storage-witness-tool",
        tool.path,
        "--expect-storage-witness-tool",
        tool.digest,
      ]
    : [];
  if (
    !isAbsolute(opts.sourceFile) ||
    expected.provenance.run !== opts.run ||
    opts.startupTimeoutMs > 300_000
  ) {
    throw new ClosedCliError(
      "Native authored source selection is invalid; values omitted."
    );
  }
  // Capture the pair before awaiting freshness. Rust independently opens and
  // admits these exact bytes before provider state or a storage effect.
  if (tool) {
    await tool.assertFresh();
  }
  return await serveGraphProcess({
    ...opts,
    command: [
      "graph",
      "native",
      opts.frontendHooks ? "frontend-serve" : "serve",
      "--source-file",
      opts.sourceFile,
      "--expect-review",
      expected.review_id,
      "--timeout-seconds",
      String(Math.ceil(opts.startupTimeoutMs / 1000)),
      ...(opts.privateInput ? ["--environment-stdin"] : []),
      ...toolArgs,
      "--json",
    ],
    readyLimit: 64 * 1024,
    strictReady: true,
    onReady: async (value, interrupted, ownerSignal, publishReady) => {
      const receipt = parseNativeAuthoredReady(value, expected);
      // Give the caller an independent copy so it cannot alter status admission.
      // Retain this membership for cleanup even when current readiness later fails.
      const observed: unknown = onReceipt?.(
        parseNativeAuthoredReceipt(receipt)
      );
      if (observed !== undefined) {
        void Promise.resolve(observed).catch(() => undefined);
        throw new Error(
          "Native receipt observation must be synchronous; values omitted."
        );
      }
      const status = await invokeNativeRuntime({
        runtime: opts.runtime,
        cwd: opts.projectRoot,
        args: [
          "graph",
          "native",
          "control",
          "--run-id",
          opts.run,
          "--action",
          "status",
          "--json",
        ],
        timeoutMs: 45_000,
        signal: ownerSignal,
        boundNativeStatusDrain: true,
      });
      const current = parseNativeAuthoredControl(status, receipt, "status");
      const assertRunning = () => {
        if (interrupted() || !nativeSnapshotReady(current)) {
          throw new ClosedCliError(
            "Native graph readiness identity is invalid or canceled."
          );
        }
      };
      assertRunning();
      await opts.onReady(
        current.receipt,
        assertRunning,
        async () => {
          const fresh = parseNativeAuthoredControl(
            await invokeNativeRuntime({
              runtime: opts.runtime,
              cwd: opts.projectRoot,
              args: [
                "graph",
                "native",
                "control",
                "--run-id",
                opts.run,
                "--action",
                "status",
                "--json",
              ],
              timeoutMs: 45_000,
              signal: ownerSignal,
              boundNativeStatusDrain: true,
            }),
            receipt,
            "status"
          );
          if (interrupted() || !nativeSnapshotReady(fresh)) {
            throw new ClosedCliError(
              "Native graph readiness identity changed; values omitted."
            );
          }
        },
        publishReady
      );
    },
  });
}

/** Match the admitted Rust readiness conditions without starting a monitoring loop. */
function nativeSnapshotReady(
  current: ReturnType<typeof parseNativeAuthoredControl>
): boolean {
  return (
    current.receipt.phase === "ready-observed" &&
    current.receipt.failure === undefined &&
    Object.entries(current.receipt.readiness).every(([name, condition]) => {
      const observation = current.observations?.[name];
      if (
        !observation ||
        observation.state === "dead" ||
        (observation.state === "running" && observation.health === "unhealthy")
      ) {
        return false;
      }
      if (condition === "healthy") {
        return (
          observation.state === "running" && observation.health === "healthy"
        );
      }
      const completed =
        observation.state === "exited" && observation.code === 0;
      return condition === "completed"
        ? completed
        : observation.state === "running" || completed;
    })
  );
}

function assertProcessSelection(opts: ProcessOptions): void {
  const exitDrainBoundMs = opts.exitDrainBoundMs ?? NATIVE_EXIT_DRAIN_BOUND_MS;
  if (
    !(RUN.test(opts.run) && Number.isSafeInteger(opts.startupTimeoutMs)) ||
    opts.startupTimeoutMs < 1 ||
    !(Number.isSafeInteger(exitDrainBoundMs) && exitDrainBoundMs >= 1) ||
    // The graph start budget (at most 600 s) plus the frontend's slack.
    opts.startupTimeoutMs > 615_000 ||
    (opts.privateInput?.byteLength ?? 0) > MAX_INPUT ||
    canceledAtEntry(opts)
  ) {
    throw new ClosedCliError(
      "Native graph startup input is invalid or canceled."
    );
  }
}

function canceledAtEntry(opts: ProcessOptions): boolean {
  return opts.signal?.aborted === true || opts.forceSignal?.aborted === true;
}

async function serveGraphProcess(
  opts: ProcessOptions & {
    readonly command: readonly string[];
    readonly readyLimit: number;
    readonly strictReady: boolean;
    /** Compose ownership is independent of readiness framing and optional hooks. */
    readonly isolateOwner?: boolean;
    readonly onEvent?: (line: string) => void;
    readonly ignoreBeforeReady?: (line: string) => boolean;
    readonly beforeReady?: (line: string) => Promise<boolean>;
    /** Report startup log tails even after the ready frame (a started return). */
    readonly startupLogsAfterReady?: boolean;
    readonly onReady: (
      value: unknown,
      interrupted: () => boolean,
      ownerSignal: AbortSignal,
      publishReady: () => void
    ) => Promise<void>;
  }
): Promise<number> {
  assertProcessSelection(opts);
  const environment: Record<string, string> = {};
  for (const key of ["PATH", "HOME", "TMPDIR", "USER", "LOGNAME"]) {
    const value = process.env[key];
    if (value !== undefined) {
      environment[key] = value;
    }
  }
  Object.assign(environment, nativePostStartReclaimEnvironment(opts.command));
  const child = startupTimingSpawn(
    [
      opts.runtime.binary,
      "--candidate-root",
      opts.runtime.home,
      ...opts.command,
    ],
    {
      cwd: opts.projectRoot,
      env: childEnvironment(environment),
      stdin: opts.privateInput ? "pipe" : "ignore",
      stdout: "pipe",
      stderr: "pipe",
      // Compose owners and their port publishers must outlive the terminal's
      // group interrupt until this frontend requests owned cleanup. Hooks are
      // optional; their presence must not decide process ownership.
      detached:
        opts.isolateOwner === true ||
        opts.beforeStop !== undefined ||
        opts.liveStopOwner !== undefined,
    }
  );
  // Descendants may inherit a pipe after the owned receiver exits. Its exit,
  // not unrelated writers' EOF, bounds draining (see NATIVE_EXIT_DRAIN_BOUND_MS);
  // final graph inspection remains the caller's authority for cleanup,
  // regardless of a successful exit code.
  const drain = new AbortController();
  const owner = new AbortController();
  let drainTimer: ReturnType<typeof setTimeout> | undefined;
  void child.exited.then(() => {
    owner.abort();
    drainTimer = setTimeout(
      () => drain.abort(),
      opts.exitDrainBoundMs ?? NATIVE_EXIT_DRAIN_BOUND_MS
    );
  });
  const failureCodes = readNativeStartupFailure(child.stderr, drain.signal);
  const failureCode = failureCodes.then((failure) => failure?.code);
  let ready = false;
  let canceled = false;
  let timedOut = false;
  let killTimer: ReturnType<typeof setTimeout> | undefined;
  let startupInterrupt: NativeExitDiagnostic["startupInterrupt"];
  const terminate = (trigger?: NativeExitDiagnostic["startupInterrupt"]) => {
    if (child.exitCode !== null) {
      return;
    }
    // A timer that fires during settlement must not relabel a prior stop.
    if (!ready && killTimer === undefined) {
      startupInterrupt = trigger;
    }
    child.kill("SIGTERM");
    killTimer ??= setTimeout(() => {
      if (child.exitCode === null) {
        child.kill("SIGKILL");
      }
    }, NATIVE_GRAPH_OWNER_STOP_ALLOWANCE_MS);
  };
  const stopFailure = () => {
    try {
      void Promise.resolve(opts.onStopFailure?.()).catch(() => undefined);
    } catch {
      /* observation only */
    }
  };
  let stopping: Promise<void> | undefined;
  const force = () => {
    canceled = true;
    owner.abort();
    terminate("signal");
  };
  const abort = () => {
    if (!(ready && (opts.beforeStop || opts.liveStopOwner?.requested()))) {
      force();
      return;
    }
    if (stopping) {
      return;
    }
    stopping = (async () => {
      try {
        if (
          opts.beforeStop
            ? await opts.beforeStop()
            : opts.liveStopOwner?.requested()
        ) {
          terminate();
        } else {
          stopFailure();
        }
      } catch {
        stopFailure();
      }
    })();
  };
  opts.forceSignal?.addEventListener("abort", force, { once: true });
  opts.signal?.addEventListener("abort", abort, { once: true });
  if (opts.signal?.aborted) {
    abort();
  }
  if (opts.forceSignal?.aborted) {
    force();
  }
  const startupTimer = setTimeout(() => {
    timedOut = true;
    owner.abort();
    terminate("deadline");
  }, opts.startupTimeoutMs);
  try {
    await opts.onGroup?.(child.pid);
    const inputFailure = await writeNativePrivateInput(
      child.stdin,
      opts.privateInput
    );
    ready = await consumeGraphOutput({
      output: child.stdout,
      signal: drain.signal,
      readyLimit: opts.readyLimit,
      strictReady: opts.strictReady,
      onEvent: opts.onEvent,
      ignoreBeforeReady: opts.ignoreBeforeReady,
      beforeReady: opts.beforeReady,
      interrupted: () =>
        canceled ||
        timedOut ||
        inputFailure !== undefined ||
        (opts.strictReady && child.exitCode !== null),
      onReady: async (value, interrupted) => {
        await opts.onReady(value, interrupted, owner.signal, () => {
          if (interrupted()) {
            throw new ClosedCliError(
              "Native graph publication interrupted; values omitted."
            );
          }
          ready = true;
          clearTimeout(startupTimer);
        });
        ready = true;
        clearTimeout(startupTimer);
      },
    });
    const code = await child.exited;
    const failure = await failureCode;
    await reportStartupLogs(
      opts,
      ready && opts.startupLogsAfterReady !== true,
      failureCodes
    );
    rethrowNativeInputFailure(inputFailure, {
      interrupted: timedOut || canceled,
      code,
      nativeCode: failure,
    });
    if (timedOut || canceled || !ready) {
      throw interruptedStartup(await failureCodes);
    }
    return code;
  } finally {
    clearTimeout(startupTimer);
    opts.signal?.removeEventListener("abort", abort);
    opts.forceSignal?.removeEventListener("abort", force);
    await stopping;
    if (child.exitCode === null) {
      terminate();
      await child.exited;
    }
    if (killTimer) {
      clearTimeout(killTimer);
    }
    const exitCode = await child.exited;
    const failure = await failureCodes;
    clearTimeout(drainTimer);
    drain.abort();
    try {
      opts.onExitDiagnostic?.({
        ...exitDiagnostic(exitCode, failure),
        ...(startupInterrupt ? { startupInterrupt } : {}),
      });
    } catch {
      // Observation must never replace the startup result or cleanup authority.
    }
    if (requiresGroupSettlement(opts)) {
      await requireGroupAbsent(child.pid);
    }
    await opts.onSettled?.();
  }
}

/** The value-free diagnostic of a graph owner's exit: its codes and closed detail. */
function exitDiagnostic(
  exitCode: number,
  failure: Awaited<ReturnType<typeof readNativeStartupFailure>>
): NativeExitDiagnostic {
  return {
    exitCode,
    ...(failure?.code ? { nativeCode: failure.code } : {}),
    ...(failure?.causeCode ? { nativeCauseCode: failure.causeCode } : {}),
    ...(failure?.message ? { nativeMessage: failure.message } : {}),
    ...(failure?.service ? { nativeService: failure.service } : {}),
    ...(failure?.processRefusals
      ? { processRefusals: failure.processRefusals }
      : {}),
  };
}

function requiresGroupSettlement(opts: ProcessOptions): boolean {
  return (
    (opts.beforeStop !== undefined || opts.liveStopOwner !== undefined) &&
    opts.requireGroupSettlement !== false
  );
}

/** Pass a failed startup's bounded output to the caller; ready owners report none. */
async function reportStartupLogs(
  opts: ProcessOptions,
  ready: boolean,
  failure: Promise<
    { readonly startupLogs?: readonly NativeStartupLogTail[] } | undefined
  >
): Promise<void> {
  const logs = (await failure)?.startupLogs;
  if (ready || !logs) {
    return;
  }
  try {
    opts.onStartupLogs?.(logs);
  } catch {
    // Observation must never replace the startup result or cleanup authority.
  }
}

/** Closed startup failure with the runtime's bounded code and value-free note. */
function interruptedStartup(
  failure: Awaited<ReturnType<typeof readNativeStartupFailure>>
): Error {
  return new NativeRuntimeRequestError({
    message: `Native graph startup was interrupted or failed${failure ? ` (${failure.code})` : ""}; inspect owned state before retrying.${failure ? nativeFailureNote(failure) : ""}`,
    nativeCode: failure?.code,
    nativeMessage: failure?.message,
    nativeService: failure?.service,
  });
}

/**
 * How long a graph owner's graceful stop may take before last-resort
 * termination: native cleanup permits a 120-second control request, including
 * graceful stops, and the owner is kept alive through that budget. Its frontend
 * settles the stopped owner within the same allowance (HACK-2797).
 */
export const NATIVE_GRAPH_OWNER_STOP_ALLOWANCE_MS = 130_000;

/** An attached finite-hook owner must not retire while its captured detached group is present.
 * Unknown permission or lifetime is a refusal, never a signal to a later/reused group.
 */
async function requireGroupAbsent(group: number): Promise<void> {
  for (let attempt = 0; attempt < 20; attempt++) {
    try {
      process.kill(-group, 0);
    } catch (error) {
      if (isRecord(error) && error.code === "ESRCH") {
        return;
      }
      throw error;
    }
    await Bun.sleep(50);
  }
  throw new ClosedCliError(
    "Native foreground child group settlement is unknown; values omitted."
  );
}

type GraphOutputOptions = {
  readonly output: ReadableStream<Uint8Array>;
  readonly signal: AbortSignal;
  readonly readyLimit: number;
  readonly strictReady: boolean;
  readonly onEvent?: (line: string) => void;
  readonly ignoreBeforeReady?: (line: string) => boolean;
  /** Consume one frame before the ready frame (awaited); true when it did. */
  readonly beforeReady?: (line: string) => Promise<boolean>;
  readonly interrupted: () => boolean;
  readonly onReady: (
    value: unknown,
    interrupted: () => boolean
  ) => Promise<void>;
};

async function consumeGraphOutput(opts: GraphOutputOptions): Promise<boolean> {
  const frames = graphOutputFrames(opts);
  const reader = opts.output.getReader();
  const cancel = () => {
    void reader.cancel().catch(() => undefined);
  };
  opts.signal.addEventListener("abort", cancel, { once: true });
  if (opts.signal.aborted) {
    cancel();
  }
  let total = 0;
  try {
    while (true) {
      const chunk = await reader.read();
      if (chunk.done) {
        break;
      }
      total += chunk.value.byteLength;
      if (total > MAX_OUTPUT) {
        throw new ClosedCliError(
          "Native graph control output exceeded its budget."
        );
      }
      await frames.push(chunk.value);
    }
  } finally {
    opts.signal.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
  return frames.ready();
}

/** Early notices grant no readiness; later notices may share or span chunks. */
function graphOutputFrames(opts: GraphOutputOptions) {
  let ready = false;
  let line = "";
  const decoder = new TextDecoder("utf-8", { fatal: true });
  async function acceptFrame(frame: string): Promise<void> {
    if (
      (ready || opts.strictReady) &&
      Buffer.byteLength(frame) > opts.readyLimit
    ) {
      throw new ClosedCliError(
        "Native graph control response exceeded its budget."
      );
    }
    if (ready) {
      opts.onEvent?.(frame);
    } else if (opts.beforeReady && (await opts.beforeReady(frame))) {
      // A frame the caller handles before readiness (the started line under --wait).
    } else if (!ignoreStartupNotice(opts, frame)) {
      await acceptGraphReady({ ...opts, line: frame });
      ready = true;
    }
  }
  return {
    ready: () => ready,
    push: async (chunk: Uint8Array) => {
      if (ready && !opts.onEvent) {
        return;
      }
      line += decoder.decode(chunk, { stream: true });
      let end = line.indexOf("\n");
      while (end >= 0) {
        const frame = line.slice(0, end);
        await acceptFrame(frame);
        if (!opts.onEvent) {
          line = "";
          return;
        }
        line = line.slice(end + 1);
        end = line.indexOf("\n");
      }
      if (readyFrameSize(line, opts.strictReady) > opts.readyLimit) {
        throw new ClosedCliError(
          "Native graph readiness response exceeded its budget."
        );
      }
    },
  };
}

function ignoreStartupNotice(opts: GraphOutputOptions, frame: string): boolean {
  return (
    Buffer.byteLength(frame) <= opts.readyLimit &&
    opts.ignoreBeforeReady?.(frame) === true
  );
}

function readyFrameSize(line: string, strict: boolean): number {
  return strict ? Buffer.byteLength(line) : line.length;
}

async function acceptGraphReady(opts: {
  readonly line: string;
  readonly strictReady: boolean;
  readonly interrupted: () => boolean;
  readonly onReady: (
    value: unknown,
    interrupted: () => boolean
  ) => Promise<void>;
}): Promise<void> {
  let value: unknown;
  try {
    value = JSON.parse(opts.line);
  } catch {
    throw new ClosedCliError("Native graph readiness response is invalid.");
  }
  if (opts.interrupted()) {
    throw new ClosedCliError(
      "Native graph readiness identity is invalid or canceled."
    );
  }
  await opts.onReady(value, opts.interrupted);
  if (opts.strictReady && opts.interrupted()) {
    throw new ClosedCliError(
      "Native graph readiness identity is invalid or canceled."
    );
  }
}
