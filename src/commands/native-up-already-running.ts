import { readFile, realpath } from "node:fs/promises";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import {
  type NativeAuthoredProjectStatus,
  nativeAuthoredProjectPs,
} from "../backends/native-authored-project-observe.ts";
import { declaredComposeProfiles } from "../backends/native-profile-selection.ts";
import { nativeServiceActive } from "../backends/native-project-builds.ts";
import {
  type NativeProjectPsResult,
  nativeProjectPs,
  observeNativeProjectPs,
} from "../backends/native-project-observe.ts";
import { needsNativeRouteReview } from "../backends/native-project-routing.ts";
import {
  isNativeForeignHomeRefusal,
  loadNativeProjectRun,
  type NativeProjectRun,
  type NativeProjectRunScope,
  nativeForeignHomeRefusal,
  normalizeNativeProfiles,
} from "../backends/native-project-run.ts";
import {
  extractWokenContainerIdentity,
  isNativeWakeContainersChangedError,
  isSleepingReceiptPhase,
  matchesWokenContainerIdentity,
  type WokenContainerIdentity,
  waitForWokenReadiness,
  wakeNativeProjectRun,
} from "../backends/native-project-sleep.ts";
import type { NativeRuntimeSelection } from "../backends/native-runtime-client.ts";
import { emitCliResult, HackCliError, okResult } from "../lib/cli-result.ts";
import { beginUpTiming, completeUpTimings } from "../lib/command-timings.ts";
import { resolveComposeProjectName } from "../lib/compose-project-name.ts";
import { getString, isRecord } from "../lib/guards.ts";
import { resolveLifecycleComposeProjectName } from "../lib/lifecycle-runtime.ts";
import { quoteShellWord } from "../lib/logs.ts";
import { nativeAuthoredFormRefusalMessage } from "../lib/native-authored-form-refusal.ts";
import { authoredDirectRoutesReady } from "../lib/native-authored-open.ts";
import { readNativeComposeDocument } from "../lib/native-compose-backend-features.ts";
import { selectNativeComposeProject } from "../lib/native-compose-selection.ts";
import {
  loadNativeEnvFingerprint,
  type NativeEnvSelection,
} from "../lib/native-env-fingerprint-state.ts";
import { warmingItem } from "../lib/native-start-wait.ts";
import {
  canPrintStartSelection,
  scopedHackCommand,
} from "../lib/printed-shell-command.ts";
import { type ProjectContext, readProjectConfig } from "../lib/project.ts";
import { nativeProjectFileAtRoot } from "../lib/project-input-selection.ts";
import { runtimeHostMetadataComposeProject } from "../lib/runtime-host-metadata.ts";

/**
 * `hack up --detach` on a native project that is already up (HACK-2102).
 *
 * A detached native `up` launches a background foreground `up`. When the
 * project already has a live graph, that child refuses it and exits, and the
 * launcher could only report that startup "was not confirmed". On Compose the
 * same command is a successful no-op, and agents run it freely. So the
 * launcher first makes one read-only observation, the same one `hack ps`
 * makes, and answers from it when the project is already up.
 *
 * Only a confirmed state is answered here: a ready graph whose foreground
 * owner answered and whose runtime it verified. Every other state launches
 * exactly as before, so a start that is genuinely unconfirmed still reports
 * its own reason.
 */
export type NativeAlreadyRunning =
  /** Not a confirmed live, ready graph: launch as before. */
  | { readonly kind: "launch" }
  /** Every service is running, or is a one-shot that finished successfully. */
  | {
      readonly kind: "running";
      readonly started: string[];
      readonly completed: string[];
      /**
       * Running services whose own goal is not met yet, while the run is
       * `started-observed` (an `up` that returned at started); empty once ready.
       */
      readonly warming: string[];
      /** From the graph: `warming` while `started-observed`, else `ready`. */
      readonly readiness: "warming" | "ready";
    }
  /** The graph is live and ready, but these services are not up. */
  | {
      readonly kind: "partial";
      readonly down: string[];
      readonly resumable: boolean;
    }
  /** The graph is cgroup-frozen (`sleeping`, `sleep-intent`, or `wake-intent`) and ready to wake. */
  | { readonly kind: "sleeping" };

