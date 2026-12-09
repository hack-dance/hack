import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import {
  invokeNativeRuntime,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";

const SLEEPABLE_RECEIPT_PHASES = new Set([
  "ready-observed",
  "sleep-intent",
  "sleeping",
]);

const SLEEPING_RECEIPT_PHASES = new Set([
  "sleeping",
  "sleep-intent",
  "wake-intent",
]);

const WAKEABLE_RECEIPT_PHASES = new Set([
  "sleeping",
  "sleep-intent",
  "wake-intent",
  "ready-observed",
]);

export interface NativeProjectSleepResult {
  readonly run: string;
  readonly phase: "sleeping";
  readonly containersPaused: number;
  readonly alreadySleeping: boolean;
  readonly elapsedMs: number;
}

export interface NativeProjectWakeService {
  readonly service: string;
  readonly container: string | null;
  readonly state: string;
  readonly health: string | null;
  readonly exitCode: number | null;
  readonly readiness?: "started" | "healthy" | "completed";
}

export interface NativeProjectWakeResult {
  readonly run: string;
  readonly phase: "ready-observed";
  readonly containersUnpaused: number;
  readonly alreadyAwake: boolean;
  readonly elapsedMs: number;
  readonly services?: readonly NativeProjectWakeService[];
}

const WAKE_SERVICE_NAME = /^[A-Za-z0-9_.-]{1,128}$/;
const WAKE_CONTAINER_ID = /^[a-f0-9]{64}$/;
const WAKE_MAX_SERVICES = 32;

/**
 * Whether opt-in project sleep is enabled via environment (`HACK_NATIVE_SLEEP=1`).
 *
 * Ordinary `hack down` keeps its default stop/remove behavior unless explicitly
 * opted in. When opt-in sleep runs on `hack down`, containers are frozen via
 * cgroups and `down` returns before lifecycle `down` hooks and frontend
 * finalization, intentionally retaining the foreground owner, routes/ports, and
 * pool capacity so a subsequent `hack up` can wake in place.
 */
export function isNativeSleepOptInEnabled(
  env: Readonly<Record<string, string | undefined>> = process.env
): boolean {
  return env.HACK_NATIVE_SLEEP?.trim() === "1";
}

export function isSleepableReceiptPhase(phase: unknown): boolean {
  return typeof phase === "string" && SLEEPABLE_RECEIPT_PHASES.has(phase);
}

/** True when a run's receipt phase is in the sleeping/transition state (not already ready-observed). */
export function isSleepingReceiptPhase(phase: unknown): boolean {
  return typeof phase === "string" && SLEEPING_RECEIPT_PHASES.has(phase);
}

export function isWakeableReceiptPhase(phase: unknown): boolean {
  return typeof phase === "string" && WAKEABLE_RECEIPT_PHASES.has(phase);
}

function isNonNegativeInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

function parseSleepResult(
  value: unknown,
  expectedRun: string
): NativeProjectSleepResult {
  if (
    !(
      isRecord(value) &&
      value.run === expectedRun &&
      value.phase === "sleeping" &&
      isNonNegativeInteger(value.containers_paused) &&
      typeof value.already_sleeping === "boolean" &&
      isNonNegativeInteger(value.elapsed_ms)
    )
  ) {
    throw new ClosedCliError(
      "Native project sleep returned an unconfirmed response; inspect the run with hack ps --json before retrying."
    );
  }
  return {
    run: value.run,
    phase: "sleeping",
    containersPaused: value.containers_paused,
    alreadySleeping: value.already_sleeping,
    elapsedMs: value.elapsed_ms,
  };
}

function parseWakeReadiness(
  value: unknown
): "started" | "healthy" | "completed" | undefined | null {
  if (value === "started" || value === "healthy" || value === "completed") {
    return value;
  }
  if (value === null || value === undefined) {
    return undefined;
  }
  return null;
}

function parseWakeServiceEntry(
  entry: unknown
): NativeProjectWakeService | undefined {
  if (!isRecord(entry)) {
    return undefined;
  }
  const validService =
    typeof entry.service === "string" && WAKE_SERVICE_NAME.test(entry.service);
  const validContainer =
    entry.container === null ||
    (typeof entry.container === "string" &&
      WAKE_CONTAINER_ID.test(entry.container));
  const validState = typeof entry.state === "string" && entry.state.length > 0;
  const validHealth = entry.health === null || typeof entry.health === "string";
  const validExitCode =
    entry.exit_code === null ||
    (typeof entry.exit_code === "number" &&
      Number.isSafeInteger(entry.exit_code));
  if (
    !(
      validService &&
      validContainer &&
      validState &&
      validHealth &&
      validExitCode
    )
  ) {
    return undefined;
  }
  const readiness = parseWakeReadiness(entry.readiness);
  if (readiness === null) {
    return undefined;
  }
  return {
    service: entry.service as string,
    container: entry.container as string | null,
    state: entry.state as string,
    health: entry.health as string | null,
    exitCode: entry.exit_code as number | null,
    ...(readiness !== undefined ? { readiness } : {}),
  };
}

function parseWakeServices(
  raw: unknown
): readonly NativeProjectWakeService[] | undefined {
  if (!Array.isArray(raw) || raw.length > WAKE_MAX_SERVICES) {
    return undefined;
  }
  const parsed: NativeProjectWakeService[] = [];
  for (const entry of raw) {
    const item = parseWakeServiceEntry(entry);
    if (!item) {
      return undefined;
    }
    parsed.push(item);
  }
  return parsed;
}

function parseWakeResult(
  value: unknown,
  expectedRun: string
): NativeProjectWakeResult {
  if (
    !(
      isRecord(value) &&
      value.run === expectedRun &&
      value.phase === "ready-observed" &&
      isNonNegativeInteger(value.containers_unpaused) &&
      typeof value.already_awake === "boolean" &&
      isNonNegativeInteger(value.elapsed_ms)
    )
  ) {
    throw new ClosedCliError(
      "Native project wake returned an unconfirmed response; inspect the run with hack ps --json before retrying."
    );
  }
  let services: readonly NativeProjectWakeService[] | undefined;
  if (value.services !== undefined) {
    services = parseWakeServices(value.services);
    if (services === undefined) {
      throw new ClosedCliError(
        "Native project wake returned an unconfirmed response; inspect the run with hack ps --json before retrying."
      );
    }
  }
  return {
    run: value.run,
    phase: "ready-observed",
    containersUnpaused: value.containers_unpaused,
    alreadyAwake: value.already_awake,
    elapsedMs: value.elapsed_ms,
    ...(services !== undefined ? { services } : {}),
  };
}

/**
 * Freeze all live owned containers of a native graph run via `graph sleep`.
 */
export async function sleepNativeProjectRun(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly run: string;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
}): Promise<NativeProjectSleepResult> {
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const reply = await invoke({
    runtime: opts.runtime,
    cwd: opts.projectRoot,
    args: ["graph", "sleep", "--run-id", opts.run, "--json"],
    timeoutMs: opts.timeoutMs ?? 60_000,
    signal: opts.signal,
  });
  return parseSleepResult(reply, opts.run);
}

