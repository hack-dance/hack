import { childEnvironment } from "../lib/child-environment.ts";
import { isRecord } from "../lib/guards.ts";
import { readLinesFromStream } from "../ui/lines.ts";

export type DockerEvent = Record<string, unknown>;

export interface DockerEventWatcher {
  stop(): void;
  /** Resolves once the watcher retry loop has exited cleanly. */
  readonly stopped: Promise<void>;
}

const ignoredContainerActions = new Set([
  "attach",
  "commit",
  "copy",
  "detach",
  "exec_create",
  "exec_detach",
  "exec_die",
  "exec_start",
  "export",
  "resize",
  "top",
]);

/**
 * Returns false only for known container actions that cannot change Hack's
 * cached topology, state, ports, labels, mounts, or networks. Unknown actions
 * fail open so the periodic reconciliation is not the only freshness path for
 * new Docker event types.
 */
export function shouldRefreshForDockerEvent(opts: {
  readonly event: DockerEvent;
}): boolean {
  const action = readDockerEventAction({ event: opts.event });
  if (!action) {
    return true;
  }
  return !ignoredContainerActions.has(action);
}

const DOCKER_ID = /^[a-f0-9]{64}$/;

/** A health event selects an inspect target. Its text never supplies health. */
export function dockerHealthChange(
  event: DockerEvent
): { id: string | null } | null {
  if (readDockerEventAction({ event }) !== "health_status") {
    return null;
  }
  const id = (isRecord(event.Actor) ? event.Actor.ID : null) ?? event.id;
  return { id: typeof id === "string" && DOCKER_ID.test(id) ? id : null };
}

export const DOCKER_EVENTS_BASE_BACKOFF_MS = 200;
export const DOCKER_EVENTS_MAX_BACKOFF_MS = 30_000;
export const DOCKER_EVENTS_STABLE_AFTER_MS = 30_000;
const MAX_STDERR_LINES = 10;

/** Exponential backoff capped at 30s for both missing-binary and exit failures. */
export function computeDockerEventsBackoffMs(opts: {
  readonly attempt: number;
}): number {
  const exponent = Math.min(Math.max(1, opts.attempt), 16);
  return Math.min(
    DOCKER_EVENTS_MAX_BACKOFF_MS,
    DOCKER_EVENTS_BASE_BACKOFF_MS * 2 ** exponent
  );
}

export type DockerEventExitInfo = {
  /** True when stderr already described this outage start via `onError`. */
  readonly hasError: boolean;
};

export type DockerEventRecoveryInfo = {
  /** Number of consecutive failed attempts before the stream recovered. */
  readonly failures: number;
};

