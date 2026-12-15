import { constants as fsConstants } from "node:fs";
import { open } from "node:fs/promises";
import { join } from "node:path";
import { dockerHelperRunEnvironment } from "./docker-helper-environment.ts";
import { isRecord } from "./guards.ts";
import { exec } from "./shell.ts";

/**
 * A service whose container did not exit on its stop signal (typically SIGTERM)
 * and had to be killed after waiting out the stop grace period (HACK-3251).
 */
export type StopKillTimeoutEntry = {
  readonly service: string;
  readonly waitMs: number;
};

const DOCKER_EVENTS_TIMEOUT_MS = 2000;
const NATIVE_RUN_ID_PATTERN = /^[a-f0-9]{32}$/;
const MAX_SHUTDOWN_JSON_BYTES = 256 * 1024;
const MAX_NATIVE_STATE_JSON_BYTES = 1024 * 1024;

function isSigkillSignal(signal: string): boolean {
  const normalized = signal.trim().toUpperCase();
  return (
    normalized === "9" || normalized === "KILL" || normalized === "SIGKILL"
  );
}

function parseSignalValue(value: unknown): string | null {
  if (typeof value === "string") {
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
  }
  if (typeof value === "number" && Number.isFinite(value)) {
    return String(Math.trunc(value));
  }
  return null;
}

function parseEventTimeNano(event: Record<string, unknown>): number | null {
  if (typeof event.timeNano === "number" && Number.isFinite(event.timeNano)) {
    return event.timeNano;
  }
  if (typeof event.time === "number" && Number.isFinite(event.time)) {
    return event.time * 1_000_000_000;
  }
  return null;
}

function readContainerId(
  parsed: Record<string, unknown>,
  actor: Record<string, unknown> | null
): string | null {
  if (typeof actor?.ID === "string" && actor.ID.length > 0) {
    return actor.ID;
  }
  if (typeof parsed.id === "string" && parsed.id.length > 0) {
    return parsed.id;
  }
  return null;
}

function readEventAction(parsed: Record<string, unknown>): string | null {
  if (typeof parsed.Action === "string") {
    return parsed.Action;
  }
  if (typeof parsed.status === "string") {
    return parsed.status;
  }
  return null;
}

type ParsedDockerEvent = {
  readonly containerId: string;
  readonly action: string;
  readonly service: string;
  readonly signal: string | null;
  readonly timeNano: number | null;
};

const RESET_ACTIONS = new Set(["start", "restart", "die", "stop"]);

function parseDockerEventLine(rawLine: string): ParsedDockerEvent | null {
  const line = rawLine.trim();
  if (!line.startsWith("{")) {
    return null;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    return null;
  }
  if (!isRecord(parsed)) {
    return null;
  }
  const actor = isRecord(parsed.Actor) ? parsed.Actor : null;
  const containerId = readContainerId(parsed, actor);
  const action = readEventAction(parsed);
  if (!(containerId && action)) {
    return null;
  }
  const attributes =
    actor && isRecord(actor.Attributes) ? actor.Attributes : null;
  const rawService = attributes?.["com.docker.compose.service"];
  return {
    containerId,
    action,
    service: typeof rawService === "string" ? rawService.trim() : "",
    signal: parseSignalValue(attributes?.signal),
    timeNano: parseEventTimeNano(parsed),
  };
}

function isWithinEventWindow(opts: {
  readonly gracefulNano: number;
  readonly killNano: number;
  readonly sinceNano: number | null;
  readonly untilNano: number | null;
}): boolean {
  if (opts.killNano < opts.gracefulNano) {
    return false;
  }
  if (opts.sinceNano !== null && opts.gracefulNano < opts.sinceNano) {
    return false;
  }
  if (opts.untilNano !== null && opts.killNano > opts.untilNano) {
    return false;
  }
  return true;
}

function isTrackableKillEvent(
  event: ParsedDockerEvent,
  serviceFilter: string | undefined
): event is ParsedDockerEvent & {
  readonly signal: string;
  readonly timeNano: number;
} {
  return (
    event.action === "kill" &&
    event.service.length > 0 &&
    (serviceFilter === undefined || event.service === serviceFilter) &&
    event.signal !== null &&
    event.timeNano !== null
  );
}

