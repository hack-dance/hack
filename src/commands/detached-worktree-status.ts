import { realpath } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { nativeImageTagStatuses } from "../backends/native-image-tags.ts";
import {
  type NativeProjectPsResult,
  nativeProjectPs,
} from "../backends/native-project-observe.ts";
import type { NativeRuntimeSelection } from "../backends/native-runtime-client.ts";
import { composeRuntimeBackend } from "../backends/runtime-backend.ts";
import {
  listNativeCopyInstances,
  listRegistrationCheckouts,
} from "../lib/branch-instance-identity.ts";
import { readBranchUsage } from "../lib/branch-usage.ts";
import { readBranchesFile } from "../lib/branches.ts";
import { emitCliResult, okResult } from "../lib/cli-result.ts";
import {
  effectiveComposeProfiles,
  readComposeInterpolationEnv,
  readComposeOneShotGraph,
  waitingDependents,
} from "../lib/compose-oneshot-progress.ts";
import { resolveDesktopComposeProjectName } from "../lib/compose-project-name.ts";
import {
  composePsTextFallbackAllowed,
  readComposePs,
} from "../lib/compose-ps-result.ts";
import { annotateEmulatedPsItems } from "../lib/container-architecture.ts";
import { isRecord } from "../lib/guards.ts";
import type { ProjectConfig, ProjectContext } from "../lib/project.ts";
import { observedRemoteChoices } from "../lib/project-remote-compose.ts";
import {
  type ProjectRemoteStatus,
  projectRemoteStatuses,
} from "../lib/project-remote-status.ts";
import {
  type RegisteredProject,
  readProjectsRegistry,
} from "../lib/projects-registry.ts";
import { readRuntimeProjects } from "../lib/runtime-projects.ts";
import { createTextOutput } from "../ui/text-output.ts";
import { displayComposePs } from "./compose-ps-display.ts";
import { displayNativePs } from "./native-ps-display.ts";

export type DetachedWorktreeComposeInstance = {
  readonly branch: string | null;
  readonly composeProject: string;
  readonly currentCheckout: boolean;
  readonly workingDir: string | null;
  readonly items: readonly Record<string, unknown>[];
  readonly waiting: Readonly<Record<string, readonly string[]>>;
  readonly remotes?: readonly ProjectRemoteStatus[];
};

export type DetachedWorktreeNativeInstance = {
  readonly branch: string | null;
  readonly currentCheckout: boolean;
  readonly checkoutRoot: string | null;
  readonly observation: NativeProjectPsResult | null;
  readonly observationStatus: "observed" | "checkout_unknown";
};

async function canonicalPath(path: string): Promise<string> {
  return await realpath(path).catch(() => resolve(path));
}

/**
 * Extract `com.docker.compose.project.working_dir` from Compose `ps --format json`
 * entries when Docker's runtime inventory does not include the project.
 */
export function extractComposeWorkingDirFromEntries(
  entries: readonly Record<string, unknown>[]
): string | null {
  for (const entry of entries) {
    const labels = entry.Labels;
    if (typeof labels === "string") {
      for (const pair of labels.split(",")) {
        const idx = pair.indexOf("=");
        if (idx <= 0) {
          continue;
        }
        const key = pair.slice(0, idx).trim();
        if (key === "com.docker.compose.project.working_dir") {
          const value = pair.slice(idx + 1).trim();
          if (value.length > 0) {
            return value;
          }
        }
      }
    } else if (isRecord(labels)) {
      const value = labels["com.docker.compose.project.working_dir"];
      if (typeof value === "string" && value.trim().length > 0) {
        return value.trim();
      }
    }
  }
  return null;
}

function findMatchingRegistration(opts: {
  readonly projects: readonly RegisteredProject[];
  readonly canonicalRoot: string;
  readonly canonicalProjectDir: string;
}): RegisteredProject | undefined {
  return opts.projects.find(
    (entry) =>
      resolve(entry.projectDir) === opts.canonicalProjectDir ||
      resolve(entry.repoRoot) === opts.canonicalRoot ||
      entry.worktrees?.some(
        (worktree) => resolve(worktree.path) === opts.canonicalRoot
      )
  );
}

/**
 * Discover all known branch slugs for a Compose project in a detached linked
 * worktree, returning `[null, ...sortedBranchSlugs]` (base first).
 */
