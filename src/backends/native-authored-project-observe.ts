import { isRecord } from "../lib/guards.ts";
import {
  nativeAuthoredRouteAddress,
  parseNativeAuthoredControl,
} from "./native-authored-graph-protocol.ts";
import {
  type NativeAuthoredProjectRunScope,
  nativeAuthoredProjectNamespace,
  withAuthoredDirectStatus,
  withNativeAuthoredProjectStatus,
} from "./native-authored-project-run.ts";
import { withPinnedRuntimeBinary } from "./native-authored-runtime-binary.ts";
import { type DirectPsObservation, directPs } from "./native-direct-observe.ts";
import { isNativeStoppedPoolPhase } from "./native-https-pool-boot.ts";
import {
  invokeNativeRuntime,
  isNativeRuntimeNotRunning,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";
import { nativeRuntimeFirstRun } from "./native-runtime-setup-state.ts";

function refused(): never {
  throw new Error(
    "Native authored status is unconfirmed or its selection changed; values omitted."
  );
}
function active(signal?: AbortSignal) {
  if (signal?.aborted) {
    return refused();
  }
}
type Item = {
  readonly service: string;
  readonly container: string | null;
  readonly state: string;
  readonly health: string | null;
  readonly exitCode: number | null;
  readonly readiness?: "started" | "healthy" | "completed";
  /**
   * The published route of this service (HACK-3013), as `hack up` reports it:
   * `https://<hostname>` with the machine's native HTTPS port unless it is 443.
   * Absent for a service without a published route and when no port was given.
   */
  readonly address?: string;
};
export type NativeAuthoredProjectStatus = {
  readonly backend: "native";
  /**
   * `runtime_not_running`: a Ready generation is saved but the candidate
   * runtime is stopped. Nothing was observed: `phase` is null, `items` empty.
   */
  readonly status:
    | "not_started"
    /** `hack native setup` has not run and the project has no native state (HACK-2883). */
    | "runtime_not_set_up"
    | "pending"
    | "runtime_busy"
    | "runtime_not_running"
    | "runtime_degraded"
    | "observed";
  readonly recovery_pending?: true;
  readonly run: string | null;
  readonly phase: string | null;
  readonly items: readonly Item[];
  /**
   * `lost`: the run's foreground `hack up` is gone while its graph owner
   * still runs the project (HACK-2780); plain `hack down` stops it.
   */
  readonly frontend?: "lost";
};

/** One service of an observed run: its container, fresh state and published route. */
function observedItem(
  current: ReturnType<typeof parseNativeAuthoredControl>,
  service: string,
  opts: {
    readonly includeReadiness: boolean | undefined;
    readonly httpsPort: number | null | undefined;
    readonly preferredHostname: string | undefined;
  }
): Item {
  const observation = current.observations?.[service];
  const resource = current.receipt.resources[`container:${service}`];
  if (!resource?.id) {
    return refused();
  }
  const address = nativeAuthoredRouteAddress({
    route: resource.routing,
    httpsPort: opts.httpsPort,
    preferred: opts.preferredHostname,
  });
  return {
    service,
    ...(address === undefined ? {} : { address }),
    ...(opts.includeReadiness
      ? { readiness: current.receipt.readiness[service] }
      : {}),
    container: resource.id,
    state: observation?.state ?? "absent",
    health: observation?.state === "running" ? observation.health : null,
    exitCode: observation?.state === "exited" ? observation.code : null,
  };
}

/** One authenticated current status request, with no input acquisition or mutation.
 * Receipt phase is historical; only fresh member observations supply state/health. */
export async function nativeAuthoredProjectPs(input: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeAuthoredProjectRunScope;
  readonly signal?: AbortSignal;
  readonly includeReadiness?: boolean;
  /** The machine's native HTTPS port; a routed service's `address` needs it. */
  readonly httpsPort?: number | null;
  /**
   * The host `hack open` gives (HACK-3048). A routed service's `address`
   * shows it when the run serves it, and the route's first host otherwise.
   */
  readonly preferredHostname?: string;
  /** Inspect this boot while the authored record and runtime executable are
   * held. Neither the record nor the runtime belongs in the public result. */
  readonly onDirectStatus?: (status: DirectPsObservation) => Promise<void>;
  /** A repeated detached start can inspect an enrolled Direct VM even if
   * shared pool setup is incomplete. Never ask a pool owner in that case. */
  readonly directOnly?: true;
  readonly invoke?: typeof invokeNativeRuntime;
  /** Control seam; production always uses the held saved-status owner. */
  readonly withStatus?: typeof withNativeAuthoredProjectStatus;
  /** Control seam for the authenticated completed-recovery history check. */
  readonly completedRecoveryIsEmpty?: (
    scope: NativeAuthoredProjectRunScope
  ) => Promise<boolean>;
}): Promise<NativeAuthoredProjectStatus> {
  const runtime = { ...input.runtime },
    scope = { ...input.scope },
    signal = input.signal;
  const invoke = input.invoke ?? invokeNativeRuntime;
  const withStatus = input.withStatus ?? withNativeAuthoredProjectStatus;
  active(signal);
  if (runtime.home !== scope.nativeHome) {
    return refused();
  }
  if (
    await nativeRuntimeFirstRun({
      home: scope.nativeHome,
      projectRoot: scope.projectRoot,
      projectDir: scope.projectDir,
    })
  ) {
    return {
      backend: "native",
      status: "runtime_not_set_up",
      run: null,
      phase: null,
      items: [],
    };
  }
  // A Direct refusal is final. Pool recovery cannot prove that a different
  // provider's retained enrollment was removed.
  if (!input.withStatus) {
    const direct = await withAuthoredDirectStatus(scope, (run, check) =>
      withPinnedRuntimeBinary(
        { binary: runtime.binary, signal, refused },
        async (pin) => {
          await check();
          await pin.check();
          let snapshot: DirectPsObservation | undefined;
          const observed = await directPs(
            {
              runtime,
              scope,
              signal,
              invoke,
              includeReadiness: input.includeReadiness,
              onDirectStatus: (status) => {
                snapshot = status;
              },
            },
            run
          );
          await pin.check();
          if (snapshot && input.onDirectStatus) {
            await check();
            await input.onDirectStatus(snapshot);
            await pin.check();
          }
          return observed;
        }
      )
    );
    if (direct) {
      active(signal);
      return direct;
    }
  }
  if (input.directOnly) {
    return refused();
  }
  let result: NativeAuthoredProjectStatus;
  try {
    result = await withStatus<NativeAuthoredProjectStatus>(
      scope,
      async (saved) => {
        active(signal);
        if (!saved.ready) {
          return {
            backend: "native",
            status: saved.pending ? "pending" : "not_started",
            run: null,
            phase: null,
            items: [],
          };
        }
        const receipt = saved.ready.record.receipt;
        if (
          receipt.review.provenance.namespace !==
          nativeAuthoredProjectNamespace(scope)
        ) {
          return refused();
        }
        return await withPinnedRuntimeBinary(
          { binary: runtime.binary, signal, refused },
          async (pin) => {
            const check = async () => {
              await pin.check();
              await saved.assertFresh();
              active(signal);
            };
            await check();
            let value: unknown;
            try {
              value = await invoke({
                runtime,
                cwd: scope.projectRoot,
                args: [
                  "graph",
                  "native",
                  "control",
                  "--run-id",
                  receipt.review.provenance.run,
                  "--action",
                  "observe",
                  "--json",
                ],
                timeoutMs: 15_000,
                signal,
                boundNativeStatusDrain: true,
              });
            } catch (error: unknown) {
              const changed =
                error instanceof NativeRuntimeRequestError &&
                (error.nativeCode === "graph_status_changed" ||
                  (error.nativeCode === "native_graph_foreground" &&
                    error.nativeCauseCode === "graph_status_changed"));
              if (!(changed || isNativeRuntimeNotRunning(error))) {
                throw error;
              }
              // A stopped runtime is a status, not a refusal; the same saved
              // selection and executable must still hold.
              await check();
              return {
                backend: "native",
                status: changed ? "runtime_busy" : "runtime_not_running",
                run: receipt.review.provenance.run,
                phase: null,
                items: [],
              };
            }
            await check();
            const current = parseNativeAuthoredControl(
              value,
              receipt,
              "observe"
            );
            const items = Object.keys(current.receipt.readiness).map(
              (service) =>
                observedItem(current, service, {
                  includeReadiness: input.includeReadiness,
                  httpsPort: input.httpsPort,
                  preferredHostname: input.preferredHostname,
                })
            );
            await check();
            return {
              backend: "native",
              status: "observed",
              run: receipt.review.provenance.run,
              phase: current.receipt.phase,
              items,
            };
          }
        );
      }
    );
  } catch (error) {
    // Recovery owns these files, so the ordinary saved-status reader must refuse.
    active(signal);
    const recovery = await import("./native-authored-project-recovery.ts");
    const isEmpty =
      input.completedRecoveryIsEmpty ??
      recovery.nativeAuthoredCompletedRecoveryIsEmpty;
    if (await isEmpty(scope).catch(() => false)) {
      active(signal);
      return {
        backend: "native",
        status: "not_started",
        run: null,
        phase: null,
        items: [],
      };
    }
    const run = await recovery
      .nativeAuthoredStoppedRecoveryRun(scope, () =>
        withPinnedRuntimeBinary(
          { binary: runtime.binary, signal, refused },
          async (pin) => {
            await pin.check();
            const status = await invoke({
              runtime,
              cwd: scope.projectRoot,
              args: ["runtime", "status", "--json"],
              timeoutMs: 15_000,
              signal,
            });
            await pin.check();
            return stoppedPool(status);
          }
        )
      )
      .catch(() => null);
    active(signal);
    if (run === null) {
      throw error;
    }
    return {
      backend: "native",
      status: "runtime_not_running",
      recovery_pending: true,
      run,
      phase: null,
      items: [],
    };
  }
  active(signal);
  return result;
}

/** Transitional phases (including quiescing) and incomplete status replies prove nothing. */
function stoppedPool(status: unknown): boolean {
  return (
    isRecord(status) &&
    ((isNativeStoppedPoolPhase(status.phase) &&
      (status.process_alive === null || status.process_alive === false)) ||
      (status.phase === "process-exited" && status.process_alive === false))
  );
}