/** Byte-wise order, so output does not depend on the caller's locale. */
function byCodePoint(a: string, b: string): number {
  if (a === b) {
    return 0;
  }
  return a < b ? -1 : 1;
}

type PsItem = NativeProjectPsResult["items"][number];

/** Running with its own goal met (a job's goal is completion, not running). */
function startedItem(item: PsItem): boolean {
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
 * One service of a live run. In `started-observed` (an `up` that returned at
 * started) a service still waiting on its health check is warming, not down.
 */
function classifyItem(
  item: PsItem,
  startedRun: boolean
): "started" | "completed" | "warming" | "down" {
  if (startedRun && warmingItem(item)) {
    return "warming";
  }
  if (startedItem(item)) {
    return "started";
  }
  return item.readiness === "completed" &&
    item.state === "exited" &&
    item.exitCode === 0
    ? "completed"
    : "down";
}

export function classifyNativeAlreadyRunning(
  result: NativeProjectPsResult
): NativeAlreadyRunning {
  if (
    result.status === "observed" &&
    isSleepingReceiptPhase(result.phase) &&
    result.items.length > 0
  ) {
    return { kind: "sleeping" };
  }
  const startedRun = result.phase === "started-observed";
  if (
    result.status !== "observed" ||
    !(startedRun || result.phase === "ready-observed")
  ) {
    return { kind: "launch" };
  }
  const by = { started: [], completed: [], warming: [], down: [] } as Record<
    "started" | "completed" | "warming" | "down",
    string[]
  >;
  let resumable = !startedRun;
  for (const item of result.items) {
    const status = classifyItem(item, startedRun);
    by[status].push(item.service);
    if (status === "down" && item.state !== "exited") {
      resumable = false;
    }
  }
  if (result.items.length === 0) {
    return { kind: "launch" };
  }
  return by.down.length > 0
    ? { kind: "partial", down: by.down.sort(byCodePoint), resumable }
    : {
        kind: "running",
        started: by.started.sort(byCodePoint),
        completed: by.completed.sort(byCodePoint),
        warming: by.warming.sort(byCodePoint),
        readiness: startedRun ? "warming" : "ready",
      };
}

/**
 * Classify a graph immediately after `graph wake` unpauses its containers.
 *
 * Docker's periodic `HEALTHCHECK` timer continues ticking while a container's
 * cgroup is frozen, so a healthy service (e.g. Postgres or Redis) commonly
 * reports stale `health: "unhealthy"` or `"starting"` immediately after thaw
 * until the next healthcheck interval fires. Because `wakeNativeProjectRun`
 * already proved every live owned container is running and unpaused, any
 * `state === "running"` service whose healthcheck has not refreshed yet is
 * reported as `warming` rather than `down`; genuinely stopped/dead/absent
 * containers still classify as `partial`/`down`.
 */
export function classifyPostWake(
  result: NativeProjectPsResult
): NativeAlreadyRunning {
  if (
    result.status !== "observed" ||
    !(
      result.phase === "ready-observed" || result.phase === "started-observed"
    ) ||
    result.items.length === 0
  ) {
    return { kind: "launch" };
  }
  const by = { started: [], completed: [], warming: [], down: [] } as Record<
    "started" | "completed" | "warming" | "down",
    string[]
  >;
  let resumable = result.phase === "ready-observed";
  for (const item of result.items) {
    let status: "started" | "completed" | "warming" | "down";
    if (startedItem(item)) {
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

/**
 * A running service with an unmet goal cannot be resumed in place.
 *
 * The JSON message keeps its inline restart command. Text output shows the
 * shared start blocker instead, with the single-line scoped restart only when
 * the selection can be printed safely.
 */
export function nativePartiallyRunningRefusal(
  down: readonly string[],
  selection: NativeUpSelection
): HackCliError {
  const restartCommand = nativeScopedCommand({ action: "restart", selection });
  return new HackCliError({
    code: "E_STARTUP_INCOMPLETE",
    message: `Native project is already running, but these services have not reached their required state: ${down.join(", ")}. To start them again, run ${restartCommand}. Nothing was started or stopped.`,
    startBlocker: {
      thing: "project",
      problem: "already running with services not at their required state",
      which: down.join(", "),
      needs: "this start needs the running instance restarted",
      command: canPrintStartSelection(selection)
        ? nativeScopedCommand({
            action: "restart",
            selection,
            singleLine: true,
          })
        : undefined,
    },
  });
}

/**
 * The instance is up with a different or unknown env/profile selection.
 * `selection` names the instance; `requested` is the selection as given, which
 * decides whether a single-line command can be printed.
 */
function nativeSelectionMismatchRefusal(
  selection: NativeUpSelection,
  requested: NativeUpSelection
): HackCliError {
  const command = nativeScopedCommand({ action: "down", selection });
  return new HackCliError({
    code: "E_STARTUP_INCOMPLETE",
    message: `Native project is already running with a different or unknown environment/profile selection. Stop it with ${command}, then rerun this up command. Nothing was started or stopped.`,
    startBlocker: {
      thing: "project",
      problem: "already running with a different or unknown selection",
      needs: "this start needs the running instance stopped first",
      command: canPrintStartSelection(requested)
        ? nativeScopedCommand({ action: "down", selection, singleLine: true })
        : undefined,
    },
  });
}

/** The successful no-op, in the same shape as a detached start that became ready. */
export function reportNativeAlreadyRunning(opts: {
  readonly json: boolean;
  readonly project: string;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly started: readonly string[];
  readonly completed: readonly string[];
  readonly warming?: readonly string[];
  /** From the graph phase; see `NativeAlreadyRunning`. */
  readonly readiness?: "warming" | "ready";
  readonly startedAtMs: number;
  readonly restartCommand: string;
}): void {
  const warming = opts.warming ?? [];
  if (!opts.json) {
    const still =
      warming.length > 0 ? ` ${warming.join(", ")} still warming.` : "";
    process.stdout.write(
      `Project is already running.${still} Configuration changes were not applied; run ${opts.restartCommand} to apply edits.\n`
    );
    return;
  }
  emitCliResult({
    result: okResult({
      data: {
        action: "up",
        alreadyRunning: true,
        project: opts.project,
        branch: opts.branch,
        composeProject: opts.composeProject,
        services: {
          started: [...opts.started],
          completed: [...opts.completed],
          warming: [...warming],
          stopped: [],
          failed: [],
        },
        readiness: opts.readiness ?? "ready",
        timings: completeUpTimings(),
        durationMs: Date.now() - opts.startedAtMs,
      },
    }),
  });
}

/** Report a sleeping project woken in place without relaunching its owner. */
export function reportNativeWoken(opts: {
  readonly json: boolean;
  readonly project: string;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly started: readonly string[];
  readonly completed: readonly string[];
  readonly warming?: readonly string[];
  readonly readiness?: "warming" | "ready";
  readonly startedAtMs: number;
  readonly wakeElapsedMs: number;
  readonly containersUnpaused: number;
}): void {
  const warming = opts.warming ?? [];
  if (!opts.json) {
    const still =
      warming.length > 0 ? ` ${warming.join(", ")} still warming.` : "";
    process.stdout.write(
      `Project woken from sleep (${opts.wakeElapsedMs}ms).${still}\n`
    );
    return;
  }
  emitCliResult({
    result: okResult({
      data: {
        action: "up",
        alreadyRunning: false,
        woken: true,
        wakeElapsedMs: opts.wakeElapsedMs,
        containersUnpaused: opts.containersUnpaused,
        project: opts.project,
        branch: opts.branch,
        composeProject: opts.composeProject,
        services: {
          started: [...opts.started],
          completed: [...opts.completed],
          warming: [...warming],
          stopped: [],
          failed: [],
        },
        readiness: opts.readiness ?? "ready",
        timings: completeUpTimings(),
        durationMs: Date.now() - opts.startedAtMs,
      },
    }),
  });
}

export type NativeUpSelection = {
  readonly path?: string;
  readonly project?: string;
  readonly branch?: string;
  readonly env?: string | null;
  readonly profiles?: readonly string[];
};

type ValidateRunning = (projectRoot: string, branch: string | null) => void;

/** One shell-safe command targeting the same instance, without changing its env/profiles. */
export function nativeScopedCommand(opts: {
  readonly action: "restart" | "down";
  readonly singleLine?: boolean;
  readonly selection: NativeUpSelection;
}): string {
  if (opts.singleLine) {
    return scopedHackCommand(opts.action, {
      path: opts.selection.path,
      project: opts.selection.project,
      branch: opts.selection.branch,
    });
  }
  const words = ["hack", opts.action];
  for (const [key, value] of Object.entries({
    path: opts.selection.path,
    project: opts.selection.project,
    branch: opts.selection.branch,
  })) {
    if (value !== undefined) {
      words.push(`--${key}`, quoteShellWord(value));
    }
  }
  return words.join(" ");
}

function selectionMatches(
  saved: NativeProjectRun,
  requested: NativeUpSelection
): boolean {
  if (requested.env !== undefined && saved.effectiveEnvName !== requested.env) {
    return false;
  }
  return (
    requested.profiles === undefined ||
    (saved.profiles !== undefined &&
      JSON.stringify(normalizeNativeProfiles(saved.profiles)) ===
        JSON.stringify(normalizeNativeProfiles(requested.profiles)))
  );
}

/**
 * Explains a detached start whose child was not confirmed. A run mapping from
 * another native home can appear after the launcher's probe (another version
 * starting the same instance); the child's own refusal cannot cross IPC, so
 * re-inspect the mapping and return its coded refusal instead of the generic
 * `E_STARTUP_INCOMPLETE` (HACK-2339). Any other error is returned unchanged.
 */
export async function explainUnconfirmedNativeDetachedStart(opts: {
  readonly error: unknown;
  readonly scope: NativeProjectRunScope | null;
  readonly inspect?: (
    scope: NativeProjectRunScope
  ) => Promise<Error | undefined>;
}): Promise<unknown> {
  if (
    opts.scope === null ||
    !(opts.error instanceof HackCliError) ||
    opts.error.code !== "E_STARTUP_INCOMPLETE"
  ) {
    return opts.error;
  }
  const foreign = await (opts.inspect ?? nativeForeignHomeRefusal)(
    opts.scope
  ).catch(() => undefined);
  return foreign ?? opts.error;
}

/** Read-only admission adapter; resolving the CLI's project and branch stays injected. */

export async function answerNativeAlreadyRunning(opts: {
  readonly native: NativeRuntimeSelection;
  readonly json: boolean;
  /** When true (`up --wait`), wait for refreshed post-wake readiness before returning. */
  readonly wait?: boolean;
  /** Test seam for `--wait` post-wake readiness polling timeout. */
  readonly waitTimeoutMs?: number;
  /** Test seam for `--wait` post-wake readiness polling interval. */
  readonly waitPollIntervalMs?: number;
  readonly selection: NativeUpSelection;
  readonly resolveProject: () => Promise<ProjectContext>;
  readonly resolveBranch: (project: ProjectContext) => Promise<string | null>;
  readonly onBranchResolved?: (branch: string | null) => void;
  /** Reject flags that require a stopped project, even if resume must check TLS. */
  readonly validateRunning?: ValidateRunning;
  /**
   * Called before reporting an already-running graph, with its saved run:
   * for example to say that the environment now selects other profiles
   * than the ones the run keeps (HACK-2338 item 8). Notices go to stderr.
   */
  readonly notifyRunning?: (
    saved: NativeProjectRun,
    project: ProjectContext
  ) => Promise<void>;
  /**
   * The authored (`.hack/hack.project.json`) project this `up` selects, or
   * null for a Compose-file project. Authored projects are resolved before
   * `resolveProject`, which refuses them. Omitted: no authored answer.
   */
  readonly resolveAuthored?: () => Promise<NativeAuthoredUpSelection | null>;
  /** Test seam for the authored read-only observation. */
  readonly authoredPs?: typeof nativeAuthoredProjectPs;
  /** Test seam for the env and profile selectors the authored run started with. */
  readonly authoredSelection?: typeof savedAuthoredSelection;
  /** Test seam for Compose-file read-only observation. */
  readonly ps?: typeof nativeProjectPs;
  /** Test seam for saved run mapping lookup. */
  readonly loadRun?: typeof loadNativeProjectRun;
  /** Test seam for waking a sleeping graph run. */
  readonly wake?: typeof wakeNativeProjectRun;
}): Promise<number | null> {
  const startedAtMs = Date.now();
  const authored = await opts.resolveAuthored?.().catch(() => null);
  if (authored) {
    return await answerAuthoredAlreadyRunning({
      ...opts,
      authored,
      startedAtMs,
    });
  }
  const observePs = opts.ps ?? nativeProjectPs;
  const loadRun = opts.loadRun ?? loadNativeProjectRun;
  let observed: {
    state: NativeAlreadyRunning;
    sleepingContainers: WokenContainerIdentity | null;
    projectName: string;
    branch: string | null;
    matches: boolean;
    requiresRouteCheck: boolean;
    saved: NativeProjectRun;
    project: ProjectContext;
    scope: NativeProjectRunScope;
  };
  try {
    const selectionTiming = beginUpTiming("cli.project.selection");
    const project = await opts.resolveProject();
    const branch = await opts.resolveBranch(project);
    opts.onBranchResolved?.(branch);
    const scope = {
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      nativeHome: opts.native.home,
      branch,
    };
    selectionTiming?.();
    const { result, direct } = await observeNativeProjectPs(
      {
        runtime: opts.native,
        scope,
        includeReadiness: true,
      },
      observePs
    );
    const state = classifyNativeAlreadyRunning(result);
    if (state.kind === "launch") {
      return null;
    }
    const saved = await loadRun(scope);
    if (
      !saved ||
      saved.run !== result.run ||
      (direct && !isDeepStrictEqual(saved, direct.run))
    ) {
      return null;
    }
    const compose = await readNativeComposeDocument(project.composeFile);
    const names = new Set(result.items.map((item) => item.service));
    const active =
      isRecord(compose) && isRecord(compose.services)
        ? Object.entries(compose.services).flatMap(([name, service]) =>
            isRecord(service) &&
            nativeServiceActive(service, saved.profiles ?? [])
              ? [{ name, labels: service.labels }]
              : []
          )
        : null;
    if (
      (result.phase === "ready-observed" ||
        isSleepingReceiptPhase(result.phase)) &&
      active?.some(({ name }) => !names.has(name))
    ) {
      return null;
    }
    observed = {
      state,
      // Both the live boot and today's active services must be unrouted.
      // Only resume can check a new or changed route against the lease.
      requiresRouteCheck: Boolean(
        saved.direct &&
          (!direct?.view ||
            direct.view.routes.length > 0 ||
            !active ||
            active.some(({ labels }) => needsNativeRouteReview(labels)))
      ),
      sleepingContainers:
        state.kind === "sleeping"
          ? extractWokenContainerIdentity(result.items)
          : null,
      branch,
      saved,
      project,
      scope,
      // Compose's `*` selects every declared profile; the saved run records
      // the expanded names.
      matches: selectionMatches(saved, {
        ...opts.selection,
        profiles: opts.selection.profiles?.includes("*")
          ? declaredComposeProfiles(compose)
          : opts.selection.profiles,
      }),
      projectName: await resolveComposeProjectName({
        project,
        cfg: await readProjectConfig(project),
        composeName: isRecord(compose)
          ? (getString(compose, "name") ?? null)
          : null,
      }),
    };
  } catch (error) {
    // A run mapping that another native home owns is a refusal, not "not
    // running": starting would fail in the child with no way out (HACK-2339).
    if (isNativeForeignHomeRefusal(error)) {
      throw error;
    }
    return null;
  }
  const selection = {
    ...opts.selection,
    branch: observed.branch ?? opts.selection.branch,
  };
  const restartCommand = nativeScopedCommand({ action: "restart", selection });
  if (!observed.matches) {
    throw nativeSelectionMismatchRefusal(selection, opts.selection);
  }
  if (observed.state.kind === "sleeping") {
    const expectedContainers = observed.sleepingContainers;
    if (!expectedContainers) {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message:
          "Native project woke from sleep, but readiness could not be confirmed (containers_changed).",
      });
    }
    let woken: Awaited<ReturnType<typeof wakeNativeProjectRun>>;
    try {
      woken = await (opts.wake ?? wakeNativeProjectRun)({
        runtime: opts.native,
        projectRoot: observed.project.projectRoot,
        run: observed.saved.run,
        expectedContainers,
      });
    } catch (error) {
      if (isNativeWakeContainersChangedError(error)) {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message:
            "Native project containers changed before wake; nothing was unpaused (containers_changed).",
        });
      }
      throw error;
    }
    if (woken.run !== observed.saved.run) {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message:
          "Native project woke from sleep, but readiness could not be confirmed (run_changed).",
      });
    }
    const afterWake: NativeProjectPsResult =
      woken.services && woken.services.length > 0
        ? {
            backend: "native",
            status: "observed",
            run: woken.run,
            phase: woken.phase,
            items: woken.services.map((svc) => ({
              service: svc.service,
              container: svc.container,
              phase: "started",
              state: svc.state,
              health: svc.health,
              exitCode: svc.exitCode,
              ...(svc.readiness !== undefined
                ? { readiness: svc.readiness }
                : {}),
            })),
          }
        : await observePs({
            runtime: opts.native,
            scope: observed.scope,
            includeReadiness: true,
          });
    if (afterWake.status === "observed" && afterWake.run !== woken.run) {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message:
          "Native project woke from sleep, but readiness could not be confirmed (run_changed).",
      });
    }
    if (
      afterWake.status === "observed" &&
      !matchesWokenContainerIdentity(afterWake.items, expectedContainers)
    ) {
      throw new HackCliError({
        code: "E_STARTUP_INCOMPLETE",
        message:
          "Native project woke from sleep, but readiness could not be confirmed (containers_changed).",
      });
    }
    let postState = classifyPostWake(afterWake);
    if (postState.kind === "partial") {
      if (postState.resumable) {
        return null;
      }
      throw nativePartiallyRunningRefusal(postState.down, selection);
    }
    if (postState.kind !== "running") {
      return null;
    }
    if (opts.wait === true && postState.readiness === "warming") {
      const waited = await waitForWokenReadiness({
        expectedRun: woken.run,
        expectedContainers,
        initial: postState,
        observe: () =>
          observePs({
            runtime: opts.native,
            scope: observed.scope,
            includeReadiness: true,
          }),
        timeoutMs: opts.waitTimeoutMs,
        pollIntervalMs: opts.waitPollIntervalMs,
      });
      if (waited.kind === "partial") {
        if (waited.resumable) {
          return null;
        }
        throw nativePartiallyRunningRefusal(waited.down, selection);
      }
      if (waited.kind === "timeout") {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message: `Native project woke from sleep, but these services did not become ready before the --wait deadline: ${waited.warming.join(", ")}.`,
        });
      }
      if (waited.kind === "unconfirmed") {
        throw new HackCliError({
          code: "E_STARTUP_INCOMPLETE",
          message: `Native project woke from sleep, but readiness could not be confirmed (${waited.reason}).`,
        });
      }
      postState = waited;
    }
    opts.validateRunning?.(observed.project.projectRoot, observed.branch);
    await opts.notifyRunning?.(observed.saved, observed.project);
    reportNativeWoken({
      json: opts.json,
      project: observed.projectName,
      branch: observed.branch,
      composeProject: resolveLifecycleComposeProjectName({
        projectName: observed.projectName,
        branch: observed.branch,
      }),
      started: postState.started,
      completed: postState.completed,
      warming: postState.warming,
      readiness: postState.readiness,
      startedAtMs,
      wakeElapsedMs: woken.elapsedMs,
      containersUnpaused: woken.containersUnpaused,
    });
    return 0;
  }
  if (observed.state.kind === "partial") {
    if (observed.state.resumable) {
      return null;
    }
    throw nativePartiallyRunningRefusal(observed.state.down, selection);
  }
  if (observed.state.kind === "running") {
    opts.validateRunning?.(observed.project.projectRoot, observed.branch);
    if (observed.requiresRouteCheck) {
      return null;
    }
    await opts.notifyRunning?.(observed.saved, observed.project);
    const state = observed.state;
    reportNativeAlreadyRunning({
      json: opts.json,
      project: observed.projectName,
      branch: observed.branch,
      composeProject: resolveLifecycleComposeProjectName({
        projectName: observed.projectName,
        branch: observed.branch,
      }),
      started: state.started,
      completed: state.completed,
      warming: state.warming,
      readiness: state.readiness,
      startedAtMs,
      restartCommand,
    });
  }
  return 0;
}