export function isNativeWakeContainersChangedError(error: unknown): boolean {
  return (
    error instanceof NativeRuntimeRequestError &&
    error.nativeCode === "graph_wake_containers_changed"
  );
}

/**
 * Thaw all paused owned containers of a native graph run via `graph wake`.
 *
 * When `expectedContainers` is supplied, every expected `service=container_id`
 * pair is forwarded via `--expect-container` so the runtime verifies the
 * container generation under the provider lease before mutating `state.json`
 * or dispatching any unpause request.
 */
export async function wakeNativeProjectRun(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly run: string;
  readonly expectedContainers?: WokenContainerIdentity;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
}): Promise<NativeProjectWakeResult> {
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const args = ["graph", "wake", "--run-id", opts.run];
  if (opts.expectedContainers !== undefined) {
    if (
      opts.expectedContainers.size === 0 ||
      opts.expectedContainers.size > WAKE_MAX_SERVICES
    ) {
      throw new ClosedCliError(
        "Native project wake expected container set is invalid (containers_changed); inspect the run with hack ps --json."
      );
    }
    const sortedServices = [...opts.expectedContainers.keys()].sort(
      byCodePoint
    );
    for (const service of sortedServices) {
      const containerId = opts.expectedContainers.get(service);
      if (
        !WAKE_SERVICE_NAME.test(service) ||
        typeof containerId !== "string" ||
        !WAKE_CONTAINER_ID.test(containerId)
      ) {
        throw new ClosedCliError(
          "Native project wake expected container set is invalid (containers_changed); inspect the run with hack ps --json."
        );
      }
      args.push("--expect-container", `${service}=${containerId}`);
    }
  }
  args.push("--json");
  const reply = await invoke({
    runtime: opts.runtime,
    cwd: opts.projectRoot,
    args,
    timeoutMs: opts.timeoutMs ?? 60_000,
    signal: opts.signal,
  });
  return parseWakeResult(reply, opts.run);
}

