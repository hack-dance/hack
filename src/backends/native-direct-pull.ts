/** Refresh a Direct project's host cache without enrolling or starting it.
 * Only a fresh, explicitly unsupported selection can transfer to the pool. */
import { randomBytes } from "node:crypto";
import { lstat, realpath } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { CliUsageError } from "../cli/command.ts";
import { ClosedCliError, HackCliError } from "../lib/cli-result.ts";
import {
  type HeldDirectory,
  hasCode,
  holdDirectory,
  recheckDirectories,
} from "../lib/native-compose-private-state.ts";
import {
  pullRefused,
  refreshCacheImages,
  selectCacheImages,
} from "./native-direct-image-cache.ts";
import {
  type DirectContext,
  directProjectAvailable,
  prepareDirectHome,
  selectDirect,
} from "./native-direct-project.ts";
import { nativeImagePolicyArgs } from "./native-image-policy.ts";
import { prepareNativePullInput } from "./native-image-tags.ts";
import { prepareNativeProjectBranch } from "./native-project-branch.ts";
import {
  admitNativeProjectBuilds,
  nativeBuildBases,
  nativeBuildsEnabled,
  nativeRebuildRequested,
  refuseManagedSecretBuildArguments,
} from "./native-project-builds.ts";
import {
  mergeNativeShellEnvironment,
  nativeReviewedActiveServices,
} from "./native-project-input.ts";
import { withNativeProjectReview } from "./native-project-review.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
  type NativeProjectRunScope,
  nativeRunMappingPath,
  withVerifiedNativeRestartLock,
} from "./native-project-run.ts";
import { selectNativeEnvFile } from "./native-project-selection.ts";
import { resolveNativeHostSettings } from "./native-project-settings.ts";
import { sentinelStaticReviewComposeJson } from "./native-project-start-preflight.ts";
import {
  invokeNativeRuntime,
  NativeCacheImageRateLimitError,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";
import {
  applyNativeRuntimeMetadata,
  type NativeRuntimeMetadataSelection,
  verifyNativeRuntimeMetadataRoutes,
} from "./native-runtime-metadata.ts";
import { inspectNativeSetup } from "./native-runtime-setup.ts";
import { nativeRuntimeFirstRun } from "./native-runtime-setup-state.ts";

type Selection = {
  readonly profiles: readonly string[];
  readonly branch: string | null;
  readonly metadata: NativeRuntimeMetadataSelection;
};

type Options = {
  readonly runtime: NativeRuntimeSelection;
  readonly project: Parameters<typeof prepareNativePullInput>[0]["project"];
  readonly select: () => Promise<Selection>;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly available?: typeof directProjectAvailable;
};

/** Only the configured parents may be aliases. Resolve the nearest existing
 * parent for a new home without creating it or following a dangling link. */
async function homePath(home: string) {
  const existing = await lstat(home).catch(missing);
  if (existing) {
    if (!existing.isDirectory()) {
      throw pullRefused();
    }
    return await realpath(home);
  }
  let parent = dirname(home);
  let suffix = basename(home);
  while (!(await lstat(parent).catch(missing))) {
    suffix = join(basename(parent), suffix);
    parent = dirname(parent);
  }
  return join(await realpath(parent), suffix);
}

function missing(error: unknown) {
  if (!hasCode(error, "ENOENT")) {
    throw error;
  }
}

async function canonicalPaths(opts: Options) {
  const { projectRoot, projectDir, composeFile } = opts.project;
  if (
    dirname(projectDir) !== projectRoot ||
    dirname(composeFile) !== projectDir ||
    ![".hack", ".dev"].includes(basename(projectDir)) ||
    !(await lstat(projectRoot)).isDirectory() ||
    !(await lstat(projectDir)).isDirectory()
  ) {
    throw pullRefused();
  }
  const root = await realpath(projectRoot);
  const dir = await realpath(projectDir);
  if (dir !== join(root, basename(projectDir))) {
    throw pullRefused();
  }
  return {
    projectRoot: root,
    projectDir: dir,
    nativeHome: await homePath(opts.runtime.home),
  };
}

/** Pass only canonical paths to the runtime. Keep checking the user's
 * selection as well as the held directories if an alias is retargeted. */
async function resolvePaths(configured: Options) {
  const paths = await canonicalPaths(configured);
  const checkPaths = async () => {
    if (!isDeepStrictEqual(await canonicalPaths(configured), paths)) {
      throw pullRefused();
    }
  };
  const project = {
    ...configured.project,
    callerProjectRoot: configured.project.projectRoot,
    projectRoot: paths.projectRoot,
    projectDir: paths.projectDir,
    composeFile: join(
      paths.projectDir,
      basename(configured.project.composeFile)
    ),
  };
  const runtime = { ...configured.runtime, home: paths.nativeHome };
  return { opts: { ...configured, project, runtime }, paths, checkPaths };
}

async function observe(path: string) {
  try {
    const { dev, ino, ctimeNs } = await lstat(path, { bigint: true });
    return { dev, ino, ctimeNs };
  } catch (error) {
    if (!hasCode(error, "ENOENT")) {
      throw error;
    }
    return null;
  }
}

/** The writer lock covers the fresh eligibility check only. Keep the same
 * private directories and mapping, including absence, across registry I/O. */
async function holdSelection(
  scope: NativeProjectRunScope,
  retained: NativeProjectRun | null,
  held: HeldDirectory[],
  checkPaths: () => Promise<void>
) {
  const file = await nativeRunMappingPath(scope, false);
  const root = dirname(file);
  const marker = join(root, ".gitignore");
  const lock = `${file.slice(0, -5)}.lock`;
  held.push(await holdDirectory(scope.projectRoot, false));
  held.push(await holdDirectory(scope.projectDir, false));
  held.push(await holdDirectory(scope.nativeHome, true));
  held.push(await holdDirectory(dirname(root), false));
  held.push(await holdDirectory(root, true));
  const mapping = await observe(file);
  const ignore = await observe(marker);
  if (!ignore || Boolean(mapping) !== Boolean(retained)) {
    throw pullRefused();
  }
  const verify = async () => {
    await checkPaths();
    await recheckDirectories(held);
    if (
      (await observe(lock)) ||
      !isDeepStrictEqual(await loadNativeProjectRun(scope), retained) ||
      !isDeepStrictEqual(await observe(file), mapping) ||
      !isDeepStrictEqual(await observe(marker), ignore)
    ) {
      throw pullRefused();
    }
  };
  await verify();
  return verify;
}

async function source(
  opts: Options,
  selection: Selection,
  scope: NativeProjectRunScope
) {
  const { project } = opts;
  const { profiles, metadata } = selection;
  const host = await resolveNativeHostSettings({
    env: process.env,
    projectName: metadata.projectName,
    projectRoot: project.projectRoot,
  });
  const { input, specs, adaptation } = await prepareNativePullInput({
    project,
    profiles,
  });
  const dependency = selectNativeEnvFile({
    selection: {
      file: host.dependencyFile,
      fileByEnv: host.dependencyFileByEnv,
    },
    envName: input.effectiveEnvName,
  });
  if (
    adaptation ||
    dependency ||
    host.aws ||
    host.gcloud ||
    host.allowedHosts.length ||
    Object.keys(input.managedFiles ?? {}).length ||
    specs.some(
      ([, spec]) =>
        (spec.platform !== undefined && spec.platform !== "linux/arm64") ||
        (typeof spec.image === "string" && spec.image.startsWith("sha256:"))
    )
  ) {
    return;
  }
  const builds = admitNativeProjectBuilds({
    services: Object.fromEntries(specs),
    projectRoot: project.projectRoot,
    composeFile: project.composeFile,
    // Pull inspects bases even when building is disabled. In that case only
    // the pool supports a fresh build selection, as in the Rust CLI.
    enabled: true,
  });
  refuseManagedSecretBuildArguments({
    builds,
    managedSecretValues: input.managedSecretValues ?? [],
  });
  if (
    (builds.size && !nativeBuildsEnabled()) ||
    [...builds.values()].some((build) => Object.keys(build.args).length)
  ) {
    return;
  }
  const branchInput = await prepareNativeProjectBranch({
    scope,
    composeFile: project.composeFile,
    input: mergeNativeShellEnvironment(input),
  });
  const reviewed = applyNativeRuntimeMetadata({
    input: builds.size
      ? {
          ...branchInput,
          normalizedComposeJson: sentinelStaticReviewComposeJson({
            normalizedComposeJson: branchInput.normalizedComposeJson,
            buildServices: new Set(builds.keys()),
          }),
        }
      : branchInput,
    selection: metadata,
    branch: scope.branch,
    httpsPort: host.https?.httpsPort ?? null,
  });
  const images = specs.flatMap(([, spec]) =>
    typeof spec.image === "string" ? [spec.image] : []
  );
  if (!(images.length || builds.size)) {
    return;
  }
  const policy = nativeRebuildRequested()
    ? ("rebuild" as const)
    : ("missing" as const);
  return {
    selection,
    builds,
    images,
    reviewed,
    policy,
    services: new Set(specs.map(([name]) => name)),
    https: Boolean(host.https),
    flags: [...nativeImagePolicyArgs(), "--image-tag-mode", "refresh"],
  };
}

type Source = NonNullable<Awaited<ReturnType<typeof source>>>;

async function eligible(
  ctx: DirectContext,
  selected: Source,
  composeFile: string,
  retained?: NativeProjectRun
) {
  const { scope, runtime, invoke } = ctx;
  const { profiles } = selected.selection;
  const { builds, policy, reviewed } = selected;
  return await withNativeProjectReview({
    runtime,
    invoke,
    composeFile,
    profiles,
    input: reviewed.input,
    projectRoot: scope.projectRoot,
    branch: scope.branch,
    run: async (review) => {
      verifyNativeRuntimeMetadataRoutes({
        routes: reviewed.routes,
        plan: review.report.plan,
      });
      if (
        !isDeepStrictEqual(
          nativeReviewedActiveServices(review.report.plan),
          selected.services
        )
      ) {
        throw pullRefused();
      }
      // A retained project may select a different overlay and profiles
      // for this pull. Its checkout namespace must still be the same.
      if (retained) {
        if (review.namespace !== retained.namespace) {
          throw pullRefused();
        }
        return true;
      }
      return await selectDirect(ctx, {
        run: {
          run: randomBytes(16).toString("hex"),
          owner: randomBytes(16).toString("hex"),
          namespace: review.namespace,
          planId: review.planId,
          profiles,
          direct: { phase: "reserving", boot: null },
        },
        input: {
          review,
          composeFile,
          input: reviewed.input,
          builds: builds.size
            ? Object.fromEntries(
                [...builds].map(([name, spec]) => [name, { ...spec, policy }])
              )
            : undefined,
          // The check only compiles the plan. It cannot mount a share.
          sharedSource: true,
          https: selected.https,
          imageTagMode: "refresh",
        },
      });
    },
  });
}

async function refresh(
  opts: Options,
  scope: NativeProjectRunScope,
  selected: Source,
  verify: () => Promise<void>
) {
  const client = {
    projectRoot: scope.projectRoot,
    runtime: opts.runtime,
    invoke: opts.invoke ?? invokeNativeRuntime,
  };
  const references = async () =>
    selectCacheImages({
      ...client,
      references: [
        ...selected.images,
        ...(await nativeBuildBases({ ...client, builds: selected.builds })),
      ],
    });
  const images = await references();
  return await refreshCacheImages({
    ...client,
    images,
    flags: selected.flags,
    current: async () => {
      await verify();
      const fresh = await source(opts, await opts.select(), scope);
      if (
        !isDeepStrictEqual(fresh, selected) ||
        (selected.builds.size && !isDeepStrictEqual(await references(), images))
      ) {
        throw pullRefused();
      }
      await verify();
    },
  });
}

async function readSelection(scope: NativeProjectRunScope) {
  return (await nativeRuntimeFirstRun({ ...scope, home: scope.nativeHome }))
    ? null
    : await loadNativeProjectRun(scope);
}

async function preflight(
  opts: Options,
  selection: Selection,
  scope: NativeProjectRunScope,
  retained: NativeProjectRun | null
) {
  try {
    const inspection = await inspectNativeSetup({
      runtime: opts.runtime,
      cwd: scope.projectRoot,
      invoke: opts.invoke,
    });
    if (
      inspection.direct_projects &&
      ["ready", "not_set_up", "partial_resumable"].includes(inspection.state)
    ) {
      return await source(opts, selection, scope);
    }
  } catch (error) {
    if (
      !retained &&
      (error instanceof HackCliError ||
        error instanceof ClosedCliError ||
        error instanceof CliUsageError)
    ) {
      throw error;
    }
    throw pullRefused();
  }
}

export async function tryDirectPull(configured: Options) {
  const available = await (configured.available ?? directProjectAvailable)(
    configured.runtime
  );
  if (
    !(
      available ||
      (await observe(
        join(configured.project.projectDir, ".internal", "native-runs")
      ))
    )
  ) {
    return;
  }
  const { opts, paths, checkPaths } = await resolvePaths(configured).catch(
    () => {
      throw pullRefused();
    }
  );
  const { project, runtime, invoke } = opts;
  const selection = await opts.select();
  const scope = { ...paths, branch: selection.branch };
  await checkPaths().catch(() => {
    throw pullRefused();
  });
  const retained = await readSelection(scope);
  if (retained && !retained.direct) {
    return;
  }
  if (!available) {
    if (retained) {
      throw pullRefused();
    }
    return;
  }
  const selected = await preflight(opts, selection, scope, retained);
  const held: HeldDirectory[] = [];
  try {
    await checkPaths();
    if (!selected) {
      if (
        retained ||
        !isDeepStrictEqual(await opts.select(), selection) ||
        (await readSelection(scope))
      ) {
        throw pullRefused();
      }
      await checkPaths();
      return;
    }
    const previous =
      retained && (await holdSelection(scope, retained, held, checkPaths));
    await prepareDirectHome({ ...scope, runtime, invoke });
    await checkPaths();
    const ctx = { runtime, scope, invoke };
    if (retained && previous) {
      await previous();
      await eligible(ctx, selected, project.composeFile, retained);
      await previous();
      return await refresh(opts, scope, selected, previous);
    }
    const verify = await withVerifiedNativeRestartLock(
      scope,
      async (_, checkLock) => {
        const current = await holdSelection(scope, null, held, checkPaths);
        await checkLock();
        const accepted = await eligible(ctx, selected, project.composeFile);
        if (!isDeepStrictEqual(await opts.select(), selection)) {
          throw pullRefused();
        }
        await checkLock();
        await current();
        return accepted ? current : undefined;
      }
    );
    if (verify) {
      return await refresh(opts, scope, selected, verify);
    }
  } catch (error) {
    // Do not emit an untrusted cache reply or pass a failed refresh to the pool.
    if (error instanceof NativeCacheImageRateLimitError) {
      throw error;
    }
    throw pullRefused();
  } finally {
    await Promise.all(held.map((dir) => dir.file.close()));
  }
}