/** An authored project's root and instance, as authored dispatch selects them. */
export type NativeAuthoredUpSelection = {
  readonly projectRoot: string;
  /** `--branch` as given: authored commands use it unresolved. */
  readonly branch: string | null;
  /**
   * `--profile` as authored dispatch reads it: absent when not given, and an
   * explicit empty `--profile ""` is the empty selection, not "no selection".
   */
  readonly profiles?: readonly string[];
};

/**
 * The admitted project name of an authored project: the plan's `name`, the
 * `name` of its native project file. Null when it cannot be read, so the
 * start reports its own reason as before.
 */
export async function nativeAuthoredProjectName(
  projectRoot: string
): Promise<string | null> {
  try {
    const file = await nativeProjectFileAtRoot({ projectRoot });
    if (!file) {
      return null;
    }
    const manifest: unknown = JSON.parse(await readFile(file, "utf8"));
    const name = isRecord(manifest) ? getString(manifest, "name") : undefined;
    return name && name.length > 0 ? name : null;
  } catch {
    return null;
  }
}

/** The authored selection of an `up`, before Compose-file project resolution. */
export async function selectNativeAuthoredUp(opts: {
  readonly cwd: string;
  readonly path?: string;
  readonly project?: string;
  readonly branch?: string;
  readonly profiles?: readonly string[];
}): Promise<NativeAuthoredUpSelection | null> {
  const selected = await selectNativeComposeProject(opts);
  // Authored dispatch scopes every command by the real root, so a symlinked
  // --path names the same run (macOS /tmp is a symlink).
  return selected
    ? {
        projectRoot: await realpath(selected.projectRoot),
        branch: opts.branch ?? null,
        ...(opts.profiles === undefined ? {} : { profiles: opts.profiles }),
      }
    : null;
}

