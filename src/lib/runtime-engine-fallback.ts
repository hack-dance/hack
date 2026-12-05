import { HackCliError } from "./cli-result.ts";
import type { ComposeEnginePreflightDeps } from "./compose-engine-preflight.ts";
import {
  isInstanceContainerActive,
  parseComposePsInstanceContainers,
  selectOwnedInstanceContainers,
} from "./compose-instance-stop.ts";
import { createProjectDockerExec } from "./docker-helper-environment.ts";
import { isRecord } from "./guards.ts";
import type { EngineSelection } from "./runtime-engine.ts";
import { findExecutableInPath } from "./shell.ts";

export const NATIVE_UNSUPPORTED_FALLBACK_NOTICE =
  "Native engine cannot run this project yet; falling back to Docker Compose. Pin this project to Compose with `hack config set runtime.engine compose`.";

export const COMPOSE_RUNNING_UP_NOTICE =
  "Project is already running on Docker Compose; staying on Compose. Run `hack down` before switching to native, or pin Compose with `hack config set runtime.engine compose`.";

export const COMPOSE_RUNNING_DOWN_NOTICE =
  "Project is running on Docker Compose; stopping it with Compose.";

export const COMPOSE_RUNNING_RESTART_NOTICE =
  "Project is running on Docker Compose; restarting it with Compose.";

const COMPOSE_RUNNING_CHECK_TIMEOUT_MS = 5000;
const DOCKER_REACHABILITY_TIMEOUT_MS = 5000;
const COMPOSE_V2_VERSION = /^v?([2-9]|[1-9]\d+)\./;

/**
 * Authored native startup stages guaranteed to precede `up.before` hooks,
 * host process launches, journal reservation, and container creation.
 * Later stages (such as `"review"`, `"up.before"`, `"start"`) may follow host
 * side effects and are never eligible for automatic Compose fallback.
 */
const PRESTART_NATIVE_STAGES = new Set([
  "preflight",
  "inputs",
  "storage-tool",
  "source",
  "native-plan",
]);

export type RunningComposeProtectedAction =
  | "up"
  | "down"
  | "restart"
  | "status"
  | "ps"
  | "logs"
  | "exec"
  | "run"
  | "open";

export type NativeRefusalFallbackDecision =
  | {
      readonly action: "fallback-compose";
      readonly selection: EngineSelection;
      readonly notice: string;
    }
  | {
      readonly action: "refuse";
      readonly reason:
        | "explicit_native"
        | "not_prestart_unsupported"
        | "docker_unreachable";
    };

export type RunningComposeProtectionDecision =
  | {
      readonly action: "stay-compose";
      readonly selection: EngineSelection;
      readonly notice: string | null;
    }
  | {
      readonly action: "keep-selection";
      readonly selection: EngineSelection;
    };

/**
 * True only when the error proves the native engine refused the project shape
 * before starting any container, VM graph, host hook, or lifecycle effect.
 *
 * Post-hook refusals (`stage: "review"` / `"up.before"`), partial starts,
 * retained attempts, canceled starts, and runtime errors return false so
 * automatic fallback can never hide or duplicate a started run.
 */
export function isPrestartNativeProjectUnsupported(error: unknown): boolean {
  if (
    !(
      error instanceof HackCliError &&
      error.code === "E_NATIVE_PROJECT_UNSUPPORTED" &&
      isRecord(error.detail)
    )
  ) {
    return false;
  }
  const { detail } = error;
  if (
    detail.backend === "compose" &&
    Array.isArray(detail.features) &&
    detail.features.length > 0
  ) {
    return true;
  }
  return (
    detail.outcome === "not-started" &&
    detail.canceled !== true &&
    detail.nativeCode === "native_graph_subset" &&
    typeof detail.stage === "string" &&
    PRESTART_NATIVE_STAGES.has(detail.stage)
  );
}

/**
 * Decide whether a native refusal may fall back automatically to Docker Compose.
 *
 * Automatic fallback is allowed only when all three hold:
 * 1. The engine came from `default-native` (never an explicit pin).
 * 2. The refusal was proven before anything started (`isPrestartNativeProjectUnsupported`).
 * 3. Docker Engine + Docker Compose v2 are positively reachable.
 */
