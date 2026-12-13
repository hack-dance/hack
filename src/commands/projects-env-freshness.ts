import { realpath } from "node:fs/promises";
import { basename, dirname, isAbsolute, resolve } from "node:path";
import { HACK_PROJECT_DIR_PRIMARY } from "../constants.ts";
import { COMPOSE_PROJECT_NAME_TIMEOUT_MS } from "../lib/compose-project-name.ts";
import {
  type InstanceEnvFreshness,
  inspectComposeInstanceEnvFreshness,
  serializeStatusEnvFreshness,
} from "../lib/env-freshness.ts";
import { getString, isRecord } from "../lib/guards.ts";
import { findProjectContext } from "../lib/project.ts";
import {
  currentWorktreeBaseServices,
  type ProjectView,
} from "../lib/project-views.ts";
import type { RuntimeProject } from "../lib/runtime-projects.ts";
import { resolveVerifiedPrimaryWorktreeRoot } from "../lib/worktree-local-config.ts";

type WorktreeEnv = {
  readonly root: string;
  readonly freshness: InstanceEnvFreshness;
};

export type ProjectStatusEnvFreshness = {
  readonly base: InstanceEnvFreshness | null;
  // Preserve the original positions. Neither slugs nor checkout roots are unique.
  readonly branches: ReadonlyMap<number, InstanceEnvFreshness>;
  readonly worktrees: ReadonlyMap<number, WorktreeEnv>;
};

type Runtime = {
  readonly project: string;
  readonly workingDir: string | null;
  readonly running: readonly string[];
};

type StatusInstance = {
  readonly runtime: Runtime | null;
  readonly composeProject?: string | null;
  readonly branch: string | null;
  readonly branchIndex?: number;
  readonly copy?: {
    readonly index: number;
    readonly root: string;
    readonly projectDir: string;
  };
  readonly allServiceNames?: readonly string[];
};
type Project = {
  readonly name: string;
  readonly root: string;
  readonly projectDir: string;
  readonly base: StatusInstance;
  readonly branches: readonly StatusInstance[];
  readonly worktrees: readonly StatusInstance[];
  readonly cachedComposeDeadline?: number;
};

const STATUS_ENV_FRESHNESS_CONCURRENCY = 4;

async function canonicalizePath(targetPath: string): Promise<string> {
  const resolved = resolve(targetPath);
  return await realpath(resolved).catch(() => resolved);
}

async function resolveCurrentCheckoutRoot(cwd: string): Promise<string | null> {
  const ctx = await findProjectContext(cwd).catch(() => null);
  return ctx ? await canonicalizePath(ctx.projectRoot) : null;
}

async function resolveStatusApplyCommandPath(opts: {
  readonly cwdProjectRoot: string | null;
  readonly checkoutRoot: string;
}): Promise<string | null> {
  const canonicalCheckout = await canonicalizePath(opts.checkoutRoot);
  if (
    opts.cwdProjectRoot !== null &&
    opts.cwdProjectRoot === canonicalCheckout
  ) {
    return null;
  }
  return opts.checkoutRoot;
}

async function mapWithConcurrency<T, R>(opts: {
  readonly items: readonly T[];
  readonly limit: number;
  readonly worker: (item: T) => Promise<R>;
}): Promise<R[]> {
  if (opts.items.length === 0) {
    return [];
  }
  const results = new Array<R>(opts.items.length);
  let nextIndex = 0;
  const workerCount = Math.min(Math.max(1, opts.limit), opts.items.length);
  await Promise.all(
    Array.from({ length: workerCount }, async () => {
      while (nextIndex < opts.items.length) {
        const index = nextIndex;
        nextIndex += 1;
        const item = opts.items[index];
        if (item !== undefined) {
          results[index] = await opts.worker(item);
        }
      }
    })
  );
  return results;
}

function resolveRuntimeCheckoutPaths(opts: {
  readonly workingDir: string | null | undefined;
  readonly fallbackRepoRoot: string;
  readonly fallbackProjectDir: string;
}): { readonly projectRoot: string; readonly projectDir: string } {
  const workingDir = opts.workingDir?.trim();
  if (!workingDir) {
    return {
      projectRoot: opts.fallbackRepoRoot,
      projectDir: opts.fallbackProjectDir,
    };
  }
  const resolved = resolve(workingDir);
  if (basename(resolved) === HACK_PROJECT_DIR_PRIMARY) {
    return {
      projectRoot: dirname(resolved),
      projectDir: resolved,
    };
  }
  return {
    projectRoot: opts.fallbackRepoRoot,
    projectDir: opts.fallbackProjectDir,
  };
}

function viewRuntime(
  runtime: RuntimeProject | null | undefined
): Runtime | null {
  if (!runtime) {
    return null;
  }
  const running: string[] = [];
  for (const [service, info] of runtime.services) {
    if (info.containers.some((container) => container.state === "running")) {
      running.push(service);
    }
  }
  return {
    project: runtime.project,
    workingDir: runtime.workingDir ?? null,
    running,
  };
}

