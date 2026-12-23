import { randomBytes } from "node:crypto";
import { watch } from "node:fs";
import { dirname } from "node:path";
import { ClosedCliError } from "../lib/cli-result.ts";
import { isNativeDetachedOwnerProcess } from "../lib/native-detached-up.ts";
import { requireDirectRun, retireDirect } from "./native-direct-down.ts";
import {
  acquireDirectHttps,
  borrowDirectHttps,
  directHttpsRoutes,
} from "./native-direct-https.ts";
import { directReady } from "./native-direct-observe.ts";
import {
  type DirectContext,
  type DirectInput,
  type DirectStatus,
  directRefused,
  directStatus,
  enrollDirect,
  selectDirect,
} from "./native-direct-project.ts";
import { nativeStartBudgetSeconds } from "./native-graph-start-budget.ts";
import {
  type NativeBuildRequest,
  nativeRebuildRequested,
} from "./native-project-builds.ts";
import { beginNativeProjectFinalization } from "./native-project-finalization.ts";
import {
  createNativeForegroundStop,
  nativeForegroundStopSignals,
} from "./native-project-foreground-stop.ts";
import {
  type NativeProjectInput,
  requireNativeShellDeliveryFits,
} from "./native-project-input.ts";
import type {
  NativeProjectReviewSelection,
  withNativeProjectReview,
} from "./native-project-review.ts";
import {
  directRunStopped,
  type NativeProjectRun,
  type NativeRunEnvironmentMarkers,
  nativeRunMappingPath,
  saveNativeProjectRun,
  withNativeRestartLock,
} from "./native-project-run.ts";
import type {
  NativeProjectStartOptions,
  verifyHttpsRoutes,
} from "./native-project-start.ts";
import { sentinelStaticReviewComposeJson } from "./native-project-start-preflight.ts";
import type { invokeNativeRuntime } from "./native-runtime-client.ts";
import {
  applyNativeRuntimeMetadata,
  type NativeRuntimeMetadataSelection,
  verifyNativeRuntimeMetadataRoutes,
} from "./native-runtime-metadata.ts";

interface Settings {
  readonly builds: ReadonlyMap<string, NativeBuildRequest>;
  readonly opts: NativeProjectStartOptions;
  readonly input: NativeProjectInput;
  readonly retained?: NativeProjectRun | null;
  readonly environmentMarkers: NativeRunEnvironmentMarkers;
  readonly runtimeMetadata?: NativeRuntimeMetadataSelection;
  readonly profiles: readonly string[];
  readonly supported: boolean;
  readonly review: typeof withNativeProjectReview;
  readonly selection?: NativeProjectReviewSelection;
  readonly invoke: typeof invokeNativeRuntime;
  readonly finishObservation: () => Promise<void>;
  readonly finishInput: () => void;
  readonly environment?: Parameters<
    NonNullable<NativeProjectStartOptions["onEnvironmentReady"]>
  >[0]["fingerprint"];
  readonly verifyHttps: typeof verifyHttpsRoutes;
}

// The runtime accepts a longer deadline only when starting a VM. Restart
// on an already running VM shares the five-minute operation limit.
function directTimeoutMs(opts: NativeProjectStartOptions, inPlace: boolean) {
  const start = nativeStartBudgetSeconds(opts.startTimeoutSeconds) * 1000;
  return inPlace ? Math.min(start, 300_000) : start;
}

function identity(settings: Settings, input: DirectInput): NativeProjectRun {
  return {
    run: randomBytes(16).toString("hex"),
    owner: settings.retained?.owner ?? randomBytes(16).toString("hex"),
    namespace: input.review.namespace,
    planId: input.review.planId,
    direct: { phase: "reserving", boot: null },
    effectiveEnvName: input.input.effectiveEnvName,
    profiles: settings.profiles,
    aws: null,
    ...(isNativeDetachedOwnerProcess() ? { detached: true } : {}),
    ...(settings.runtimeMetadata ? { runtimeMetadata: true } : {}),
    ...settings.environmentMarkers,
  };
}

async function bind(
  ctx: DirectContext,
  input: DirectInput,
  prior: NativeProjectRun | null | undefined,
  next: NativeProjectRun
) {
  const scope = ctx.scope;
  let current = prior;
  if (current) {
    await requireDirectRun(ctx, current);
  } else {
    await saveNativeProjectRun({ ...scope, run: next });
    current = next;
  }
  if (current.direct?.phase === "reserving") {
    await enrollDirect(ctx, { run: current, input });
    const idle: NativeProjectRun = {
      ...current,
      direct: { phase: "idle", boot: null },
    };
    await saveNativeProjectRun({ ...scope, run: idle, expected: current });
    current = idle;
  }
  if (current.direct?.phase !== "idle") {
    throw directRefused();
  }
  const run: NativeProjectRun = {
    ...next,
    direct: { phase: "starting", boot: null },
  };
  await saveNativeProjectRun({ ...scope, run, expected: current });
  return run;
}

