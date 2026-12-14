import { fileURLToPath } from "node:url";
import {
  childEnvironment,
  hackReexecEnvironment,
} from "./child-environment.ts";
import type { RunExitEvent, RunOptions } from "./shell.ts";
import { openTerminalControl, signalOwnedGroup } from "./tty-process-group.ts";
import {
  isCurrentSupervisorReady,
  TTY_SUPERVISOR_ARGUMENT,
  TTY_SUPERVISOR_START_REFUSED,
  TTY_SUPERVISOR_START_UNCONFIRMED,
} from "./tty-supervisor.ts";

/** How long the supervisor has to answer a start request. */
const START_ACKNOWLEDGEMENT_MS = 10_000;

/** Own descendants before starting the command while preserving its real TTY. */
export async function runWithTerminalGroup(opts: {
  readonly command: readonly string[];
  readonly hackReexec?: boolean;
  readonly cwd?: string;
  readonly env: Record<string, string>;
  readonly stdout?: RunOptions["stdout"];
  readonly stderr?: RunOptions["stderr"];
  readonly stdin?: RunOptions["stdin"];
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
  readonly beforeSpawn?: RunOptions["beforeSpawn"];
  readonly onSpawn?: RunOptions["onSpawn"];
  readonly onExit?: RunOptions["onExit"];
  readonly onOutput?: (output: {
    readonly stdout: ReadableStream<Uint8Array>;
    readonly stderr: ReadableStream<Uint8Array>;
  }) => void;
  /** Pipe only stderr, keeping stdout inherited (or routed via `stdout`). */
  readonly onStderr?: (stderr: ReadableStream<Uint8Array>) => void;
}): Promise<number> {
  // Awaited supervisor setup must not retain mutable caller options or argv.
  const options = { ...opts, command: [...opts.command], env: { ...opts.env } };
  const signal = options.signal;
  if (signal?.aborted) {
    return 143;
  }
  const terminal = openTerminalControl();
  const parentGroup = terminal.group();
  const originalAttributes = terminal.attributes();
  let suspendedAttributes: Uint8Array | null = null;
  let ready = false;
  let stopping = false;
  let acknowledged = false;
  let cancellationCode: number | null = null;
  let escalation: ReturnType<typeof setTimeout> | undefined;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  let startAcknowledgement: ReturnType<typeof setTimeout> | undefined;
  let spawnObservation: Promise<void> = Promise.resolve();
  let observationError: unknown;
  const measurements: {
    accounting: Pick<
      RunExitEvent,
      "finishedAt" | "cpuTimeMs" | "maxRssBytes"
    > | null;
  } = { accounting: null };
  const entrypoint = fileURLToPath(new URL("../../index.ts", import.meta.url));
  const invocation = Bun.main.startsWith("/$bunfs/")
    ? [process.execPath]
    : [process.execPath, entrypoint];
  try {
    options.beforeSpawn?.();
  } catch (error) {
    terminal.close();
    throw error;
  }
  if (signal?.aborted) {
    terminal.close();
    return 143;
  }
  const stdout =
    options.stdout === "stderr" ? 2 : (options.stdout ?? "inherit");
  const child = Bun.spawn([...invocation, TTY_SUPERVISOR_ARGUMENT], {
    cwd: options.cwd,
    // The supervisor is Hack itself, so it runs with Hack's own environment.
    // The command's environment travels in the start message and is applied
    // only to the command: a value meant for the user's program (a
    // `NODE_OPTIONS`, a loader setting, a secret) must not configure Hack.
    env: childEnvironment(process.env),
    stdin: options.stdin ?? "inherit",
    stdout: options.onOutput ? "pipe" : stdout,
    stderr:
      options.onOutput || options.onStderr
        ? "pipe"
        : (options.stderr ?? "inherit"),
    ipc(message: unknown) {
      if (
        typeof message !== "object" ||
        message === null ||
        !("kind" in message)
      ) {
        return;
      }
      if (message.kind === "ready") {
        if (isCurrentSupervisorReady(message)) {
          startCommand();
        } else {
          // Another version of Hack answered: it would not apply the
          // command's environment the way this one expects.
          failStartup(TTY_SUPERVISOR_START_REFUSED);
        }
      } else if (
        message.kind === "cancel" &&
        "signal" in message &&
        (message.signal === "SIGINT" || message.signal === "SIGTERM")
      ) {
        cancel(message.signal, message.signal === "SIGINT" ? 130 : 143, false);
      } else if (
        message.kind === "spawn" &&
        "pid" in message &&
        typeof message.pid === "number"
      ) {
        clearTimeout(startAcknowledgement);
        observeSpawn(message.pid);
      } else if (message.kind === "done") {
        clearTimeout(startAcknowledgement);
        finishCommand(message);
      } else if (message.kind === "stop") {
        suspend();
      }
    },
  });
  if (
    options.onOutput &&
    typeof child.stdout === "object" &&
    child.stdout &&
    child.stderr
  ) {
    options.onOutput({ stdout: child.stdout, stderr: child.stderr });
  } else if (options.onStderr && child.stderr) {
    options.onStderr(child.stderr);
  }
  function finishCommand(message: object): void {
    clearTimeout(timeout);
    measurements.accounting = readAccounting(message);
    if (cancellationCode !== null) {
      signalOwnedGroup(child.pid, "SIGKILL");
    } else {
      acknowledged = true;
      child.send("ack");
    }
  }
  function observeSpawn(pid: number): void {
    spawnObservation = Promise.resolve()
      .then(() =>
        options.onSpawn?.({
          pid,
          ownsProcessGroup: true,
          processGroupId: child.pid,
        })
      )
      .catch((error: unknown) => {
        observationError = error;
      });
  }
  function startCommand(): void {
    ready = true;
    if (cancellationCode !== null) {
      signalOwnedGroup(child.pid, "SIGKILL");
      return;
    }
    if (
      terminal.foreground() === parentGroup &&
      !terminal.setForeground(child.pid)
    ) {
      cancel("SIGTERM", 1, true);
      return;
    }
    try {
      child.send({
        kind: "start",
        command: [...options.command],
        // Over the private channel to the supervisor; never a file or argv.
        env: options.hackReexec
          ? hackReexecEnvironment(options.env)
          : childEnvironment(options.env),
        hackReexec: options.hackReexec === true,
      });
    } catch {
      // The request may or may not have reached the supervisor.
      failStartup(TTY_SUPERVISOR_START_UNCONFIRMED);
      return;
    }
    // The supervisor normally answers a start request at once, with the
    // command's pid or with its failure. Silence does not prove the command
    // never started: the supervisor can start it and be held up before it
    // reports. So this failure says "not confirmed", never "not started".
    startAcknowledgement = setTimeout(
      () => failStartup(TTY_SUPERVISOR_START_UNCONFIRMED),
      START_ACKNOWLEDGEMENT_MS
    );
  }
  /**
   * The command's start failed, or could not be confirmed, for a reason of
   * Hack's own. Say which, end the supervisor and everything in its group,
   * restore the terminal, exit 1.
   */
  function failStartup(message: string): void {
    if (cancellationCode !== null) {
      return;
    }
    process.stderr.write(`${message}\n`);
    cancel("SIGTERM", 1, true);
    if (!ready) {
      child.kill("SIGKILL");
    }
  }
  function cancel(
    signal: "SIGINT" | "SIGTERM",
    code: number,
    forward: boolean
  ): void {
    if (cancellationCode !== null) {
      if (forward && ready) {
        signalOwnedGroup(child.pid, "SIGKILL");
      }
      return;
    }
    cancellationCode = code;
    if (ready && forward) {
      signalOwnedGroup(child.pid, signal);
    }
    escalation = setTimeout(() => {
      if (ready) {
        signalOwnedGroup(child.pid, "SIGKILL");
      } else {
        child.kill("SIGKILL");
      }
    }, 2000);
  }
  function restoreTerminal(): void {
    if (terminal.foreground() === child.pid) {
      terminal.setForeground(parentGroup);
    }
  }
  function suspend(): void {
    if (stopping || cancellationCode !== null) {
      return;
    }
    stopping = true;
    signalOwnedGroup(child.pid, "SIGSTOP");
    suspendedAttributes = terminal.attributes();
    restoreTerminal();
    terminal.restoreAttributes(originalAttributes);
    process.kill(process.pid, "SIGSTOP");
  }
  function resume(): void {
    stopping = false;
    if (ready) {
      if (terminal.foreground() === parentGroup) {
        terminal.setForeground(child.pid);
        terminal.restoreAttributes(suspendedAttributes);
      }
      signalOwnedGroup(child.pid, "SIGCONT");
    }
  }
  const interrupt = () => cancel("SIGINT", 130, true);
  const terminate = () => cancel("SIGTERM", 143, true);
  process.on("SIGINT", interrupt);
  process.on("SIGTERM", terminate);
  process.on("SIGTSTP", suspend);
  process.on("SIGCONT", resume);
  const disposeAbort = observeAbort(signal, () => {
    if (cancellationCode === null) {
      terminate();
    }
  });
  if (options.timeoutMs !== undefined) {
    timeout = setTimeout(() => cancel("SIGTERM", 124, true), options.timeoutMs);
  }
  let result: RunExitEvent;
  try {
    const code = await child.exited;
    result = {
      finishedAt:
        measurements.accounting?.finishedAt ?? new Date().toISOString(),
      exitCode: cancellationCode ?? code,
      cancelled: cancellationCode === 130 || cancellationCode === 143,
      timedOut: cancellationCode === 124,
      cpuTimeMs: measurements.accounting?.cpuTimeMs ?? null,
      maxRssBytes: measurements.accounting?.maxRssBytes ?? null,
    };
  } finally {
    clearTimeout(timeout);
    clearTimeout(escalation);
    clearTimeout(startAcknowledgement);
    process.off("SIGINT", interrupt);
    process.off("SIGTERM", terminate);
    process.off("SIGTSTP", suspend);
    process.off("SIGCONT", resume);
    disposeAbort();
    if (cancellationCode !== null || !acknowledged) {
      if (ready) {
        signalOwnedGroup(child.pid, "SIGKILL");
      }
      terminal.restoreAttributes(originalAttributes);
    }
    restoreTerminal();
    terminal.close();
  }
  await spawnObservation;
  if (observationError) {
    throw observationError;
  }
  await options.onExit?.(result);
  return result.exitCode;
}

function observeAbort(
  signal: AbortSignal | undefined,
  cancel: () => void
): () => void {
  let active = true;
  const onAbort = () => {
    // The caller can abort from an earlier OS handler; preserve that dispatch's
    // signal-specific exit code before considering generic signal cancellation.
    queueMicrotask(() => {
      if (active) {
        cancel();
      }
    });
  };
  signal?.addEventListener("abort", onAbort, { once: true });
  if (signal?.aborted) {
    onAbort();
  }
  return () => {
    active = false;
    signal?.removeEventListener("abort", onAbort);
  };
}

function readAccounting(
  message: object
): Pick<RunExitEvent, "finishedAt" | "cpuTimeMs" | "maxRssBytes"> | null {
  if (!("finishedAt" in message) || typeof message.finishedAt !== "string") {
    return null;
  }
  return {
    finishedAt: message.finishedAt,
    cpuTimeMs:
      "cpuTimeMs" in message && typeof message.cpuTimeMs === "number"
        ? message.cpuTimeMs
        : null,
    maxRssBytes:
      "maxRssBytes" in message && typeof message.maxRssBytes === "number"
        ? message.maxRssBytes
        : null,
  };
}