/**
 * Correlate `docker events --format '{{json .}}'` lines for a Compose project
 * stop window. A container reached the kill timeout when Docker sent a
 * non-SIGKILL stop signal (such as SIGTERM/15) and later sent SIGKILL (9)
 * before the container died or restarted. (An external `docker kill -s 9`
 * arriving during the grace window is indistinguishable in the event stream
 * and also counts as a forced kill.)
 */
export function parseDockerStopKillTimeouts(opts: {
  readonly stdout: string;
  readonly service?: string;
  readonly containerIds?: readonly string[];
  readonly sinceMs?: number;
  readonly untilMs?: number;
}): StopKillTimeoutEntry[] {
  const allowedIds =
    opts.containerIds && opts.containerIds.length > 0
      ? new Set(opts.containerIds)
      : null;
  const sinceNano =
    opts.sinceMs !== undefined ? Math.floor(opts.sinceMs * 1_000_000) : null;
  const untilNano =
    opts.untilMs !== undefined ? Math.ceil(opts.untilMs * 1_000_000) : null;
  const lastGracefulKillByContainer = new Map<string, number>();
  const maxWaitByService = new Map<string, number>();

  for (const rawLine of opts.stdout.split("\n")) {
    const event = parseDockerEventLine(rawLine);
    if (!event || (allowedIds && !allowedIds.has(event.containerId))) {
      continue;
    }
    if (RESET_ACTIONS.has(event.action)) {
      lastGracefulKillByContainer.delete(event.containerId);
      continue;
    }
    if (!isTrackableKillEvent(event, opts.service)) {
      continue;
    }
    if (!isSigkillSignal(event.signal)) {
      lastGracefulKillByContainer.set(event.containerId, event.timeNano);
      continue;
    }
    const gracefulNano = lastGracefulKillByContainer.get(event.containerId);
    lastGracefulKillByContainer.delete(event.containerId);
    if (
      gracefulNano === undefined ||
      !isWithinEventWindow({
        gracefulNano,
        killNano: event.timeNano,
        sinceNano,
        untilNano,
      })
    ) {
      continue;
    }
    const waitMs = Math.max(
      0,
      Math.round((event.timeNano - gracefulNano) / 1_000_000)
    );
    const previous = maxWaitByService.get(event.service);
    if (previous === undefined || waitMs > previous) {
      maxWaitByService.set(event.service, waitMs);
    }
  }

  return [...maxWaitByService.entries()]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([service, waitMs]) => ({ service, waitMs }));
}

export type DockerEventsExecutor = (
  cmd: readonly string[],
  opts: {
    readonly cwd?: string;
    readonly stdin: "ignore";
    readonly env?: Record<string, string>;
    readonly unsetEnvKeys?: readonly string[];
    readonly timeoutMs: number;
  }
) => Promise<{ readonly exitCode: number; readonly stdout: string }>;

function toDefinedEnv(
  env: Readonly<Record<string, string | undefined>> | undefined
): Record<string, string> | undefined {
  if (!env) {
    return undefined;
  }
  const out: Record<string, string> = {};
  for (const [key, value] of Object.entries(env)) {
    if (value !== undefined) {
      out[key] = value;
    }
  }
  return out;
}

/**
 * Best-effort query of Docker Engine container events covering a Compose stop
 * window. Never throws or fails `hack down`.
 */
export async function collectComposeKillTimeouts(opts: {
  readonly composeProject: string;
  readonly sinceMs: number;
  readonly untilMs: number;
  readonly cwd?: string;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly service?: string;
  readonly containerIds?: readonly string[];
  readonly executeDocker?: DockerEventsExecutor;
}): Promise<readonly StopKillTimeoutEntry[]> {
  if (!opts.composeProject) {
    return [];
  }
  const effectiveUntilMs = Math.max(opts.untilMs, opts.sinceMs);
  const run = opts.executeDocker ?? exec;
  const definedEnv = toDefinedEnv(opts.env);
  try {
    const result = await run(
      [
        "docker",
        "events",
        "--since",
        new Date(opts.sinceMs).toISOString(),
        "--until",
        new Date(effectiveUntilMs).toISOString(),
        "--filter",
        "type=container",
        "--filter",
        `label=com.docker.compose.project=${opts.composeProject}`,
        "--format",
        "{{json .}}",
      ],
      {
        ...(opts.cwd ? { cwd: opts.cwd } : {}),
        stdin: "ignore",
        ...dockerHelperRunEnvironment(definedEnv),
        timeoutMs: DOCKER_EVENTS_TIMEOUT_MS,
      }
    );
    if (result.exitCode !== 0 || result.stdout.trim().length === 0) {
      return [];
    }
    return parseDockerStopKillTimeouts({
      stdout: result.stdout,
      service: opts.service,
      containerIds: opts.containerIds,
      sinceMs: opts.sinceMs,
      untilMs: effectiveUntilMs,
    });
  } catch {
    return [];
  }
}

