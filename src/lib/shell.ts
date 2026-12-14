import {
  childEnvironment,
  hackReexecEnvironment,
} from "./child-environment.ts";
import {
  beginNativeCpuChild,
  nativeCpuCommandCategory,
} from "./native-cpu-diagnostics.ts";
import { type OutputSink, pumpOutput } from "./output-sink.ts";
import { boundedTimeoutMs } from "./process-deadline.ts";
import { waitForOwnedProcessGroupSettlement } from "./process-group-settlement.ts";
import { readSubprocessResourceUsage } from "./process-resource-usage.ts";
import { hasControllingTerminal } from "./tty-process-group.ts";

export interface ExecResult {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}

export interface ExecOptions {
  readonly cwd?: string;
  readonly env?: Record<string, string>;
  /** Inherited variables to drop from the child env (before `env` applies). */
  readonly unsetEnvKeys?: readonly string[];
  readonly stdin?: "inherit" | "pipe" | "ignore" | Blob;
  readonly timeoutMs?: number;
  /** Called after the command has been dispatched to an owned subprocess. */
  readonly onSpawn?: () => void;
  /**
   * Capture stdout as raw bytes under this budget. `stdout` is then
   * latin1-decoded (one char per byte, so `Buffer.from(stdout, "latin1")`
   * restores the exact bytes). Past the budget the child is killed and the
   * result reports exit 125 with empty stdout; nothing beyond the budget is
   * held in memory.
   */
  readonly maxStdoutBytes?: number;
  /** Opt-in bounded stderr capture; both streams are drained concurrently. */
  readonly maxStderrBytes?: number;
  /** Forward OS cancellation to the owned capture group and await settlement. */
  readonly forwardSignals?: boolean;
}

/** Exit code `exec` reports when `maxStdoutBytes` was exceeded. */
export const EXEC_STDOUT_OVERFLOW_EXIT = 125;

class StdoutOverflow extends Error {}

/**
 * Build the child env from the CURRENT `process.env` plus overrides.
 *
 * Always returns an explicit env (never undefined): `Bun.spawn` without an
 * env resolves argv[0] against the PATH snapshot captured at process
 * startup, which ignores runtime PATH changes — the same pitfall
 * `findExecutableInPath` documents. Passing the live env keeps child
 * behavior identical for normal runs while honoring runtime PATH.
 */
function buildSpawnEnv(
  override: Record<string, string> | undefined,
  unsetKeys: readonly string[] = [],
  hackReexec = false
): Record<string, string> {
  if (hackReexec) {
    const base = hackReexecEnvironment();
    for (const key of unsetKeys) {
      delete base[key];
    }
    return hackReexecEnvironment({ ...base, ...override });
  }
  return childEnvironment(process.env, override, unsetKeys);
}

export async function exec(
  cmd: readonly string[],
  opts: ExecOptions = {}
): Promise<ExecResult> {
  // Within a process deadline (withProcessDeadline), never outlive it, and
  // start nothing once it has passed.
  const timeoutMs = boundedTimeoutMs(opts.timeoutMs);
  if (timeoutMs !== undefined && timeoutMs <= 0) {
    return { exitCode: 124, stdout: "", stderr: "" };
  }
  if (opts.maxStderrBytes !== undefined || opts.forwardSignals) {
    return await execBoundedOwned(cmd, opts, timeoutMs);
  }
  const proc = Bun.spawn([...cmd], {
    cwd: opts.cwd,
    env: buildSpawnEnv(opts.env, opts.unsetEnvKeys),
    stdin: opts.stdin ?? "inherit",
    stdout: "pipe",
    stderr: "pipe",
    detached: timeoutMs !== undefined,
  });
  opts.onSpawn?.();

  const timeout = installSubprocessTimeout({
    pid: proc.pid,
    timeoutMs,
  });
  const observeCpu = beginNativeCpuChild(proc, nativeCpuCommandCategory(cmd));

  const limit = opts.maxStdoutBytes;
  let overflowed = false;
  const stderrRead = streamToText(proc.stderr);
  let stdoutText = "";
  if (limit === undefined) {
    stdoutText = await streamToText(proc.stdout);
  } else {
    try {
      const bytes = await readBoundedStream(
        proc.stdout,
        limit,
        undefined,
        () => {
          throw new StdoutOverflow();
        }
      );
      stdoutText = Buffer.from(bytes).toString("latin1");
    } catch (error) {
      if (!(error instanceof StdoutOverflow)) {
        throw error;
      }
      overflowed = true;
      proc.kill("SIGKILL");
    }
  }
  const stderrText = await stderrRead;
  const exitCode = await proc.exited;
  observeCpu(exitCode);
  timeout.dispose();

  if (overflowed) {
    return {
      exitCode: EXEC_STDOUT_OVERFLOW_EXIT,
      stdout: "",
      stderr: stderrText,
    };
  }
  return {
    exitCode: timeout.didTimeout() ? 124 : exitCode,
    stdout: stdoutText,
    stderr: stderrText,
  };
}