export type WokenServicesState =
  | {
      readonly kind: "running";
      readonly started: string[];
      readonly completed: string[];
      readonly warming: string[];
      readonly readiness: "warming" | "ready";
    }
  | {
      readonly kind: "partial";
      readonly down: string[];
      readonly resumable: boolean;
    };

export type WokenReadinessWaitResult =
  | Extract<WokenServicesState, { readonly kind: "running" }>
  | Extract<WokenServicesState, { readonly kind: "partial" }>
  | { readonly kind: "unconfirmed"; readonly reason: string }
  | { readonly kind: "timeout"; readonly warming: readonly string[] };

function byCodePoint(a: string, b: string): number {
  if (a === b) {
    return 0;
  }
  return a < b ? -1 : 1;
}

function wokeItemReady(item: NativeProjectWakeService): boolean {
  if (item.state !== "running" || item.readiness === "completed") {
    return false;
  }
  return item.readiness === "healthy"
    ? item.health === "healthy"
    : item.health === null ||
        item.health === "none" ||
        item.health === "healthy";
}

/**
 * Classify per-service observations immediately after `graph wake`.
 *
 * Non-completed services that are `state === "running"` with a stale
 * healthcheck (`unhealthy` or `starting`) are reported as `warming`; any
 * non-completed service that exited, died, or stayed paused is reported as
 * `partial`/`down` so callers never falsely declare the run ready.
 */
export function classifyWokenServices(
  services: readonly NativeProjectWakeService[],
  opts?: { readonly phase?: string | null }
): WokenServicesState {
  const by = { started: [], completed: [], warming: [], down: [] } as Record<
    "started" | "completed" | "warming" | "down",
    string[]
  >;
  let resumable = (opts?.phase ?? "ready-observed") === "ready-observed";
  for (const item of services) {
    let status: "started" | "completed" | "warming" | "down";
    if (wokeItemReady(item)) {
      status = "started";
    } else if (item.state === "running" && item.readiness !== "completed") {
      status = "warming";
    } else if (
      item.readiness === "completed" &&
      item.state === "exited" &&
      item.exitCode === 0
    ) {
      status = "completed";
    } else {
      status = "down";
    }
    by[status].push(item.service);
    if (status === "down" && item.state !== "exited") {
      resumable = false;
    }
  }
  return by.down.length > 0
    ? { kind: "partial", down: by.down.sort(byCodePoint), resumable }
    : {
        kind: "running",
        started: by.started.sort(byCodePoint),
        completed: by.completed.sort(byCodePoint),
        warming: by.warming.sort(byCodePoint),
        readiness: by.warming.length > 0 ? "warming" : "ready",
      };
}

function sleepAbortable(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal?.aborted) {
      resolve();
      return;
    }
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

export type WokenContainerIdentity = ReadonlyMap<string, string>;

/**
 * Extract the exact `(service -> containerId)` generation identity from a
 * service list. Returns `null` when the list is empty, has duplicate services,
 * or any service lacks a valid 64-hex container ID so callers fail closed
 * rather than accepting unpinned replacement containers.
 */