function requireLive(view: DirectStatus) {
  if (!(view.boot && directReady(view))) {
    throw new ClosedCliError(
      "The direct VM did not confirm every required service. Inspect hack ps and hack logs."
    );
  }
  return view.boot;
}

async function ready(
  settings: Settings,
  run: NativeProjectRun,
  view: DirectStatus
) {
  const { opts } = settings;
  const httpsPort = opts.https?.httpsPort;
  const endpoints = [
    ...(httpsPort
      ? view.routes.map(
          (route) =>
            `https://${route.hostname}${httpsPort === 443 ? "" : `:${httpsPort}`}`
        )
      : []),
    ...view.forwards
      .filter((forward) => forward.published)
      .map((forward) => `127.0.0.1:${forward.host_port}`),
  ];
  await settings.finishObservation();
  await opts.onReady?.(
    {
      completed: view.completed,
      started: view.services.filter((s) => !view.completed.includes(s)),
      readiness: "ready",
      warming: [],
      ...(opts.directRestart ? { restart: "in-place" as const } : {}),
      ...(!httpsPort && view.routes.length
        ? { warnings: ["Native HTTPS is not configured for these routes."] }
        : {}),
    },
    endpoints
  );
  opts.onProgress?.({
    phase: "ready",
    run: run.run,
    services: view.services,
    endpoints,
  });
}

async function fingerprint(settings: Settings, run: NativeProjectRun) {
  if (settings.environment) {
    await settings.opts
      .onEnvironmentReady?.({
        run: run.run,
        fingerprint: settings.environment,
        overlay: settings.input.effectiveEnvName,
      })
      .catch(() => undefined);
  }
}

async function resume(
  settings: Settings,
  ctx: DirectContext,
  run: NativeProjectRun,
  input: DirectInput
) {
  await requireDirectRun(ctx, run);
  const { opts } = settings;
  if (run.namespace !== input.review.namespace) {
    throw new ClosedCliError(
      "The project changed. Run hack down before starting the new direct VM configuration."
    );
  }
  const plan = input.review.report.plan;
  const routes = opts.https && directHttpsRoutes(plan);
  const frontend =
    opts.https && routes?.routed
      ? await borrowDirectHttps({ ctx, run, selection: opts.https })
      : undefined;
  if (frontend) {
    await requireDirectRun(ctx, run);
  }
  // A live source edit may change the snapshot id. Have the owner verify
  // execution, policy and mount identity against the new review.
  const view = await directStatus(ctx, opts.directRestart ? "restart" : "up", {
    run,
    input,
    timeoutMs: directTimeoutMs(opts, opts.directRestart === true),
  });
  requireLive(view);
  const services = routes?.match(view);
  if (frontend && services) {
    await settings.verifyHttps(frontend, plan, services);
    await frontend.current();
    await requireDirectRun(ctx, run);
  }
  if (opts.directRestart) {
    await fingerprint(settings, run);
  }
  await ready(settings, run, view);
  return 0;
}

/** Watch the CAS publication, including the read after registration. A down
 * from another CLI writes idle before it waits for this owner's finalizers. */
async function waitForStop(
  ctx: DirectContext,
  run: NativeProjectRun,
  signal: AbortSignal
) {
  const path = await nativeRunMappingPath(ctx.scope, false);
  const ended = Promise.withResolvers<"external" | "signal">();
  const inspect = async () => {
    if (await directRunStopped(ctx.scope, run)) {
      ended.resolve("external");
    }
  };
  let checking = false;
  let again = false;
  const check = () => {
    if (checking) {
      again = true;
      return;
    }
    checking = true;
    const drain = async () => {
      do {
        again = false;
        await inspect();
      } while (again);
    };
    drain()
      .catch(ended.reject)
      .finally(() => {
        checking = false;
      });
  };
  const watcher = watch(dirname(path), check);
  watcher.on("error", ended.reject);
  // Directory changes can be coalesced or dropped. Reconcile against the
  // durable mapping so a missed rename cannot strand a detached frontend.
  const reconcile = setInterval(check, 1000);
  const abort = () => ended.resolve("signal");
  signal.addEventListener("abort", abort, { once: true });
  try {
    if (signal.aborted) {
      abort();
    }
    await inspect();
    return await ended.promise;
  } finally {
    clearInterval(reconcile);
    watcher.close();
    signal.removeEventListener("abort", abort);
  }
}

