/**
 * The native VM for a native-format project's start (HACK-3007).
 *
 * A native-format `hack up` used to need a native runtime that was already
 * running: on a stopped one, or in a home with no VM yet, it refused with
 * "Native runtime is not running" and named no command that starts it, while
 * a Compose-format project in the same home started the VM itself. A
 * native-format start now does the same, once its own static checks have
 * passed and before any hook, host process or startup intent:
 *
 * - `runtime status` proves the runtime running, or cannot be read: nothing
 *   is done here. After an unreadable status, and after a lifecycle hook ran
 *   in between, the start's later read-only check still refuses a runtime
 *   that is stopped.
 * - the home has no VM yet (`uninitialized`): `runtime up` creates one from
 *   what this project needs, with the arguments a Compose-format start sends
 *   for the same needs ({@link nativeAuthoredPoolCreateArgs}).
 * - the VM exists and is not running: `runtime up --json` boots it exactly as
 *   its record describes. The runtime never resizes or re-shares an existing
 *   VM for a start, so asking for more here could only refuse.
 * - the provider exited while its record still says running
 *   (`process-exited`): `runtime recover` first, as `up` and `down` of a
 *   Compose-format project do (HACK-2579).
 *
 * Starting the VM grants nothing: the start's review, reservation and the
 * runtime's own admission of the graph follow as on a VM that was running.
 *
 * A VM is created only from the machine's own choices. A start that could not
 * look them up (see {@link NativeAuthoredPoolSettingsUnknownError}) creates
 * none: a VM made without them would have unrestricted outbound access even
 * on a machine that approves named hosts only.
 */

import { currentLauncherCommand } from "../lib/candidate-launcher.ts";
import { isRecord } from "../lib/guards.ts";
import {
  nativeAdmissionRefusalMessage,
  nativeAdmissionUnreadMessage,
} from "./native-admission-refusal.ts";
import {
  type NativePreparedBase,
  preparedBaseArguments,
} from "./native-prepared-base.ts";
import type { NativeRuntimeSelection } from "./native-runtime-client.ts";
import {
  invokeNativeRuntime,
  NATIVE_ADMISSION_REJECTED,
  NativeRuntimeRequestError,
  nativeFailureNote,
  nativeProviderPinMessage,
} from "./native-runtime-client.ts";
import {
  nativeRuntimeStatusStopped,
  recoverExitedNativeRuntime,
} from "./native-runtime-preflight.ts";

/** What the project's reviewed plan needs from a VM created for it. */
export type NativeAuthoredPoolNeeds = {
  /** A workload mounts project source, which needs the project's own share. */
  readonly source: boolean;
  /** The start publishes the project's one route, which uses one bridge socket. */
  readonly route: boolean;
};

/** The machine's choices for a new VM, as a Compose-format start resolves them. */
export type NativeAuthoredPoolSettings = {
  /** The machine grants sharing this project's tree with the VM. */
  readonly sharedSource: boolean;
  /** Approved outbound hosts; empty selects plain internet access. */
  readonly allowedHosts: readonly string[];
  readonly preparedBase?: NativePreparedBase;
};

/**
 * The home has no VM yet and this start does not know the machine's choices
 * for a new one, because the project's name, which the machine settings file
 * is kept under, could not be read. No VM is created and no request that can
 * change the runtime is sent.
 */
export class NativeAuthoredPoolSettingsUnknownError extends Error {
  constructor() {
    super(
      "The machine's settings for a new native VM could not be looked up; no VM was created."
    );
    this.name = "NativeAuthoredPoolSettingsUnknownError";
  }
}

/**
 * Bridge and dependency sockets a VM this start creates has at least. They
 * are the spare capacity the runtime gives the new VM of a Compose-format
 * project (`fresh_project_capacity` in the runtime: 16 and 8). The runtime
 * applies that only to a VM created with a project share, which a
 * native-format project often does not need, and it never resizes a VM. So
 * without this floor a first project with no route created a home in which no
 * project could publish a route or a port (HACK-2573 has the resize).
 */
export const NATIVE_AUTHORED_NEW_POOL_BRIDGE_SOCKETS = 16;
export const NATIVE_AUTHORED_NEW_POOL_DEPENDENCY_SOCKETS = 8;

/** Upper bound of the read-only status check that decides whether to start. */
const STATUS_TIMEOUT_MS = 5000;

