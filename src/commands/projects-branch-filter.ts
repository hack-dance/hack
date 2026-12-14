import { applyBranchToHosts } from "../lib/branch-hosts.ts";
import { sanitizeBranchSlug } from "../lib/project.ts";
import {
  type ProjectObservation,
  projectObservation,
} from "../lib/project-observation.ts";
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
  const trimmed = (raw ?? "").trim();
  if (trimmed.length === 0) {
    return null;
  }
  const slug = sanitizeBranchSlug(trimmed);
  return slug.length > 0 ? slug : "branch";
}

/**
 * Return the trimmed raw `--branch` value without slug sanitization.
 * Authored-native commands and saved run records preserve the exact instance
 * name (for example `feature/demo`), unlike slugged Compose/native-compose
 * instances.
 */
export function resolveRawRequestedBranchFilter(
  raw: string | undefined
): string | null {
  const trimmed = (raw ?? "").trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * Select the instance identifier that matches a given {@link ProjectView}:
 * native-authored projects keep the exact raw name, while slugged backends
 * (Compose and native-compose) use the sanitized branch slug.
 */
export function resolveBranchForProjectView(opts: {
  readonly view: ProjectView;
  readonly branch: string;
  readonly rawBranch?: string | null;
}): string {
  const isAuthoredNative =
    opts.view.projectFormat === "native" ||
    opts.view.inputDiagnostic?.code === "E_NATIVE_PROJECT_UNSUPPORTED";
  return isAuthoredNative ? (opts.rawBranch ?? opts.branch) : opts.branch;
}

function resolveBranchRuntimeStatus(opts: {
  readonly view: ProjectView;
  readonly runtimeOk: boolean;
  readonly running: number;
  readonly isNative: boolean;
}): ProjectRuntimeStatus {
  if (opts.view.status === "missing") {
    return "missing";
  }
  if (opts.view.runtimeConfigured === false) {
    return "not_configured";
  }
  if (opts.isNative || !opts.runtimeOk) {
    return "unknown";
  }
  return opts.running > 0 ? "running" : "stopped";
}

function resolveBranchProjectStatus(opts: {
  readonly view: ProjectView;
  readonly runtimeOk: boolean;
  readonly running: number;
  readonly isNative: boolean;
}): ProjectView["status"] {
  if (opts.view.status === "missing") {
    return "missing";
  }
  if (opts.isNative || !opts.runtimeOk) {
    return "unknown";
  }
  return opts.running > 0 ? "running" : "stopped";
}

function projectServiceHostsForBranch(opts: {
  readonly view: ProjectView;
  readonly branch: string;
  readonly runtimeServiceHosts:
    | Readonly<Record<string, readonly string[]>>
    | null
    | undefined;
}): Readonly<Record<string, readonly string[]>> | null {
  if (opts.runtimeServiceHosts !== undefined) {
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
 * Apply a live native branch observation onto a projected branch {@link ProjectView},
 * deriving `status` and `runtimeStatus` from the observed native state instead of
 * Compose containers.
 */
export function applyNativeBranchObservation(opts: {
  readonly view: ProjectView;
  readonly observation: ProjectObservation;
}): ProjectView {
  if (opts.view.status === "missing") {
    return { ...opts.view, observation: opts.observation };
  }
  const { state } = opts.observation;
  let status: "running" | "stopped" | "unknown" = "running";
  if (state === "unknown") {
    status = "unknown";
  } else if (state === "stopped" || state === "failed") {
    status = "stopped";
  }
  return {
    ...opts.view,
    status,
    runtimeStatus:
      opts.view.runtimeConfigured === false ? "not_configured" : status,
    observation: opts.observation,
  };
}

/**
 * Project a {@link ProjectView} onto a single branch instance for
 * `hack status --branch <name>` and `hack projects --details --branch <name>`
 * (HACK-3249).
 */
export function projectViewForBranch(opts: {
  readonly view: ProjectView;
  readonly branch: string;
  readonly rawBranch?: string | null;
  readonly runtimeOk: boolean;
}): {
  readonly view: ProjectView;
  readonly hasBranch: boolean;
} {
  const { view, branch, rawBranch, runtimeOk } = opts;
  const matchedRuntime = view.branchRuntime.find(
    (entry) => entry.branch === branch
  );
  const matchedCopy = view.branchCopies?.find(
    (entry) => entry.branch === branch
  );
  const matchedNative = view.nativeBranchRuntime?.find((entry) =>
    entry.store === "authored"
      ? entry.branch === (rawBranch ?? branch)
      : entry.branch === branch
  );
  const hasBranch =
    matchedRuntime !== undefined ||
    matchedCopy !== undefined ||
    matchedNative !== undefined;

  const isNative =
    view.observation?.backend === "native" ||
    view.engineSelection?.engine === "native" ||
    (matchedNative !== undefined &&
      matchedRuntime === undefined &&
      matchedCopy === undefined);

  const runtime = isNative
    ? null
    : (matchedRuntime?.runtime ?? matchedCopy?.runtime ?? null);
  const running = !isNative && runtimeOk ? countRunningServices(runtime) : 0;
  const baseCompose = view.composeProject ?? view.name;
  const composeProject =
    matchedRuntime?.composeProject ??
    matchedCopy?.composeProject ??
    `${baseCompose}--${branch}`;
  let devHost: string | null = view.devHost
    ? `${branch}.${view.devHost}`
    : null;
  if (matchedCopy?.devHost !== undefined) {
    devHost = matchedCopy.devHost;
  }
  let openUrl: ProjectView["openUrl"] = null;
  if (matchedRuntime?.identity?.url && matchedRuntime.identity.urlHost) {
    openUrl = {
      url: matchedRuntime.identity.url,
      host: matchedRuntime.identity.urlHost,
    };
  } else if (matchedCopy?.openUrl) {
    openUrl = matchedCopy.openUrl;
  } else if (matchedCopy?.url) {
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
      matchedNative?.identity.serviceHosts ??
      matchedCopy?.serviceHosts,
  });

  const hasCopyComposeMetadata = matchedCopy?.serviceActivation !== undefined;
  const projectedBase: ProjectView = {
    ...view,
    devHost,
    openUrl,
    serviceHosts,
    runtime,
    composeProject,
    ...(hasCopyComposeMetadata
      ? {
          definedServices: matchedCopy.definedServices,
          serviceReadiness: matchedCopy.serviceReadiness,
          serviceActivation: matchedCopy.serviceActivation,
        }
      : {}),
    branchRuntime: matchedRuntime ? [matchedRuntime] : [],
    branchCopies: matchedCopy ? [matchedCopy] : [],
    nativeBranchRuntime: matchedNative ? [matchedNative] : [],
    runtimeStatus: resolveBranchRuntimeStatus({
      view,
      runtimeOk,
      running,
      isNative,
    }),
    status: resolveBranchProjectStatus({
      view,
      runtimeOk,
      running,
      isNative,
    }),
  };

  return {
    view: {
      ...projectedBase,
      observation: projectObservation({
        view: projectedBase,
        runtimeOk,
        nativeSelected: isNative,
      }),
    },
    hasBranch,
  };
}