async function start(
  settings: Settings,
  ctx: DirectContext,
  input: DirectInput,
  next: NativeProjectRun,
  release: () => Promise<void>
) {
  const { opts } = settings;
  const { scope } = ctx;
  const signals = nativeForegroundStopSignals(opts);
  const { signal } = signals.controller;
  const own = { ...ctx, signal };
  const cleanup = { ...ctx, signal: undefined };
  let hooks: Awaited<ReturnType<typeof opts.before>> | undefined;
  let finalization:
    | Awaited<ReturnType<typeof beginNativeProjectFinalization>>
    | undefined;
  let frontend: Awaited<ReturnType<typeof acquireDirectHttps>> | undefined;
  let stop: ReturnType<typeof createNativeForegroundStop> | undefined;
  let run: NativeProjectRun | undefined;
  let acknowledged = false;
  let external = false;
  let stopped = false;
  async function finishStop() {
    await hooks?.cleanup();
    if (acknowledged && !external) {
      const failure = await stop?.finish(stopped);
      if (failure) {
        throw failure;
      }
    }
    if (stopped) {
      await finalization?.complete();
    }
  }

  try {
    opts.onStopSignals?.();
    signals.admitPending();
    signal.throwIfAborted();
    run = await bind(own, input, settings.retained, next);
    finalization = await beginNativeProjectFinalization({ scope, run });
    hooks = await opts.before(settings.input, signal);
    signal.throwIfAborted();
    opts.onProgress?.({ phase: "runtime" });
    opts.onProgress?.({ phase: "images" });
    const view = await directStatus(own, "up", {
      run,
      input,
      timeoutMs: directTimeoutMs(opts, false),
    });
    const boot = requireLive(view);
    const live: NativeProjectRun = {
      ...run,
      direct: { phase: "running", boot },
    };
    await saveNativeProjectRun({ ...scope, run: live, expected: run });
    run = live;
    const plan = input.review.report.plan;
    const services = opts.https && directHttpsRoutes(plan).match(view);
    if (opts.https && services?.size) {
      frontend = await acquireDirectHttps({
        ctx: own,
        selection: opts.https,
        run,
        view,
      });
      await settings.verifyHttps(frontend, plan, services);
      void frontend.exited.then(() => signals.controller.abort());
    }
    signal.throwIfAborted();
    await fingerprint(settings, run);
    await hooks.ready?.(signal);
    if (hooks.stop) {
      stop = createNativeForegroundStop({
        scope,
        run: run.run,
        commands: hooks.stop,
        force: signals.force,
      });
      await stop.owe(() => signal.aborted);
    }
    signal.throwIfAborted();
    await release();
    await ready(settings, run, view);
    acknowledged = true;
    external = (await waitForStop(ctx, run, signal)) === "external";
    return external ? 0 : signals.interruptedExit();
  } finally {
    signals.dispose();
    try {
      if (run && !external) {
        opts.onProgress?.({ phase: "stopping" });
        if (acknowledged) {
          await stop?.serve.beforeStop();
        }
        await retireDirect(cleanup, run);
      }
      stopped = true;
    } finally {
      try {
        if (stopped) {
          await frontend?.releaseAfterCleanup();
        }
      } finally {
        await finishStop();
      }
    }
  }
}

export async function tryDirectStart(
  settings: Settings
): Promise<number | undefined> {
  const { opts, retained, invoke } = settings;
  if (!settings.supported) {
    if (retained?.direct) {
      throw new ClosedCliError(
        "The selected options cannot run against this direct VM. Its data was retained."
      );
    }
    return;
  }
  // Only an active, admitted local Dockerfile gets a placeholder. Keep the
  // original input untouched in case a fresh project needs the pool.
  const reviewed = settings.builds.size
    ? {
        ...settings.input,
        normalizedComposeJson: sentinelStaticReviewComposeJson({
          normalizedComposeJson: settings.input.normalizedComposeJson,
          buildServices: new Set(settings.builds.keys()),
        }),
      }
    : settings.input;
  const metadata = settings.runtimeMetadata
    ? applyNativeRuntimeMetadata({
        input: reviewed,
        selection: settings.runtimeMetadata,
        branch: opts.scope.branch,
        httpsPort: opts.https?.httpsPort ?? null,
      })
    : undefined;
  const selected = metadata?.input ?? reviewed;
  const policy: "rebuild" | "missing" = nativeRebuildRequested()
    ? "rebuild"
    : "missing";
  const ctx: DirectContext = {
    runtime: opts.runtime,
    scope: opts.scope,
    invoke,
    signal: opts.signal,
  };
  return await settings.review({
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    composeFile: opts.composeFile,
    profiles: settings.profiles,
    branch: opts.scope.branch,
    input: selected,
    invoke,
    selectedIdentity: settings.selection,
    run: async (review) => {
      if (metadata) {
        verifyNativeRuntimeMetadataRoutes({
          routes: metadata.routes,
          plan: review.report.plan,
        });
      }
      const input: DirectInput = {
        review,
        builds: settings.builds.size
          ? Object.fromEntries(
              [...settings.builds].map(([name, spec]) => [
                name,
                { ...spec, policy },
              ])
            )
          : undefined,
        composeFile: opts.composeFile,
        input: selected,
        sharedSource: opts.sharedSource,
        https: Boolean(opts.https),
        imageTagMode: opts.imageTagMode,
      };
      const next = identity(settings, input);
      if (!(retained || (await selectDirect(ctx, { run: next, input })))) {
        return;
      }
      requireNativeShellDeliveryFits(selected);
      settings.finishInput();
      return withNativeRestartLock(opts.scope, (release) => {
        if (retained?.direct?.phase === "running") {
          return resume(settings, ctx, retained, input);
        }
        return start(settings, ctx, input, next, release);
      });
    },
  });
}