/**
 * `up -d <service>` (or `up --json <service>`) on an authored project. Service
 * selection starts a detached child, which authored dispatch refuses where the
 * launcher cannot hear it, so the launcher used to report only
 * `E_STARTUP_INCOMPLETE`. Refuse with authored dispatch's own code first. A
 * selection that cannot be read launches as before.
 */
export async function refuseAuthoredTargetedUp(opts: {
  readonly cwd: string;
  readonly path?: string;
  readonly project?: string;
  readonly select?: typeof selectNativeAuthoredUp;
}): Promise<void> {
  const authored = await (opts.select ?? selectNativeAuthoredUp)({
    cwd: opts.cwd,
    path: opts.path,
    project: opts.project,
  }).catch(() => null);
  if (authored) {
    // The sentence authored dispatch gives a service selection (HACK-3003).
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: nativeAuthoredFormRefusalMessage(
        { operation: "up", services: ["selected"] },
        process.platform
      ),
    });
  }
}

/**
 * The public env and profile selectors the given authored run started with,
 * from its value-free env record (HACK-1140), or null when no record for that
 * run is readable. The record is written once the run is ready.
 */
export async function savedAuthoredSelection(opts: {
  readonly projectDir: string;
  readonly branch: string | null;
  readonly run: string;
}): Promise<NativeEnvSelection | null> {
  const entry = await loadNativeEnvFingerprint({
    projectDir: opts.projectDir,
    owner: "authored",
    branch: opts.branch,
  });
  return entry?.run === opts.run ? entry.selection : null;
}