export function decideNativeRefusalFallback(opts: {
  readonly selection: EngineSelection;
  readonly error: unknown;
  readonly dockerReachable: boolean;
}): NativeRefusalFallbackDecision {
  if (
    opts.selection.engine !== "native" ||
    opts.selection.engine_source !== "default-native"
  ) {
    return { action: "refuse", reason: "explicit_native" };
  }
  if (!isPrestartNativeProjectUnsupported(opts.error)) {
    return { action: "refuse", reason: "not_prestart_unsupported" };
  }
  if (!opts.dockerReachable) {
    return { action: "refuse", reason: "docker_unreachable" };
  }
  return {
    action: "fallback-compose",
    selection: {
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "native_project_unsupported_fallback",
    },
    notice: NATIVE_UNSUPPORTED_FALLBACK_NOTICE,
  };
}

export type ComposeRunningObservation =
  | { readonly status: "running" }
  | { readonly status: "not-running" }
  | { readonly status: "unknown"; readonly reason: string };

/**
 * Keep a project that is already running on Docker Compose on Compose under
 * `default-native` so upgrading Hack never switches a running project mid-flight.
 * When a saved Compose launch exists and Docker cannot confirm the stack is
 * stopped (e.g. daemon timeout or error), stay on Compose instead of silently
 * starting native alongside a potentially live Compose stack.
 * Explicit `runtime.engine: native` or `HACK_RUNTIME_BACKEND=native` is never overridden.
 */
export function decideRunningComposeProtection(opts: {
  readonly selection: EngineSelection;
  readonly composeRunning?: boolean;
  readonly observation?: ComposeRunningObservation;
  readonly hasLaunchEvidence?: boolean;
  readonly action: RunningComposeProtectedAction;
}): RunningComposeProtectionDecision {
  if (
    opts.selection.engine !== "native" ||
    opts.selection.engine_source !== "default-native"
  ) {
    return {
      action: "keep-selection",
      selection: opts.selection,
    };
  }
  const confirmedRunning =
    opts.observation !== undefined
      ? opts.observation.status === "running"
      : opts.composeRunning === true;
  const unverifiedWithEvidence =
    opts.observation?.status === "unknown" && opts.hasLaunchEvidence === true;
  if (!(confirmedRunning || unverifiedWithEvidence)) {
    return {
      action: "keep-selection",
      selection: opts.selection,
    };
  }
  let notice: string | null = null;
  if (unverifiedWithEvidence && opts.observation?.status === "unknown") {
    if (
      opts.action === "up" ||
      opts.action === "down" ||
      opts.action === "restart"
    ) {
      notice = `Saved Docker Compose launch could not be verified as stopped (${opts.observation.reason}); staying on Compose. Verify Docker is reachable and run \`hack down\` before switching to native, or pin Compose with \`hack config set runtime.engine compose\`.`;
    }
  } else if (opts.action === "up") {
    notice = COMPOSE_RUNNING_UP_NOTICE;
  } else if (opts.action === "down") {
    notice = COMPOSE_RUNNING_DOWN_NOTICE;
  } else if (opts.action === "restart") {
    notice = COMPOSE_RUNNING_RESTART_NOTICE;
  }
  return {
    action: "stay-compose",
    selection: {
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: unverifiedWithEvidence
        ? "compose_launch_unverified"
        : "compose_project_running",
    },
    notice,
  };
}

export function formatDockerUnreachableRefusal(
  error: HackCliError
): HackCliError {
  const hint =
    "Docker is not reachable for automatic Compose fallback. Start Docker and retry, or pin Compose with `hack config set runtime.engine compose`.";
  const message = error.message.includes("runtime.engine compose")
    ? error.message
    : `${error.message} ${hint}`;
  return new HackCliError({
    code: error.code,
    message,
    ...(error.detail === undefined ? {} : { detail: error.detail }),
  });
}

function defaultComposePreflightDeps(opts?: {
  readonly env?: Readonly<Record<string, string>>;
  readonly cwd?: string;
}): ComposeEnginePreflightDeps {
  const executeDocker = createProjectDockerExec();
  return {
    dockerOnPath: () => findExecutableInPath("docker") !== null,
    run: async (argv, timeoutMs) =>
      await executeDocker(argv, {
        cwd: opts?.cwd,
        env: opts?.env,
        stdin: "ignore",
        timeoutMs,
      }),
  };
}

