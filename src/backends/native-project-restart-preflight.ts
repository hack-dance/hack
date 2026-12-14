import { createHash } from "node:crypto";
import { rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { ClosedCliError, HackCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import {
  reportNativeImageDownloadWait,
  reportNativeImageNotice,
} from "../lib/native-detached-up.ts";
import { requireWrappableNativeProcesses } from "../lib/native-process-wrappers.ts";
import { nativeRuntimeTempDirectory } from "../lib/native-runtime-temp.ts";
import {
  nativeAdmissionRefusalText,
  nativeAdmissionRemedy,
  readNativeAdmissionRefusal,
} from "./native-admission-refusal.ts";
import { adaptNativeAwsEnvironment } from "./native-aws-environment.ts";
import type { NativeDependencyOwnerResolver } from "./native-dependency-owners.ts";
import { adaptNativeGcloudEnvironment } from "./native-gcloud-environment.ts";
import {
  NATIVE_IMAGE_ENSURE_TIMEOUT_MS,
  nativeImagePolicyArgs,
} from "./native-image-policy.ts";
import { prepareNativeProjectAdaptation } from "./native-project-adaptation.ts";
import {
  admitNativeProjectBuilds,
  invokeNativeBuild,
  type NativeBuildRequest,
  type NativeVerifiedBuild,
  nativeBuildsEnabled,
  nativeRebuildRequested,
  nativeServiceActive,
  resolveNativeRestartBuilds,
} from "./native-project-builds.ts";
import {
  compileNativeHostDependencySelection,
  discoverNativeHostDependency,
  discoverNativeOwnedHostDependency,
  type NativeHostDependency,
  prepareNativeDependencyServices,
  provisionalNativeHostDependencies,
  readNativeHostDependencies,
} from "./native-project-dependencies.ts";
import {
  mergeNativeShellEnvironment,
  type NativeProjectInput,
  prepareNativeProjectInput,
  requireNativeShellDeliveryFits,
  selectActiveNativeProjectInput,
} from "./native-project-input.ts";
import { inspectNativeProjectGraph } from "./native-project-inspect.ts";
import {
  applyNativeInternalHostAliases,
  type NativeHostAliasSource,
  nativeServiceHostAliases,
  requireNativeHostAliasBindings,
} from "./native-project-internal-hosts.ts";
import { validateNativeAllowedHosts } from "./native-project-network.ts";
import {
  ensuredPlatformAccepted,
  type NativeEmulationPolicy,
  nativeEmulationPolicy,
  nativeEnsureImageArgs,
} from "./native-project-platform.ts";
import {
  nativeReviewNeedsCompatibility,
  verifyNativeSourceCompatibility,
} from "./native-project-restore.ts";
import { confirmedNativeRetainedGraph } from "./native-project-retained.ts";
import {
  selectNativeActiveImages,
  selectNativeRetainedImages,
} from "./native-project-retained-images.ts";
import {
  prepareNativeReviewBranch,
  selectNativeProjectReviewIdentity,
  verifyNativeActiveReview,
  withNativeProjectReview,
} from "./native-project-review.ts";
import {
  describeNativeRunEnvironmentChange,
  type NativeProjectRun,
  type NativeProjectRunScope,
  nativeRunEnvironmentAvailable,
  nativeRunEnvironmentChange,
  nativeRunEnvironmentRemedy,
  normalizeNativeProfiles,
} from "./native-project-run.ts";
import {
  readNativeSelection,
  selectNativeEnvFile,
} from "./native-project-selection.ts";
import {
  requireCapturedNativeSourceWithinLimit,
  requireNativeSourceWithinLimit,
} from "./native-project-source-size.ts";
import {
  nativeRuntimeMetadataSelected,
  prepareNativeProjectServices,
} from "./native-project-start.ts";
import {
  computeNativeStaticStartReviewKey,
  type NativeVerifiedStaticStartReview,
} from "./native-project-start-preflight.ts";
import {
  invokeNativeRuntime,
  isNativeRuntimeStopError,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";
import {
  applyNativeRuntimeMetadata,
  type NativeRuntimeMetadataSelection,
  verifyNativeRuntimeMetadataRoutes,
} from "./native-runtime-metadata.ts";
import { readNativeStartRefusals } from "./native-start-refusals.ts";

const DEFAULTS = {
  prepare: prepareNativeProjectInput,
  adapt: prepareNativeProjectAdaptation,
  aws: adaptNativeAwsEnvironment,
  gcloud: adaptNativeGcloudEnvironment,
  dependencies: readNativeHostDependencies,
  invoke: invokeNativeRuntime,
  review: withNativeProjectReview,
  selectReview: selectNativeProjectReviewIdentity,
  retainedImages: selectNativeRetainedImages,
  activeImages: selectNativeActiveImages,
  sourceSize: requireNativeSourceWithinLimit,
  build: invokeNativeBuild,
};
const IMAGE = /^sha256:[a-f0-9]{64}$/;
const SHA = /^[a-f0-9]{64}$/;

/** Review the relay artifact and, for an active graph, its selected live listeners. */
async function verifyNativeRestartListeners(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly planId: string;
  readonly dependencies: readonly NativeHostDependency[];
  readonly invoke: typeof invokeNativeRuntime;
  readonly cleanedRetry: boolean;
}): Promise<void> {
  if (opts.dependencies.length === 0) {
    return;
  }
  const artifact = join(dirname(opts.runtime.binary), "hack-relay-guest");
  const file = Bun.file(artifact);
  if (
    !(await file.exists()) ||
    file.size === 0 ||
    file.size > 16 * 1024 * 1024
  ) {
    throw new ClosedCliError(
      "Native restart needs its bundled dependency relay before cleanup; the current graph was not stopped."
    );
  }
  const artifactHash = createHash("sha256")
    .update(new Uint8Array(await file.arrayBuffer()))
    .digest("hex");
  if (opts.cleanedRetry) {
    return;
  }
  const directory = await nativeRuntimeTempDirectory(
    "hack-native-restart-deps-"
  );
  try {
    const path = join(directory, "dependencies.json");
    await writeFile(
      path,
      JSON.stringify({
        version: 1,
        plan: opts.planId,
        artifact,
        artifact_sha256: artifactHash,
        dependencies: opts.dependencies,
      }),
      { mode: 0o600, flag: "wx" }
    );
    let result: unknown;
    try {
      result = await opts.invoke({
        runtime: opts.runtime,
        cwd: opts.projectRoot,
        args: ["graph", "dependency-plan", "--dependencies", path, "--json"],
      });
    } catch (error) {
      if (isNativeRuntimeStopError(error)) {
        throw error;
      }
      throw new ClosedCliError(
        "Native restart host dependency listener is unavailable or changed; refresh its private selection before restart. The current graph was not stopped."
      );
    }
    if (
      !isRecord(result) ||
      result.plan_id !== opts.planId ||
      typeof result.dependency_plan_id !== "string" ||
      !SHA.test(result.dependency_plan_id)
    ) {
      throw new ClosedCliError(
        "Native restart host dependency selection was not confirmed; the current graph was not stopped."
      );
    }
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}

/**
 * A confirmed cleaned retry has no listener authority to capture yet. Validate
 * only the complete public intent; normal startup captures it after before hooks.
 * The provisional PID never reaches native dependency-plan or graph admission.
 */
async function readNativeRestartDependencyIntent(opts: {
  readonly path?: string;
  readonly services: readonly string[];
  readonly hostAliases: Readonly<Record<string, readonly string[]>>;
}): Promise<NativeHostDependency[]> {
  if (opts.path === undefined) {
    return [];
  }
  try {
    // Owner and executable entries validate with a provisional PID only.
    return provisionalNativeHostDependencies({
      services: opts.services,
      value: compileNativeHostDependencySelection({
        value: await readNativeSelection(opts.path),
        hostAliases: opts.hostAliases,
      }),
    });
  } catch {
    throw new ClosedCliError(
      "Native restart dependency intent is invalid; values omitted."
    );
  }
}

export function requireNativeRestartNetwork(
  status: unknown,
  hosts: readonly string[] = []
): void {
  const selected = validateNativeAllowedHosts(hosts).slice().sort();
  const network = isRecord(status) ? status.network : undefined;
  const approved = isRecord(network) ? network["approved-hosts"] : undefined;
  if (selected.length === 0 && network === "internet") {
    return;
  }
  if (
    selected.length > 0 &&
    isRecord(approved) &&
    Array.isArray(approved.hosts) &&
    approved.hosts.every((host) => typeof host === "string") &&
    JSON.stringify([...approved.hosts].sort()) === JSON.stringify(selected)
  ) {
    return;
  }
  throw new ClosedCliError(
    "Native restart network selection differs from the owned pool; migrate its network policy explicitly before restart. The current graph was not stopped."
  );
}

/** Restart keeps the startup selection; omitted flags never select a new default. */
export function nativeRestartSelection(opts: {
  readonly run: NativeProjectRun;
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
}) {
  const { run } = opts;
  if (
    run.effectiveEnvName === undefined ||
    run.profiles === undefined ||
    run.aws === undefined
  ) {
    throw new ClosedCliError(
      "Native restart requires recorded startup selectors; legacy state needs explicit recovery."
    );
  }
  if (
    (opts.envName !== undefined && opts.envName !== run.effectiveEnvName) ||
    (opts.profiles !== undefined &&
      JSON.stringify(normalizeNativeProfiles(opts.profiles)) !==
        JSON.stringify(run.profiles))
  ) {
    throw new ClosedCliError(
      "Native restart cannot change the startup environment or profiles; the current graph was not stopped."
    );
  }
  return {
    envName: run.effectiveEnvName,
    profiles: run.profiles,
    aws: run.aws ?? undefined,
    gcloud: run.gcloud ?? undefined,
  };
}

async function inspectRestartGraph(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly run: NativeProjectRun;
  readonly invoke: typeof invokeNativeRuntime;
}): Promise<unknown> {
  try {
    return await inspectNativeProjectGraph({
      runtime: opts.runtime,
      projectRoot: opts.scope.projectRoot,
      run: opts.run.run,
      invoke: opts.invoke,
    });
  } catch (error) {
    if (isNativeRuntimeStopError(error)) {
      throw error;
    }
    throw new ClosedCliError(
      "Native restart cannot confirm the stopped retained graph; no listener discovery or cleanup was requested."
    );
  }
}

async function stoppedRestartMode(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly run: NativeProjectRun;
  readonly cleanedRetry?: boolean;
  readonly recoverStopped?: boolean;
  readonly invoke: typeof invokeNativeRuntime;
}): Promise<boolean> {
  if (!(opts.cleanedRetry || opts.recoverStopped)) {
    return false;
  }
  const observed = await inspectRestartGraph(opts);
  const confirmed = confirmedNativeRetainedGraph(observed, opts.run);
  if (
    !confirmed &&
    (opts.cleanedRetry ||
      (isRecord(observed) &&
        isRecord(observed.receipt) &&
        observed.receipt.phase === "stopped-data-retained"))
  ) {
    throw new ClosedCliError(
      "Native restart cannot confirm the stopped retained graph; no listener discovery or cleanup was requested."
    );
  }
  // Unconfirmed graphs retain active selection and live-listener checks.
  return confirmed;
}

async function pinRestartImages(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly branch: string | null | undefined;
  readonly profiles: readonly string[];
  readonly builds: ReadonlyMap<string, NativeBuildRequest>;
  readonly specs: Record<string, Record<string, unknown>>;
  readonly retainedImages: ReadonlyMap<string, string>;
  readonly amd64Emulation?: Readonly<Record<string, NativeEmulationPolicy>>;
  readonly invoke: typeof invokeNativeRuntime;
  readonly build: typeof invokeNativeBuild;
  readonly managedSecretValues: readonly string[] | undefined;
  readonly signal: AbortSignal | undefined;
}): Promise<ReadonlyMap<string, NativeVerifiedBuild>> {
  // Resolve builds before anything stops; the review below still sees the images
  // the graph runs, and the replacement start pins the resolved ones (HACK-2533).
  const resolved = await resolveNativeRestartBuilds({
    runtime: opts.runtime,
    projectRoot: opts.projectRoot,
    branch: opts.branch,
    profiles: opts.profiles,
    builds: opts.builds,
    specs: opts.specs,
    images: opts.retainedImages,
    managedSecretValues: opts.managedSecretValues ?? [],
    rebuild: nativeRebuildRequested(),
    signal: opts.signal ?? new AbortController().signal,
    onNotice: (line) => {
      if (!reportNativeImageNotice(line)) {
        process.stderr.write(`${line}\n`);
      }
    },
    onImageWait: reportNativeImageDownloadWait,
    invoke: opts.build,
  });
  for (const [name, spec] of Object.entries(opts.specs)) {
    const retainedImage = opts.retainedImages.get(name);
    if (retainedImage) {
      spec.image = retainedImage;
      // Startup pins a built image the same way: the content ID replaces the build
      // declaration, so the restart review matches the saved image-only plan.
      Reflect.deleteProperty(spec, "build");
      continue;
    }
    if (spec.image === undefined && spec.build !== undefined) {
      // Outside the selected profiles a build service is never built or pinned
      // (as at startup), so it keeps its build declaration.
      if (!nativeServiceActive(spec, opts.profiles)) {
        continue;
      }
      throw new ClosedCliError(
        `Native restart reuses built images; no running or retained image was found for ${name}. Run hack up to build it; nothing was stopped.`
      );
    }
    // As at startup, an image service outside the selected profiles is not
    // acquired (HACK-2338 item 4).
    if (!nativeServiceActive(spec, opts.profiles)) {
      continue;
    }
    const image = String(spec.image);
    if (IMAGE.test(image)) {
      continue;
    }
    // Owned cache acquisition grants no authority to stop the current graph.
    const policy = nativeEmulationPolicy(opts.amd64Emulation, name);
    const pinned = await opts.invoke({
      runtime: opts.runtime,
      cwd: opts.projectRoot,
      args: [
        ...nativeEnsureImageArgs(image, policy),
        ...nativeImagePolicyArgs(),
      ],
      timeoutMs: NATIVE_IMAGE_ENSURE_TIMEOUT_MS,
    });
    if (
      !isRecord(pinned) ||
      typeof pinned.image_id !== "string" ||
      !IMAGE.test(pinned.image_id) ||
      !ensuredPlatformAccepted(pinned.platform, policy)
    ) {
      throw new ClosedCliError(
        "Native restart image selection failed before cleanup."
      );
    }
    spec.image = pinned.image_id;
  }
  return resolved;
}

