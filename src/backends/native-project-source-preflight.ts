import { currentLauncherCommand } from "../lib/candidate-launcher.ts";
import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import { reportNativeImageNotice } from "../lib/native-detached-up.ts";
import { describeLivePoolRuns } from "./native-pool-run-names.ts";
import {
  invokeNativeRuntime,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";

/** Native code: the pool exists but does not share this exact project root yet. */
export const NATIVE_PROJECT_SHARE_EXTENSION_REQUIRED =
  "project_share_extension_required";
/** Native code: the running pool is in use, so it was not stopped (HACK-2535). */
export const NATIVE_PROJECT_SHARE_POOL_IN_USE = "project_share_pool_in_use";
/** The one line a start prints when it restarts an idle pool for its root. */
export const NATIVE_IDLE_POOL_RESTART_NOTICE =
  "Restarting the native runtime to add this project's folder.";

interface ProjectShareRequest {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
  readonly invoke?: typeof invokeNativeRuntime;
  /** Active publications in the selected services, including any held by this run. */
  readonly bridgeDemand?: {
    readonly services: Readonly<Record<string, number>>;
    readonly run?: string;
  };
  /**
   * Where the idle-pool restart line goes. By default a detached start's owner hands
   * it to the launching CLI over the validated owner notice channel, which prints it
   * on standard error (so `--json` output stays clean); otherwise standard error.
   */
  readonly notice?: (line: string) => void;
  /** Names the projects of live runs in a refusal; see `describeLivePoolRuns`. */
  readonly describe?: (runs: readonly string[]) => Promise<string>;
}

/**
 * Reject incompatible source pools before hooks; runtime up rechecks before effects.
 *
 * One pool hosts several project roots. When the pool does not share this root yet,
 * a stopped pool gains it through the runtime's journaled stopped-pool share update
 * (mounted at the next boot), with the same explicit unfiltered-source consent the
 * first root's `up` gives. A running pool's mounts never change. When nothing uses it
 * live, it is stopped first, then gains the root the same way, and this start boots
 * it again (HACK-2535; the runtime checks idleness twice under its provider lease).
 * A pool in use, or one still starting or stopping, refuses before hooks with the
 * steps that make the root shareable.
 */
export async function preflightNativeProjectSource(
  opts: ProjectShareRequest
): Promise<boolean> {
  try {
    return await checkProjectShare(opts);
  } catch (error) {
    if (
      !(error instanceof NativeRuntimeRequestError) ||
      error.nativeCode !== NATIVE_PROJECT_SHARE_EXTENSION_REQUIRED
    ) {
      throw error;
    }
  }
  const stoppedIdlePool = await addNativeProjectShare({
    ...opts,
    invoke: opts.invoke ?? invokeNativeRuntime,
  });
  if (stoppedIdlePool) {
    (opts.notice ?? writeNotice)(NATIVE_IDLE_POOL_RESTART_NOTICE);
  }
  return await checkProjectShare(opts);
}

/** Prepare a granted root for the next boot, including resuming its stopped-pool journal.
 * Recheck admission: an interrupted add can finish with the original root's identity. */
export async function prepareNativeProjectShare(
  opts: Pick<ProjectShareRequest, "runtime" | "projectRoot">
): Promise<boolean> {
  const stoppedIdlePool = await addNativeProjectShare({
    ...opts,
    invoke: invokeNativeRuntime,
  });
  if (!(await checkProjectShare(opts))) {
    throw new ClosedCliError(
      "The native pool disappeared before its project share could be confirmed."
    );
  }
  return stoppedIdlePool;
}

async function checkProjectShare(opts: ProjectShareRequest): Promise<boolean> {
  const result = await (opts.invoke ?? invokeNativeRuntime)({
    runtime: opts.runtime,
    cwd: opts.runtime.home,
    args: [
      "runtime",
      "check-project-share",
      "--project-share",
      opts.projectRoot,
      "--unfiltered-source",
      ...(opts.bridgeDemand
        ? ["--bridge-demand", JSON.stringify(opts.bridgeDemand)]
        : []),
      "--json",
    ],
    timeoutMs: 5000,
    signal: opts.signal,
  });
  if (
    !isRecord(result) ||
    result.source_admitted !== true ||
    typeof result.pool_initialized !== "boolean"
  ) {
    throw new ClosedCliError(
      "Native source admission returned an invalid receipt; startup hooks were not run."
    );
  }
  return result.pool_initialized;
}

/** Prepare the exact root without booting. Returns whether this request stopped an idle pool. */
async function addNativeProjectShare(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
  readonly invoke: typeof invokeNativeRuntime;
  readonly describe?: (runs: readonly string[]) => Promise<string>;
}): Promise<boolean> {
  const status = await opts.invoke({
    runtime: opts.runtime,
    cwd: opts.runtime.home,
    args: ["runtime", "status", "--json"],
    timeoutMs: 5000,
    signal: opts.signal,
  });
  if (!isRecord(status) || typeof status.phase !== "string") {
    throw new ClosedCliError(
      "Native runtime status returned an invalid receipt; the project share was not changed and startup hooks were not run."
    );
  }
  if (status.phase === "uninitialized") {
    throw new ClosedCliError(
      `This native home has no project pool yet. Start the first project with ${currentLauncherCommand(["up", "-d"])}, run ${currentLauncherCommand(["down"])} there, then prepare the additional folders.`
    );
  }
  // Only a running pool with a live provider is stopped from here; one still starting
  // or stopping, or a running record whose provider is gone, refuses as before.
  const running = status.phase === "running" && status.process_alive === true;
  if (
    !running &&
    (status.phase === "running" || status.process_alive === true)
  ) {
    throw runningPoolShareRefusal(
      "it is still starting or stopping, or its provider has exited"
    );
  }
  const added = await opts
    .invoke({
      runtime: opts.runtime,
      cwd: opts.runtime.home,
      args: [
        "runtime",
        "project-share",
        "add",
        "--project-share",
        opts.projectRoot,
        "--unfiltered-source",
        ...(running ? ["--stop-idle-pool"] : []),
        "--json",
      ],
      // Stopping the guest takes longer than the stopped-pool record update.
      timeoutMs: running ? 120_000 : 30_000,
      signal: opts.signal,
    })
    .catch(async (error: unknown) => {
      if (
        error instanceof NativeRuntimeRequestError &&
        (error.nativeCode === NATIVE_PROJECT_SHARE_EXTENSION_REQUIRED ||
          error.nativeCode === NATIVE_PROJECT_SHARE_POOL_IN_USE)
      ) {
        throw runningPoolShareRefusal(
          await inUseReason({
            ...opts,
            describe: opts.describe ?? describeLivePoolRuns,
          })
        );
      }
      // `runtime down` refuses while an image build runs, under the same lease.
      if (
        error instanceof NativeRuntimeRequestError &&
        error.nativeCode === "provider_busy"
      ) {
        throw runningPoolShareRefusal("a native image build is running");
      }
      throw error;
    });
  if (
    !isRecord(added) ||
    added.kind !== "project_share_added" ||
    added.project !== opts.projectRoot ||
    added.restarted !== false ||
    added.disks_preserved !== true ||
    (running && typeof added.stopped_idle_pool !== "boolean")
  ) {
    throw new ClosedCliError(
      "Native project share update returned an invalid receipt; startup hooks were not run."
    );
  }
  return added.stopped_idle_pool === true;
}

