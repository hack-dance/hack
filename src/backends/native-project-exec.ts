import { noteNativeExitConfirmed } from "../lib/background-command/native-exit.ts";
import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import { waitForNativeProjectReady } from "../lib/native-start-wait.ts";
import { nativeAuthoredExecOptions } from "./native-authored-exec-options.ts";
import {
  isNativeCommandLeaseRefusal,
  isNativeCommandNotRun,
  NATIVE_COMMAND_LEASE_WAIT_SECONDS,
  nativeCommandLeaseRefusal,
  nativeCommandLeaseWaitReporter,
} from "./native-command-lease.ts";
import { prepareNativeExecEnvironment } from "./native-exec-environment.ts";
import { resolveNativeStartTimeoutSeconds } from "./native-graph-start-budget.ts";
import {
  nativeInteractiveExec,
  nativeInteractiveRequested,
} from "./native-interactive-exec.ts";
import { refreshNativeProjectDependencies } from "./native-project-dependency-refresh.ts";
import {
  type NativeOwnerExecProof,
  type NativeProjectPsResult,
  nativeProjectPs,
} from "./native-project-observe.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
  type NativeProjectRunScope,
} from "./native-project-run.ts";
import {
  extractWokenContainerIdentity,
  isNativeWakeContainersChangedError,
  isSleepingReceiptPhase,
  wakeNativeProjectRun,
} from "./native-project-sleep.ts";
import {
  invokeNativeRuntime,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
  nativeProviderPinMessage,
} from "./native-runtime-client.ts";

/**
 * The `graph exec` request's bound: the runtime's 35 s lease wait, the 30 s
 * exec, 20 s of output still arriving, the 5 s inspection grace and a 5 s
 * margin.
 */
export const NATIVE_EXEC_REQUEST_TIMEOUT_MS = 95_000;

/**
 * The delivery lifetime of an exec's fresh per-command values. The runtime
 * starts it when `graph exec` receives them, before its lease wait, and stops
 * that wait once the lifetime has passed. It covers the whole 35 s lease wait
 * (HACK-2729) and keeps the 30 s it gave delivery before that wait grew.
 */
export const NATIVE_EXEC_VALUES_LIFETIME_SECONDS =
  NATIVE_COMMAND_LEASE_WAIT_SECONDS + 30;

function refused(): Error {
  return new ClosedCliError(
    "Native exec identity or response is unconfirmed; command effects may have occurred. No request was replayed."
  );
}
function decode(value: unknown): Buffer {
  if (typeof value !== "string" || value.length > 6 * 1024 * 1024) {
    throw refused();
  }
  const bytes = Buffer.from(value, "base64");
  if (bytes.toString("base64") !== value) {
    throw refused();
  }
  return bytes;
}
const GENERATION = /^[a-f0-9]{64}$/;
function execIdentityPinArgs(opts: {
  readonly planId: string;
  readonly container: string;
  readonly generation: string;
}): string[] {
  return [
    "--expect-plan",
    opts.planId,
    "--expect-container",
    opts.container,
    "--expect-generation",
    opts.generation,
  ];
}

async function freshDelivery(opts: {
  readonly scope: NativeProjectRunScope;
  readonly mapping: NativeProjectRun;
  readonly service: string;
  readonly run: string;
  readonly container: string;
  readonly generation: string;
  readonly composeFile: string;
}) {
  const { mapping } = opts;
  if (mapping.run !== opts.run || !GENERATION.test(opts.generation)) {
    throw refused();
  }
  const extra = execIdentityPinArgs({
    planId: mapping.planId,
    container: opts.container,
    generation: opts.generation,
  });
  const values = await prepareNativeExecEnvironment({
    ...opts,
    run: mapping,
    composeFile: opts.composeFile,
  });
  if (
    JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
    JSON.stringify(mapping)
  ) {
    throw refused();
  }
  if (Object.keys(values).length === 0) {
    return { payload: undefined, extra, generation: opts.generation };
  }
  const payload = Buffer.from(
    JSON.stringify({
      version: 1,
      plan: mapping.planId,
      run: mapping.run,
      lifetime_seconds: NATIVE_EXEC_VALUES_LIFETIME_SECONDS,
      services: { [opts.service]: values },
    })
  );
  // `graph exec` re-checks these exact plan, container and generation pins
  // inside the runtime before delivering private stdin to the container.
  extra.push("--environment-stdin");
  return { payload, extra, generation: opts.generation };
}
/**
 * The `graph exec` request, with its own expired lease wait reported as a plain
 * refusal (HACK-2729). The exec's lease is the first thing `graph exec` takes, so
 * that refusal means the command did not run (the refresh before it did): it is
 * not an uncertain outcome.
 */