/**
 * A restart boots nothing new while its pool runs, but a pool that stopped has
 * to be started again, and the runtime refuses that on a host short of disk or
 * memory. Refuse here, before anything is stopped, and say why with the
 * runtime's own numbers when it names its reasons (HACK-3001).
 */
export function requireNativeRestartAdmission(probe: unknown): void {
  if (isRecord(probe) && probe.admitted === true) {
    return;
  }
  const refusal = isRecord(probe)
    ? readNativeAdmissionRefusal(probe.refusal)
    : undefined;
  throw new ClosedCliError(
    refusal
      ? `Native restart refused before cleanup (admission_rejected): ${nativeAdmissionRefusalText(refusal)} ${nativeAdmissionRemedy(refusal)}, then run the command again. The current graph was not stopped.`
      : "Native restart admission failed before cleanup; inspect runtime probe --profile development. The current graph was not stopped."
  );
}

/** Review the same public graph before stopping anything; never run startup hooks here. */
export async function preflightNativeRestart(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly composeFile: string;
  readonly run: NativeProjectRun;
  readonly cleanedRetry?: boolean;
  /** Explicit frontend recovery may encounter a graph stopped before an intent was saved. */
  readonly recoverStopped?: boolean;
  /**
   * A resumed `prepared` intent (HACK-1953): the interrupted restart's stop
   * may have reached the old owner, which then stopped the graph itself. Like
   * `recoverStopped`, a graph confirmed stopped from fresh observations is
   * reviewed as retained and rechecked after review; an active graph keeps the
   * active checks; a stopped but unconfirmed graph refuses.
   */
  readonly preparedRetry?: boolean;
  readonly adaptationFile?: string;
  /** Per-env adaptations; the retained run's effective env selects as start does. */
  readonly adaptationFileByEnv?: Readonly<Record<string, string>>;
  readonly dependencyFile?: string;
  /** Per-env dependency files; the retained run's effective env selects as start does. */
  readonly dependencyFileByEnv?: Readonly<Record<string, string>>;
  /** Same project-wide host aliases the replacement startup declares. */
  readonly internalExtraHosts?: Readonly<Record<string, string>>;
  /** Resolves owner-scoped dependency selections against the running instance. */
  readonly dependencyOwners?: NativeDependencyOwnerResolver;
  /** Where each project-wide alias comes from, for refusal text only. */
  readonly internalExtraHostSources?: Readonly<
    Record<string, NativeHostAliasSource>
  >;
  readonly allowedHosts?: readonly string[];
  /** Same public metadata selection the replacement startup will review. */
  readonly runtimeMetadata?: NativeRuntimeMetadataSelection;
  readonly httpsPort?: number | null;
  /** The restart's stop request: it cancels a build check before anything is stopped. */
  readonly signal?: AbortSignal;
  /**
   * Optional witness callback fired only when this preflight's review proved
   * zero static start refusals, `enrollment_compatible === true`, shell
   * delivery fit, and no rebuilt image changed the plan, allowing the
   * replacement start to skip its duplicate pre-hook `staticReview` if its
   * freshly prepared input still matches byte-for-byte.
   */
  readonly onStaticReviewVerified?: (
    witness: NativeVerifiedStaticStartReview
  ) => void;
  readonly dependencies?: Partial<typeof DEFAULTS>;
}): Promise<ReadonlyMap<string, NativeVerifiedBuild>> {
  const deps = { ...DEFAULTS, ...opts.dependencies };
  const selected = nativeRestartSelection({ run: opts.run });
  const runtimeMetadata = nativeRuntimeMetadataSelected({
    selection: opts.runtimeMetadata,
    restore: opts.run,
  });
  const recoverStopped =
    opts.recoverStopped === true || opts.preparedRetry === true;
  const stoppedRetry = await stoppedRestartMode({
    ...opts,
    recoverStopped,
    invoke: deps.invoke,
  });
  const retainedMode = stoppedRetry ? "stopped" : "active";
  requireNativeRestartNetwork(
    await deps.invoke({
      runtime: opts.runtime,
      cwd: opts.scope.projectRoot,
      args: ["runtime", "status", "--json"],
    }),
    opts.allowedHosts
  );
  const admission = await deps.invoke({
    runtime: opts.runtime,
    cwd: opts.scope.projectRoot,
    args: ["runtime", "probe", "--profile", "development", "--json"],
  });
  requireNativeRestartAdmission(admission);
  let input = mergeNativeShellEnvironment(
    await deps.prepare({
      ...opts.scope,
      composeFile: opts.composeFile,
      envName: selected.envName,
      profiles: selected.profiles,
      // As native start: `environment` references read the caller's shell.
      env: process.env,
    })
  );
  const environmentChange = nativeRunEnvironmentChange({
    run: opts.run,
    environmentFiles: input.environmentFiles,
    projectRoot: opts.scope.projectRoot,
    projectDir: opts.scope.projectDir,
  });
  if (environmentChange) {
    throw new ClosedCliError(
      `Native restart refused: ${describeNativeRunEnvironmentChange(environmentChange)}. ${nativeRunEnvironmentRemedy({ change: environmentChange, retry: "hack restart" })}. The current graph was not stopped.`
    );
  }
  if (
    !nativeRunEnvironmentAvailable({
      run: opts.run,
      environmentFiles: input.environmentFiles,
    })
  ) {
    throw new ClosedCliError(
      "Native restart environment selection changed since startup; restart was refused. The current graph was not stopped."
    );
  }
  const adaptationFile = selectNativeEnvFile({
    selection: {
      file: opts.adaptationFile,
      fileByEnv: opts.adaptationFileByEnv,
    },
    envName: input.effectiveEnvName,
  });
  const dependencyFile = selectNativeEnvFile({
    selection: {
      file: opts.dependencyFile,
      fileByEnv: opts.dependencyFileByEnv,
    },
    envName: input.effectiveEnvName,
  });
  input = await deps.adapt({
    input,
    path: adaptationFile,
  });
  input = applyNativeInternalHostAliases({
    input,
    hosts: opts.internalExtraHosts,
    sources: opts.internalExtraHostSources,
    hasDependencySelection: opts.dependencyFile !== undefined,
  });
  const reviewedBranch = await prepareNativeReviewBranch({
    runtime: opts.runtime,
    scope: opts.scope,
    composeFile: opts.composeFile,
    profiles: selected.profiles,
    input,
    retained: opts.run,
    retainedMode,
    invoke: deps.invoke,
    select: deps.selectReview,
  });
  input = reviewedBranch.input;
  const reviewIdentity = reviewedBranch.identity;
  if (selected.aws) {
    input = (await deps.aws({ input, ...selected.aws })).input;
  }
  if (selected.gcloud) {
    input = (await deps.gcloud({ input, mode: selected.gcloud.mode })).input;
  }
  const preMetadataInput = input;
  const metadata = runtimeMetadata
    ? applyNativeRuntimeMetadata({
        input,
        selection: runtimeMetadata,
        branch: reviewIdentity ? reviewIdentity.branch : opts.scope.branch,
        httpsPort: opts.httpsPort ?? null,
      })
    : undefined;
  input = metadata?.input ?? input;
  // Restart reuses containers: an admitted build service must still resolve to the
  // image the current or retained graph runs (see resolveNativeRestartBuilds).
  const builds = admitNativeProjectBuilds({
    services: Object.fromEntries(
      Object.entries(
        JSON.parse(input.normalizedComposeJson).services ?? {}
      ).filter((entry): entry is [string, Record<string, unknown>] =>
        isRecord(entry[1])
      )
    ),
    projectRoot: opts.scope.projectRoot,
    composeFile: opts.composeFile,
    enabled: nativeBuildsEnabled(),
  });
  const specs = prepareNativeProjectServices(
    input,
    dependencyFile !== undefined,
    new Set(builds.keys())
  );
  // The replacement startup measures captured source before its hooks; refuse an
  // oversized one before the current graph is stopped. Image-only graphs skip it.
  await requireCapturedNativeSourceWithinLimit({
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    services: specs,
    profiles: selected.profiles,
    invoke: deps.invoke,
    check: deps.sourceSize,
  });
  const hostAliases = nativeServiceHostAliases({
    services: specs,
    profiles: selected.profiles,
    managedEnvironment: input.managedEnvironment,
  });
  const dependencies = stoppedRetry
    ? await readNativeRestartDependencyIntent({
        path: dependencyFile,
        services: Object.keys(specs),
        hostAliases,
      })
    : await deps.dependencies({
        path: dependencyFile,
        services: Object.keys(specs),
        hostAliases,
        discover: (selection) =>
          discoverNativeHostDependency({
            runtime: opts.runtime,
            projectRoot: opts.scope.projectRoot,
            hostPort: selection.hostPort,
            executable: selection.executable,
            invoke: deps.invoke,
          }),
        owners: opts.dependencyOwners,
        discoverOwned: (selection) =>
          discoverNativeOwnedHostDependency({
            runtime: opts.runtime,
            projectRoot: opts.scope.projectRoot,
            hostPort: selection.hostPort,
            ancestorPid: selection.ancestorPid,
            invoke: deps.invoke,
          }),
      });
  requireNativeHostAliasBindings({
    dependencies,
    hostAliases,
    sources: opts.internalExtraHostSources,
  });
  prepareNativeDependencyServices({ dependencies, services: specs });
  // The replacement startup would refuse these before its VM work; refuse
  // before the current graph is stopped.
  requireWrappableNativeProcesses({
    services: specs,
    profiles: selected.profiles,
    managedEnvironment: input.managedEnvironment,
    managedFiles: input.managedFiles,
    dependencyServices: dependencies.map((binding) => binding.service),
  });
  const activeImages = stoppedRetry
    ? undefined
    : await deps.activeImages({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        originalSha256: input.originalSha256,
        amd64Emulation: input.amd64Emulation,
        restore: opts.run,
        invoke: deps.invoke,
      });
  const retainedImages = stoppedRetry
    ? await deps.retainedImages({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        originalSha256: input.originalSha256,
        amd64Emulation: input.amd64Emulation,
        restore: opts.run,
        invoke: deps.invoke,
      })
    : (activeImages?.images ?? new Map<string, string>());
  const verifiedBuilds = await pinRestartImages({
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    branch: opts.scope.branch,
    profiles: selected.profiles ?? [],
    builds,
    specs,
    retainedImages,
    amd64Emulation: input.amd64Emulation,
    invoke: deps.invoke,
    build: deps.build,
    managedSecretValues: input.managedSecretValues,
    signal: opts.signal,
  });
  const compose = JSON.parse(input.normalizedComposeJson);
  compose.services = specs;
  let staticReviewWitness: NativeVerifiedStaticStartReview | undefined;
  const canReuseStaticReview =
    !(opts.scope.branch || selected.aws || selected.gcloud) &&
    dependencyFile === undefined &&
    opts.dependencyFile === undefined &&
    opts.dependencyFileByEnv === undefined &&
    dependencies.length === 0 &&
    builds.size === 0 &&
    reviewIdentity === undefined &&
    opts.onStaticReviewVerified !== undefined;
  const staticReviewKeyOpts = {
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    projectDir: opts.scope.projectDir,
    composeFile: opts.composeFile,
    input: preMetadataInput,
    profiles: selected.profiles ?? [],
    branch: opts.scope.branch,
    deferredRestore: true,
    buildServices: new Set<string>(),
    hasDependencySelection: false,
    runtimeMetadata,
    httpsPort: opts.httpsPort ?? null,
  };
  const staticReviewKeyBefore = canReuseStaticReview
    ? await computeNativeStaticStartReviewKey(staticReviewKeyOpts)
    : undefined;
  await deps.review({
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    composeFile: opts.composeFile,
    profiles: selected.profiles,
    branch: opts.scope.branch,
    retained: opts.run,
    retainedMode,
    reviewIdentity,
    invoke: deps.invoke,
    input: { ...input, normalizedComposeJson: JSON.stringify(compose) },
    run: async (review) => {
      try {
        requireNativeShellDeliveryFits(
          selectActiveNativeProjectInput({
            input,
            reviewedPlan: review.report.plan,
          })
        );
      } catch (error: unknown) {
        if (error instanceof HackCliError) {
          throw new ClosedCliError(
            `${error.message}. The current graph was not stopped.`
          );
        }
        throw error;
      }
      if (review.namespace !== opts.run.namespace) {
        throw new ClosedCliError(
          "Native restart configuration changed; the current graph was not stopped."
        );
      }
      if (metadata) {
        verifyNativeRuntimeMetadataRoutes({
          plan: review.report.plan,
          routes: metadata.routes,
        });
      }
      if (nativeReviewNeedsCompatibility({ saved: opts.run, review })) {
        await verifyNativeSourceCompatibility({
          runtime: opts.runtime,
          projectRoot: opts.scope.projectRoot,
          saved: opts.run,
          review,
          invoke: deps.invoke,
        });
      }
      await verifyNativeRestartListeners({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        planId: review.planId,
        dependencies,
        invoke: deps.invoke,
        cleanedRetry: stoppedRetry,
      });
      await verifyNativeActiveReview({
        runtime: opts.runtime,
        projectRoot: opts.scope.projectRoot,
        retained: opts.run,
        proof: activeImages?.proof,
        invoke: deps.invoke,
      });
      if (
        reviewIdentity?.activeProof !== undefined &&
        !isDeepStrictEqual(reviewIdentity.activeProof, activeImages?.proof)
      ) {
        await verifyNativeActiveReview({
          runtime: opts.runtime,
          projectRoot: opts.scope.projectRoot,
          retained: opts.run,
          proof: reviewIdentity.activeProof,
          invoke: deps.invoke,
        });
      }
      if (stoppedRetry && recoverStopped && !opts.cleanedRetry) {
        const observed = await inspectRestartGraph({
          ...opts,
          invoke: deps.invoke,
        });
        if (!confirmedNativeRetainedGraph(observed, opts.run)) {
          throw new ClosedCliError(
            "Native restart stopped recovery changed during review; no cleanup was requested."
          );
        }
      }
      if (staticReviewKeyBefore !== undefined) {
        const plan = review.report.plan;
        if (
          isRecord(plan) &&
          isRecord(plan.services) &&
          plan.enrollment_compatible === true
        ) {
          const refusals = readNativeStartRefusals(
            review.report.start_refusals,
            Object.keys(plan.services)
          );
          if (refusals !== null && refusals.length === 0) {
            const staticReviewKeyAfter =
              await computeNativeStaticStartReviewKey(staticReviewKeyOpts);
            if (
              staticReviewKeyAfter !== undefined &&
              staticReviewKeyAfter === staticReviewKeyBefore
            ) {
              staticReviewWitness = {
                key: staticReviewKeyAfter,
                ...(review.selection ? { selection: review.selection } : {}),
              };
            }
          }
        }
      }
    },
  });
  const replacementChanged = [...verifiedBuilds].some(
    ([service, build]) => retainedImages.get(service) !== build.imageId
  );
  await verifyNativeRestartReplacement({
    runtime: opts.runtime,
    projectRoot: opts.scope.projectRoot,
    composeFile: opts.composeFile,
    profiles: selected.profiles,
    branch: opts.scope.branch,
    run: opts.run,
    retainedMode,
    reviewIdentity,
    input,
    specs,
    resolved: verifiedBuilds,
    running: retainedImages,
    review: deps.review,
    invoke: deps.invoke,
  });
  if (staticReviewWitness && !replacementChanged) {
    opts.onStaticReviewVerified?.(staticReviewWitness);
  }
  return verifiedBuilds;
}