async function discoverComposeInstances(opts: {
  readonly project: ProjectContext;
  readonly baseProjectName: string;
  readonly effectiveBaseProjectName: string;
  readonly canonicalRoot: string;
  readonly canonicalProjectDir: string;
}): Promise<{
  readonly branches: readonly (string | null)[];
  readonly workingDirs: ReadonlyMap<string | null, string | null>;
}> {
  const branchSet = new Set<string>();
  const workingDirs = new Map<string | null, string | null>();
  const prefix = `${opts.baseProjectName}--`;

  const runtimeResult = await readRuntimeProjects({
    includeGlobal: false,
  }).catch(() => null);
  if (runtimeResult?.ok) {
    for (const entry of runtimeResult.runtime) {
      if (entry.project === opts.effectiveBaseProjectName) {
        workingDirs.set(
          null,
          entry.workingDir ? await canonicalPath(entry.workingDir) : null
        );
      } else if (
        entry.project.startsWith(prefix) &&
        entry.project.length > prefix.length
      ) {
        const slug = entry.project.slice(prefix.length);
        branchSet.add(slug);
        workingDirs.set(
          slug,
          entry.workingDir ? await canonicalPath(entry.workingDir) : null
        );
      }
    }
  }

  const localBranches = await readBranchesFile({
    projectDir: opts.project.projectDir,
  }).catch(() => null);
  for (const entry of localBranches?.file.branches ?? []) {
    if (entry.slug) {
      branchSet.add(entry.slug);
    }
  }

  const localUsage = await readBranchUsage({
    projectDir: opts.project.projectDir,
  }).catch(() => null);
  for (const slug of localUsage?.keys() ?? []) {
    if (slug) {
      branchSet.add(slug);
    }
  }

  const registry = await readProjectsRegistry().catch(() => null);
  const registration = registry
    ? findMatchingRegistration({
        projects: registry.projects,
        canonicalRoot: opts.canonicalRoot,
        canonicalProjectDir: opts.canonicalProjectDir,
      })
    : undefined;
  if (registration) {
    const seenProjectDirs = new Set<string>([opts.canonicalProjectDir]);
    for (const checkout of listRegistrationCheckouts(registration)) {
      const checkoutProjectDir = await canonicalPath(checkout.projectDir);
      if (seenProjectDirs.has(checkoutProjectDir)) {
        continue;
      }
      seenProjectDirs.add(checkoutProjectDir);
      const checkoutBranches = await readBranchesFile({
        projectDir: checkoutProjectDir,
      }).catch(() => null);
      for (const entry of checkoutBranches?.file.branches ?? []) {
        if (entry.slug) {
          branchSet.add(entry.slug);
        }
      }
      const checkoutUsage = await readBranchUsage({
        projectDir: checkoutProjectDir,
      }).catch(() => null);
      for (const slug of checkoutUsage?.keys() ?? []) {
        if (slug) {
          branchSet.add(slug);
        }
      }
    }
  }

  const sortedBranches = [...branchSet].sort((a, b) => a.localeCompare(b));
  return {
    branches: [null, ...sortedBranches],
    workingDirs,
  };
}

/**
 * Read-only `hack ps` in a detached linked worktree on the Compose backend:
 * lists the base instance and every branch instance, marking which one(s)
 * this checkout maps to, instead of refusing with E_USAGE (HACK-3242).
 */
