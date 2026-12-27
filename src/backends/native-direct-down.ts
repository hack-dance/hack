import { ClosedCliError } from "../lib/cli-result.ts";
import { selectDirectLifecycle } from "./native-direct-lifecycle.ts";
import {
  type DirectContext,
  directRefused,
  directStatus,
} from "./native-direct-project.ts";
import type { nativeProjectDown } from "./native-project-down.ts";
import { openNativeDownHookSession } from "./native-project-down-hooks.ts";
import {
  assertNativeProjectFinalization,
  captureNativeProjectFinalization,
  waitNativeProjectFinalization,
} from "./native-project-finalization.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
  saveNativeProjectRun,
  withVerifiedNativeRestartLock,
} from "./native-project-run.ts";

export async function requireDirectRun(
  ctx: DirectContext,
  run: NativeProjectRun
) {
  if (
    !run.direct ||
    JSON.stringify(await loadNativeProjectRun(ctx.scope)) !==
      JSON.stringify(run)
  ) {
    throw directRefused();
  }
}

function stoppedMapping(run: NativeProjectRun): NativeProjectRun {
  return { ...run, direct: { phase: "idle", boot: null } };
}

const DIRECT_DOWN_TIMEOUT_MS = 45_000;

/** The native home retires the VM before the checkout acknowledges the stop.
 * A lost acknowledgement is retryable against this same enrollment only. */
async function stopDirectVm(
  ctx: DirectContext,
  run: NativeProjectRun,
  verify: () => Promise<void>
) {
  await verify();
  const result = await directStatus(ctx, "down", {
    run,
    timeoutMs: DIRECT_DOWN_TIMEOUT_MS,
  });
  await verify();
  return result;
}

async function publishIdle(ctx: DirectContext, run: NativeProjectRun) {
  await saveNativeProjectRun({
    ...ctx.scope,
    expected: run,
    run: stoppedMapping(run),
  });
}

export async function retireDirect(
  ctx: DirectContext,
  run: NativeProjectRun,
  verify = () => requireDirectRun(ctx, run)
) {
  const result = await stopDirectVm(ctx, run, verify);
  await publishIdle(ctx, run);
  return result;
}

type Options = Parameters<typeof nativeProjectDown>[0];

type Selection = Awaited<ReturnType<typeof selectDirectLifecycle>> | undefined;
type Verify = (selected: NativeProjectRun) => Promise<void>;

async function finishIdle(
  opts: Options,
  run: NativeProjectRun,
  lifecycle: Selection,
  verify: Verify
) {
  const { scope } = opts;
  if (lifecycle?.pending()) {
    // Only an interrupted helper release may run again. Do not replay
    // hooks, send another VM stop or stop a new lifecycle controller.
    const token = await captureNativeProjectFinalization({ scope, run });
    if ((await directStatus(opts, "ps", { run })).phase !== "idle") {
      throw directRefused();
    }
    await lifecycle.release(async () => {
      await assertNativeProjectFinalization({
        scope,
        run,
        token,
        acknowledged: true,
      });
      await verify(run);
    });
  }
  return {
    backend: "native",
    status: "not_started",
    dataPreserved: true,
  } as const;
}

async function retireController(
  opts: Options,
  lifecycle: Selection,
  run: NativeProjectRun,
  mayHaveFinalized: boolean,
  check: () => Promise<void>
) {
  if (lifecycle) {
    try {
      await lifecycle.retire(check);
    } catch (error) {
      // The launching CLI may have retired this controller after idle
      // was published. Require its acknowledgement and a positive empty
      // journal below before allowing any helper release.
      if (!mayHaveFinalized) {
        throw error;
      }
    }
  } else {
    await opts.retireHostProcesses?.(run);
  }
}

async function stopRunning(
  opts: Options,
  run: NativeProjectRun,
  lifecycle: Selection,
  verify: Verify
) {
  const { scope } = opts;
  const live = run.direct?.phase === "running";
  const token = live
    ? await captureNativeProjectFinalization({ scope, run })
    : undefined;
  const current = async (selected: NativeProjectRun, acknowledged = false) => {
    if (token) {
      await assertNativeProjectFinalization({
        scope,
        run,
        token,
        acknowledged,
      });
    }
    await verify(selected);
  };
  const configured = opts.hooks;
  const journal =
    live && configured
      ? await openNativeDownHookSession({
          scope,
          run,
          configured: configured.configured,
          graphStopped: false,
        })
      : undefined;
  const before = await directStatus(opts, "ps", { run });
  await current(run);
  await opts.before?.(run);
  if (journal && configured) {
    await journal.before(async () => {
      await current(run);
      await configured.run({ phase: "before", run, graphStopped: false });
    });
  }
  if (lifecycle) {
    await lifecycle.mark(() => current(run));
  } else {
    await current(run);
    await opts.beforeCleanup?.(run);
  }
  // A running frontend needs idle to begin finalization. A provisional
  // start may have no frontend receipt at all. Keep it in starting until
  // release succeeds so a retry can recheck the same stop and helper ledger.
  const stopped = await stopDirectVm(opts, run, () => current(run));
  if (live) {
    await publishIdle(opts, run);
  }
  const selected = live ? stoppedMapping(run) : run;

  await retireController(opts, lifecycle, run, Boolean(token), () =>
    current(selected)
  );
  if (token) {
    await waitNativeProjectFinalization({
      scope,
      run,
      token,
      timeoutMs: opts.finalizationTimeoutMs,
    });
  }
  const acknowledged = () => current(selected, true);
  await lifecycle?.release(acknowledged);
  await acknowledged();
  if (!live) {
    await publishIdle(opts, run);
  }
  if (journal && configured) {
    await journal.after(async () => {
      await acknowledged();
      await configured.run({ phase: "after", run, graphStopped: true });
    });
  }
  await opts.after?.(run);
  if (stopped.graceful === false) {
    opts.notice?.(
      "The direct VM stopped without confirming a graceful exit. Its data directories were retained."
    );
  }
  const { killTimeouts } = stopped;
  const remaining = new Set(stopped.services);
  const confirmed =
    live &&
    before.running &&
    killTimeouts?.length &&
    killTimeouts.every(
      ({ service, waitMs }) =>
        waitMs <= DIRECT_DOWN_TIMEOUT_MS &&
        before.services.includes(service) &&
        !before.completed.includes(service) &&
        !stopped.completed.includes(service) &&
        remaining.delete(service)
    );
  return {
    backend: "native",
    status: "stopped",
    run: run.run,
    dataPreserved: true,
    ...(confirmed ? { killTimeouts } : {}),
  } as const;
}

export async function directDown(opts: Options, run: NativeProjectRun) {
  if (!run.direct || opts.sleep || opts.deferFinalization) {
    throw new ClosedCliError(
      "Use plain hack down to stop this direct VM and retain its data."
    );
  }
  return await withVerifiedNativeRestartLock(
    opts.scope,
    async (_, verifyLock) => {
      const scope = opts.scope;
      const verify = async (selected: NativeProjectRun) => {
        await requireDirectRun(opts, selected);
        await verifyLock();
      };
      await verify(run);
      if (run.direct?.phase === "reserving") {
        throw new ClosedCliError(
          "Direct VM enrollment did not finish. Retry hack up with the original project."
        );
      }
      const lifecycle = opts.directLifecycle
        ? await selectDirectLifecycle(opts.directLifecycle, scope, run)
        : undefined;
      return run.direct?.phase === "idle"
        ? finishIdle(opts, run, lifecycle, verify)
        : stopRunning(opts, run, lifecycle, verify);
    }
  );
}
