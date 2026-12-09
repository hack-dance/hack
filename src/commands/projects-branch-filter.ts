import { CliUsageError } from "../cli/command.ts";
import { applyBranchToHosts } from "../lib/branch-hosts.ts";
import { sanitizeBranchSlug } from "../lib/project.ts";
import { projectObservation } from "../lib/project-observation.ts";
import type {
  ProjectRuntimeStatus,
  ProjectView,
} from "../lib/project-views.ts";
import { countRunningServices } from "../lib/runtime-projects.ts";

/**
 * Parse and sanitize `--branch` for `hack status` and `hack projects --details`
 * using the same slug rules as `hack ps --branch <name>` (HACK-3249).
 */
export function resolveRequestedBranchFilter(
  raw: string | undefined
): string | null {
  if (raw === undefined) {
    return null;
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    throw new CliUsageError("--branch requires a non-empty branch name.");
  }
  const slug = sanitizeBranchSlug(trimmed);
  return slug.length > 0 ? slug : "branch";
}

function resolveBranchRuntimeStatus(opts: {
  readonly view: ProjectView;
  readonly runtimeOk: boolean;
  readonly running: number;
}): ProjectRuntimeStatus {
  if (opts.view.status === "missing") {
    return "missing";
  }
  if (opts.view.runtimeConfigured === false) {
    return "not_configured";
  }
  if (!opts.runtimeOk) {
    return "unknown";
  }
  return opts.running > 0 ? "running" : "stopped";
}

function resolveBranchProjectStatus(opts: {
  readonly view: ProjectView;
  readonly runtimeOk: boolean;
  readonly running: number;
}): ProjectView["status"] {
  if (opts.view.status === "missing") {
    return "missing";
  }
  if (!opts.runtimeOk) {
    return "unknown";
  }
  return opts.running > 0 ? "running" : "stopped";
}

function projectServiceHostsForBranch(opts: {
  readonly view: ProjectView;
  readonly branch: string;
  readonly runtimeServiceHosts:
    | Readonly<Record<string, readonly string[]>>
    | undefined;
}): Readonly<Record<string, readonly string[]>> | null {
  if (opts.runtimeServiceHosts) {
    return opts.runtimeServiceHosts;
  }
  if (!opts.view.serviceHosts) {
    return null;
  }
  if (!opts.view.devHost) {
    return opts.view.serviceHosts;
  }
  const projected: Record<string, readonly string[]> = {};
  for (const [service, hosts] of Object.entries(opts.view.serviceHosts)) {
    projected[service] = applyBranchToHosts({
      hosts,
      branch: opts.branch,
      baseHosts: [opts.view.devHost],
    });
  }
  return projected;
}

/**
 * Project a {@link ProjectView} onto a single branch instance for
 * `hack status --branch <name>` and `hack projects --details --branch <name>`
 * (HACK-3249).
 */
export function projectViewForBranch(opts: {
  readonly view: ProjectView;
  readonly branch: string;
  readonly runtimeOk: boolean;
}): {
  readonly view: ProjectView;
  readonly hasBranch: boolean;
} {
  const { view, branch, runtimeOk } = opts;
  const matchedRuntime = view.branchRuntime.find(
    (entry) => entry.branch === branch
  );
  const matchedCopy = view.branchCopies?.find(
    (entry) => entry.branch === branch
  );
  const matchedNative = view.nativeBranchRuntime?.find(
    (entry) => entry.branch === branch
  );
  const hasBranch =
    matchedRuntime !== undefined ||
    matchedCopy !== undefined ||
    matchedNative !== undefined;

  const runtime = matchedRuntime?.runtime ?? matchedCopy?.runtime ?? null;
  const running = runtimeOk ? countRunningServices(runtime) : 0;
  const baseCompose = view.composeProject ?? view.name;
  const composeProject =
    matchedRuntime?.composeProject ??
    matchedCopy?.composeProject ??
    `${baseCompose}--${branch}`;
  const devHost = view.devHost ? `${branch}.${view.devHost}` : null;
  let openUrl: ProjectView["openUrl"] = null;
  if (matchedCopy?.url) {
    openUrl = {
      url: matchedCopy.url,
      host: view.openUrl?.host ?? ("dev" as const),
    };
  } else if (devHost) {
    openUrl = { url: `https://${devHost}`, host: "dev" as const };
  }
  const serviceHosts = projectServiceHostsForBranch({
    view,
    branch,
    runtimeServiceHosts:
      matchedRuntime?.identity?.serviceHosts ??
      matchedNative?.identity.serviceHosts,
  });

  const projectedBase: ProjectView = {
    ...view,
    devHost,
    openUrl,
    serviceHosts,
    runtime,
    composeProject,
    branchRuntime: matchedRuntime ? [matchedRuntime] : [],
    branchCopies: matchedCopy ? [matchedCopy] : [],
    nativeBranchRuntime: matchedNative ? [matchedNative] : [],
    runtimeStatus: resolveBranchRuntimeStatus({ view, runtimeOk, running }),
    status: resolveBranchProjectStatus({ view, runtimeOk, running }),
  };

  return {
    view: {
      ...projectedBase,
      observation: projectObservation({
        view: projectedBase,
        runtimeOk,
        nativeSelected: false,
      }),
    },
    hasBranch,
  };
}