/** New bounded-capture callers own the child group and never infer absence from a failed probe. */
async function execBoundedOwned(
  cmd: readonly string[],
  opts: ExecOptions,
  timeoutMs: number | undefined
): Promise<ExecResult> {
  const abort = new AbortController();
  const proc = Bun.spawn([...cmd], {
    cwd: opts.cwd,
    env: buildSpawnEnv(opts.env, opts.unsetEnvKeys),
    stdin: opts.stdin ?? "ignore",
    stdout: "pipe",
    stderr: "pipe",
    detached: true,
  });
  opts.onSpawn?.();
  let exited = false;
  let failedCapture = false;
  let drainTimer: ReturnType<typeof setTimeout> | undefined;
  const timeout = installSubprocessTimeout({ pid: proc.pid, timeoutMs });
  const cancellation = installSubprocessSignalForwarding({
    pid: proc.pid,
    forwardSignals: opts.forwardSignals === true,
  });
  const observeCpu = beginNativeCpuChild(proc, nativeCpuCommandCategory(cmd));
  const failCapture = () => {
    failedCapture = true;
    if (!exited && proc.exitCode === null) {
      try {
        process.kill(-proc.pid, "SIGKILL");
      } catch {
        proc.kill("SIGKILL");
      }
    }
    abort.abort();
  };
  const capture = async (
    stream: ReadableStream<Uint8Array>,
    limit: number
  ): Promise<string> => {
    try {
      const bytes = await readBoundedStream(stream, limit, abort.signal, () => {
        failCapture();
        throw new StdoutOverflow();
      });
      return Buffer.from(bytes).toString("latin1");
    } catch {
      failCapture();
      return "";
    }
  };
  const stdout = capture(proc.stdout, opts.maxStdoutBytes ?? 65_536);
  const stderr = capture(proc.stderr, opts.maxStderrBytes ?? 4096);
  const completion = (async () => {
    try {
      const code = await proc.exited;
      observeCpu(code);
      return code;
    } finally {
      exited = true;
      timeout.dispose();
      cancellation.dispose();
      drainTimer = setTimeout(failCapture, 200);
    }
  })();
  try {
    const [code, stdoutText, stderrText] = await Promise.all([
      completion,
      stdout,
      stderr,
    ]);
    if (
      (failedCapture ||
        timeout.didTimeout() ||
        cancellation.exitCode() !== null) &&
      !(await waitForOwnedProcessGroupSettlement({ processGroupId: proc.pid }))
    ) {
      throw new Error(
        "Captured subprocess group settlement could not be confirmed. Values omitted."
      );
    }
    let exitCode = failedCapture ? EXEC_STDOUT_OVERFLOW_EXIT : code;
    if (timeout.didTimeout()) {
      exitCode = 124;
    }
    exitCode = cancellation.exitCode() ?? exitCode;
    return {
      exitCode,
      stdout: failedCapture ? "" : stdoutText,
      stderr: failedCapture ? "" : stderrText,
    };
  } finally {
    clearTimeout(drainTimer);
    timeout.dispose();
    cancellation.dispose();
    abort.abort();
    if (!exited && proc.exitCode === null) {
      failCapture();
    }
    await Promise.allSettled([completion, stdout, stderr]);
  }
}

