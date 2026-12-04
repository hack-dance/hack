import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import {
  invokeNativeRuntime,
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

export interface NativeProjectWakeResult {
  readonly run: string;
  readonly phase: "ready-observed";
  readonly containersUnpaused: number;
  readonly alreadyAwake: boolean;
  readonly elapsedMs: number;
}

/**
 * Whether opt-in project sleep is enabled via environment (`HACK_NATIVE_SLEEP=1`).
 * Ordinary `hack down` keeps its default stop/remove behavior unless explicitly opted in.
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
  return {
    run: value.run,
    phase: "ready-observed",
    containersUnpaused: value.containers_unpaused,
    alreadyAwake: value.already_awake,
    elapsedMs: value.elapsed_ms,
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

/**
 * Thaw all paused owned containers of a native graph run via `graph wake`.
 */
export async function wakeNativeProjectRun(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly run: string;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
}): Promise<NativeProjectWakeResult> {
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const reply = await invoke({
    runtime: opts.runtime,
    cwd: opts.projectRoot,
    args: ["graph", "wake", "--run-id", opts.run, "--json"],
    timeoutMs: opts.timeoutMs ?? 60_000,
    signal: opts.signal,
  });
  return parseWakeResult(reply, opts.run);
}