/** Whether a requested env/profile selection is the one the run started with. */
function authoredSelectionMatches(
  saved: NativeEnvSelection | null,
  requested: NativeUpSelection
): boolean {
  if (saved === null) {
    return false;
  }
  if (requested.env !== undefined && saved.overlay !== requested.env) {
    return false;
  }
  return (
    requested.profiles === undefined ||
    (saved.profiles !== undefined &&
      JSON.stringify(normalizeNativeProfiles(saved.profiles)) ===
        JSON.stringify(normalizeNativeProfiles(requested.profiles)))
  );
}

/** Authored status in the shape the already-running classifier reads. */
function authoredPsResult(
  status: NativeAuthoredProjectStatus
): NativeProjectPsResult {
  return {
    backend: "native",
    status: status.status === "observed" ? "observed" : "not_started",
    run: status.run,
    phase: status.phase,
    items: status.items.map((item) => ({
      ...item,
      phase: status.phase ?? "",
    })),
  };
}

/**
 * HACK-2620: `hack up -d` on an authored project that is already running.
 * The detached child refuses the live generation, and the launcher used to
 * report only `E_STARTUP_INCOMPLETE`. Answer from the same read-only status
 * `hack ps` makes, in the Compose-file path's shape. Anything but a confirmed
 * live, ready generation launches as before. An explicit env or profile
 * selection is compared with the selectors the run started with: the same
 * selection is answered, and a different or unknown one is refused, as on the
 * Compose-file path, because the child would refuse the live run anyway.
 */