/** Whether any workload of the plan mounts project source. */
export function nativeAuthoredPlanMountsSource(plan: unknown): boolean {
  return (
    isRecord(plan) &&
    [plan.services, plan.jobs].some(
      (group) =>
        isRecord(group) &&
        Object.values(group).some(
          (workload) =>
            isRecord(workload) &&
            Array.isArray(workload.mounts) &&
            workload.mounts.some(
              (mount) => isRecord(mount) && Object.hasOwn(mount, "source")
            )
        )
    )
  );
}

/**
 * The `runtime up` request that creates a home's first VM for a native-format
 * project: the Development profile, the project's own share only when a
 * workload mounts source and the machine grants it, the socket capacity a
 * Compose-format project's new VM has (which covers the one bridge socket of
 * a published route), and the machine's network and prepared-base choices. A
 * native-format graph keeps its implicit outbound network, so the VM gets
 * internet access unless the machine names approved hosts.
 */
export function nativeAuthoredPoolCreateArgs(opts: {
  readonly projectRoot: string;
  readonly needs: NativeAuthoredPoolNeeds;
  readonly settings: NativeAuthoredPoolSettings;
}): string[] {
  const { needs, settings } = opts;
  const bridgeSockets = Math.max(
    needs.route ? 1 : 0,
    NATIVE_AUTHORED_NEW_POOL_BRIDGE_SOCKETS
  );
  return [
    "runtime",
    "up",
    "--profile",
    "development",
    ...(needs.source && settings.sharedSource
      ? ["--project-share", opts.projectRoot, "--unfiltered-source"]
      : []),
    "--minimum-bridge-sockets",
    String(bridgeSockets),
    "--minimum-dependency-sockets",
    String(NATIVE_AUTHORED_NEW_POOL_DEPENDENCY_SOCKETS),
    ...(settings.allowedHosts.length > 0
      ? settings.allowedHosts.flatMap((host) => ["--allow-host", host])
      : ["--internet"]),
    ...preparedBaseArguments(settings.preparedBase),
    "--json",
  ];
}

/** The one line a start prints when it creates the home's first VM. */
export const NATIVE_AUTHORED_POOL_CREATE_NOTICE =
  "The native runtime has no VM yet; creating and starting it for this project. The first start takes longer.";

/** The one line a start prints when it boots a VM that was stopped. */
export const NATIVE_AUTHORED_POOL_START_NOTICE =
  "The native runtime is not running; starting it for this project.";

/**
 * What the start knows about the native VM after this check: it `started` it,
 * `runtime status` proved it `running`, or the status could not be read
 * (`unknown`).
 */
export type NativeAuthoredPoolState = "started" | "running" | "unknown";

/** Whether a `runtime status --json` reply proves a running runtime. */
function provenRunning(status: unknown): boolean {
  return (
    isRecord(status) &&
    status.phase === "running" &&
    status.process_alive !== false
  );
}

/**
 * Start the native VM for a native-format start when `runtime status` proves
 * it is not running, and report what is known about it. A failed recovery or
 * `runtime up` throws the runtime's own closed error; nothing of the project
 * exists at that point.
 *
 * `starting` is called once, before the first request that can change the
 * runtime, with whether the VM is created; `started` once it is up.
 */