export async function runDetachedWorktreeComposePs(opts: {
  readonly project: ProjectContext;
  readonly cfg: ProjectConfig;
  readonly baseProjectName: string;
  readonly profiles: readonly string[];
  readonly wide: boolean;
  readonly json: boolean;
  readonly readAddresses: (
    branch: string | null
  ) => Promise<ReadonlyMap<string, readonly string[]>>;
}): Promise<number> {
  const canonicalRoot = await canonicalPath(opts.project.projectRoot);
  const canonicalProjectDir = await canonicalPath(opts.project.projectDir);
  // Resolve the effective base Compose project name separately so shell/.env
  // COMPOSE_PROJECT_NAME overrides are respected for the base instance while
  // branch instances retain the configured `<base>--<branch>` suffix base.
  const effectiveBaseProjectName =
    (await resolveDesktopComposeProjectName({
      project: opts.project,
      cfg: opts.cfg,
      forBranch: false,
    })) ?? opts.baseProjectName;
  const { branches, workingDirs } = await discoverComposeInstances({
    project: opts.project,
    baseProjectName: opts.baseProjectName,
    effectiveBaseProjectName,
    canonicalRoot,
    canonicalProjectDir,
  });

  const cwd = dirname(opts.project.composeFile);
  const psInterpolationEnv = await readComposeInterpolationEnv({
    composeFiles: [opts.project.composeFile],
    env: process.env,
  });
  const activeProfiles = effectiveComposeProfiles({
    cliProfiles: opts.profiles,
    env: psInterpolationEnv,
  });

  const instances: DetachedWorktreeComposeInstance[] = [];
  for (const branch of branches) {
    const composeProjectName = branch
      ? `${opts.baseProjectName}--${branch}`
      : effectiveBaseProjectName;
    const read = await readComposePs({
      run: () =>
        composeRuntimeBackend.psJson({
          composeFiles: [opts.project.composeFile],
          composeProject: composeProjectName,
          profiles: opts.profiles,
          cwd,
          all: true,
        }),
    });
    if (!read.ok) {
      if (!opts.json && read.error.code === "E_DOCKER_UNAVAILABLE") {
        process.stderr.write(
          "E_DOCKER_UNAVAILABLE: docker engine unavailable\n"
        );
        return 1;
      }
      if (!opts.json && read.error.code === "E_PERMISSION") {
        process.stderr.write(
          "E_PERMISSION: access denied while reading compose status\n"
        );
        return 1;
      }
      if (!opts.json && composePsTextFallbackAllowed(read.error)) {
        process.stderr.write(
          `${read.error.code}: docker compose did not return a formatted service list\n`
        );
        return 1;
      }
      throw read.error;
    }

    const entries = read.entries;
    const rawWorkingDir =
      workingDirs.get(branch) ?? extractComposeWorkingDirFromEntries(entries);
    const workingDir = rawWorkingDir
      ? await canonicalPath(rawWorkingDir)
      : null;
    const currentCheckout =
      workingDir !== null &&
      (workingDir === canonicalProjectDir || workingDir === canonicalRoot);

    const waiting =
      entries.length > 0
        ? waitingDependents({
            graph: await readComposeOneShotGraph([opts.project.composeFile], {
              activeProfiles,
              interpolationEnv: psInterpolationEnv,
              presentServices: new Set(
                entries.flatMap((entry) =>
                  typeof entry.Service === "string" ? [entry.Service] : []
                )
              ),
            }),
            entries,
          })
        : {};
    const remotes = projectRemoteStatuses(
      opts.cfg.prerequisites?.config?.selected,
      await observedRemoteChoices(
        opts.project,
        opts.cfg,
        composeProjectName,
        entries
      )
    );
    const items = opts.json
      ? await annotateEmulatedPsItems({ items: entries })
      : entries;

    instances.push({
      branch,
      composeProject: composeProjectName,
      currentCheckout,
      workingDir,
      items,
      waiting,
      ...(remotes.length > 0 ? { remotes } : {}),
    });
  }

  const mappedInstances = instances.filter((entry) => entry.currentCheckout);
  const singleMapped =
    mappedInstances.length === 1 ? (mappedInstances[0] ?? null) : null;
  const mappedBranch = singleMapped ? singleMapped.branch : null;
  const mappedToCheckout = mappedInstances.length > 0;

  if (opts.json) {
    // `instances` is the authoritative per-instance list. Top-level `branch`,
    // `composeProject`, `items`, and `waiting` reflect only the single instance
    // mapped to this checkout (or null/empty when zero or multiple map) so
    // containers from other instances are never attributed to the base project.
    const payload = {
      project: opts.baseProjectName,
      branch: singleMapped ? singleMapped.branch : null,
      composeProject: singleMapped ? singleMapped.composeProject : null,
      detachedWorktree: true,
      checkoutRoot: opts.project.projectRoot,
      mappedBranch,
      mappedToCheckout,
      instances,
      items: singleMapped ? singleMapped.items : [],
      waiting: singleMapped ? singleMapped.waiting : {},
    };
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
    return 0;
  }

  const out = createTextOutput();
  out.line(
    `Detached linked worktree — listing all instances for ${opts.baseProjectName} (pass --branch <name> to target one)`,
    "faint"
  );
  for (const instance of instances) {
    const label =
      instance.branch === null ? "base" : `branch ${instance.branch}`;
    const marker = instance.currentCheckout ? " [this checkout]" : "";
    out.line(`${label} (${instance.composeProject})${marker}`);
    if (instance.items.length === 0 && (instance.remotes?.length ?? 0) === 0) {
      out.line("  (no containers)", "faint");
      continue;
    }
    const addresses = await opts.readAddresses(instance.branch);
    displayComposePs({
      entries: instance.items,
      addresses,
      waiting: instance.waiting,
      remotes: instance.remotes ?? [],
      wide: opts.wide,
      hintWhenEmpty: false,
    });
  }
  return 0;
}