function withExecLeaseRefusal(
  invoke: typeof invokeNativeRuntime
): typeof invokeNativeRuntime {
  return async (request) => {
    try {
      return await invoke(request);
    } catch (error) {
      if (isNativeCommandLeaseRefusal(error)) {
        throw nativeCommandLeaseRefusal({
          nativeMessage: error.nativeMessage,
          command: "hack exec",
          stage: "exec",
        });
      }
      throw error;
    }
  };
}

/**
 * One bounded noninteractive command; fresh values use private stdin when a
 * Compose source is supplied. A refusal whose command was never sent releases a
 * native background command's admission slot: no guest process exists for it.
 */
export async function nativeProjectExec(
  opts: Parameters<typeof nativeProjectExecAttempt>[0]
): Promise<Awaited<ReturnType<typeof nativeProjectExecAttempt>>> {
  try {
    return await nativeProjectExecAttempt(opts);
  } catch (error) {
    if (isNativeCommandNotRun(error)) {
      await noteNativeExitConfirmed();
    }
    throw error;
  }
}

async function nativeProjectExecAttempt(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly service: string;
  readonly argv: readonly string[];
  readonly workdir?: string;
  readonly composeFile?: string;
  readonly invoke?: typeof invokeNativeRuntime;
  /** The lease-wait progress line; the CLI prints it once per command. */
  readonly onLeaseWait?: (holder: string) => void;
}) {
  if (!nativeAuthoredExecOptions(opts.service, opts.argv, opts.workdir)) {
    throw new ClosedCliError(
      "Native exec requires one service and bounded command arguments with an optional absolute workdir."
    );
  }
  const directRun = await loadNativeProjectRun(opts.scope);
  if (directRun?.direct) {
    const { directExec, directRefused } = await import(
      "./native-direct-project.ts"
    );
    if (directRun.direct.phase !== "running") {
      throw directRefused();
    }
    const environment = opts.composeFile
      ? await prepareNativeExecEnvironment({
          scope: opts.scope,
          run: directRun,
          service: opts.service,
          composeFile: opts.composeFile,
        })
      : undefined;
    if (
      JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
      JSON.stringify(directRun)
    ) {
      throw directRefused();
    }
    const result = await directExec(opts, {
      run: directRun,
      service: opts.service,
      argv: opts.argv,
      workdir: opts.workdir,
      environment,
    });
    await noteNativeExitConfirmed();
    if (
      JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
      JSON.stringify(directRun)
    ) {
      throw refused();
    }
    return result;
  }
  // `up` may have returned at started: wait for ready first, as scripts
  // written for `up -d && hack exec` expect (bounded by the start budget).
  let readyPs: NativeProjectPsResult | undefined;
  let ownerExecProof: NativeOwnerExecProof | undefined;
  await waitForNativeProjectReady({
    ps: async () => {
      ownerExecProof = undefined;
      const snapshot = await nativeProjectPs({
        ...opts,
        includeReadiness: true,
        onOwnerExecProof: (proof) => {
          ownerExecProof = proof;
        },
      });
      readyPs = snapshot;
      return snapshot;
    },
    budgetMs:
      resolveNativeStartTimeoutSeconds({
        env: process.env,
        project: undefined,
      }) * 1000,
    onWaiting: (line) => {
      process.stderr.write(`${line}\n`);
    },
  });
  // Auto-wake a sleeping project before refreshing dependencies or executing:
  // dependency refresh requires `ready-observed`, and waking preserves the
  // transparent sleep/wake experience for `hack exec`.
  let woke = false;
  if (
    readyPs?.status === "observed" &&
    isSleepingReceiptPhase(readyPs.phase) &&
    readyPs.run
  ) {
    const expectedContainers = extractWokenContainerIdentity(readyPs.items);
    if (!expectedContainers) {
      throw new ClosedCliError(
        "Native project containers could not be confirmed before wake (containers_changed); inspect with hack ps --json."
      );
    }
    try {
      await wakeNativeProjectRun({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        run: readyPs.run,
        expectedContainers,
        invoke: opts.invoke,
      });
      woke = true;
    } catch (error) {
      if (isNativeWakeContainersChangedError(error)) {
        throw new ClosedCliError(
          "Native project containers changed before wake; nothing was unpaused (containers_changed)."
        );
      }
      throw error;
    }
  }
  // Both requests that may wait for the lock (the refresh, then the exec) share
  // one progress line (HACK-2729).
  const onLeaseWait = nativeCommandLeaseWaitReporter({
    given: opts.onLeaseWait,
  });
  // When the live foreground owner already confirmed during `status_with_owner`
  // that this `ready-observed` run has zero host dependency bindings, no active
  // one-off jobs, and no pending extension/rebind, `refresh-dependencies` is a
  // provable no-op and we can reuse the verified owner generation and container
  // snapshot directly without two extra roundtrips.
  const verifiedNoopProof =
    !woke &&
    readyPs?.status === "observed" &&
    readyPs.phase === "ready-observed" &&
    ownerExecProof?.dependencyRefreshNoop === true &&
    ownerExecProof.mapping.run === readyPs.run &&
    GENERATION.test(ownerExecProof.generation)
      ? ownerExecProof
      : undefined;
  const refreshed = verifiedNoopProof
    ? {
        mapping: verifiedNoopProof.mapping,
        generation: verifiedNoopProof.generation,
        changedSlots: [],
      }
    : await refreshNativeProjectDependencies({
        ...opts,
        command: "hack exec",
        onLeaseWait,
      });
  // Re-read live container identities after dependency refresh so a same-run
  // replacement completing during refresh (even with changed_slots = []) is
  // freshly observed and pinned before `graph exec`.
  const before =
    verifiedNoopProof && readyPs ? readyPs : await nativeProjectPs(opts);
  if (before.status === "provider_pin_changed") {
    throw new NativeRuntimeRequestError({
      nativeCode: "provider_pin_changed",
      message: nativeProviderPinMessage(),
    });
  }
  if (!before.run) {
    throw new ClosedCliError(
      "Native project has not been started; no owned graph mapping exists."
    );
  }
  const service = before.items.find((item) => item.service === opts.service);
  const mappingUnchanged =
    before.run === refreshed.mapping.run &&
    JSON.stringify(await loadNativeProjectRun(opts.scope)) ===
      JSON.stringify(refreshed.mapping);
  if (
    before.status === "observed" &&
    before.phase === "ready-observed" &&
    mappingUnchanged &&
    !service
  ) {
    throw new ClosedCliError(
      `Native service ${opts.service} is not active in this run; nothing was executed.`
    );
  }
  if (
    !mappingUnchanged ||
    before.status !== "observed" ||
    before.phase !== "ready-observed" ||
    service?.state !== "running" ||
    !service.container
  ) {
    throw refused();
  }
  if (
    refreshed.mapping.run !== before.run ||
    !GENERATION.test(refreshed.generation)
  ) {
    throw refused();
  }
  const invoke = withExecLeaseRefusal(opts.invoke ?? invokeNativeRuntime);
  const { payload, extra, generation } = opts.composeFile
    ? await freshDelivery({
        scope: opts.scope,
        mapping: refreshed.mapping,
        service: opts.service,
        run: before.run,
        container: service.container,
        generation: refreshed.generation,
        composeFile: opts.composeFile,
      })
    : {
        payload: undefined,
        extra: execIdentityPinArgs({
          planId: refreshed.mapping.planId,
          container: service.container,
          generation: refreshed.generation,
        }),
        generation: refreshed.generation,
      };
  if (!opts.invoke && nativeInteractiveRequested()) {
    try {
      const exitCode = await nativeInteractiveExec({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        branch: opts.scope.branch,
        run: before.run,
        owner: refreshed.mapping.owner,
        plan: refreshed.mapping.planId,
        namespace: refreshed.mapping.namespace,
        service: opts.service,
        command: opts.argv,
        workdir: opts.workdir,
        native: false,
        payload,
        expectedContainer: service.container,
        expectedGeneration: generation,
      });
      return {
        exitCode,
        stdout: Buffer.alloc(0),
        stderr: Buffer.alloc(0),
        truncated: false,
      };
    } finally {
      payload?.fill(0);
    }
  }
  let value: unknown;
  try {
    value = await invoke({
      runtime: opts.runtime,
      cwd: opts.scope.projectRoot,
      // The runtime may first wait up to 35 s for the provider lease, which a ready
      // owner holds briefly (HACK-2669) and another project's stop holds for its
      // whole stop (HACK-2729). Its 30 s exec bound may then be followed by up to
      // 20 s of reading output that is still arriving and a 5 s inspection grace
      // (HACK-2357); do not kill it first.
      timeoutMs: NATIVE_EXEC_REQUEST_TIMEOUT_MS,
      serviceExecResponse: true,
      onLeaseWait,
      privateInput: payload,
      args: [
        "graph",
        "exec",
        "--run-id",
        before.run,
        "--service",
        opts.service,
        "--timeout-seconds",
        "30",
        "--json",
        ...extra,
        ...(opts.workdir ? ["--workdir", opts.workdir] : []),
        "--",
        ...opts.argv,
      ],
    });
  } finally {
    payload?.fill(0);
  }
  if (
    !(isRecord(value) && Number.isInteger(value.exit_code)) ||
    typeof value.exit_code !== "number" ||
    value.exit_code < 0 ||
    value.exit_code > 255 ||
    typeof value.truncated !== "boolean"
  ) {
    throw refused();
  }
  const stdout = decode(value.stdout_base64),
    stderr = decode(value.stderr_base64);
  if (verifiedNoopProof && value.post_verified === true) {
    // Only on dependency-free runs (where the owner proved `dependency_refresh_noop`
    // before exec) AND when `service_exec_inner` confirmed unchanged container
    // `StartedAt`, provider pin, and healthy post-exec foreground owner status
    // (including publisher liveness via `Publishers::observe_readonly`) can we
    // skip the extra post-exec `nativeProjectPs` RPC. Still confirm the local
    // project run mapping did not switch.
    if (
      JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
      JSON.stringify(refreshed.mapping)
    ) {
      throw refused();
    }
  } else {
    const after = await nativeProjectPs(opts);
    if (after.status === "provider_pin_changed") {
      throw new NativeRuntimeRequestError({
        nativeCode: "provider_pin_changed",
        message: nativeProviderPinMessage(),
      });
    }
    if (
      after.status !== "observed" ||
      after.run !== before.run ||
      after.items.find((item) => item.service === opts.service)?.container !==
        service.container
    ) {
      throw refused();
    }
  }
  // A native background command's supervisor holds the admission slot
  // unless the guest exit code is known; it is, from here on.
  await noteNativeExitConfirmed();
  return {
    exitCode: value.exit_code,
    stdout,
    stderr,
    truncated: value.truncated,
  };
}