export interface RunOptions {
  /** Deliberate Hack re-exec only: retain credentials needed to decrypt layers. */
  readonly hackReexec?: boolean;
  readonly cwd?: string;
  readonly env?: Record<string, string>;
  /** Remove explicitly unset authored destinations from the inherited host environment. */
  readonly unsetEnvKeys?: readonly string[];
  readonly stdin?: "inherit" | "pipe" | "ignore";
  /**
   * Route the child's stdout to THIS process's stderr (fd 2). Used by
   * `--json` code paths where stdout must stay a single parseable
   * envelope while subprocess output remains visible to humans. Ignore output
   * when an owned mutation would disclose private resource identities.
   */
  readonly stdout?: "inherit" | "stderr" | "ignore";
  readonly stderr?: "inherit" | "ignore";
  /**
   * Send the child's stdout and stderr to this sink, chunk by chunk, instead
   * of this process's streams; it takes precedence over `stdout` and
   * `stderr`. `run` returns only after both streams end, or after
   * OUTPUT_DRAIN_GRACE_MS once the command settles if a descendant still
   * holds them. Works with and without a terminal group.
   */
  readonly outputSink?: OutputSink;
  /**
   * Like `outputSink`, but pipes only stderr so stdout stays inherited (or
   * routed to fd 2 via `stdout: "stderr"`). Ignored when `outputSink` is set.
   */
  readonly stderrSink?: OutputSink;
  /** Non-TTY owner-supplied descriptors. The caller holds them through settlement;
   * run captures numbers synchronously and never reopens names or closes the FDs. */
  readonly privateIo?: {
    readonly stdin: number;
    readonly stdout: number;
    readonly stderr: number;
  };
  readonly timeoutMs?: number;
  /** Forward cancellation to an owned command process group, preserving TTY input. */
  readonly forwardSignals?: boolean;
  /** Refuse cancellation settlement until the captured group has no live members.
   * Opt-in for startup phases whose owner must keep its project lock through cleanup. */
  readonly settleProcessGroupOnCancel?: boolean;
  /**
   * Cancel the same owned process group as OS forwarding. Pre-aborted admission
   * returns 143 without spawning or invoking observations. The reason is private.
   */
  readonly signal?: AbortSignal;
  /** Synchronous admission after awaited setup, immediately before spawning. */
  readonly beforeSpawn?: () => void;
  readonly onSpawn?: (event: {
    readonly pid: number;
    readonly ownsProcessGroup: boolean;
    readonly processGroupId?: number;
    /** One-use continuation for a caller's fixed pre-exec STOP handshake.
     * Uses only the captured live child; never signals a former process group. */
    readonly resumeSuspended?: () => boolean;
  }) => Promise<void>;
  readonly onExit?: (event: RunExitEvent) => Promise<void>;
}

export type RunExitEvent = {
  readonly finishedAt: string;
  readonly exitCode: number;
  readonly timedOut: boolean;
  readonly cancelled: boolean;
  readonly cpuTimeMs: number | null;
  readonly maxRssBytes: number | null;
};