/**
 * Positive read-only proof that Docker Engine AND Docker Compose v2+ can accept
 * a fallback. Unrecognized nonzero failures, empty server versions, and Compose
 * v1 versions all return false.
 */
export async function isDockerComposeReachable(opts?: {
  readonly env?: Readonly<Record<string, string>>;
  readonly cwd?: string;
  readonly deps?: ComposeEnginePreflightDeps;
}): Promise<boolean> {
  const deps = opts?.deps ?? defaultComposePreflightDeps(opts);
  try {
    if (!deps.dockerOnPath()) {
      return false;
    }
    const server = await deps.run(
      ["docker", "version", "--format", "{{.Server.Version}}"],
      DOCKER_REACHABILITY_TIMEOUT_MS
    );
    if (server.exitCode !== 0 || server.stdout.trim().length === 0) {
      return false;
    }
    const compose = await deps.run(
      ["docker", "compose", "version", "--short"],
      DOCKER_REACHABILITY_TIMEOUT_MS
    );
    if (compose.exitCode !== 0) {
      return false;
    }
    return COMPOSE_V2_VERSION.test(compose.stdout.trim());
  } catch {
    return false;
  }
}

/**
 * Read-only observation of whether a Compose project owned by this checkout
 * currently has running or restarting containers. Distinguishes confirmed
 * absence (`not-running`) from an unverified Docker observation (`unknown`),
 * ignores one-off containers, and when `projectDir` is supplied ignores
 * containers owned by other checkouts sharing the Compose project name.
 */
export async function observeRunningComposeProject(opts: {
  readonly composeProject: string;
  readonly projectDir?: string;
  readonly cwd?: string;
  readonly env?: Readonly<Record<string, string>>;
  readonly dockerOnPath?: () => boolean;
  readonly run?: (
    argv: readonly string[],
    timeoutMs: number
  ) => Promise<{ readonly exitCode: number; readonly stdout: string }>;
}): Promise<ComposeRunningObservation> {
  const project = opts.composeProject.trim();
  if (project.length === 0) {
    return { status: "not-running" };
  }
  const hasDocker =
    opts.dockerOnPath ?? (() => findExecutableInPath("docker") !== null);
  if (!hasDocker()) {
    return { status: "unknown", reason: "docker is not on PATH" };
  }
  const run =
    opts.run ??
    (() => {
      const executeDocker = createProjectDockerExec();
      return (argv: readonly string[], timeoutMs: number) =>
        executeDocker(argv, {
          cwd: opts.cwd,
          env: opts.env,
          stdin: "ignore",
          timeoutMs,
        });
    })();
  try {
    const result = await run(
      [
        "docker",
        "ps",
        "-a",
        "--no-trunc",
        "--filter",
        `label=com.docker.compose.project=${project}`,
        "--format",
        "json",
      ],
      COMPOSE_RUNNING_CHECK_TIMEOUT_MS
    );
    if (result.exitCode !== 0) {
      return {
        status: "unknown",
        reason:
          result.exitCode === 124
            ? "docker ps timed out"
            : `docker ps exited ${result.exitCode}`,
      };
    }
    const listing = parseComposePsInstanceContainers(result.stdout);
    if (!listing.ok) {
      return { status: "unknown", reason: listing.reason };
    }
    const owned =
      opts.projectDir !== undefined
        ? selectOwnedInstanceContainers({
            containers: listing.containers,
            projectDir: opts.projectDir,
          })
        : listing.containers.filter((container) => container.oneOff !== true);
    const active = owned.some((container) =>
      isInstanceContainerActive(container)
    );
    return active ? { status: "running" } : { status: "not-running" };
  } catch (error: unknown) {
    return {
      status: "unknown",
      reason: error instanceof Error ? error.message : "docker ps failed",
    };
  }
}

/**
 * Convenience boolean wrapper around `observeRunningComposeProject`.
 */
export async function hasRunningComposeProject(
  opts: Parameters<typeof observeRunningComposeProject>[0]
): Promise<boolean> {
  return (await observeRunningComposeProject(opts)).status === "running";
}