function cachedRuntime(runtime: unknown): Runtime | null {
  if (!(isRecord(runtime) && Array.isArray(runtime.services))) {
    return null;
  }
  const running: string[] = [];
  for (const service of runtime.services) {
    if (
      !isRecord(service) ||
      typeof service.service !== "string" ||
      !Array.isArray(service.containers)
    ) {
      continue;
    }
    if (
      service.containers.some(
        (container: unknown) =>
          isRecord(container) && container.state === "running"
      )
    ) {
      running.push(service.service);
    }
  }
  return {
    project: getString(runtime, "project") ?? "",
    workingDir: getString(runtime, "working_dir") ?? null,
    running,
  };
}

function cachedBranch(row: unknown, index: number): StatusInstance[] {
  if (!isRecord(row) || typeof row.branch !== "string") {
    return [];
  }
  return [
    {
      branch: row.branch,
      branchIndex: index,
      composeProject: getString(row, "compose_project"),
      runtime: cachedRuntime(row.runtime),
    },
  ];
}

function cachedWorktree(row: unknown, index: number): StatusInstance[] {
  if (
    !isRecord(row) ||
    row.branch !== null ||
    !isRecord(row.checkout) ||
    row.checkout.kind !== "worktree"
  ) {
    return [];
  }
  const root = getString(row.checkout, "root");
  const projectDir = getString(row.checkout, "project_dir");
  if (!(root && projectDir)) {
    return [];
  }
  return [
    {
      branch: null,
      composeProject: getString(row, "compose_project"),
      copy: { index, root, projectDir },
      runtime: cachedRuntime(row.runtime),
    },
  ];
}

/** A linked checkout with auto_branch disabled owns a base instance. Its Git
 * branch is a display label, never the branch argument of the refresh command.
 * A daemon snapshot may predate a moved worktree or a changed Compose owner. */
async function ownedWorktree(opts: {
  project: Project;
  instance: StatusInstance;
  runtime: Runtime;
}) {
  const { project, instance, runtime } = opts;
  const { copy } = instance;
  if (
    !(copy && runtime.project) ||
    runtime.project !== instance.composeProject ||
    !runtime.workingDir
  ) {
    return null;
  }
  const { root, projectDir } = copy;
  if (
    !(
      isAbsolute(root) &&
      isAbsolute(projectDir) &&
      isAbsolute(runtime.workingDir)
    )
  ) {
    return null;
  }
  const [dir, working, expected] = await Promise.all([
    realpath(projectDir),
    realpath(runtime.workingDir),
    realpath(resolve(root, basename(project.projectDir))),
  ]);
  if (dir !== working || dir !== expected) {
    return null;
  }
  if (project.cachedComposeDeadline !== undefined) {
    const primary = await resolveVerifiedPrimaryWorktreeRoot({
      projectRoot: root,
    });
    if (primary !== (await realpath(project.root))) {
      return null;
    }
    const allServiceNames = await currentWorktreeBaseServices({
      projectRoot: root,
      projectDir: dir,
      composeProject: runtime.project,
      deadline: project.cachedComposeDeadline,
    });
    return allServiceNames
      ? { projectRoot: root, projectDir, allServiceNames }
      : null;
  }
  return { projectRoot: root, projectDir };
}

async function inspectInstance(opts: {
  project: Project;
  instance: StatusInstance;
  cwdProjectRoot: string | null;
}) {
  const { project, instance, cwdProjectRoot } = opts;
  const { runtime, branch } = instance;
  if (!runtime?.running.length) {
    return null;
  }
  const checkout = instance.copy
    ? await ownedWorktree({ project, instance, runtime })
    : resolveRuntimeCheckoutPaths({
        workingDir: runtime.workingDir,
        fallbackRepoRoot: project.root,
        fallbackProjectDir: project.projectDir,
      });
  if (!checkout) {
    return null;
  }
  const base =
    project.base.runtime?.project ||
    project.base.composeProject ||
    project.name;
  const composeProject =
    runtime.project ||
    instance.composeProject ||
    (branch && instance !== project.base ? `${base}--${branch}` : base);
  return await inspectComposeInstanceEnvFreshness({
    allServiceNames: instance.allServiceNames,
    ...checkout,
    composeProject,
    projectName: project.name,
    branch,
    commandPath: await resolveStatusApplyCommandPath({
      cwdProjectRoot,
      checkoutRoot: checkout.projectRoot,
    }),
    runningServices: runtime.running,
  });
}

async function inspectProject(
  project: Project,
  cwdProjectRoot: string | null
): Promise<ProjectStatusEnvFreshness> {
  const instances = [project.base, ...project.branches, ...project.worktrees];
  const results = await mapWithConcurrency({
    items: instances,
    limit: STATUS_ENV_FRESHNESS_CONCURRENCY,
    worker: async (instance) => ({
      instance,
      freshness: await inspectInstance({
        project,
        instance,
        cwdProjectRoot,
      }).catch(() => null),
    }),
  });
  const branches = new Map<number, InstanceEnvFreshness>();
  const worktrees = new Map<number, WorktreeEnv>();
  let base: InstanceEnvFreshness | null = null;
  for (const { instance, freshness } of results) {
    if (!freshness) {
      continue;
    }
    if (instance === project.base) {
      base = freshness;
    } else if (instance.copy) {
      worktrees.set(instance.copy.index, {
        root: instance.copy.root,
        freshness,
      });
    } else if (instance.branchIndex !== undefined) {
      branches.set(instance.branchIndex, freshness);
    }
  }
  return { base, branches, worktrees };
}