/**
 * A rebuilt image changes the plan the replacement start reviews after `down`. Before
 * anything is stopped, review that replacement plan and prove it with the same
 * source-compatibility check a restore makes, so a replacement the retained run could
 * not take refuses while the old graph still runs (HACK-2533).
 */
async function verifyNativeRestartReplacement(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly composeFile: string;
  readonly profiles: readonly string[] | undefined;
  readonly branch: string | null | undefined;
  readonly run: NativeProjectRun;
  readonly retainedMode: "stopped" | "active";
  readonly reviewIdentity: Parameters<
    typeof withNativeProjectReview
  >[0]["reviewIdentity"];
  readonly input: NativeProjectInput;
  readonly specs: Record<string, Record<string, unknown>>;
  readonly resolved: ReadonlyMap<string, NativeVerifiedBuild>;
  readonly running: ReadonlyMap<string, string>;
  readonly review: typeof withNativeProjectReview;
  readonly invoke: typeof invokeNativeRuntime;
}): Promise<void> {
  const changed = [...opts.resolved]
    .map(([service, build]) => [service, build.imageId] as const)
    .filter(([service, image]) => opts.running.get(service) !== image);
  if (changed.length === 0) {
    return;
  }
  const services = { ...opts.specs };
  for (const [service, image] of changed) {
    services[service] = { ...services[service], image };
  }
  const compose = JSON.parse(opts.input.normalizedComposeJson);
  compose.services = services;
  await opts.review({
    runtime: opts.runtime,
    projectRoot: opts.projectRoot,
    composeFile: opts.composeFile,
    profiles: opts.profiles,
    branch: opts.branch,
    retained: opts.run,
    retainedMode: opts.retainedMode,
    reviewIdentity: opts.reviewIdentity,
    invoke: opts.invoke,
    input: { ...opts.input, normalizedComposeJson: JSON.stringify(compose) },
    run: async (review) => {
      if (review.namespace !== opts.run.namespace) {
        throw new ClosedCliError(
          "Native restart configuration changed; the current graph was not stopped."
        );
      }
      await verifyNativeSourceCompatibility({
        runtime: opts.runtime,
        projectRoot: opts.projectRoot,
        saved: opts.run,
        review,
        invoke: opts.invoke,
      });
    },
  });
}