/**
 * Read-only `hack ps` / `hack status` in a detached linked worktree on the
 * native backend: lists the base instance and every known branch instance,
 * marking which one(s) this checkout maps to (HACK-3242).
 */
export async function runDetachedWorktreeNativeStatus(opts: {
  readonly project: ProjectContext;
  readonly native: NativeRuntimeSelection;
  readonly baseProjectName: string;
  readonly json: boolean;
  readonly wide?: boolean;
  readonly psFn?: typeof nativeProjectPs;
  readonly readRegistry?: typeof readProjectsRegistry;
  readonly readAddresses?: (
    branch: string | null
  ) => Promise<ReadonlyMap<string, readonly string[]>>;
  readonly statusMetadata?: Readonly<Record<string, unknown>>;
}): Promise<number> {
  const canonicalRoot = await canonicalPath(opts.project.projectRoot);
  const canonicalProjectDir = await canonicalPath(opts.project.projectDir);
  const readRegistry = opts.readRegistry ?? readProjectsRegistry;
  const registry = await readRegistry().catch(() => ({
    version: 1 as const,
    projects: [] as readonly RegisteredProject[],
  }));
  const registration = findMatchingRegistration({
    projects: registry.projects,
    canonicalRoot,
    canonicalProjectDir,
  });

  const currentCheckoutObj = {
    root: canonicalRoot,
    projectDir: canonicalProjectDir,
    kind: "worktree" as const,
  };
  const currentSaved = new Set(
    await listNativeCopyInstances({
      checkout: currentCheckoutObj,
      store: "runtime",
      includePending: true,
    }).catch(() => [])
  );

  type DiscoveredNativeTarget = {
    readonly branch: string | null;
    readonly projectRoot: string | null;
    readonly projectDir: string | null;
    readonly currentCheckout: boolean;
    readonly knownCheckout: boolean;
  };
  const nativeInstanceKey = (entry: {
    readonly projectDir: string | null;
    readonly branch: string | null;
  }): string => `${entry.projectDir ?? ""}\0${entry.branch ?? ""}`;

  // Key discovered native instances by (checkout, branch) so two checkouts
  // owning the same branch slug (including base `null`) remain distinct.
  const discoveredByKey = new Map<string, DiscoveredNativeTarget>();
  const seenBranches = new Set<string | null>();

  for (const branch of currentSaved) {
    const key = nativeInstanceKey({
      projectDir: canonicalProjectDir,
      branch,
    });
    discoveredByKey.set(key, {
      branch,
      projectRoot: opts.project.projectRoot,
      projectDir: opts.project.projectDir,
      currentCheckout: true,
      knownCheckout: true,
    });
    seenBranches.add(branch);
  }

  if (registration) {
    for (const checkout of listRegistrationCheckouts(registration)) {
      const root = await canonicalPath(checkout.root);
      const dir = await canonicalPath(checkout.projectDir);
      const isCurrent = root === canonicalRoot || dir === canonicalProjectDir;
      const saved = await listNativeCopyInstances({
        checkout: { ...checkout, root, projectDir: dir },
        store: "runtime",
        includePending: true,
      }).catch(() => []);
      for (const branch of saved) {
        const key = nativeInstanceKey({ projectDir: dir, branch });
        if (!discoveredByKey.has(key)) {
          discoveredByKey.set(key, {
            branch,
            projectRoot: root,
            projectDir: dir,
            currentCheckout: isCurrent,
            knownCheckout: true,
          });
        }
        seenBranches.add(branch);
      }
    }
  }

  const localBranches = await readBranchesFile({
    projectDir: opts.project.projectDir,
  }).catch(() => null);
  for (const entry of localBranches?.file.branches ?? []) {
    if (entry.slug && !seenBranches.has(entry.slug)) {
      const key = nativeInstanceKey({ projectDir: null, branch: entry.slug });
      discoveredByKey.set(key, {
        branch: entry.slug,
        projectRoot: null,
        projectDir: null,
        currentCheckout: false,
        knownCheckout: false,
      });
      seenBranches.add(entry.slug);
    }
  }

  if (!seenBranches.has(null)) {
    const primaryRoot = registration
      ? await canonicalPath(registration.repoRoot)
      : opts.project.projectRoot;
    const primaryDir = registration
      ? await canonicalPath(registration.projectDir)
      : opts.project.projectDir;
    discoveredByKey.set(
      nativeInstanceKey({ projectDir: primaryDir, branch: null }),
      {
        branch: null,
        projectRoot: primaryRoot,
        projectDir: primaryDir,
        currentCheckout: currentSaved.has(null),
        knownCheckout: true,
      }
    );
    seenBranches.add(null);
  }

  const orderedTargets = [...discoveredByKey.values()].sort((left, right) => {
    if (left.branch === null && right.branch !== null) {
      return -1;
    }
    if (left.branch !== null && right.branch === null) {
      return 1;
    }
    if (left.branch !== null && right.branch !== null) {
      const byBranch = left.branch.localeCompare(right.branch);
      if (byBranch !== 0) {
        return byBranch;
      }
    }
    if (left.currentCheckout !== right.currentCheckout) {
      return left.currentCheckout ? -1 : 1;
    }
    return (left.projectRoot ?? "").localeCompare(right.projectRoot ?? "");
  });

  const psFn = opts.psFn ?? nativeProjectPs;
  const instances: DetachedWorktreeNativeInstance[] = [];
  for (const target of orderedTargets) {
    if (!(target.knownCheckout && target.projectRoot && target.projectDir)) {
      instances.push({
        branch: target.branch,
        currentCheckout: false,
        checkoutRoot: null,
        observation: null,
        observationStatus: "checkout_unknown",
      });
      continue;
    }
    const observation = await psFn({
      runtime: opts.native,
      scope: {
        projectRoot: target.projectRoot,
        projectDir: target.projectDir,
        nativeHome: opts.native.home,
        branch: target.branch,
      },
      includeReadiness: true,
    });
    instances.push({
      branch: target.branch,
      currentCheckout: target.currentCheckout,
      checkoutRoot: target.projectRoot,
      observation,
      observationStatus: "observed",
    });
  }

  const imageTags =
    !opts.psFn && (opts.json || opts.wide)
      ? await nativeImageTagStatuses({
          runtime: opts.native,
          projectRoot: opts.project.projectRoot,
          composeFile: opts.project.composeFile,
        }).catch(() => [])
      : [];

  const mappedInstances = instances
    .filter((entry) => entry.currentCheckout)
    .map((entry) => entry.branch);
  const mappedBranch =
    mappedInstances.length === 1 ? (mappedInstances[0] ?? null) : null;
  const mappedToCheckout = mappedInstances.length > 0;

  if (opts.json) {
    emitCliResult({
      result: okResult({
        data: {
          backend: "native" as const,
          project: opts.baseProjectName,
          detachedWorktree: true,
          checkoutRoot: opts.project.projectRoot,
          mappedBranch,
          mappedToCheckout,
          instances,
          ...(imageTags.length > 0 ? { imageTags } : {}),
          ...(opts.statusMetadata ?? {}),
        },
      }),
    });
    return 0;
  }

  const out = createTextOutput();
  out.line(
    `Detached linked worktree — listing all native instances for ${opts.baseProjectName} (pass --branch <name> to target one)`,
    "faint"
  );
  for (const instance of instances) {
    const label =
      instance.branch === null ? "base" : `branch ${instance.branch}`;
    const marker = instance.currentCheckout ? " [this checkout]" : "";
    out.line(`${label}${marker}`);
    if (!instance.observation) {
      out.line(
        "  (owning checkout unknown — no native runtime record in registered checkouts)",
        "faint"
      );
      continue;
    }
    const addresses = opts.readAddresses
      ? await opts.readAddresses(instance.branch)
      : new Map<string, readonly string[]>();
    await displayNativePs(instance.observation, false, {
      addresses,
      wide: opts.wide,
    });
  }
  return 0;
}