export async function run(
  cmd: readonly string[],
  opts: RunOptions = {}
): Promise<number> {
  const options = {
    ...opts,
    env: opts.env ? { ...opts.env } : undefined,
    unsetEnvKeys: opts.unsetEnvKeys ? [...opts.unsetEnvKeys] : undefined,
    privateIo: opts.privateIo ? { ...opts.privateIo } : undefined,
  };
  const command = [...cmd];
  if (
    options.privateIo &&
    (options.forwardSignals === true ||
      !(
        typeof options.timeoutMs === "number" &&
        Number.isFinite(options.timeoutMs) &&
        options.timeoutMs > 0
      ) ||
      ![
        options.privateIo.stdin,
        options.privateIo.stdout,
        options.privateIo.stderr,
      ].every((fd) => Number.isInteger(fd) && fd >= 0 && fd <= 2_147_483_647))
  ) {
    throw new Error(
      "Private subprocess descriptors require a non-TTY owned invocation."
    );
  }
  const signal = options.signal;
  if (signal?.aborted) {
    return 143;
  }
  const beforeSpawn = options.beforeSpawn;
  let capturedGroup: number | undefined;
  const onSpawn: RunOptions["onSpawn"] = async (event) => {
    if (event.ownsProcessGroup) {
      capturedGroup = event.processGroupId ?? event.pid;
    }
    await options.onSpawn?.(event);
  };
  const onExit = async (event: RunExitEvent) => {
    if (
      options.settleProcessGroupOnCancel &&
      (event.cancelled || event.timedOut) &&
      (capturedGroup === undefined ||
        !(await waitForOwnedProcessGroupSettlement({
          processGroupId: capturedGroup,
        })))
    ) {
      throw new Error(
        "Cancelled subprocess group settlement could not be confirmed; no successful startup result was recorded. Values omitted."
      );
    }
    await options.onExit?.(event);
  };
  if (
    options.forwardSignals &&
    (process.stdin.isTTY || hasControllingTerminal())
  ) {
    const { runWithTerminalGroup } = await import("./tty-run.ts");
    const output = sinkPump(options.outputSink, options.stderrSink);
    try {
      return await runWithTerminalGroup({
        command,
        cwd: options.cwd,
        hackReexec: options.hackReexec,
        env: buildSpawnEnv(
          options.env,
          options.unsetEnvKeys,
          options.hackReexec
        ),
        stdout: options.stdout,
        stderr: options.stderr,
        stdin: options.stdin,
        timeoutMs: options.timeoutMs,
        signal,
        beforeSpawn,
        onSpawn,
        onExit,
        // The supervisor's pipes, which the command it starts inherits.
        onOutput: options.outputSink ? output.attach : undefined,
        onStderr:
          !options.outputSink && options.stderrSink
            ? (stderr) => output.attach?.({ stdout: null, stderr })
            : undefined,
      });
    } finally {
      await output.settle();
    }
  }
  const ownsProcessGroup =
    options.timeoutMs !== undefined ||
    options.forwardSignals === true ||
    signal !== undefined;
  beforeSpawn?.();
  if (signal?.aborted) {
    return 143;
  }
  const proc = Bun.spawn(command, {
    cwd: options.cwd,
    env: buildSpawnEnv(options.env, options.unsetEnvKeys, options.hackReexec),
    stdin: options.privateIo?.stdin ?? options.stdin ?? "inherit",
    ...childOutput(options),
    detached: ownsProcessGroup,
  });
  // Read from the first moment, so a chatty child never fills its pipe.
  const output = sinkPump(options.outputSink, options.stderrSink);
  output.attach?.(proc);
  const observeCpu = beginNativeCpuChild(
    proc,
    nativeCpuCommandCategory(command)
  );
  const timeout = installSubprocessTimeout({
    pid: proc.pid,
    timeoutMs: options.timeoutMs,
  });
  const cancellation =
    options.forwardSignals || signal
      ? installSubprocessSignalForwarding({
          pid: proc.pid,
          forwardSignals: options.forwardSignals === true,
          signal,
        })
      : null;
  // Observe completion immediately: diagnostic setup must not keep deadlines armed
  // after the command has exited. Record callbacks still finish in spawn/exit order.
  let originalExited = false;
  const completion = (async (): Promise<RunExitEvent> => {
    try {
      const exitCode = await proc.exited;
      originalExited = true;
      const diagnosticUsage = observeCpu(exitCode);
      const code =
        cancellation?.exitCode() ?? (timeout.didTimeout() ? 124 : exitCode);
      const usage = options.onExit
        ? (diagnosticUsage ?? readSubprocessResourceUsage(proc))
        : { cpuTimeMs: null, maxRssBytes: null };
      return {
        finishedAt: new Date().toISOString(),
        exitCode: code,
        timedOut: timeout.didTimeout(),
        cancelled: cancellation?.exitCode() != null,
        ...usage,
      };
    } finally {
      originalExited = true;
      timeout.dispose();
      cancellation?.dispose();
    }
  })();
  let resumed = false;
  const resumeSuspended = () => {
    if (
      !options.privateIo ||
      resumed ||
      originalExited ||
      proc.exitCode !== null
    ) {
      return false;
    }
    resumed = true;
    try {
      // Bun 1.4.2's Subprocess.kill(SIGCONT) does not resume a stopped child on
      // macOS. Delivery remains inside this original owner, to its captured PID
      // before observed completion; no saved/reacquired PID or group is used.
      process.kill(proc.pid, "SIGCONT");
      return true;
    } catch {
      return false;
    }
  };
  try {
    const [result] = await Promise.all([
      completion,
      onSpawn({ pid: proc.pid, ownsProcessGroup, resumeSuspended }),
    ]);
    await onExit(result);
    return result.exitCode;
  } finally {
    await output.settle();
  }
}