export async function answerAuthoredAlreadyRunning(opts: {
  readonly native: NativeRuntimeSelection;
  readonly json: boolean;
  readonly selection: NativeUpSelection;
  readonly authored: NativeAuthoredUpSelection;
  readonly startedAtMs: number;
  readonly directOnly?: true;
  readonly validateRunning?: ValidateRunning;
  readonly authoredPs?: typeof nativeAuthoredProjectPs;
  readonly authoredSelection?: typeof savedAuthoredSelection;
}): Promise<number | null> {
  const { projectRoot, branch } = opts.authored;
  const projectName = await nativeAuthoredProjectName(projectRoot);
  if (projectName === null) {
    return null;
  }
  const projectDir = join(projectRoot, ".hack");
  let state: NativeAlreadyRunning;
  let run: string | null;
  let directRoutesReady: boolean | undefined;
  try {
    const status = await (opts.authoredPs ?? nativeAuthoredProjectPs)({
      runtime: opts.native,
      scope: {
        projectRoot,
        projectDir,
        nativeHome: opts.native.home,
        branch,
      },
      includeReadiness: true,
      directOnly: opts.directOnly,
      onDirectStatus: async (direct) => {
        if (direct.view?.running) {
          directRoutesReady = await authoredDirectRoutesReady(
            direct,
            process.env
          ).catch(() => false);
        }
      },
    });
    run = status.run;
    state = classifyNativeAlreadyRunning(authoredPsResult(status));
  } catch {
    return null;
  }
  if (state.kind === "launch" || state.kind === "sleeping" || run === null) {
    return null;
  }
  const selection = {
    ...opts.selection,
    branch: branch ?? opts.selection.branch,
  };
  // The authored reading of --profile: `--profile ""` selects no profiles.
  const requested = {
    env: opts.selection.env,
    profiles: opts.authored.profiles,
  };
  if (requested.env !== undefined || requested.profiles !== undefined) {
    const saved = await (opts.authoredSelection ?? savedAuthoredSelection)({
      projectDir,
      branch,
      run,
    }).catch(() => null);
    if (!authoredSelectionMatches(saved, requested)) {
      throw nativeSelectionMismatchRefusal(selection, opts.selection);
    }
  }
  if (state.kind === "partial") {
    // Unlike a Compose-file run, the authored owner never resumes in place.
    throw nativePartiallyRunningRefusal(state.down, selection);
  }
  if (directRoutesReady !== undefined) {
    opts.validateRunning?.(projectRoot, branch);
  }
  if (directRoutesReady === false) {
    throw new HackCliError({
      code: "E_STARTUP_INCOMPLETE",
      message:
        "The Direct VM is running, but Hack could not confirm its HTTPS routes. Check the original installation, project routes and HTTPS settings. Nothing was started or stopped.",
    });
  }
  reportNativeAlreadyRunning({
    json: opts.json,
    project: projectName,
    branch,
    composeProject: runtimeHostMetadataComposeProject({ projectName, branch }),
    started: state.started,
    completed: state.completed,
    warming: state.warming,
    readiness: state.readiness,
    startedAtMs: opts.startedAtMs,
    restartCommand: nativeScopedCommand({ action: "restart", selection }),
  });
  return 0;
}