export function extractWokenContainerIdentity(
  items: readonly Pick<NativeProjectWakeService, "service" | "container">[]
): WokenContainerIdentity | null {
  if (items.length === 0) {
    return null;
  }
  const map = new Map<string, string>();
  for (const item of items) {
    if (
      typeof item.container !== "string" ||
      !WAKE_CONTAINER_ID.test(item.container) ||
      map.has(item.service)
    ) {
      return null;
    }
    map.set(item.service, item.container);
  }
  return map;
}

/**
 * True iff `items` represents the exact same service set and per-service
 * 64-hex container IDs as `expected` (blocking a retained restore that reuses
 * the run ID while replacing containers).
 */
export function matchesWokenContainerIdentity(
  items: readonly Pick<NativeProjectWakeService, "service" | "container">[],
  expected: WokenContainerIdentity
): boolean {
  if (expected.size === 0 || items.length !== expected.size) {
    return false;
  }
  const seen = new Set<string>();
  for (const item of items) {
    if (seen.has(item.service)) {
      return false;
    }
    const expectedId = expected.get(item.service);
    if (expectedId === undefined || item.container !== expectedId) {
      return false;
    }
    seen.add(item.service);
  }
  return seen.size === expected.size;
}

/**
 * When `up --wait` wakes a sleeping project whose healthchecks are still
 * refreshing (`readiness === "warming"`), poll read-only `ps` until every
 * running service of that exact woken container generation refreshes to
 * `ready`, or fail closed if any service exits, container/run identity
 * changes, owner confirmation is lost, or the deadline expires.
 */
export async function waitForWokenReadiness(opts: {
  readonly expectedRun: string;
  readonly expectedContainers: WokenContainerIdentity;
  readonly initial: Extract<WokenServicesState, { readonly kind: "running" }>;
  readonly observe: () => Promise<{
    readonly status: string;
    readonly run: string | null;
    readonly phase: string | null;
    readonly items: readonly NativeProjectWakeService[];
  }>;
  readonly timeoutMs?: number;
  readonly pollIntervalMs?: number;
  readonly signal?: AbortSignal;
}): Promise<WokenReadinessWaitResult> {
  if (opts.expectedContainers.size === 0) {
    return { kind: "unconfirmed", reason: "containers_changed" };
  }
  if (opts.initial.readiness === "ready") {
    return opts.initial;
  }
  const deadline = Date.now() + (opts.timeoutMs ?? 60_000);
  const pollMs = opts.pollIntervalMs ?? 250;
  let latest = opts.initial;
  while (Date.now() < deadline) {
    if (opts.signal?.aborted) {
      return { kind: "unconfirmed", reason: "canceled" };
    }
    await sleepAbortable(
      Math.min(pollMs, Math.max(0, deadline - Date.now())),
      opts.signal
    );
    if (opts.signal?.aborted) {
      return { kind: "unconfirmed", reason: "canceled" };
    }
    const polled = await opts.observe();
    if (polled.status === "runtime_busy") {
      if (polled.run !== null && polled.run !== opts.expectedRun) {
        return { kind: "unconfirmed", reason: "run_changed" };
      }
      continue;
    }
    if (polled.status !== "observed") {
      return { kind: "unconfirmed", reason: polled.status };
    }
    if (polled.run !== opts.expectedRun) {
      return { kind: "unconfirmed", reason: "run_changed" };
    }
    if (
      !(
        polled.phase === "ready-observed" || polled.phase === "started-observed"
      ) ||
      polled.items.length === 0
    ) {
      return { kind: "unconfirmed", reason: polled.phase ?? "unobserved" };
    }
    if (!matchesWokenContainerIdentity(polled.items, opts.expectedContainers)) {
      return { kind: "unconfirmed", reason: "containers_changed" };
    }
    const classified = classifyWokenServices(polled.items, {
      phase: polled.phase,
    });
    if (classified.kind === "partial") {
      return classified;
    }
    latest = classified;
    if (classified.readiness === "ready") {
      return classified;
    }
  }
  return { kind: "timeout", warming: latest.warming };
}