export async function startNativePoolForAuthoredStart(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly needs: NativeAuthoredPoolNeeds;
  /**
   * The machine's choices for a VM this start creates; undefined when they
   * could not be looked up, and then a home without a VM refuses
   * ({@link NativeAuthoredPoolSettingsUnknownError}). An existing VM starts
   * as its record describes and needs none.
   */
  readonly settings: NativeAuthoredPoolSettings | undefined;
  /** The start's cancellation; every request observes it. */
  readonly signal: AbortSignal;
  /** The bound of the status check; at most {@link STATUS_TIMEOUT_MS}. */
  readonly statusTimeoutMs?: number;
  readonly starting?: (created: boolean) => void;
  readonly started?: () => void;
  /** Where the one-line notices go; stderr by default. */
  readonly notice?: (line: string) => void;
  readonly onLeaseWait?: (holder: string) => void;
  readonly invoke?: typeof invokeNativeRuntime;
}): Promise<NativeAuthoredPoolState> {
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const notice =
    opts.notice ?? ((line: string) => process.stderr.write(`${line}\n`));
  const status = await invoke({
    runtime: opts.runtime,
    cwd: opts.projectRoot,
    // HACK-3457: the runtime returns guest memory 15 s after a project stops
    // unless a start arrives, and it sees a start only once the start's graph
    // owner has recorded the run, seconds from now. With `--start-hold` this
    // first read cancels that pending memory return first, so it never runs
    // under this start. It never waits for the runtime's lease.
    args: ["runtime", "status", "--json", "--start-hold"],
    timeoutMs: Math.min(
      STATUS_TIMEOUT_MS,
      opts.statusTimeoutMs ?? STATUS_TIMEOUT_MS
    ),
    signal: opts.signal,
  }).catch(() => undefined);
  // An unreadable status proves nothing; the start's later check decides.
  if (!nativeRuntimeStatusStopped(status) || opts.signal.aborted) {
    return provenRunning(status) && !opts.signal.aborted
      ? "running"
      : "unknown";
  }
  const phase = isRecord(status) ? status.phase : undefined;
  const created = phase === "uninitialized";
  opts.starting?.(created);
  const settings = opts.settings;
  if (created && settings === undefined) {
    throw new NativeAuthoredPoolSettingsUnknownError();
  }
  notice(
    created
      ? NATIVE_AUTHORED_POOL_CREATE_NOTICE
      : NATIVE_AUTHORED_POOL_START_NOTICE
  );
  if (phase === "process-exited") {
    // A state that changed since the status read recovers nothing; `runtime
    // up` then reports the state it finds.
    await recoverExitedNativeRuntime({
      runtime: opts.runtime,
      cwd: opts.projectRoot,
      invoke,
      notice,
      signal: opts.signal,
    });
    if (opts.signal.aborted) {
      throw new NativeRuntimeRequestError({
        message:
          "Native project start was canceled before the native runtime was started.",
      });
    }
  }
  await invoke({
    runtime: opts.runtime,
    cwd: opts.projectRoot,
    args:
      created && settings !== undefined
        ? nativeAuthoredPoolCreateArgs({
            projectRoot: opts.projectRoot,
            needs: opts.needs,
            settings,
          })
        : ["runtime", "up", "--json"],
    signal: opts.signal,
    ...(opts.onLeaseWait ? { onLeaseWait: opts.onLeaseWait } : {}),
  });
  opts.started?.();
  return "started";
}

const CODE = /^[a-z][a-z0-9_]{0,63}$/;

/**
 * What `hack up` says when the VM could not be started for a native-format
 * start: that nothing of the project was started, the runtime's own closed
 * code and fixed sentence when it gave them, and the next command. Only fixed
 * text, a checked code and the runtime's validated sentence appear.
 *
 * A start the runtime refused before booting the VM (`admission_rejected`:
 * free disk or memory under the budget, pressure, a thermal warning or swap)
 * is reported in the same words as for a Compose-format start (HACK-3001):
 * the reasons with their numbers and what to do about them.
 *
 * A home without a VM whose machine settings could not be looked up says so:
 * no VM was created (see {@link NativeAuthoredPoolSettingsUnknownError}).
 */
export function nativeAuthoredPoolStartReport(error: unknown): string {
  const refused = "so this project was not started.";
  if (error instanceof NativeAuthoredPoolSettingsUnknownError) {
    return `The native runtime has no VM yet, and the machine's settings for a new one (source sharing, approved outbound hosts and the prepared base) could not be looked up because this project's name could not be read. No VM was created, ${refused} Run ${currentLauncherCommand(["config", "validate"])} in this project, then run this command again.`;
  }
  const next = `Run ${currentLauncherCommand(["doctor"])} for the native runtime's state, then run this command again.`;
  if (
    !(
      error instanceof NativeRuntimeRequestError &&
      error.nativeCode !== undefined &&
      CODE.test(error.nativeCode)
    )
  ) {
    return `The native runtime could not be started, ${refused} ${next}`;
  }
  if (error.nativeCode === NATIVE_ADMISSION_REJECTED) {
    return error.nativeAdmission
      ? nativeAdmissionRefusalMessage(error.nativeAdmission)
      : nativeAdmissionUnreadMessage(currentLauncherCommand(["doctor"]));
  }
  if (error.nativeCode === "provider_pin_changed") {
    return `The native runtime could not be started (provider_pin_changed), ${refused} ${nativeProviderPinMessage()}`;
  }
  const cause =
    error.nativeCauseCode !== undefined && CODE.test(error.nativeCauseCode)
      ? `: ${error.nativeCauseCode}`
      : "";
  return `The native runtime could not be started (${error.nativeCode}${cause}), ${refused}${nativeFailureNote({ message: error.nativeMessage })} ${next}`;
}