/** The non-terminal child's stdout and stderr targets. */
function childOutput(options: RunOptions): {
  readonly stdout: "inherit" | "ignore" | "pipe" | number;
  readonly stderr: "inherit" | "ignore" | "pipe" | number;
} {
  if (options.outputSink) {
    return {
      stdout: options.privateIo?.stdout ?? "pipe",
      stderr: options.privateIo?.stderr ?? "pipe",
    };
  }
  const stdout =
    options.privateIo?.stdout ??
    (options.stdout === "stderr" ? 2 : (options.stdout ?? "inherit"));
  if (options.stderrSink) {
    return {
      stdout,
      stderr: options.privateIo?.stderr ?? "pipe",
    };
  }
  return {
    stdout,
    stderr: options.privateIo?.stderr ?? options.stderr ?? "inherit",
  };
}

/**
 * Feeds a child's piped streams into `sink` once attached; `settle` waits for
 * them as pumpOutput describes. Without a sink, nothing attaches.
 */
function sinkPump(
  outputSink: OutputSink | undefined,
  stderrSink?: OutputSink | undefined
): {
  readonly attach?: (streams: {
    readonly stdout: unknown;
    readonly stderr: unknown;
  }) => void;
  settle(): Promise<void>;
} {
  const sink = outputSink ?? stderrSink;
  if (!sink) {
    return { settle: async () => undefined };
  }
  const stderrOnly = outputSink === undefined;
  let pump: ReturnType<typeof pumpOutput> | undefined;
  return {
    attach: ({ stdout, stderr }) => {
      if (!(stderr instanceof ReadableStream)) {
        return;
      }
      if (stderrOnly) {
        pump = pumpOutput({ stderr, sink });
      } else if (stdout instanceof ReadableStream) {
        pump = pumpOutput({ stdout, stderr, sink });
      }
    },
    settle: async () => {
      await pump?.settle();
    },
  };
}

/** Detached noninteractive children keep cancellation scoped to their group. */
function installSubprocessSignalForwarding(opts: {
  readonly pid: number;
  readonly forwardSignals: boolean;
  readonly signal?: AbortSignal;
}): {
  readonly dispose: () => void;
  readonly exitCode: () => number | null;
} {
  let exitCode: number | null = null;
  let active = true;
  let forceKillTimer: ReturnType<typeof setTimeout> | null = null;
  const send = (signal: NodeJS.Signals): void => {
    try {
      process.kill(-opts.pid, signal);
    } catch {
      // The owned group may already have exited.
    }
  };
  const cancel = (signal: "SIGINT" | "SIGTERM"): void => {
    if (exitCode !== null) {
      send("SIGKILL");
      return;
    }
    exitCode = signal === "SIGINT" ? 130 : 143;
    send(signal);
    forceKillTimer = setTimeout(() => send("SIGKILL"), 2000);
  };
  const onInterrupt = (): void => cancel("SIGINT");
  const onTerminate = (): void => cancel("SIGTERM");
  const onAbort = (): void => {
    // A caller's earlier OS handler may abort this signal in the same dispatch.
    // Let the existing OS owner retain SIGINT's 130 before generic abort's 143.
    queueMicrotask(() => {
      if (active && exitCode === null) {
        onTerminate();
      }
    });
  };
  if (opts.forwardSignals) {
    process.on("SIGINT", onInterrupt);
    process.on("SIGTERM", onTerminate);
  }
  opts.signal?.addEventListener("abort", onAbort, { once: true });
  if (opts.signal?.aborted) {
    onAbort();
  }
  return {
    exitCode: () => exitCode,
    dispose: () => {
      if (!active) {
        return;
      }
      active = false;
      process.off("SIGINT", onInterrupt);
      process.off("SIGTERM", onTerminate);
      opts.signal?.removeEventListener("abort", onAbort);
      if (forceKillTimer) {
        clearTimeout(forceKillTimer);
      }
      if (exitCode !== null) {
        send("SIGKILL");
      }
    },
  };
}