function writeNotice(line: string): void {
  if (!reportNativeImageNotice(line)) {
    process.stderr.write(`${line}\n`);
  }
}

/** Why the running pool is in use, naming the projects of its live runs. */
async function inUseReason(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly signal?: AbortSignal;
  readonly invoke: typeof invokeNativeRuntime;
  readonly describe: (runs: readonly string[]) => Promise<string>;
}): Promise<string> {
  const status = await opts
    .invoke({
      runtime: opts.runtime,
      cwd: opts.runtime.home,
      args: ["runtime", "status", "--json"],
      timeoutMs: 5000,
      signal: opts.signal,
    })
    .catch(() => undefined);
  const runs =
    isRecord(status) && Array.isArray(status.live_runs)
      ? status.live_runs.filter((run): run is string => typeof run === "string")
      : undefined;
  if (runs === undefined) {
    return "it is in use, and its live runs could not be read";
  }
  if (runs.length === 0) {
    return "it is in use (an open interactive session, which `hack exec-sessions --reconcile` clears once finished, or a pending recovery)";
  }
  return `it is in use by ${await opts.describe(runs)}`;
}

function runningPoolShareRefusal(reason: string): ClosedCliError {
  const down = currentLauncherCommand(["down"]);
  const up = currentLauncherCommand(["up", "-d"]);
  return new ClosedCliError(
    `The running native pool does not share this project root, and ${reason}, so it was not restarted to add it: a running pool's mounts never change. ` +
      `Run \`${down}\` in each running project, then \`${up}\` here to add this root. Run \`${up}\` in the first project again; the pool now shares both folders. To prepare several folders before starting any, run \`${currentLauncherCommand(["native", "prepare-share"])}\` in each additional project after the running projects are down. Startup hooks were not run.`
  );
}