export function startDockerEventWatcher(opts: {
  readonly onEvent: (event: DockerEvent) => void;
  /** Fired once when a Docker events outage starts (spawn error or exit with stderr). */
  readonly onError: (message: string) => void;
  /** Fired once when a Docker events outage starts via process exit (suppressed on subsequent retries until recovery). */
  readonly onExit: (exitCode: number, info?: DockerEventExitInfo) => void;
  /** Fired once when the stream recovers after an outage (on first valid event or after staying healthy for `stableAfterMs`). */
  readonly onRecover?: (info: DockerEventRecoveryInfo) => void;
  /** The Docker CLI to run (tests name one that does not exist). */
  readonly dockerCommand?: string;
  /** Optional extra environment overrides for the spawned Docker CLI. */
  readonly env?: Record<string, string | undefined>;
  /** Override sleep for deterministic tests. */
  readonly sleepMs?: (ms: number, signal: AbortSignal) => Promise<void>;
  /** How long `docker events` must stay alive without stderr to count as recovered (default 30000ms). */
  readonly stableAfterMs?: number;
}): DockerEventWatcher {
  let stopped = false;
  let current: Bun.Subprocess<"ignore", "pipe", "pipe"> | null = null;
  let activeStableTimer: ReturnType<typeof setTimeout> | null = null;
  const stopController = new AbortController();
  const sleepFn = opts.sleepMs ?? sleepWithAbort;
  const stableAfterMs = opts.stableAfterMs ?? DOCKER_EVENTS_STABLE_AFTER_MS;

  const clearStableTimer = () => {
    if (activeStableTimer !== null) {
      clearTimeout(activeStableTimer);
      activeStableTimer = null;
    }
  };

  const runLoop = async () => {
    let attempt = 0;
    let outageActive = false;
    let outageFailures = 0;

    const recordFailure = (reportOutageStart: () => void) => {
      attempt += 1;
      outageFailures += 1;
      if (!outageActive) {
        outageActive = true;
        reportOutageStart();
      }
    };

    while (!stopped) {
      let proc: Bun.Subprocess<"ignore", "pipe", "pipe">;
      try {
        proc = Bun.spawn(
          [
            opts.dockerCommand ?? "docker",
            "events",
            "--filter",
            "type=container",
            "--format",
            "{{json .}}",
          ],
          {
            env: opts.env
              ? { ...childEnvironment(), ...opts.env }
              : childEnvironment(),
            stdin: "ignore",
            stdout: "pipe",
            stderr: "pipe",
          }
        );
      } catch (error: unknown) {
        // Bun.spawn throws synchronously when `docker` is not on PATH (a
        // host without Docker, or a service with a narrow PATH). Inside this
        // un-awaited loop that rejection would crash hackd, so report the
        // outage once and retry with capped backoff: Docker may be installed
        // or started later.
        recordFailure(() => {
          opts.onError(
            `docker events could not start: ${error instanceof Error ? error.message : String(error)}`
          );
        });
        await sleepFn(
          computeDockerEventsBackoffMs({ attempt }),
          stopController.signal
        );
        continue;
      }
      current = proc;

      let procExited = false;
      let runMarkedHealthy = false;
      const stderrLines: string[] = [];
      const markHealthy = () => {
        if (stopped || procExited || runMarkedHealthy) {
          return;
        }
        runMarkedHealthy = true;
        clearStableTimer();
        attempt = 0;
        if (outageActive) {
          const failures = outageFailures;
          outageActive = false;
          outageFailures = 0;
          opts.onRecover?.({ failures });
        }
      };

      activeStableTimer = setTimeout(() => {
        if (stderrLines.length === 0) {
          markHealthy();
        }
      }, stableAfterMs);

      const stdoutTask = (async () => {
        for await (const line of readLinesFromStream(proc.stdout)) {
          const event = parseDockerEvent({ line });
          if (event) {
            markHealthy();
            opts.onEvent(event);
          }
        }
      })();

      const stderrTask = (async () => {
        for await (const line of readLinesFromStream(proc.stderr)) {
          const trimmed = line.trim();
          if (trimmed.length > 0) {
            if (stderrLines.length >= MAX_STDERR_LINES) {
              stderrLines.shift();
            }
            stderrLines.push(trimmed);
            clearStableTimer();
          }
        }
      })();

      const exitCode = await proc.exited;
      procExited = true;
      clearStableTimer();
      await Promise.all([stdoutTask, stderrTask]);
      if (current === proc) {
        current = null;
      }

      if (stopped) {
        return;
      }

      const hasError = stderrLines.length > 0;
      recordFailure(() => {
        if (hasError) {
          opts.onError(`exited (${exitCode}): ${stderrLines.join(" | ")}`);
        }
        opts.onExit(exitCode, { hasError });
      });

      await sleepFn(
        computeDockerEventsBackoffMs({ attempt }),
        stopController.signal
      );
    }
  };

  const loopPromise = runLoop();

  return {
    stop() {
      stopped = true;
      clearStableTimer();
      stopController.abort();
      if (current) {
        current.kill();
        current = null;
      }
    },
    stopped: loopPromise,
  };
}

function parseDockerEvent(opts: { readonly line: string }): DockerEvent | null {
  const trimmed = opts.line.trim();
  if (trimmed.length === 0) {
    return null;
  }
  try {
    const parsed: unknown = JSON.parse(trimmed);
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function readDockerEventAction(opts: {
  readonly event: DockerEvent;
}): string | null {
  const rawAction = opts.event.Action ?? opts.event.status;
  if (typeof rawAction !== "string") {
    return null;
  }
  const action = rawAction.split(":", 1)[0]?.trim().toLowerCase() ?? "";
  return action.length > 0 ? action : null;
}

export function sleepWithAbort(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}