/**
 * Extract kill-timeout records from a native runtime-core terminal map
 * (`shutdown.json` `containers` or native-authored `state.json` `terminal`).
 */
export function extractKillTimeoutsFromTerminals(
  terminals: unknown
): StopKillTimeoutEntry[] {
  if (!isRecord(terminals)) {
    return [];
  }
  const entries: StopKillTimeoutEntry[] = [];
  for (const [key, value] of Object.entries(terminals)) {
    if (!key.startsWith("container:")) {
      continue;
    }
    const service = key.slice("container:".length).trim();
    if (!(service && isRecord(value))) {
      continue;
    }
    const waitMs = value.kill_timeout_ms;
    if (typeof waitMs === "number" && Number.isFinite(waitMs) && waitMs >= 0) {
      entries.push({ service, waitMs: Math.round(waitMs) });
    }
  }
  return entries.sort((left, right) =>
    left.service.localeCompare(right.service)
  );
}

async function readBoundedJsonNoFollow(
  path: string,
  maxBytes: number
): Promise<unknown | null> {
  const flags =
    fsConstants.O_RDONLY |
    (fsConstants.O_NOFOLLOW ?? 0) |
    (fsConstants.O_NONBLOCK ?? 0);
  let handle: Awaited<ReturnType<typeof open>> | null = null;
  try {
    handle = await open(path, flags);
    const info = await handle.stat();
    if (!info.isFile() || info.size > maxBytes) {
      return null;
    }
    const buffer = Buffer.alloc(info.size);
    const { bytesRead } = await handle.read(buffer, 0, info.size, 0);
    return JSON.parse(buffer.subarray(0, bytesRead).toString("utf8"));
  } catch {
    return null;
  } finally {
    await handle?.close().catch(() => undefined);
  }
}

/**
 * Best-effort read of kill-timeout observations from a native Compose run's
 * `shutdown.json` evidence file.
 */
export async function readNativeShutdownKillTimeouts(opts: {
  readonly nativeHome: string;
  readonly run: string;
}): Promise<readonly StopKillTimeoutEntry[]> {
  if (!NATIVE_RUN_ID_PATTERN.test(opts.run)) {
    return [];
  }
  const path = join(
    opts.nativeHome,
    ".hack-local",
    "run",
    "graphs",
    opts.run,
    "shutdown.json"
  );
  const parsed = await readBoundedJsonNoFollow(path, MAX_SHUTDOWN_JSON_BYTES);
  if (!isRecord(parsed)) {
    return [];
  }
  return extractKillTimeoutsFromTerminals(parsed.containers);
}

/**
 * Best-effort read of kill-timeout observations from a native-authored run's
 * `state.json` receipt (checking both active and archived directories).
 */
export async function readNativeAuthoredKillTimeouts(opts: {
  readonly nativeHome: string;
  readonly run: string;
}): Promise<readonly StopKillTimeoutEntry[]> {
  if (!NATIVE_RUN_ID_PATTERN.test(opts.run)) {
    return [];
  }
  for (const dir of ["native-graphs", "native-graph-archive"] as const) {
    const path = join(
      opts.nativeHome,
      ".hack-local",
      "run",
      dir,
      opts.run,
      "state.json"
    );
    const parsed = await readBoundedJsonNoFollow(
      path,
      MAX_NATIVE_STATE_JSON_BYTES
    );
    if (isRecord(parsed)) {
      return extractKillTimeoutsFromTerminals(parsed.terminal);
    }
  }
  return [];
}