export async function buildStatusEnvFreshness(opts: {
  readonly branch: string | null;
  readonly views: readonly ProjectView[];
  readonly cwd: string;
}): Promise<Map<ProjectView, ProjectStatusEnvFreshness>> {
  const out = new Map<ProjectView, ProjectStatusEnvFreshness>();
  const cwdProjectRoot = await resolveCurrentCheckoutRoot(opts.cwd);
  await mapWithConcurrency({
    items: opts.views,
    limit: STATUS_ENV_FRESHNESS_CONCURRENCY,
    worker: async (view) => {
      if (
        view.kind !== "registered" ||
        !view.repoRoot ||
        !view.projectDir ||
        view.inputDiagnostic ||
        view.projectFormat === "native"
      ) {
        return;
      }
      const allServiceNames = view.definedServices ?? undefined;
      const project: Project = {
        name: view.name,
        root: view.repoRoot,
        projectDir: view.projectDir,
        base: {
          runtime: viewRuntime(view.runtime),
          composeProject: view.composeProject,
          branch: opts.branch,
          allServiceNames,
        },
        branches: view.branchRuntime.map((entry, branchIndex) => ({
          branchIndex,
          branch: entry.branch,
          composeProject: entry.composeProject,
          runtime: viewRuntime(entry.runtime),
          allServiceNames,
        })),
        worktrees: (view.branchCopies ?? []).flatMap((entry, index) =>
          entry.branch === null &&
          entry.checkout.kind === "worktree" &&
          entry.runtime
            ? [
                {
                  branch: null,
                  composeProject: entry.composeProject,
                  runtime: viewRuntime(entry.runtime),
                  copy: {
                    index,
                    root: entry.checkout.root,
                    projectDir: entry.checkout.projectDir,
                  },
                  allServiceNames: entry.definedServices,
                },
              ]
            : []
        ),
      };
      out.set(view, await inspectProject(project, cwdProjectRoot));
    },
  });
  return out;
}

function withEnv(row: unknown, freshness: InstanceEnvFreshness | undefined) {
  return freshness && isRecord(row)
    ? { ...row, env_freshness: serializeStatusEnvFreshness(freshness) }
    : row;
}

/** Only status decorates its response. Never mutate the daemon's project rows. */
export function statusEnvFields(
  row: Record<string, unknown>,
  env?: ProjectStatusEnvFreshness
) {
  if (!env) {
    return {};
  }
  const fields: Record<string, unknown> = {};
  if (env.base) {
    fields.env_freshness = serializeStatusEnvFreshness(env.base);
  }
  if (env.branches.size && Array.isArray(row.branch_runtime)) {
    fields.branch_runtime = row.branch_runtime.map(
      (entry: unknown, index: number) => withEnv(entry, env.branches.get(index))
    );
  }
  if (env.worktrees.size && Array.isArray(row.branch_copies)) {
    fields.branch_copies = row.branch_copies.map(
      (entry: unknown, index: number) =>
        withEnv(entry, env.worktrees.get(index)?.freshness)
    );
  }
  return fields;
}

export async function overlayStatusEnvFreshness(opts: {
  readonly rows: readonly unknown[];
  readonly cwd: string;
}): Promise<readonly unknown[]> {
  const cwdProjectRoot = await resolveCurrentCheckoutRoot(opts.cwd);
  const cachedComposeDeadline = Date.now() + COMPOSE_PROJECT_NAME_TIMEOUT_MS;
  return await mapWithConcurrency({
    items: opts.rows,
    limit: STATUS_ENV_FRESHNESS_CONCURRENCY,
    worker: async (row) => {
      if (
        !isRecord(row) ||
        row.kind !== "registered" ||
        typeof row.name !== "string" ||
        typeof row.repo_root !== "string" ||
        typeof row.project_dir !== "string" ||
        row.input_diagnostic ||
        row.engine === "native"
      ) {
        return row;
      }
      const project: Project = {
        cachedComposeDeadline,
        name: row.name,
        root: row.repo_root,
        projectDir: row.project_dir,
        base: {
          branch: null,
          composeProject: getString(row, "compose_project"),
          runtime: cachedRuntime(row.runtime),
        },
        branches: Array.isArray(row.branch_runtime)
          ? row.branch_runtime.flatMap(cachedBranch)
          : [],
        worktrees: Array.isArray(row.branch_copies)
          ? row.branch_copies.flatMap(cachedWorktree)
          : [],
      };
      return {
        ...row,
        ...statusEnvFields(row, await inspectProject(project, cwdProjectRoot)),
      };
    },
  });
}