function installSubprocessTimeout(opts: {
  readonly pid: number;
  readonly timeoutMs: number | undefined;
}): { readonly dispose: () => void; readonly didTimeout: () => boolean } {
  let timedOut = false;
  if (opts.timeoutMs === undefined) {
    return { dispose: () => undefined, didTimeout: () => false };
  }
  let forceKillTimer: ReturnType<typeof setTimeout> | null = null;
  const signalProcessGroup = (signal: NodeJS.Signals): void => {
    try {
      process.kill(-opts.pid, signal);
    } catch {
      try {
        process.kill(opts.pid, signal);
      } catch {
        return;
      }
    }
  };
  let disposed = false;
  const timer = setTimeout(() => {
    timedOut = true;
    signalProcessGroup("SIGTERM");
    forceKillTimer = setTimeout(() => signalProcessGroup("SIGKILL"), 2000);
  }, opts.timeoutMs);
  return {
    dispose: () => {
      if (disposed) {
        return;
      }
      disposed = true;
      clearTimeout(timer);
      if (forceKillTimer) {
        clearTimeout(forceKillTimer);
        // The direct child may honor SIGTERM before its descendants do. Once
        // the child exits, finish cleaning the detached process group instead
        // of cancelling the only pending SIGKILL and orphaning descendants.
        signalProcessGroup("SIGKILL");
      }
    },
    didTimeout: () => timedOut,
  };
}

async function streamToText(
  stream: ReadableStream<Uint8Array> | null
): Promise<string> {
  if (!stream) {
    return "";
  }
  return await new Response(stream).text();
}

/**
 * Collect a readable stream into memory under a byte budget. `onOverflow` is
 * the caller's own closed refusal and must throw once `limit` is exceeded; it
 * never receives stream content. The reader is cancelled on abort, on overflow
 * and after completion so a stopped child never blocks on a full pipe, and the
 * stream lock is always released. The returned bytes are a fresh copy.
 */
export async function readBoundedStream(
  stream: ReadableStream<Uint8Array>,
  limit: number,
  signal: AbortSignal | undefined,
  onOverflow: () => never
): Promise<Uint8Array> {
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  const cancel = () => {
    void reader.cancel().catch(() => undefined);
  };
  signal?.addEventListener("abort", cancel, { once: true });
  if (signal?.aborted) {
    cancel();
  }
  try {
    while (true) {
      const next = await reader.read();
      if (next.done) {
        break;
      }
      size += next.value.byteLength;
      if (size > limit) {
        onOverflow();
      }
      chunks.push(next.value);
    }
    return Buffer.concat(chunks, size);
  } finally {
    signal?.removeEventListener("abort", cancel);
    cancel();
    reader.releaseLock();
  }
}

/**
 * Resolve an executable from the CURRENT `process.env.PATH`.
 *
 * `Bun.which(name)` consults the PATH snapshot captured at process startup,
 * so runtime PATH edits (tests isolating tool discovery, wrappers that
 * prepend shim dirs) would be ignored. Passing PATH explicitly keeps lookup
 * behavior identical for normal runs while honoring runtime changes.
 */
export function findExecutableInPath(executableName: string): string | null {
  const resolved = Bun.which(executableName, {
    PATH: process.env.PATH ?? "",
  });
  return typeof resolved === "string" ? resolved : null;
}

export class CommandError extends Error {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
  readonly cmd: readonly string[];

  constructor(opts: {
    readonly cmd: readonly string[];
    readonly exitCode: number;
    readonly stdout: string;
    readonly stderr: string;
    readonly message?: string;
  }) {
    super(
      opts.message ??
        `Command failed (exit ${opts.exitCode}): ${opts.cmd.join(" ")}`
    );
    this.name = "CommandError";
    this.exitCode = opts.exitCode;
    this.stdout = opts.stdout;
    this.stderr = opts.stderr;
    this.cmd = opts.cmd;
  }
}

export async function execOrThrow(
  cmd: readonly string[],
  opts: ExecOptions = {}
): Promise<ExecResult> {
  const res = await exec(cmd, opts);
  if (res.exitCode !== 0) {
    throw new CommandError({
      cmd,
      exitCode: res.exitCode,
      stdout: res.stdout,
      stderr: res.stderr,
    });
  }
  return res;
}
