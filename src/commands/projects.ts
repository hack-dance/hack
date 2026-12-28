import { realpath } from "node:fs/promises";
import { basename, dirname, resolve } from "node:path";
import type { DirectPsObservation } from "../backends/native-direct-observe.ts";
import { nativeImageTagStatuses } from "../backends/native-image-tags.ts";
import {
  type nativeProjectPs,
  nativeServiceRoutes,
  observeNativeProjectPs,
} from "../backends/native-project-observe.ts";
import { resolveNativeStatusHttpsPort } from "../backends/native-project-settings.ts";
import {
  type NativeRuntimeSelection,
  resolveNativeRuntimeSelection,
} from "../backends/native-runtime-client.ts";
import {
  CliUsageError,
  type CommandHandlerFor,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { optJson, optProject } from "../cli/options.ts";
import {
  commandRegistration,
  commandRegistrations,
  type ProjectSelector,
  parseProjectSelectorOption,
  resolveRegisteredProjectOption,
} from "../cli/project-selector.ts";
import { selectedRegistration } from "../cli/selected-checkout.ts";
import { PROJECT_COMPOSE_FILENAME } from "../constants.ts";
import { requestDaemonJson } from "../daemon/client.ts";
import {
  type AutostartGlobalView,
  projectAutostartFromGlobal,
  readAutostartServiceReady,
  serializeAutostartGlobal,
} from "../lib/autostart-view.ts";
import { resolveEffectiveBranch } from "../lib/branches.ts";
import {
  readInternalExtraHostsIp,
  resolveGlobalCaddyIp,
} from "../lib/caddy-hosts.ts";
import { emitCliResult, okResult } from "../lib/cli-result.ts";
import { resolveComposeProjectName } from "../lib/compose-project-name.ts";
import { readComposeProvider } from "../lib/compose-provider.ts";
import { readGlobalConfig } from "../lib/config.ts";
import {
  formatStaleEnvSummary,
  inspectNativeInstanceEnvFreshness,
  serializePsEnvFreshness,
} from "../lib/env-freshness.ts";
import { isRecord } from "../lib/guards.ts";
import { confirmSafe } from "../lib/interactivity.ts";
import { noteBrowserTargetsForLocalNetworkHint } from "../lib/local-network-hint.ts";
import { MACHINE_SCHEMAS, machineSuccess } from "../lib/machine-output.ts";
import { tryNativeComposeCommand } from "../lib/native-compose-command.ts";
import {
  createOperationTimings,
  type OperationTimings,
} from "../lib/operation-timings.ts";
import {
  findProjectContext,
  findProjectContextAtRoot,
  readProjectConfig,
  readProjectConfigInDirectory,
  readProjectDevHost,
  resolveProjectRouteBaseHosts,
  resolveWorktreeAutoBranch,
} from "../lib/project.ts";
import {
  inspectProjectInputsAtRoot,
  ProjectInputSelectionError,
} from "../lib/project-input-selection.ts";
import { type ProjectMeta, resolveProjectMeta } from "../lib/project-meta.ts";
import {
  AmbiguousProjectNameError,
  normalizeProjectName,
} from "../lib/project-name.ts";
import {
  inspectObservedDirectRoutes,
  observeNativeProject,
} from "../lib/project-native-observation.ts";
import { assertPruneRuntimeOwnership } from "../lib/project-prune-ownership.ts";
import {
  findOrphanRuntimeProjects,
  type OrphanedRuntimeProject,
} from "../lib/project-runtime-hygiene.ts";
import { readNativeProjectSettings } from "../lib/project-settings.ts";
import type { ProjectView } from "../lib/project-views.ts";
import {
  buildProjectViews,
  registeredProjectDirPresent,
  savedDirectSelection,
  serializeProjectAutostart,
  serializeProjectSummary,
  serializeProjectView,
} from "../lib/project-views.ts";
import {
  findDeadProjectRegistrations,
  findMissingWorktreeRecords,
  getDefaultAutostartGlobal,
  type MissingWorktreeRecord,
  pruneMissingTempRootProjects,
  type RegisteredProject,
  readProjectsRegistry,
  removeProjectsById,
  removeWorktreeRecords,
  selectRegisteredProjectByName,
  touchProjectRegistration,
} from "../lib/projects-registry.ts";
import {
  createRouteDnsLookupPool,
  extractComposeServiceRouteUpstreams,
  extractLoopbackPublicationsFromDockerPorts,
  formatRouteDnsState,
  formatRouteStatusLines,
  type HostAddressLookupResult,
  inspectRoutesStatus,
  observedBranchRoutes,
  type RouteCandidate,
  type RouteServingState,
  type RouteStatus,
  resolveRouteUpstream,
  selectDirectLoopbackEndpoint,
} from "../lib/route-status.ts";
import {
  activeEngineLabel,
  activeRuntimeEngine,
  ENGINE_CONFIG_KEY,
  type EngineSelection,
  inspectedProjectRoots,
  parseRuntimeEngine,
  type RuntimeEngine,
  runtimeEngineScope,
  selectRuntimeEngine,
  standardNativeIdentity,
} from "../lib/runtime-engine.ts";
import {
  composeServiceAddresses,
  concreteCaddySiteUrls,
} from "../lib/runtime-host-metadata.ts";
import type {
  RuntimeContainer,
  RuntimeProject,
  RuntimeService,
} from "../lib/runtime-projects.ts";
import {
  autoRegisterRuntimeHackProjects,
  countRunningServices,
  readRuntimeProjects,
} from "../lib/runtime-projects.ts";
import { exec } from "../lib/shell.ts";
import { display } from "../ui/display.ts";
import { runDetachedWorktreeNativeStatus } from "./detached-worktree-status.ts";
import { noteNativeBackendBeta } from "./native-beta-notice.ts";
import { displayNativePs } from "./native-ps-display.ts";
import {
  applyNativeBranchObservation,
  projectViewForBranch,
  resolveBranchForProjectView,
  resolveRawRequestedBranchFilter,
  resolveRequestedBranchFilter,
} from "./projects-branch-filter.ts";
import {
  buildStatusEnvFreshness,
  overlayStatusEnvFreshness,
  type ProjectStatusEnvFreshness,
  statusEnvFields,
} from "./projects-env-freshness.ts";

const optDetails = defineOption({
  name: "details",
  type: "boolean",
  long: "--details",
  description: "Show per-project service tables",
} as const);

const optBranch = defineOption({
  name: "branch",
  type: "string",
  long: "--branch",
  valueHint: "<name>",
  description: "Target a specific branch instance (implies --details)",
} as const);

const optIncludeGlobal = defineOption({
  name: "includeGlobal",
  type: "boolean",
  long: "--include-global",
  description:
    "Include global infra projects under ~/.hack (e.g. logging stack)",
} as const);

const optAll = defineOption({
  name: "all",
  type: "boolean",
  long: "--all",
  description: "Include unregistered docker compose projects (best-effort)",
} as const);

const optMeta = defineOption({
  name: "meta",
  type: "boolean",
  long: "--meta",
  description: "Include git/worktree/session/env metadata (implies --details)",
} as const);

const optSummary = defineOption({
  name: "summary",
  type: "boolean",
  long: "--summary",
  description:
    "Return compact project counts with --json; load details with --project",
} as const);
const optTimings = defineOption({
  name: "timings",
  type: "boolean",
  long: "--timings",
  description:
    "Write numeric listing phase timings to stderr (requires --json)",
} as const);
const optNoDaemon = defineOption({
  name: "noDaemon",
  type: "boolean",
  long: "--no-daemon",
  description: "Read runtime directly instead of the daemon cache",
} as const);
const optObserve = defineOption({
  name: "observe",
  type: "boolean",
  long: "--observe",
  description:
    "Read projects without registry writes or engine contact; --runtime opts in to Docker queries (requires --json)",
} as const);
const optRuntime = defineOption({
  name: "runtime",
  type: "boolean",
  long: "--runtime",
  description:
    "With --observe, query Docker for live state; socket contact can start an on-demand engine",
} as const);
const optDryRun = defineOption({
  name: "dryRun",
  type: "boolean",
  long: "--dry-run",
  description:
    "Report prune candidates without changing registry entries or containers",
} as const);

const options = [
  optProject,
  optBranch,
  optDetails,
  optSummary,
  optTimings,
  optNoDaemon,
  optObserve,
  optRuntime,
  optMeta,
  optIncludeGlobal,
  optAll,
  optJson,
] as const;
const positionals = [] as const;

const statusOptions = [
  optProject,
  optBranch,
  optIncludeGlobal,
  optAll,
  optMeta,
  optJson,
] as const;

const statusSpec = defineCommand({
  name: "status",
  summary: "Show project status (shortcut for `hack projects --details`)",
  group: "Global",
  options: statusOptions,
  positionals,
  subcommands: [],
  expandInRootHelp: true,
} as const);

const pruneOptions = [
  optProject,
  optIncludeGlobal,
  optDryRun,
  optJson,
] as const;
const pruneSpec = defineCommand({
  name: "prune",
  summary: "Remove stale registry entries and stop orphaned containers",
  group: "Global",
  options: pruneOptions,
  positionals,
  subcommands: [],
} as const);

const spec = defineCommand({
  name: "projects",
  summary: "Show all projects (registry + running docker compose)",
  group: "Global",
  options,
  positionals,
  subcommands: [pruneSpec],
  expandInRootHelp: true,
} as const);

const handleProjects: CommandHandlerFor<typeof spec> = async ({
  ctx,
  args,
}): Promise<number> => {
  if (args.options.observe && (!args.options.json || args.options.meta)) {
    throw new CliUsageError("--observe requires --json and cannot use --meta.");
  }
  if (args.options.runtime && !args.options.observe) {
    throw new CliUsageError("--runtime requires --observe.");
  }
  if ((args.options.summary || args.options.timings) && !args.options.json) {
    throw new CliUsageError("--summary and --timings require --json.");
  }
  const branch = resolveRequestedBranchFilter(args.options.branch);
  const rawBranch = resolveRawRequestedBranchFilter(args.options.branch);
  if (
    args.options.summary &&
    (args.options.meta || args.options.details || branch !== null)
  ) {
    throw new CliUsageError(
      "--summary cannot be combined with --meta, --details, or --branch."
    );
  }
  const profiler = createOperationTimings();
  const started = performance.now();
  const selector = parseProjectFilter(args.options.project);
  if (!args.options.observe) {
    await profiler.measure("cwd_registration_ms", () =>
      touchCwdProjectRegistration({ cwd: ctx.cwd })
    );
  }
  return await runProjects({
    profiler,
    started,
    cwd: ctx.cwd,
    branch,
    rawBranch,
    summary: args.options.summary === true,
    timings: args.options.timings === true,
    noDaemon:
      args.options.noDaemon === true ||
      args.options.observe === true ||
      branch !== null,
    observe: args.options.observe === true,
    observeRuntime: args.options.runtime === true,
    selector,
    includeGlobal: args.options.includeGlobal === true,
    includeUnregistered: args.options.all === true,
    details:
      args.options.details === true ||
      args.options.meta === true ||
      branch !== null,
    meta: args.options.meta === true,
    json: args.options.json === true,
  });
};

/**
 * Lightweight registry touch for the current checkout: keeps `lastSeenAt`
 * fresh and records linked-worktree checkouts on the family registration
 * even when no full registration command runs.
 */
async function touchCwdProjectRegistration(opts: {
  readonly cwd: string;
}): Promise<void> {
  if (selectedRegistration.getStore()) {
    return;
  }
  let project: Awaited<ReturnType<typeof findProjectContext>>;
  try {
    project = await findProjectContext(opts.cwd);
  } catch (error: unknown) {
    if (error instanceof ProjectInputSelectionError) {
      return;
    }
    throw error;
  }
  if (!project) {
    return;
  }
  await touchProjectRegistration({ project });
}

type PruneRegistryCandidate = {
  readonly project: RegisteredProject;
  readonly reason: string;
};

/**
 * Worktree records of projects that stay registered whose path is gone (a
 * removed linked worktree). A project being removed takes its records with it.
 */
async function collectPruneWorktreeCandidates(opts: {
  readonly projects: readonly RegisteredProject[];
  readonly removing: readonly PruneRegistryCandidate[];
}): Promise<MissingWorktreeRecord[]> {
  const removing = new Set(opts.removing.map((entry) => entry.project.id));
  return await findMissingWorktreeRecords({
    projects: opts.projects.filter((project) => !removing.has(project.id)),
  });
}

/** The interactive prune preview: one table per kind of candidate. */
async function showPruneCandidates(opts: {
  readonly candidates: readonly PruneRegistryCandidate[];
  readonly worktrees: readonly MissingWorktreeRecord[];
  readonly orphaned: readonly OrphanedRuntimeProject[];
}): Promise<void> {
  const { candidates, worktrees, orphaned } = opts;
  await display.section("Prune candidates");

  if (candidates.length > 0) {
    await display.section("Registry entries");
    await display.table({
      columns: ["Project", "Repo Root", "Reason"],
      rows: candidates.map((entry) => [
        entry.project.name,
        entry.project.repoRoot,
        entry.reason,
      ]),
    });
  }

  if (worktrees.length > 0) {
    await display.section("Worktree records");
    await display.table({
      columns: ["Project", "Worktree", "Reason"],
      rows: worktrees.map((entry) => [
        entry.project.name,
        entry.worktree.path,
        entry.reason,
      ]),
    });
  }

  if (orphaned.length > 0) {
    await display.section("Orphaned containers");
    await display.table({
      columns: ["Compose Project", "Working Dir", "Reason", "Containers"],
      rows: orphaned.map((entry) => [
        entry.project,
        entry.workingDir ?? "",
        entry.reason,
        entry.containerIds.length,
      ]),
    });
  }
}

async function applyPrune(opts: {
  readonly candidates: readonly PruneRegistryCandidate[];
  readonly worktrees: readonly MissingWorktreeRecord[];
  readonly orphaned: readonly OrphanedRuntimeProject[];
}): Promise<{
  readonly registry: readonly PruneRegistryCandidate[];
  readonly worktrees: readonly MissingWorktreeRecord[];
}> {
  // Only the records the under-lock recheck actually removed: a checkout
  // restored after the preview keeps its record and is not reported.
  const { removed: removedPaths } = await removeWorktreeRecords({
    records: opts.worktrees.map((entry) => ({
      id: entry.project.id,
      path: entry.worktree.path,
    })),
  });
  const gone = new Set(removedPaths.map((r) => `${r.id}\0${r.path}`));
  const worktrees = opts.worktrees.filter((entry) =>
    gone.has(`${entry.project.id}\0${entry.worktree.path}`)
  );
  const { removed } = await removeProjectsById({
    ids: opts.candidates.map((entry) => entry.project.id),
    onlyMissingRoots: true,
  });
  if (opts.orphaned.length > 0) {
    const ids = opts.orphaned.flatMap((entry) => entry.containerIds);
    await removeContainerIds(ids);
  }
  return {
    registry: removed.map((project) => ({
      project,
      reason: "missing repo root" as const,
    })),
    worktrees,
  };
}

/**
 * `hack projects prune`: removes registry entries whose checkout no longer
 * exists (missing repo root), worktree records whose path is gone from
 * projects that stay, and stops containers of compose projects whose working
 * dir is gone.
 *
 * A missing Docker runtime only skips the container half — registry pruning
 * never requires Docker. `--json` runs non-interactively, applies the prune,
 * and emits the standard `{ok, data}` envelope reporting what was removed.
 */
const handlePrune: CommandHandlerFor<typeof pruneSpec> = async ({
  args,
}): Promise<number> => {
  const filter = parseProjectFilter(args.options.project)?.name ?? null;
  const includeGlobal = args.options.includeGlobal === true;
  const json = args.options.json === true;
  const registry = await readProjectsRegistry();
  const projects = filterPruneRegistryProjects({
    projects: registry.projects,
    filter,
  });
  const candidates = await findDeadProjectRegistrations({ projects });
  const worktrees = await collectPruneWorktreeCandidates({
    projects,
    removing: candidates,
  });

  const runtimeResult = await readRuntimeProjects({ includeGlobal });
  const runtime = filterPruneRuntimeProjects({
    runtime: runtimeResult.runtime,
    filter,
  });
  await assertPruneRuntimeOwnership({ projects, runtime });
  const orphaned = runtimeResult.ok
    ? await findOrphanRuntimeProjects({ runtime })
    : [];
  const orphanedContainerCount = orphaned.reduce(
    (sum, entry) => sum + entry.containerIds.length,
    0
  );

  if (args.options.dryRun) {
    const data = {
      dryRun: true,
      runtimeOk: runtimeResult.ok,
      registryCandidates: candidates.map((entry) => ({
        name: entry.project.name,
        projectDir: entry.project.projectDir,
        reason: entry.reason,
      })),
      worktreeCandidates: worktrees.map((entry) => ({
        name: entry.project.name,
        path: entry.worktree.path,
        reason: entry.reason,
      })),
      orphanedProjects: orphaned.map((entry) => ({ ...entry })),
      candidateContainerCount: orphanedContainerCount,
    };
    if (json) {
      emitCliResult({ result: okResult({ data }) });
    } else {
      await display.panel({
        title: "Prune preview",
        tone: "info",
        lines: [JSON.stringify(data, null, 2)],
      });
    }
    return 0;
  }

  if (json) {
    const removed = await applyPrune({ candidates, worktrees, orphaned });
    emitCliResult({
      result: okResult({
        data: {
          runtimeOk: runtimeResult.ok,
          runtimeError: runtimeResult.ok ? null : (runtimeResult.error ?? null),
          removedRegistryEntries: removed.registry.map((entry) => ({
            id: entry.project.id,
            name: entry.project.name,
            repoRoot: entry.project.repoRoot,
            projectDir: entry.project.projectDir,
            reason: entry.reason,
          })),
          removedWorktreeRecords: removed.worktrees.map((entry) => ({
            id: entry.project.id,
            name: entry.project.name,
            path: entry.worktree.path,
            reason: entry.reason,
          })),
          removedOrphanedProjects: orphaned.map((entry) => ({
            project: entry.project,
            workingDir: entry.workingDir,
            reason: entry.reason,
            containerCount: entry.containerIds.length,
          })),
          removedContainerCount: orphanedContainerCount,
        },
      }),
    });
    return 0;
  }

  if (!runtimeResult.ok) {
    await display.panel({
      title: "Runtime unavailable",
      tone: "warn",
      lines: [
        runtimeResult.error ?? "Docker runtime is not responding.",
        "Orphaned-container detection skipped; registry pruning continues.",
      ],
    });
  }

  if (
    candidates.length === 0 &&
    worktrees.length === 0 &&
    orphaned.length === 0
  ) {
    await display.panel({
      title: "Prune",
      tone: "info",
      lines: [
        "No stale registry entries, worktree records or orphaned containers found.",
      ],
    });
    return 0;
  }

  await showPruneCandidates({ candidates, worktrees, orphaned });

  const ok = await confirmSafe({
    message: `Remove ${candidates.length} registry entr${candidates.length === 1 ? "y" : "ies"} and ${worktrees.length} worktree record${worktrees.length === 1 ? "" : "s"}, and stop ${orphanedContainerCount} container${orphanedContainerCount === 1 ? "" : "s"} from ${orphaned.length} orphaned project${orphaned.length === 1 ? "" : "s"}?`,
    initialValue: false,
    nonInteractive: "fail",
    hint: "Pass --json to apply the prune non-interactively.",
  });
  if (!ok) {
    return 0;
  }

  const removed = await applyPrune({ candidates, worktrees, orphaned });

  await display.panel({
    title: "Prune complete",
    tone: "success",
    lines: [
      `Registry entries removed: ${removed.registry.length}`,
      `Worktree records removed: ${removed.worktrees.length}`,
      `Orphaned containers removed: ${orphanedContainerCount}`,
    ],
  });
  return 0;
};

export const projectsCommand = withHandler(
  {
    ...spec,
    subcommands: [withHandler(pruneSpec, handlePrune)],
  },
  handleProjects
);

const handleStatus: CommandHandlerFor<typeof statusSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const branch = resolveRequestedBranchFilter(args.options.branch);
  const rawBranch = resolveRawRequestedBranchFilter(args.options.branch);
  if (!args.options.json) {
    await display.kv({ entries: [["Engine", activeEngineLabel()]] });
  }
  const native = resolveNativeRuntimeSelection();
  if (native) {
    return await runNativeStatus({
      cwd: ctx.cwd,
      native,
      projectOpt: args.options.project,
      branchOpt: args.options.branch,
      json: args.options.json === true,
    });
  }
  const selector = parseProjectFilter(args.options.project);
  await touchCwdProjectRegistration({ cwd: ctx.cwd });
  return await runProjects({
    cwd: ctx.cwd,
    branch,
    rawBranch,
    noDaemon: branch !== null,
    selector,
    includeGlobal: args.options.includeGlobal === true,
    includeUnregistered: args.options.all === true,
    status: true,
    details: true,
    meta: args.options.meta === true,
    json: args.options.json === true,
  });
};

export const statusCommand = withHandler(statusSpec, handleStatus);

/**
 * `hack status` under explicit native selection (HACK-1988). The Compose
 * listing derives "running" from Docker containers, so a native graph always
 * looked stopped. Native status is the same bounded observation as `hack ps`
 * for one project: the cwd project, or `--project <name>`. The native runtime
 * has no cross-project listing, so a cwd outside a project refuses instead of
 * printing Compose state as if it covered native graphs.
 */
async function runNativeStatus(opts: {
  readonly cwd: string;
  readonly native: NativeRuntimeSelection;
  readonly projectOpt: string | undefined;
  readonly branchOpt?: string;
  readonly json: boolean;
  readonly ps?: typeof nativeProjectPs;
  readonly authored?: typeof tryNativeComposeCommand;
  readonly readRegistry?: typeof readProjectsRegistry;
  readonly serviceReady?: typeof readAutostartServiceReady;
}): Promise<number> {
  const explicitBranch = resolveRequestedBranchFilter(opts.branchOpt);
  const engine = {
    ...activeRuntimeEngine(),
    engine: "native" as const,
    provider: null,
  };
  // Once, whichever native observer answers (HACK-2026).
  noteNativeBackendBeta({ json: opts.json });
  // A native-authored project (`.hack/hack.project.json`) has its own observer,
  // and legacy project discovery below refuses its inputs. Dispatch it first,
  // exactly as `hack ps` does.
  const authored = await (opts.authored ?? tryNativeComposeCommand)({
    cwd: opts.cwd,
    project: opts.projectOpt,
    ...(explicitBranch !== null && opts.branchOpt !== undefined
      ? { instance: opts.branchOpt }
      : {}),
    operation: "ps",
    json: opts.json,
    statusMetadata: async () => {
      const registry = await (opts.readRegistry ?? readProjectsRegistry)();
      const registration =
        opts.projectOpt === undefined
          ? registry.projects
              .filter((entry) =>
                [
                  entry.repoRoot,
                  ...(entry.worktrees ?? []).map((worktree) => worktree.path),
                ].some(
                  (root) => opts.cwd === root || opts.cwd.startsWith(`${root}/`)
                )
              )
              .sort((a, b) => b.repoRoot.length - a.repoRoot.length)[0]
          : selectRegisteredProjectByName({
              projects: registry.projects,
              name: parseProjectSelectorOption({ projectOpt: opts.projectOpt })
                .name,
            });
      const global = serializeAutostartGlobal(
        registry.autostartGlobal ?? getDefaultAutostartGlobal(),
        await (opts.serviceReady ?? readAutostartServiceReady)()
      );
      return {
        ...engine,
        autostart: projectAutostartFromGlobal({
          project: registration ?? undefined,
          global,
        }),
        autostart_global: global,
      };
    },
  });
  if (authored !== null) {
    return authored;
  }
  const project =
    opts.projectOpt === undefined
      ? await findProjectContext(opts.cwd)
      : await resolveRegisteredProjectOption({ projectOpt: opts.projectOpt });
  if (!project) {
    throw new CliUsageError(
      "Native backend is selected: hack status observes one native project. Run it inside a project or pass --project <name>."
    );
  }
  const cfg = await readProjectConfig(project);
  const resolved = await resolveEffectiveBranch({
    explicitBranch,
    projectRoot: project.projectRoot,
    autoBranchEnabled: resolveWorktreeAutoBranch(cfg),
  });
  const registry = await (opts.readRegistry ?? readProjectsRegistry)();
  const registration = registry.projects.find(
    (entry) =>
      entry.projectDir === project.projectDir ||
      entry.worktrees?.some((worktree) => worktree.path === project.projectRoot)
  );
  const global = serializeAutostartGlobal(
    registry.autostartGlobal ?? getDefaultAutostartGlobal(),
    await (opts.serviceReady ?? readAutostartServiceReady)()
  );
  const autostart = projectAutostartFromGlobal({
    project: registration,
    global,
  });
  if (resolved.source === "detached-worktree") {
    return await runDetachedWorktreeNativeStatus({
      project,
      native: opts.native,
      baseProjectName: cfg.name ?? basename(project.projectRoot),
      json: opts.json,
      psFn: opts.ps,
      readRegistry: opts.readRegistry,
      statusMetadata: {
        ...engine,
        autostart,
        autostart_global: global,
      },
    });
  }
  const branch = resolved.branch;
  const { result, direct } = await observeNativeProjectPs(
    {
      runtime: opts.native,
      scope: {
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        nativeHome: opts.native.home,
        branch,
      },
    },
    opts.ps
  );
  const imageTags = opts.ps
    ? []
    : await nativeImageTagStatuses({
        runtime: opts.native,
        projectRoot: project.projectRoot,
        composeFile: project.composeFile,
      });
  const nativeRunningServices = [
    ...new Set(
      result.items.flatMap((item) =>
        item.state === "running" ? [item.service] : []
      )
    ),
  ];
  const nativeEnvFreshness =
    result.run && nativeRunningServices.length > 0
      ? await inspectNativeInstanceEnvFreshness({
          projectRoot: project.projectRoot,
          projectDir: project.projectDir,
          composeFile: project.composeFile,
          owner: "image",
          branch,
          run: result.run,
          projectName: cfg.name,
          commandProject: opts.projectOpt ?? null,
          runningServices: nativeRunningServices,
        }).catch(() => null)
      : null;
  const withImageTags = {
    ...result,
    ...(imageTags.length ? { imageTags } : {}),
    ...(nativeEnvFreshness
      ? { env: serializePsEnvFreshness(nativeEnvFreshness) }
      : {}),
  };
  const routes = await inspectNativeStatusRoutes({
    project,
    branch,
    result,
    direct,
  });
  if (opts.json) {
    emitCliResult({
      result: okResult({
        data: {
          ...withImageTags,
          ...engine,
          autostart,
          autostart_global: global,
          ...(routes.length > 0 ? { routes } : {}),
        },
      }),
    });
  } else {
    await displayNativePs(withImageTags, false);
    for (const line of formatRouteStatusLines(routes)) {
      process.stdout.write(`${line}\n`);
    }
    if (registration?.autostart) {
      const policy = registration.autostart;
      await display.kv({
        entries: [
          ["Autostart", policy.paused ? "paused" : "always-on"],
          ["Last autostart", policy.lastResult?.status ?? "not attempted"],
          ["Autostart reason", policy.lastResult?.reason ?? ""],
        ],
      });
    }
  }
  return 0;
}

async function resolveCwdProjectFilter(opts: {
  readonly cwd: string;
  readonly registryProjects: readonly RegisteredProject[];
}): Promise<string | null> {
  let project: Awaited<ReturnType<typeof findProjectContext>>;
  try {
    project = await findProjectContext(opts.cwd);
  } catch (error: unknown) {
    if (error instanceof ProjectInputSelectionError) {
      return null;
    }
    throw error;
  }
  if (!project) {
    return null;
  }
  const canonical = async (path: string) =>
    await realpath(path).catch(() => resolve(path));
  const targetDir = await canonical(project.projectDir);
  const targetRoot = await canonical(project.projectRoot);
  for (const entry of opts.registryProjects) {
    if (
      (await canonical(entry.projectDir)) === targetDir ||
      (await canonical(entry.repoRoot)) === targetRoot
    ) {
      return normalizeProjectName(entry.name);
    }
    for (const worktree of entry.worktrees ?? []) {
      if ((await canonical(worktree.path)) === targetRoot) {
        return normalizeProjectName(entry.name);
      }
    }
  }
  const cfg = await readProjectConfig(project);
  return cfg.name ? normalizeProjectName(cfg.name) : null;
}

async function runProjects(opts: {
  /**
   * Parsed `--project` filter. Its `name` is used only for in-process
   * matching; output and the daemon query see `resolveListingFilter` instead.
   */
  readonly selector: ProjectSelector | null;
  readonly cwd?: string;
  readonly branch?: string | null;
  readonly rawBranch?: string | null;
  readonly status?: boolean;
  readonly includeGlobal: boolean;
  readonly includeUnregistered: boolean;
  readonly details: boolean;
  readonly meta: boolean;
  readonly json: boolean;
  readonly profiler?: OperationTimings;
  readonly started?: number;
  readonly summary?: boolean;
  readonly timings?: boolean;
  readonly noDaemon?: boolean;
  readonly observe?: boolean;
  readonly observeRuntime?: boolean;
}): Promise<number> {
  const profiler = opts.profiler ?? createOperationTimings();
  const started = opts.started ?? performance.now();
  const branch = opts.branch ?? null;
  const rawBranch = opts.rawBranch ?? null;
  const { filter, filterLabel, filterRedacted } = await resolveListingFilter(
    opts.selector
  );
  // Read on first use. A daemon snapshot with no Compose row answers without
  // an engine read, so the label must not cost one either.
  let providerRead: Promise<string | null> | undefined;
  const provider = (): Promise<string | null> => {
    providerRead ??=
      opts.json && (!opts.observe || opts.observeRuntime)
        ? readComposeProvider()
        : Promise.resolve(null);
    return providerRead;
  };
  const daemonRuntimeMeta =
    opts.json || opts.noDaemon ? null : await readDaemonRuntimeRecoveryMeta();

  // The daemon echoes its `filter` query back, so a filter that may not be
  // named is matched in process only and never sent to it.
  if (
    opts.json &&
    !opts.noDaemon &&
    !branch &&
    !filterRedacted &&
    !selectedRegistration.getStore() &&
    (await outputDaemonProjects({
      opts,
      filterLabel,
      profiler,
      started,
      provider,
    }))
  ) {
    return 0;
  }
  // The direct listing reads the runtime anyway; start the label beside it.
  const directProvider = provider();

  const runtime = await readListingRuntime(opts, profiler);

  // A named lookup across homes observes the live containers but must not
  // let inventory discovery register them in the other home.
  const readOnlyRegistry =
    opts.observe || selectedRegistration.getStore() !== undefined;
  if (runtime.ok && !readOnlyRegistry) {
    await profiler.measure("auto_register_ms", () =>
      autoRegisterRuntimeHackProjects({ runtime: runtime.runtime })
    );
  }
  const registry = await profiler.measure("registry_ms", async () =>
    readOnlyRegistry
      ? await readProjectsRegistry()
      : (await pruneMissingTempRootProjects()).registry
  );
  const cwdProjectFilter =
    branch && !filter && opts.cwd
      ? await resolveCwdProjectFilter({
          cwd: opts.cwd,
          registryProjects: registry.projects,
        })
      : null;
  const effectiveFilter = filter ?? cwdProjectFilter;
  const scopedToProject = effectiveFilter !== null;
  const observeNative = !opts.observe || opts.observeRuntime === true;

  const rawViews = await profiler.measure("project_views_ms", () =>
    buildProjectViews({
      observeNative,
      inspectNativeRoutes: opts.status && !opts.summary && !branch,
      registryProjects: commandRegistrations(
        registry.projects,
        effectiveFilter
      ),
      runtime: runtime.runtime,
      runtimeOk: runtime.ok,
      filter: effectiveFilter,
      includeUnregistered: opts.includeUnregistered,
    })
  );
  const projectedViews = branch
    ? rawViews
        .map((view) =>
          projectViewForBranch({
            view,
            branch,
            rawBranch,
            runtimeOk: runtime.ok,
          })
        )
        .filter((projected) => scopedToProject || projected.hasBranch)
        .map((projected) => projected.view)
    : rawViews;
  const observedViews =
    branch && observeNative
      ? await Promise.all(
          projectedViews.map(async (view) => {
            if (
              view.observation?.backend !== "native" ||
              view.status === "missing"
            ) {
              return view;
            }
            const nativeEntry = view.nativeBranchRuntime?.[0];
            const selection =
              view.engineSelection?.engine === "native"
                ? view.engineSelection
                : ({ engine: "native", engine_source: "default" } as const);
            const observation = await runtimeEngineScope.run(selection, () =>
              observeNativeProject({
                view,
                inspectRoutes: opts.status && !opts.summary,
                branch: resolveBranchForProjectView({
                  view,
                  branch,
                  rawBranch,
                }),
                projectRoot: nativeEntry?.identity.checkout?.root,
                projectDir: nativeEntry?.identity.checkout?.projectDir,
              })
            );
            return applyNativeBranchObservation({ view, observation });
          })
        )
      : projectedViews;
  const statusCaddyIp =
    opts.status && !opts.summary ? await resolveGlobalCaddyIp() : null;
  const views: readonly ProjectView[] =
    opts.status && !opts.summary
      ? await profiler.measure("routes_ms", async () => {
          const lookup = createRouteDnsLookupPool({ concurrency: 4 });
          return await Promise.all(
            observedViews.map(async (view) => ({
              ...view,
              routes: await inspectProjectViewRoutes({
                view,
                branch,
                runtimeOk: runtime.ok,
                caddyIp: statusCaddyIp,
                lookup,
              }),
            }))
          );
        })
      : observedViews;
  const envFreshnessByView =
    opts.status && !opts.summary && runtime.ok
      ? await profiler.measure("env_freshness_ms", () =>
          buildStatusEnvFreshness({
            views,
            branch,
            cwd: opts.cwd ?? process.cwd(),
          })
        )
      : new Map<ProjectView, ProjectStatusEnvFreshness>();
  const metaByName = opts.meta
    ? await profiler.measure("metadata_ms", () =>
        buildMetaByProjectName({ views })
      )
    : new Map<string, ProjectMeta>();
  const global = serializeAutostartGlobal(
    registry.autostartGlobal ?? getDefaultAutostartGlobal(),
    await readAutostartServiceReady()
  );
  if (opts.json) {
    outputProjectsJson({
      status: opts.status === true,
      branch,
      provider: await directProvider,
      autostartGlobal: global,
      observe: opts.observe === true,
      observeRuntime: opts.observeRuntime === true,
      summary: opts.summary === true,
      profiler,
      started,
      timings: opts.timings === true,
      filterLabel,
      filterRedacted,
      includeGlobal: opts.includeGlobal,
      includeUnregistered: opts.includeUnregistered,
      includeMeta: opts.meta,
      runtime,
      views,
      metaByName,
      envFreshnessByView,
    });
    return 0;
  }

  await renderRuntimeNotices({
    runtime,
    daemonRuntimeMeta,
  });

  if (views.length === 0) {
    await display.panel({
      title: "Projects",
      tone: "warn",
      lines: [
        branch && !scopedToProject
          ? `No projects found with branch instance: ${branch}`
          : noProjectsMessage({ filtered: filter !== null, filterLabel }),
      ],
    });
    return 0;
  }

  if (global.paused) {
    await display.panel({
      title: "Always-on",
      tone: "warn",
      lines: [
        "Always-on is paused for all projects. Resume with: hack autostart resume",
      ],
    });
  }
  await display.section("Projects");
  await display.table({
    columns: [
      "Name",
      "Status",
      "Autostart",
      "Last autostart",
      "Services",
      "Dev Host",
      "Repo Root",
    ],
    rows: views.map((p) => {
      const definedCount = p.definedServices ? p.definedServices.length : null;
      const runningCount = listedRunningCount({
        project: p,
        runtimeOk: runtime.ok,
      });
      const servicesCell = formatServicesCell({
        definedCount,
        runningCount,
        // A native observation can answer without the Compose runtime.
        runtimeOk: runningCount !== null,
      });
      const autostartState = serializeProjectAutostart(p.autostart, {
        globallyPaused: global.paused,
        starting:
          (global.login_run.in_progress ||
            global.login_run.waiting_for_engine) &&
          p.projectId !== undefined &&
          global.login_run.pending.includes(p.projectId),
      }).state;
      return [
        p.name,
        p.status,
        p.autostart ? autostartState : "",
        p.autostart?.lastResult
          ? [p.autostart.lastResult.status, p.autostart.lastResult.reason]
              .filter(Boolean)
              .join(": ")
          : "",
        servicesCell,
        p.devHost ?? "",
        p.repoRoot ?? "",
      ];
    }),
  });

  await renderProjectInputDiagnostics(views);

  if (opts.details) {
    const caddyIp = opts.status ? statusCaddyIp : await resolveGlobalCaddyIp();
    for (const p of views) {
      await renderProjectDetails({
        project: p,
        branch,
        caddyIp,
        runtimeOk: runtime.ok,
        meta: opts.meta ? (metaByName.get(p.name) ?? null) : null,
        envFreshness: envFreshnessByView.get(p) ?? null,
      });
    }
  }
  noteBrowserTargetsForLocalNetworkHint(
    views.flatMap((p) => (p.devHost ? [p.devHost] : []))
  );

  return 0;
}

/**
 * Running services for the Services column. A native-format project on the
 * native engine has no Compose runtime; its count comes from the native
 * observation (HACK-3022), and is unknown when that read had no answer.
 */
function listedRunningCount(opts: {
  readonly project: ProjectView;
  readonly runtimeOk: boolean;
}): number | null {
  const { observation } = opts.project;
  if (
    opts.project.projectFormat === "native" &&
    observation?.backend === "native"
  ) {
    return observation.state === "unknown"
      ? null
      : observation.services.filter((service) => service.state === "running")
          .length;
  }
  // An unverified native-format instance has no runtime to count, which is
  // not the same as no running services.
  if (
    opts.project.projectFormat === "native" &&
    opts.project.runtimeStatus === "unknown"
  ) {
    return null;
  }
  return opts.runtimeOk ? countRunningServices(opts.project.runtime) : null;
}

/** Socket contact can activate a stopped engine; default observation must not dial it. */
async function readListingRuntime(
  opts: Parameters<typeof runProjects>[0],
  profiler: OperationTimings
): ReturnType<typeof readRuntimeProjects> {
  if (opts.observe && !opts.observeRuntime) {
    return {
      ok: false,
      runtime: [],
      error: "Runtime observation was not requested.",
      checkedAtMs: Date.now(),
    };
  }
  return await readRuntimeProjects({
    includeGlobal: opts.includeGlobal,
    profiler,
  });
}

async function renderProjectInputDiagnostics(
  views: readonly ProjectView[]
): Promise<void> {
  const lines = views.flatMap((project) =>
    project.inputDiagnostic
      ? [`${project.name}: ${project.inputDiagnostic.message}`]
      : []
  );
  if (lines.length > 0) {
    await display.panel({
      title: "Project input diagnostics",
      tone: "warn",
      lines,
    });
  }
}

async function outputDaemonProjects({
  opts,
  filterLabel,
  profiler,
  started,
  provider,
}: {
  readonly opts: Parameters<typeof runProjects>[0];
  /** Filter safe to send (and have echoed back); see `resolveListingFilter`. */
  readonly filterLabel: string | null;
  readonly profiler: OperationTimings;
  readonly started: number;
  /** Starts the Compose provider read on first call. */
  readonly provider: () => Promise<string | null>;
}): Promise<boolean> {
  const daemon = await profiler.measure("daemon_request_ms", () =>
    requestDaemonJson({
      path: "/v1/projects",
      query: {
        filter: filterLabel,
        include_global: opts.includeGlobal,
        include_unregistered: opts.includeUnregistered,
        include_meta: opts.meta,
        summary: opts.summary ?? false,
        profile: opts.timings ?? false,
      },
    })
  );
  if (
    daemon?.ok &&
    daemon.json &&
    (!opts.summary || daemon.json.detail_level === "summary")
  ) {
    // `state_token` is the daemon's long-poll marker (`?wait=`), not part of
    // the published `projects --json` shape.
    const { profiling, state_token: _stateToken, ...cached } = daemon.json;
    // The daemon cannot serialize the boot or lease behind a native row.
    // Rebuild status from the local registry instead of trusting cached
    // paths or guessing the current listener from the caller's settings.
    if (
      opts.status &&
      Array.isArray(cached.projects) &&
      cached.projects.some(
        (row: unknown) =>
          isRecord(row) && (row.engine === "native" || row.backend === "native")
      )
    ) {
      return false;
    }
    // Policy changes do not wait for Docker's next cache refresh.
    const registry = await readProjectsRegistry();
    const matches = await matchingCachedEngines(
      cached.projects,
      registry.projects,
      filterLabel
    );
    if (!matches) {
      return false;
    }
    const payload = overlayAutostartPolicy({
      cached,
      projects: registry.projects,
      global: serializeAutostartGlobal(
        registry.autostartGlobal ?? getDefaultAutostartGlobal(),
        await readAutostartServiceReady()
      ),
    });
    const composeProvider =
      opts.status || hasComposeRow(payload.projects) ? await provider() : null;
    const caddyIp =
      opts.status && !opts.summary ? await resolveGlobalCaddyIp() : null;
    const enrichRows = async () => {
      const lookup =
        opts.status && !opts.summary
          ? createRouteDnsLookupPool({ concurrency: 4 })
          : undefined;
      return Array.isArray(payload.projects)
        ? await Promise.all(
            payload.projects.map(async (row: unknown) => {
              if (!isRecord(row)) {
                return row;
              }
              const routes =
                opts.status && !opts.summary
                  ? await inspectSerializedStatusRowRoutes({
                      row,
                      caddyIp,
                      lookup,
                    })
                  : undefined;
              const selection =
                typeof row.project_id === "string"
                  ? matches.get(row.project_id)
                  : undefined;
              return {
                ...row,
                // Keep the matching observation and report the caller's choice.
                ...(selection
                  ? {
                      engine_source: selection.engine_source,
                      engine_reason: selection.engine_reason,
                    }
                  : {}),
                provider: row.engine === "compose" ? composeProvider : null,
                ...(routes ? { routes } : {}),
              };
            })
          )
        : payload.projects;
    };
    const rawProjects =
      opts.status && !opts.summary
        ? await profiler.measure("routes_ms", enrichRows)
        : await enrichRows();
    const projects =
      opts.status && !opts.summary && Array.isArray(rawProjects)
        ? await profiler.measure("env_freshness_ms", () =>
            overlayStatusEnvFreshness({
              rows: rawProjects,
              cwd: opts.cwd ?? process.cwd(),
            })
          )
        : rawProjects;
    writeProfiledProjects({
      payload: {
        ...payload,
        ...(opts.status
          ? { ...activeRuntimeEngine(), provider: composeProvider }
          : {}),
        projects,
      },
      profiler,
      started,
      enabled: opts.timings === true,
      source: "daemon",
      daemonProfiling: profiling,
    });
    return true;
  }
  return false;
}

/** Whether any listed row runs on Compose, the only rows that carry a provider label. */
function hasComposeRow(rows: unknown): boolean {
  return (
    Array.isArray(rows) &&
    rows.some((row: unknown) => isRecord(row) && row.engine === "compose")
  );
}

/** A launch pin applies to every registered row. A machine default doesn't. */
function cachedEngineSelection(filter: string | null) {
  // Candidate activation commits its choice here before the listing runs.
  // Use the same precedence and source as a fresh project view.
  const pin = selectRuntimeEngine({
    environment: process.env.HACK_RUNTIME_BACKEND,
  });
  if (pin.engine_source === "environment") {
    return pin;
  }
  if (!filter || standardNativeIdentity === undefined) {
    return;
  }
  const selection = runtimeEngineScope.getStore();
  if (
    selection &&
    (selection.engine_source !== "default" ||
      inspectedProjectRoots.has(selection))
  ) {
    return selection;
  }
}

/** Reuse the daemon's observation only for the exact registered checkout. */
async function matchingCachedEngines(
  rows: unknown,
  projects: readonly RegisteredProject[],
  filter: string | null
): Promise<ReadonlyMap<string, EngineSelection> | undefined> {
  if (!Array.isArray(rows)) {
    return;
  }
  const selected = projects.filter(
    (project) =>
      !filter ||
      normalizeProjectName(project.name) === normalizeProjectName(filter)
  );
  const selection = cachedEngineSelection(filter);
  const inspected = selection && inspectedProjectRoots.get(selection);
  const byId = new Map(selected.map((project) => [project.id, project]));
  const matches = new Map<string, EngineSelection>();
  if (byId.size !== selected.length) {
    return;
  }
  const global =
    selection?.engine_source === "environment"
      ? undefined
      : parseRuntimeEngine(await readGlobalConfig({ path: ENGINE_CONFIG_KEY }));
  for (const row of rows) {
    if (!isRecord(row) || typeof row.project_id !== "string") {
      continue;
    }
    const project = byId.get(row.project_id);
    if (!(project && (await sameRegistration(project, row, inspected)))) {
      return;
    }
    byId.delete(row.project_id);
    if (row.status === "missing" && row.engine === undefined) {
      continue;
    }
    const choice = await registeredEngine({
      project,
      global,
      missing: row.status === "missing",
      selection,
    });
    if (!(choice && (await sameObservation(row, choice, project, filter)))) {
      return;
    }
    matches.set(row.project_id, choice);
  }
  return byId.size === 0 ? matches : undefined;
}

async function sameRegistration(
  project: RegisteredProject,
  row: Readonly<Record<string, unknown>>,
  inspected: string | undefined
): Promise<boolean> {
  return (
    project.repoRoot === row.repo_root &&
    (row.project_dir === undefined || row.project_dir === project.projectDir) &&
    (!inspected || inspected === resolve(project.repoRoot)) &&
    resolve(project.repoRoot, project.projectDirName) ===
      resolve(project.projectDir) &&
    (await registeredProjectDirPresent(project)) !== (row.status === "missing")
  );
}

async function sameObservation(
  row: Readonly<Record<string, unknown>>,
  choice: EngineSelection,
  project: RegisteredProject,
  filter: string | null
): Promise<boolean> {
  if (
    row.engine !== choice.engine ||
    (row.backend === "native" && choice.engine === "compose") ||
    (row.backend === "compose" && choice.engine === "native")
  ) {
    return false;
  }
  // A daemon that started with a pin can hide a saved Direct mapping.
  return (
    !!filter ||
    choice.engine_source !== "default" ||
    !(await savedDirectSelection(project))
  );
}

/** Recheck settings at the registered root without probing a second engine. */
async function registeredEngine(opts: {
  readonly project: RegisteredProject;
  readonly global: RuntimeEngine | undefined;
  readonly missing: boolean;
  readonly selection: EngineSelection | undefined;
}): Promise<EngineSelection | undefined> {
  const { project, global, selection } = opts;
  if (selection?.engine_source === "environment") {
    return selection;
  }
  if (opts.missing) {
    return selectRuntimeEngine({ global });
  }
  try {
    const selected = await inspectProjectInputsAtRoot({
      projectRoot: project.repoRoot,
    });
    if (selected.kind === "conflict") {
      return;
    }
    // A registered legacy directory can still carry config without a
    // Compose file. Use the same directory reader as a fresh project view.
    const settings =
      selected.kind === "native"
        ? await readNativeProjectSettings(selected.nativeFile)
        : await readProjectConfigInDirectory(project.projectDir);
    if (settings.parseError) {
      return;
    }
    const current = selectRuntimeEngine({
      project: parseRuntimeEngine(settings.runtimeEngineSetting),
      global,
    });
    if (!selection) {
      return current;
    }
    // A named standard default is bound to the inspected checkout.
    // Changes to an explicit setting require a fresh observation.
    return current.engine_source === selection.engine_source &&
      (current.engine_source === "default" ||
        current.engine === selection.engine)
      ? selection
      : undefined;
  } catch {
    // Let the normal listing describe invalid or inaccessible inputs.
    return;
  }
}

/** Machine intent is fresh even when runtime rows came from an older daemon snapshot. */
function overlayAutostartPolicy(opts: {
  readonly cached: Readonly<Record<string, unknown>>;
  readonly projects: readonly RegisteredProject[];
  readonly global?: AutostartGlobalView;
}): Record<string, unknown> {
  const markers = new Map(
    opts.projects.map((project) => [project.id, project])
  );
  const global =
    opts.global ?? serializeAutostartGlobal(getDefaultAutostartGlobal(), false);
  return {
    ...opts.cached,
    autostart_global: global,
    projects: Array.isArray(opts.cached.projects)
      ? opts.cached.projects.map((project: unknown) =>
          isRecord(project)
            ? {
                ...project,
                autostart: projectAutostartFromGlobal({
                  project:
                    typeof project.project_id === "string"
                      ? markers.get(project.project_id)
                      : undefined,
                  global,
                }),
              }
            : project
        )
      : opts.cached.projects,
  };
}

type RuntimeRecoveryMeta = {
  readonly resetCount: number;
  readonly lastResetSummary: string | null;
  readonly lastRepairAction: string | null;
  readonly lastRepairOutcome: "stabilized" | "manual_action_required" | null;
  readonly nextStep: string | null;
};

type RuntimeRecoveryNotice = {
  readonly title: string;
  readonly tone: "info" | "warn";
  readonly lines: readonly string[];
};

function outputProjectsJson(opts: {
  readonly status: boolean;
  readonly branch: string | null;
  readonly provider: string | null;
  readonly autostartGlobal: AutostartGlobalView;
  readonly observe: boolean;
  readonly observeRuntime: boolean;
  readonly summary: boolean;
  readonly profiler: OperationTimings;
  readonly started: number;
  readonly timings: boolean;
  /** Filter safe to echo; see `resolveListingFilter`. */
  readonly filterLabel: string | null;
  /** A filter was applied but may not be named. */
  readonly filterRedacted: boolean;
  readonly includeGlobal: boolean;
  readonly includeUnregistered: boolean;
  readonly includeMeta: boolean;
  readonly runtime: Awaited<ReturnType<typeof readRuntimeProjects>>;
  readonly views: readonly ProjectView[];
  readonly metaByName: ReadonlyMap<string, ProjectMeta>;
  readonly envFreshnessByView?: ReadonlyMap<
    ProjectView,
    ProjectStatusEnvFreshness
  >;
}): void {
  const runtimeMeta = formatRuntimeMeta({ runtime: opts.runtime });
  const payload = {
    ...(opts.status
      ? { ...activeRuntimeEngine(), provider: opts.provider }
      : {}),
    ...(opts.branch ? { branch: opts.branch } : {}),
    autostart_global: opts.autostartGlobal,
    ...(opts.observe
      ? { observe: true, runtime_requested: opts.observeRuntime }
      : {}),
    ...(opts.summary ? { detail_level: "summary" } : {}),
    generated_at: new Date().toISOString(),
    filter: opts.filterLabel,
    ...(opts.filterRedacted ? { filter_redacted: true } : {}),
    include_global: opts.includeGlobal,
    include_unregistered: opts.includeUnregistered,
    include_meta: opts.includeMeta,
    runtime_ok: runtimeMeta.ok,
    runtime_error:
      opts.observe && !opts.observeRuntime ? null : runtimeMeta.error,
    runtime_checked_at:
      opts.observe && !opts.observeRuntime ? null : runtimeMeta.checkedAt,
    runtime_last_ok_at: runtimeMeta.lastOkAt,
    runtime_reset_at: runtimeMeta.lastResetAt,
    runtime_reset_count: runtimeMeta.resetCount,
    runtime_reset_summary: runtimeMeta.lastResetSummary,
    runtime_reset_changes: runtimeMeta.lastResetChanges,
    runtime_last_repair_at: runtimeMeta.lastRepairAt,
    runtime_repair_action: runtimeMeta.lastRepairAction,
    runtime_repair_outcome: runtimeMeta.lastRepairOutcome,
    runtime_next_step: runtimeMeta.nextStep,
    projects: opts.profiler.measureSync("projection_ms", () =>
      opts.views.map((view) => {
        const serialized = opts.summary
          ? serializeProjectSummary(view)
          : serializeProjectView(view);
        const freshness = opts.summary
          ? undefined
          : opts.envFreshnessByView?.get(view);
        return {
          ...serialized,
          ...statusEnvFields(serialized, freshness),
          provider:
            view.engineSelection?.engine === "compose" ? opts.provider : null,
          autostart: serializeProjectAutostart(view.autostart, {
            globallyPaused: opts.autostartGlobal.paused,
            starting:
              (opts.autostartGlobal.login_run.in_progress ||
                opts.autostartGlobal.login_run.waiting_for_engine) &&
              view.projectId !== undefined &&
              opts.autostartGlobal.login_run.pending.includes(view.projectId),
          }),
          ...(opts.includeMeta
            ? { meta: opts.metaByName.get(view.name) ?? null }
            : {}),
        };
      })
    ),
  };
  writeProfiledProjects({
    payload: opts.observe
      ? machineSuccess({
          schema: MACHINE_SCHEMAS.projectsObserve,
          data: payload,
        })
      : payload,
    profiler: opts.profiler,
    started: opts.started,
    enabled: opts.timings,
    source: "direct",
  });
}

function writeProfiledProjects(opts: {
  readonly payload: Record<string, unknown>;
  readonly profiler: OperationTimings;
  readonly started: number;
  readonly enabled: boolean;
  readonly source: "daemon" | "direct";
  readonly daemonProfiling?: unknown;
}): void {
  const text = opts.profiler.measureSync("json_serialization_ms", () =>
    JSON.stringify(opts.payload, null, 2)
  );
  process.stdout.write(`${text}\n`);
  if (opts.enabled) {
    process.stderr.write(
      `${JSON.stringify({ source: opts.source, elapsed_ms: performance.now() - opts.started, phases_ms: opts.profiler.timings, response_bytes: Buffer.byteLength(text) + 1, daemon: opts.daemonProfiling ?? null })}\n`
    );
  }
}

async function renderRuntimeNotices(opts: {
  readonly runtime: Awaited<ReturnType<typeof readRuntimeProjects>>;
  readonly daemonRuntimeMeta: RuntimeRecoveryMeta | null;
}): Promise<void> {
  if (!opts.runtime.ok) {
    await display.panel({
      title: "Runtime unavailable",
      tone: "warn",
      lines: [opts.runtime.error ?? "Docker runtime is not responding."],
    });
  }

  const runtimeRecoveryNotice = buildRuntimeRecoveryNotice({
    runtimeMeta: opts.daemonRuntimeMeta,
  });
  if (!runtimeRecoveryNotice) {
    return;
  }

  await display.panel(runtimeRecoveryNotice);
}

async function renderProjectDetails(opts: {
  readonly project: ProjectView;
  readonly branch: string | null;
  readonly caddyIp: string | null;
  readonly runtimeOk: boolean;
  readonly meta: ProjectMeta | null;
  readonly envFreshness?: ProjectStatusEnvFreshness | null;
}): Promise<void> {
  const p = opts.project;
  await display.section(p.name);

  const meta: Array<readonly [string, string]> = [];
  meta.push(["Status", p.status]);
  if (opts.branch) {
    meta.push(["Branch", opts.branch]);
  }
  if (
    opts.envFreshness?.base?.stale &&
    opts.envFreshness.base.applyCommand !== null
  ) {
    meta.push([
      "Env",
      `stale (${formatStaleEnvSummary(opts.envFreshness.base)}) — apply with: ${opts.envFreshness.base.applyCommand}`,
    ]);
  }
  for (const {
    root,
    freshness: env,
  } of opts.envFreshness?.worktrees.values() ?? []) {
    if (env.stale && env.applyCommand) {
      meta.push([
        `Env (${root})`,
        `stale (${formatStaleEnvSummary(env)}) — apply with: ${env.applyCommand}`,
      ]);
    }
  }
  if (p.inputDiagnostic) {
    meta.push(["Input diagnostic", p.inputDiagnostic.message]);
  }
  if (p.projectId) {
    meta.push(["Project id", p.projectId]);
  }
  if (p.devHost) {
    meta.push(["Dev host", p.devHost]);
  }
  if (p.repoRoot) {
    meta.push(["Repo root", p.repoRoot]);
  }
  if (p.projectDir) {
    meta.push(["Project dir", p.projectDir]);
  }
  if (p.ownership) {
    meta.push([
      "Ownership",
      `${p.ownership.mode}:${p.ownership.ownerType}${
        p.ownership.ownerId ? `:${p.ownership.ownerId}` : ""
      }`,
    ]);
    meta.push(["Managed by", p.ownership.managedBy]);
  }
  const mappedIp = await readInternalExtraHostsIp({ projectDir: p.projectDir });
  const caddySummary = formatCaddySummary({ caddyIp: opts.caddyIp, mappedIp });
  if (caddySummary) {
    meta.push(["Caddy IP", caddySummary]);
  }
  if (p.worktrees && p.worktrees.length > 0) {
    meta.push([
      "Worktrees",
      p.worktrees
        .map((w) => `${w.path}${w.branch ? ` (${w.branch})` : ""}`)
        .join(", "),
    ]);
  }
  await display.kv({ entries: meta });

  const defined = new Set(p.definedServices ?? []);
  const runtimeServices = opts.runtimeOk
    ? (p.runtime?.services ?? new Map<string, RuntimeService>())
    : new Map();
  const all = new Set<string>([...defined, ...runtimeServices.keys()]);
  const names = [...all].sort((a, b) => a.localeCompare(b));

  const rows = names.map((svc) => {
    const runtime = runtimeServices.get(svc) ?? null;
    const containers = runtime?.containers ?? [];
    const running = containers.filter(
      (c: RuntimeContainer) => c.state === "running"
    ).length;
    const total = containers.length;
    const state = opts.runtimeOk
      ? summarizeServiceState({ running, total })
      : "unknown";
    const definedCell = defined.has(svc) ? "yes" : "";
    const statusCell = opts.runtimeOk
      ? (containers[0]?.status ?? state)
      : "runtime unavailable";
    const runningCell = opts.runtimeOk ? `${running}/${total}` : "—";
    return [svc, definedCell, runningCell, state, statusCell] as const;
  });

  await display.table({
    columns: ["Service", "Defined", "Running", "State", "Status"],
    rows,
  });

  if (p.routes && p.routes.length > 0) {
    await renderProjectRoutes({ routes: p.routes });
  }

  if (p.lifecycle) {
    await renderProjectLifecycle({ lifecycle: p.lifecycle });
  }

  if (opts.meta && p.kind === "registered") {
    await renderProjectMeta({ meta: opts.meta });
  }

  if (opts.runtimeOk && p.branchRuntime.length > 0) {
    const sortedBranches = p.branchRuntime
      .map((entry, index) => ({ entry, index }))
      .sort((a, b) => a.entry.branch.localeCompare(b.entry.branch));
    const branchRows = sortedBranches.map(({ entry }) => {
      const running = countRunningServices(entry.runtime);
      const total = entry.runtime.services.size;
      const state = summarizeServiceState({ running, total });
      return [
        entry.branch,
        state,
        `${running}/${total}`,
        entry.runtime.workingDir ?? "",
      ] as const;
    });

    await display.section("Branch instances");
    await display.table({
      columns: ["Branch", "State", "Services", "Working Dir"],
      rows: branchRows,
    });

    const staleBranchLines = sortedBranches.flatMap(({ entry, index }) => {
      const freshness = opts.envFreshness?.branches.get(index);
      if (!(freshness?.stale && freshness.applyCommand)) {
        return [];
      }
      return [
        `Branch "${entry.branch}": ${formatStaleEnvSummary(freshness)}. Apply with: ${freshness.applyCommand}`,
      ];
    });
    if (staleBranchLines.length > 0) {
      await display.panel({
        title: "Stale branch env",
        tone: "warn",
        lines: staleBranchLines,
      });
    }
  }
}

function formatServingCell(serving: RouteStatus["serving"]): string {
  if (serving === true) {
    return "serving";
  }
  if (serving === false) {
    return "not serving";
  }
  return "unknown";
}

async function renderProjectRoutes(opts: {
  readonly routes: readonly RouteStatus[];
}): Promise<void> {
  await display.section("Routes");
  await display.table({
    columns: ["Route", "Service", "Serving", "DNS", "Loopback"],
    rows: opts.routes.map((route) => [
      route.url,
      route.service ?? "",
      formatServingCell(route.serving),
      formatRouteDnsState(route.dns),
      route.loopback_url ?? "",
    ]),
  });
  const fixCommands = [
    ...new Set(
      opts.routes.flatMap((route) =>
        route.dns_fix_command ? [route.dns_fix_command] : []
      )
    ),
  ];
  if (fixCommands.length > 0) {
    await display.kv({
      entries: fixCommands.map((cmd) => ["Fix DNS", cmd] as const),
    });
  }
}

function normalizeRouteUrl(
  raw: string,
  httpsPort?: number | null
): string | null {
  return concreteCaddySiteUrls({ label: raw, httpsPort })[0] ?? null;
}

function isNativeStatusDefinitelyStopped(
  status: Awaited<ReturnType<typeof nativeProjectPs>>["status"]
): boolean {
  return (
    status === "not_started" ||
    status === "runtime_not_set_up" ||
    status === "runtime_not_running"
  );
}

async function resolveGlobalNativeHttpsPort(opts: {
  readonly backend: "compose" | "native";
  readonly projectName: string | null;
  readonly projectRoot: string | null;
  readonly nativeHttpsPort?: number | null;
}): Promise<number | null> {
  if (opts.backend !== "native") {
    return null;
  }
  if (opts.nativeHttpsPort !== undefined) {
    return opts.nativeHttpsPort;
  }
  return await resolveNativeStatusHttpsPort({
    env: process.env,
    projectName: opts.projectName ?? "",
    projectRoot: opts.projectRoot ?? "",
  }).catch(() => null);
}

async function readComposeRouteMetadata(opts: {
  readonly projectDir: string | null;
  readonly devHost: string | null;
  readonly httpsPort?: number | null;
  readonly includeUpstreams: boolean;
}): Promise<{
  readonly serviceUrls: ReadonlyMap<string, readonly string[]>;
  readonly upstreams: ReturnType<typeof extractComposeServiceRouteUpstreams>;
}> {
  if (!opts.projectDir) {
    return { serviceUrls: new Map(), upstreams: new Map() };
  }
  const composeFile = resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME);
  const composeYaml = await Bun.file(composeFile)
    .text()
    .catch(() => "");
  if (!composeYaml.trim()) {
    return { serviceUrls: new Map(), upstreams: new Map() };
  }
  const serviceUrls = composeServiceAddresses({
    composeYaml,
    branch: null,
    baseHosts: opts.devHost
      ? resolveProjectRouteBaseHosts({ devHost: opts.devHost, aliasHost: null })
      : [],
    httpsPort: opts.httpsPort,
  });
  const upstreams = opts.includeUpstreams
    ? extractComposeServiceRouteUpstreams(composeYaml)
    : new Map();
  return { serviceUrls, upstreams };
}

function mergeServiceRouteUrls(opts: {
  readonly serviceHosts: Readonly<Record<string, unknown>> | null;
  readonly composeServiceUrls: ReadonlyMap<string, readonly string[]>;
  readonly httpsPort?: number | null;
}): readonly (readonly [string, readonly string[]])[] {
  const merged = new Map<string, string[]>();
  const addLabel = (service: string, rawLabel: string) => {
    for (const url of concreteCaddySiteUrls({
      label: rawLabel,
      httpsPort: opts.httpsPort,
    })) {
      const existing = merged.get(service);
      if (existing) {
        if (!existing.includes(url)) {
          existing.push(url);
        }
        continue;
      }
      merged.set(service, [url]);
    }
  };
  if (opts.serviceHosts) {
    for (const [service, hosts] of Object.entries(opts.serviceHosts)) {
      if (!Array.isArray(hosts)) {
        continue;
      }
      for (const host of hosts) {
        if (typeof host === "string") {
          addLabel(service, host);
        }
      }
    }
  }
  for (const [service, urls] of opts.composeServiceUrls.entries()) {
    for (const url of urls) {
      addLabel(service, url);
    }
  }
  return [...merged.entries()];
}

async function inspectNativeStatusRoutes(opts: {
  readonly direct?: DirectPsObservation;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
  readonly project: NonNullable<Awaited<ReturnType<typeof findProjectContext>>>;
  readonly branch: string | null;
  readonly result: Awaited<ReturnType<typeof nativeProjectPs>>;
}): Promise<readonly RouteStatus[]> {
  const composeYaml = await Bun.file(opts.project.composeFile)
    .text()
    .catch(() => "");
  const [devHost, cfg] = await Promise.all([
    readProjectDevHost(opts.project),
    readProjectConfig(opts.project).catch(() => null),
  ]);
  const projectName = await resolveComposeProjectName({
    project: opts.project,
    cfg: cfg ?? undefined,
  });
  const input = {
    composeYaml,
    branch: opts.branch,
    baseHosts: devHost
      ? resolveProjectRouteBaseHosts({ devHost, aliasHost: null })
      : [],
  };
  const addresses = await nativeServiceRoutes({
    ...input,
    projectName,
    projectRoot: opts.project.projectRoot,
  })
    .then((routes) => routes.observed(opts.direct))
    .catch(() =>
      opts.direct
        ? new Map<string, readonly string[]>()
        : composeServiceAddresses(input)
    );
  const upstreams = extractComposeServiceRouteUpstreams(composeYaml);
  const candidates: RouteCandidate[] = [];
  const seenUrls = new Set<string>();
  const runningServices = new Set(
    opts.result.items
      .filter((item) => item.state === "running")
      .map((item) => item.service)
  );
  for (const [service, urls] of addresses.entries()) {
    let serving: RouteServingState = "unknown";
    if (opts.result.status === "observed") {
      serving = runningServices.has(service);
    } else if (isNativeStatusDefinitelyStopped(opts.result.status)) {
      serving = false;
    }
    const nativePubs =
      serving === true
        ? (opts.result.ports ?? [])
            .filter(
              (port) => port.state === "observed" && port.service === service
            )
            .map((port) => ({
              host: "127.0.0.1",
              port: port.port,
              targetPort: port.target,
            }))
        : [];
    for (const url of urls) {
      if (seenUrls.has(url)) {
        continue;
      }
      seenUrls.add(url);
      const upstream = resolveRouteUpstream({
        upstreams,
        service,
        url,
      });
      candidates.push({
        url,
        service,
        serving,
        directLoopback: selectDirectLoopbackEndpoint({
          publications: nativePubs,
          upstream,
        }),
        devHost,
      });
    }
  }
  if (candidates.length === 0) {
    return [];
  }
  return await inspectRoutesStatus({
    routes: candidates,
    backend: "native",
    lookup: opts.lookup,
  });
}

function isNativeObservationUnobserved(opts: {
  readonly state: unknown;
  readonly stateReason?: unknown;
  readonly services: readonly {
    readonly name: string;
    readonly state: string;
  }[];
}): boolean {
  if (opts.state === "unknown") {
    return true;
  }
  if (
    opts.stateReason === "native-runtime-degraded" ||
    opts.stateReason === "observation-unavailable" ||
    opts.stateReason === "native-observer-required"
  ) {
    return true;
  }
  return opts.state === "degraded" && opts.services.length === 0;
}

function resolveNativeObservedServiceServing(opts: {
  readonly state: unknown;
  readonly stateReason?: unknown;
  readonly services: readonly {
    readonly name: string;
    readonly state: string;
  }[];
  readonly service: string;
}): RouteServingState {
  if (isNativeObservationUnobserved(opts)) {
    return "unknown";
  }
  const entry = opts.services.find((svc) => svc.name === opts.service);
  if (entry?.state === "unknown") {
    return "unknown";
  }
  return entry?.state === "running";
}

function resolveNativeObservedFallbackServing(opts: {
  readonly state: unknown;
  readonly stateReason?: unknown;
  readonly services: readonly {
    readonly name: string;
    readonly state: string;
  }[];
}): RouteServingState {
  if (isNativeObservationUnobserved(opts)) {
    return "unknown";
  }
  return (
    opts.state === "running" ||
    opts.services.some((svc) => svc.state === "running")
  );
}

function resolveViewServiceServing(opts: {
  readonly view: ProjectView;
  readonly backend: "compose" | "native";
  readonly runtimeOk: boolean;
  readonly service: string;
}): {
  readonly serving: RouteServingState;
  readonly runningContainers: readonly RuntimeContainer[];
} {
  if (opts.backend === "native") {
    if (opts.view.observation?.backend === "native") {
      return {
        serving: resolveNativeObservedServiceServing({
          state: opts.view.observation.state,
          stateReason: opts.view.observation.state_reason,
          services: opts.view.observation.services,
          service: opts.service,
        }),
        runningContainers: [],
      };
    }
    return {
      serving:
        opts.view.status === "unknown"
          ? "unknown"
          : opts.view.status === "running",
      runningContainers: [],
    };
  }
  if (
    !opts.runtimeOk ||
    opts.view.status === "unknown" ||
    opts.view.runtimeStatus === "unknown"
  ) {
    return { serving: "unknown", runningContainers: [] };
  }
  if (opts.view.status !== "running") {
    return { serving: false, runningContainers: [] };
  }
  const runningContainers = (
    opts.view.runtime?.services.get(opts.service)?.containers ?? []
  ).filter((container) => container.state === "running");
  return {
    serving: runningContainers.length > 0,
    runningContainers,
  };
}

async function inspectProjectViewRoutes(opts: {
  readonly view: ProjectView;
  readonly branch?: string | null;
  readonly runtimeOk: boolean;
  readonly caddyIp: string | null;
  readonly nativeHttpsPort?: number | null;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<readonly RouteStatus[]> {
  const { view } = opts;
  const backend: "compose" | "native" =
    view.engineSelection?.engine === "native" ||
    (view.engineSelection === undefined &&
      view.observation?.backend === "native")
      ? "native"
      : "compose";
  const projectRunning =
    view.status === "running" && (backend === "native" || opts.runtimeOk);
  if (backend === "native" && view.observation) {
    const routes = await inspectObservedDirectRoutes(
      view.observation,
      async (snapshot) => {
        if ("authored" in snapshot) {
          return await inspectRoutesStatus({
            routes: [snapshot.authored],
            backend,
            lookup: opts.lookup,
          });
        }
        const { direct, result } = snapshot;
        const { projectRoot, projectDir, branch } = direct.ctx.scope;
        const project = await findProjectContextAtRoot({ projectRoot });
        if (project?.projectDir !== projectDir) {
          return [];
        }
        return await inspectNativeStatusRoutes({
          project,
          branch,
          result,
          direct,
          lookup: opts.lookup,
        });
      }
    );
    if (routes !== undefined) {
      return routes;
    }
  }
  const inspect = (routes: readonly RouteCandidate[]) =>
    inspectRoutesStatus({
      routes,
      backend,
      expectedAddresses:
        backend === "compose" && opts.caddyIp ? [opts.caddyIp] : undefined,
      lookup: opts.lookup,
    });
  if (opts.branch && backend === "compose" && view.runtime) {
    const unknown =
      !opts.runtimeOk ||
      view.status === "unknown" ||
      view.runtimeStatus === "unknown";
    const routes = observedBranchRoutes({
      containers: [...view.runtime.services.values()].flatMap(
        (svc) => svc.containers
      ),
      devHost: view.devHost,
      serving: unknown ? "unknown" : projectRunning,
    });
    if (routes.length > 0) {
      return await inspect(routes);
    }
  }
  const httpsPort = await resolveGlobalNativeHttpsPort({
    backend,
    projectName: view.composeProject ?? view.name,
    projectRoot:
      view.repoRoot ?? (view.projectDir ? dirname(view.projectDir) : null),
    nativeHttpsPort: opts.nativeHttpsPort,
  });
  const { serviceUrls: composeServiceUrls, upstreams } =
    await readComposeRouteMetadata({
      // A branch view already has the owning checkout's projected hosts.
      // The primary Compose file can describe a different, stopped instance.
      projectDir: opts.branch ? null : view.projectDir,
      devHost: view.devHost,
      httpsPort,
      includeUpstreams: projectRunning && backend === "compose",
    });

  const candidates: RouteCandidate[] = [];
  const seenUrls = new Set<string>();
  const serviceRouteEntries = mergeServiceRouteUrls({
    serviceHosts: view.serviceHosts,
    composeServiceUrls,
    httpsPort,
  });
  for (const [service, urls] of serviceRouteEntries) {
    const { serving, runningContainers } = resolveViewServiceServing({
      view,
      backend,
      runtimeOk: opts.runtimeOk,
      service,
    });
    const publications =
      serving === true && !opts.branch
        ? runningContainers.flatMap((container) =>
            extractLoopbackPublicationsFromDockerPorts(container.ports)
          )
        : [];
    for (const url of urls) {
      if (seenUrls.has(url)) {
        continue;
      }
      seenUrls.add(url);
      candidates.push({
        url,
        service,
        serving,
        directLoopback: selectDirectLoopbackEndpoint({
          publications,
          upstream: resolveRouteUpstream({ upstreams, service, url }),
        }),
        devHost: view.devHost,
      });
    }
  }

  if (candidates.length === 0) {
    const rawFallbackUrl = view.openUrl?.url ?? view.devHost ?? null;
    const fallbackUrl = rawFallbackUrl
      ? normalizeRouteUrl(rawFallbackUrl, httpsPort)
      : null;
    if (fallbackUrl) {
      const runningContainers =
        backend === "compose" && projectRunning
          ? [...(view.runtime?.services.values() ?? [])].flatMap((svc) =>
              svc.containers.filter(
                (container) => container.state === "running"
              )
            )
          : [];
      let serving: RouteServingState;
      if (backend === "native") {
        if (view.observation?.backend === "native") {
          serving = resolveNativeObservedFallbackServing({
            state: view.observation.state,
            stateReason: view.observation.state_reason,
            services: view.observation.services,
          });
        } else {
          serving =
            view.status === "unknown" ? "unknown" : view.status === "running";
        }
      } else if (
        !opts.runtimeOk ||
        view.status === "unknown" ||
        view.runtimeStatus === "unknown"
      ) {
        serving = "unknown";
      } else {
        serving = projectRunning && runningContainers.length > 0;
      }
      const fallbackPubs =
        serving === true && !opts.branch
          ? runningContainers.flatMap((container) =>
              extractLoopbackPublicationsFromDockerPorts(container.ports)
            )
          : [];
      candidates.push({
        url: fallbackUrl,
        service: null,
        serving,
        directLoopback:
          serving === true
            ? selectDirectLoopbackEndpoint({
                publications: fallbackPubs,
                upstream: null,
              })
            : null,
        devHost: view.devHost,
      });
    }
  }

  return await inspect(candidates);
}

function collectSerializedRunningContainers(
  row: Readonly<Record<string, unknown>>
) {
  const runtimeObj = isRecord(row.runtime) ? row.runtime : null;
  const runtimeServicesRaw =
    runtimeObj && Array.isArray(runtimeObj.services) ? runtimeObj.services : [];
  const runningByService = new Map<
    string,
    readonly Record<string, unknown>[]
  >();
  const allRunningContainers: Record<string, unknown>[] = [];
  for (const svcRaw of runtimeServicesRaw) {
    if (!isRecord(svcRaw) || typeof svcRaw.service !== "string") {
      continue;
    }
    const containers = Array.isArray(svcRaw.containers)
      ? svcRaw.containers.filter(
          (c): c is Record<string, unknown> =>
            isRecord(c) && c.state === "running"
        )
      : [];
    if (containers.length > 0) {
      runningByService.set(svcRaw.service, containers);
      allRunningContainers.push(...containers);
    }
  }
  return { runningByService, allRunningContainers };
}

function extractSerializedObservedServices(
  row: Readonly<Record<string, unknown>>
): readonly { readonly name: string; readonly state: string }[] {
  if (!Array.isArray(row.services)) {
    return [];
  }
  const services: { readonly name: string; readonly state: string }[] = [];
  for (const entry of row.services) {
    if (
      isRecord(entry) &&
      typeof entry.name === "string" &&
      typeof entry.state === "string"
    ) {
      services.push({ name: entry.name, state: entry.state });
    }
  }
  return services;
}

async function inspectSerializedStatusRowRoutes(opts: {
  readonly row: Readonly<Record<string, unknown>>;
  readonly caddyIp: string | null;
  readonly nativeHttpsPort?: number | null;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<readonly RouteStatus[]> {
  const backend: "compose" | "native" =
    opts.row.engine === "native" ||
    (opts.row.engine === undefined && opts.row.backend === "native")
      ? "native"
      : "compose";
  const hasNativeObservation =
    backend === "native" &&
    opts.row.backend === "native" &&
    typeof opts.row.state === "string";
  const observedServices = hasNativeObservation
    ? extractSerializedObservedServices(opts.row)
    : [];
  const statusUnknown =
    opts.row.status === "unknown" || opts.row.runtime_status === "unknown";
  const projectRunning = opts.row.status === "running";
  const devHost =
    typeof opts.row.dev_host === "string" ? opts.row.dev_host : null;
  const { runningByService, allRunningContainers } =
    collectSerializedRunningContainers(opts.row);
  const projectDir =
    typeof opts.row.project_dir === "string" ? opts.row.project_dir : null;
  let projectName: string | null = null;
  if (typeof opts.row.compose_project === "string") {
    projectName = opts.row.compose_project;
  } else if (typeof opts.row.name === "string") {
    projectName = opts.row.name;
  }
  let projectRoot: string | null = null;
  if (typeof opts.row.repo_root === "string") {
    projectRoot = opts.row.repo_root;
  } else if (projectDir) {
    projectRoot = dirname(projectDir);
  }
  const httpsPort = await resolveGlobalNativeHttpsPort({
    backend,
    projectName,
    projectRoot,
    nativeHttpsPort: opts.nativeHttpsPort,
  });
  const { serviceUrls: composeServiceUrls, upstreams } =
    await readComposeRouteMetadata({
      projectDir,
      devHost,
      httpsPort,
      includeUpstreams: projectRunning && backend === "compose",
    });

  const candidates: RouteCandidate[] = [];
  const seenUrls = new Set<string>();
  const serviceHosts = isRecord(opts.row.service_hosts)
    ? opts.row.service_hosts
    : null;
  const serviceRouteEntries = mergeServiceRouteUrls({
    serviceHosts,
    composeServiceUrls,
    httpsPort,
  });
  for (const [service, urls] of serviceRouteEntries) {
    const runningContainers =
      backend === "compose" && projectRunning
        ? (runningByService.get(service) ?? [])
        : [];
    let serving: RouteServingState;
    if (hasNativeObservation) {
      serving = resolveNativeObservedServiceServing({
        state: opts.row.state,
        stateReason: opts.row.state_reason,
        services: observedServices,
        service,
      });
    } else if (statusUnknown) {
      serving = "unknown";
    } else if (backend === "native") {
      serving = projectRunning;
    } else {
      serving = projectRunning && runningContainers.length > 0;
    }
    const publications =
      serving === true
        ? runningContainers.flatMap((c) =>
            typeof c.ports === "string"
              ? extractLoopbackPublicationsFromDockerPorts(c.ports)
              : []
          )
        : [];
    for (const url of urls) {
      if (seenUrls.has(url)) {
        continue;
      }
      seenUrls.add(url);
      const upstream = resolveRouteUpstream({
        upstreams,
        service,
        url,
      });
      candidates.push({
        url,
        service,
        serving,
        directLoopback:
          serving === true
            ? selectDirectLoopbackEndpoint({ publications, upstream })
            : null,
        devHost,
      });
    }
  }
  if (candidates.length === 0) {
    let rawFallbackUrl: string | null = null;
    if (typeof opts.row.open_url === "string") {
      rawFallbackUrl = opts.row.open_url;
    } else if (devHost) {
      rawFallbackUrl = devHost;
    }
    const fallbackUrl = rawFallbackUrl
      ? normalizeRouteUrl(rawFallbackUrl, httpsPort)
      : null;
    if (fallbackUrl) {
      let serving: RouteServingState;
      if (hasNativeObservation) {
        serving = resolveNativeObservedFallbackServing({
          state: opts.row.state,
          stateReason: opts.row.state_reason,
          services: observedServices,
        });
      } else if (statusUnknown) {
        serving = "unknown";
      } else if (backend === "native") {
        serving = projectRunning;
      } else {
        serving = projectRunning && allRunningContainers.length > 0;
      }
      const fallbackPubs =
        backend === "compose" && serving === true
          ? allRunningContainers.flatMap((c) =>
              typeof c.ports === "string"
                ? extractLoopbackPublicationsFromDockerPorts(c.ports)
                : []
            )
          : [];
      candidates.push({
        url: fallbackUrl,
        service: null,
        serving,
        directLoopback:
          serving === true
            ? selectDirectLoopbackEndpoint({
                publications: fallbackPubs,
                upstream: null,
              })
            : null,
        devHost,
      });
    }
  }
  if (candidates.length === 0) {
    return [];
  }
  return await inspectRoutesStatus({
    routes: candidates,
    backend,
    expectedAddresses:
      backend === "compose" && opts.caddyIp ? [opts.caddyIp] : undefined,
    lookup: opts.lookup,
  });
}

async function renderProjectLifecycle(opts: {
  readonly lifecycle: NonNullable<ProjectView["lifecycle"]>;
}): Promise<void> {
  const hooks = [
    ...opts.lifecycle.upBefore,
    ...opts.lifecycle.upAfter,
    ...opts.lifecycle.downBefore,
    ...opts.lifecycle.downAfter,
  ];
  const persistentHookCount = hooks.filter(
    (entry) => entry.persistent === true
  ).length;
  const summary: Array<readonly [string, string]> = [
    [
      "Startup hooks",
      String(opts.lifecycle.upBefore.length + opts.lifecycle.upAfter.length),
    ],
    [
      "Shutdown hooks",
      String(
        opts.lifecycle.downBefore.length + opts.lifecycle.downAfter.length
      ),
    ],
    ["Persistent hooks", String(persistentHookCount)],
    ["Persistent processes", String(opts.lifecycle.processes.length)],
  ];

  await display.section("Startup & lifecycle");
  await display.kv({ entries: summary });

  if (hooks.length > 0) {
    const hookRows = [
      ...opts.lifecycle.upBefore.map((entry) => ({
        phase: "up.before",
        ...entry,
      })),
      ...opts.lifecycle.upAfter.map((entry) => ({
        phase: "up.after",
        ...entry,
      })),
      ...opts.lifecycle.downBefore.map((entry) => ({
        phase: "down.before",
        ...entry,
      })),
      ...opts.lifecycle.downAfter.map((entry) => ({
        phase: "down.after",
        ...entry,
      })),
    ];

    await display.table({
      columns: ["Phase", "Persistent", "Service", "Name", "Cwd", "Command"],
      rows: hookRows.map((entry) => [
        entry.phase,
        entry.persistent === true ? "yes" : "",
        entry.service,
        entry.name ?? "",
        entry.cwd ?? "",
        entry.command,
      ]),
    });
  }

  if (opts.lifecycle.processes.length > 0) {
    await display.table({
      columns: ["Process", "Service", "Cwd", "Command"],
      rows: opts.lifecycle.processes.map((entry) => [
        entry.name,
        entry.service,
        entry.cwd ?? "",
        entry.command,
      ]),
    });
  }
}

async function buildMetaByProjectName(opts: {
  readonly views: readonly ProjectView[];
}): Promise<Map<string, ProjectMeta>> {
  const out = new Map<string, ProjectMeta>();
  const tasks = opts.views
    .filter(
      (p) =>
        p.kind === "registered" &&
        p.repoRoot &&
        p.projectDir &&
        !p.inputDiagnostic &&
        // Metadata reads the Compose-format files a native-format project lacks.
        p.projectFormat !== "native"
    )
    .map(async (p) => {
      if (!(p.repoRoot && p.projectDir)) {
        return;
      }
      const meta = await resolveProjectMeta({
        projectName: p.name,
        repoRoot: p.repoRoot,
        projectDir: p.projectDir,
        composeFile: resolve(p.projectDir, PROJECT_COMPOSE_FILENAME),
      });
      out.set(p.name, meta);
    });

  await Promise.all(tasks);
  return out;
}

async function renderProjectMeta(opts: {
  readonly meta: ProjectMeta;
}): Promise<void> {
  await display.section("Meta");

  const ownershipEntries: Array<readonly [string, string]> = opts.meta.ownership
    ? [
        ["Ownership mode", opts.meta.ownership.mode],
        ["Owner type", opts.meta.ownership.ownerType],
        ["Owner id", opts.meta.ownership.ownerId ?? ""],
        ["Managed by", opts.meta.ownership.managedBy],
      ]
    : [["Ownership", "unavailable"]];
  if (opts.meta.configError) {
    ownershipEntries.push(["Config error", opts.meta.configError]);
  }

  await display.kv({
    entries: ownershipEntries,
  });
  await renderGitMeta({ git: opts.meta.git });
  await renderGitWorktrees({ worktrees: opts.meta.git.worktrees });
  await renderSessionsMeta({ sessions: opts.meta.sessions.sessions });
  await renderEnvMeta({ env: opts.meta.env });
  await renderHackBranchesMeta({ branches: opts.meta.hackBranches.branches });
  await renderComposeBuildMeta({ services: opts.meta.composeBuild.services });
}

function formatYesNoUnknown(value: boolean | null): string {
  if (value === true) {
    return "yes";
  }
  if (value === false) {
    return "no";
  }
  return "";
}

async function renderGitMeta(opts: {
  readonly git: ProjectMeta["git"];
}): Promise<void> {
  const git = opts.git;
  const entries: Array<readonly [string, string]> = [
    ["Git repo", git.isRepo ? "yes" : "no"],
  ];

  if (!git.isRepo) {
    if (git.error) {
      entries.push(["Git error", git.error]);
    }
    await display.kv({ entries });
    return;
  }

  if (git.branch) {
    entries.push(["Branch", git.branch]);
  }
  if (git.head) {
    entries.push(["HEAD", git.head.slice(0, 12)]);
  }
  if (git.dirty !== null) {
    entries.push(["Dirty", formatYesNoUnknown(git.dirty)]);
  }
  if (git.localBranchCount !== null) {
    entries.push(["Local branches", String(git.localBranchCount)]);
  }
  if (git.worktrees) {
    entries.push(["Worktrees", String(git.worktrees.length)]);
  }
  if (git.error) {
    entries.push(["Git error", git.error]);
  }

  await display.kv({ entries });
}

async function renderGitWorktrees(opts: {
  readonly worktrees: ProjectMeta["git"]["worktrees"];
}): Promise<void> {
  const worktrees = opts.worktrees ?? [];
  if (worktrees.length === 0) {
    return;
  }

  await display.section("Git worktrees");
  await display.table({
    columns: ["Path", "Branch", "Detached"],
    rows: worktrees.map((w) => [
      w.path,
      w.branch ?? "",
      w.detached ? "yes" : "",
    ]),
  });
}

async function renderSessionsMeta(opts: {
  readonly sessions: ProjectMeta["sessions"]["sessions"];
}): Promise<void> {
  const sessions = opts.sessions ?? [];
  if (sessions.length === 0) {
    return;
  }

  await display.section("Sessions");
  await display.table({
    columns: ["Name", "Backend", "Attached"],
    rows: sessions.map((s) => [
      s.name,
      s.backend,
      formatYesNoUnknown(s.attached),
    ]),
  });
}

async function renderEnvMeta(opts: {
  readonly env: ProjectMeta["env"];
}): Promise<void> {
  if (opts.env.vars.length === 0) {
    return;
  }

  await display.section("Env");
  const missing = opts.env.missingRequired;
  await display.kv({
    entries: [
      ["Contract", opts.env.contractExists ? "yes" : "no"],
      ["Missing required", missing.length > 0 ? missing.join(", ") : ""],
    ],
  });
}

async function renderHackBranchesMeta(opts: {
  readonly branches: ProjectMeta["hackBranches"]["branches"];
}): Promise<void> {
  if (opts.branches.length === 0) {
    return;
  }

  await display.section("Hack branches");
  await display.table({
    columns: ["Slug", "Name", "Note", "Last used"],
    rows: opts.branches.map((b) => [
      b.slug,
      b.name,
      b.note ?? "",
      b.last_used_at ?? "",
    ]),
  });
}

async function renderComposeBuildMeta(opts: {
  readonly services: ProjectMeta["composeBuild"]["services"];
}): Promise<void> {
  if (opts.services.length === 0) {
    return;
  }

  await display.section("Service build");
  await display.table({
    columns: ["Service", "Build", "Context", "Dockerfile", "Exists"],
    rows: opts.services.map((s) => [
      s.service,
      s.build ? "yes" : "no",
      s.context ?? "",
      s.dockerfile ?? "",
      formatYesNoUnknown(s.dockerfileExists),
    ]),
  });
}

function formatCaddySummary(opts: {
  readonly caddyIp: string | null;
  readonly mappedIp: string | null;
}): string | null {
  if (!opts.caddyIp) {
    return null;
  }
  if (!opts.mappedIp) {
    return `${opts.caddyIp} (hosts missing)`;
  }
  if (opts.caddyIp !== opts.mappedIp) {
    return `${opts.caddyIp} (hosts ${opts.mappedIp}, restart)`;
  }
  return `${opts.caddyIp} (hosts ok)`;
}

function summarizeServiceState(opts: {
  readonly running: number;
  readonly total: number;
}): string {
  if (opts.total === 0) {
    return "not running";
  }
  if (opts.running === opts.total) {
    return "running";
  }
  if (opts.running === 0) {
    return "stopped";
  }
  return "mixed";
}

async function readDaemonRuntimeRecoveryMeta(): Promise<RuntimeRecoveryMeta | null> {
  const metrics = await requestDaemonJson({
    path: "/v1/metrics",
    autoStart: false,
  });
  if (!(metrics?.ok && metrics.json)) {
    return null;
  }
  return parseDaemonRuntimeRecoveryMeta({ json: metrics.json });
}

function parseDaemonRuntimeRecoveryMeta(opts: {
  readonly json: Record<string, unknown>;
}): RuntimeRecoveryMeta | null {
  const resetCount = readNumberField({
    json: opts.json,
    key: "runtime_reset_count",
  });
  const lastResetSummary = readStringField({
    json: opts.json,
    key: "runtime_reset_summary",
  });
  const lastRepairAction = readStringField({
    json: opts.json,
    key: "runtime_repair_action",
  });
  const lastRepairOutcome = readRepairOutcomeField({
    json: opts.json,
    key: "runtime_repair_outcome",
  });
  const nextStep = readStringField({
    json: opts.json,
    key: "runtime_next_step",
  });

  if (
    resetCount === 0 &&
    lastResetSummary === null &&
    lastRepairAction === null &&
    lastRepairOutcome === null &&
    nextStep === null
  ) {
    return null;
  }

  return {
    resetCount,
    lastResetSummary,
    lastRepairAction,
    lastRepairOutcome,
    nextStep,
  };
}

function buildRuntimeRecoveryNotice(opts: {
  readonly runtimeMeta: RuntimeRecoveryMeta | null;
}): RuntimeRecoveryNotice | null {
  if (!opts.runtimeMeta) {
    return null;
  }

  const lines: string[] = [];
  if (opts.runtimeMeta.lastResetSummary) {
    const count =
      opts.runtimeMeta.resetCount > 0
        ? `#${opts.runtimeMeta.resetCount}`
        : "detected";
    lines.push(`Detected reset ${count}: ${opts.runtimeMeta.lastResetSummary}`);
  }
  if (opts.runtimeMeta.lastRepairAction && opts.runtimeMeta.lastRepairOutcome) {
    lines.push(
      `hackd repair: ${opts.runtimeMeta.lastRepairAction} -> ${opts.runtimeMeta.lastRepairOutcome}`
    );
  }
  if (opts.runtimeMeta.nextStep) {
    lines.push(`Next step: ${opts.runtimeMeta.nextStep}`);
  }
  if (lines.length === 0) {
    return null;
  }

  return {
    title: "Runtime reset detected",
    tone:
      opts.runtimeMeta.lastRepairOutcome === "manual_action_required"
        ? "warn"
        : "info",
    lines,
  };
}

function formatRuntimeMeta(opts: {
  readonly runtime: Awaited<ReturnType<typeof readRuntimeProjects>>;
}): {
  readonly ok: boolean;
  readonly error: string | null;
  readonly checkedAt: string | null;
  readonly lastOkAt: string | null;
  readonly lastResetAt: string | null;
  readonly resetCount: number;
  readonly lastResetSummary: string | null;
  readonly lastResetChanges: readonly string[];
  readonly lastRepairAt: string | null;
  readonly lastRepairAction: string | null;
  readonly lastRepairOutcome: "stabilized" | "manual_action_required" | null;
  readonly nextStep: string | null;
} {
  const checkedAt = new Date(opts.runtime.checkedAtMs).toISOString();
  return {
    ok: opts.runtime.ok,
    error: opts.runtime.error,
    checkedAt,
    lastOkAt: opts.runtime.ok ? checkedAt : null,
    lastResetAt: null,
    resetCount: 0,
    lastResetSummary: null,
    lastResetChanges: [],
    lastRepairAt: null,
    lastRepairAction: null,
    lastRepairOutcome: null,
    nextStep: null,
  };
}

/** `--project` filter: refused value-free when malformed, never slugged from a value. */
function parseProjectFilter(value: unknown): ProjectSelector | null {
  return typeof value === "string"
    ? parseProjectSelectorOption({ projectOpt: value })
    : null;
}

/**
 * Split a `--project` listing filter into the name used for in-process
 * matching and the label that may appear in output or the daemon query.
 * The label is the name when it was typed canonically or selects a
 * registered project (whose name the listing shows anyway). Otherwise it is
 * null and `filterRedacted` is set: a slug derived from a non-canonical
 * argument is never echoed. Ambiguous registry names still throw here.
 */
async function resolveListingFilter(selector: ProjectSelector | null): Promise<{
  readonly filter: string | null;
  readonly filterLabel: string | null;
  readonly filterRedacted: boolean;
}> {
  if (!selector) {
    return { filter: null, filterLabel: null, filterRedacted: false };
  }
  const registered = await commandRegistration(selector.name);
  const nameable = selector.canonical || registered !== null;
  return {
    filter: selector.name,
    filterLabel: nameable ? selector.name : null,
    filterRedacted: !nameable,
  };
}

/** Name the filter only through `resolveListingFilter`; never a derived slug. */
function noProjectsMessage(opts: {
  readonly filtered: boolean;
  readonly filterLabel: string | null;
}): string {
  if (!opts.filtered) {
    return "No projects found.";
  }
  return opts.filterLabel
    ? `No projects matched: ${opts.filterLabel}`
    : "No projects matched the --project filter.";
}

function filterPruneRegistryProjects(opts: {
  readonly projects: readonly RegisteredProject[];
  readonly filter: string | null;
}): readonly RegisteredProject[] {
  if (!opts.filter) {
    for (const project of opts.projects) {
      selectRegisteredProjectByName({
        projects: opts.projects,
        name: project.name,
      });
    }
    return opts.projects;
  }
  const project = selectRegisteredProjectByName({
    projects: opts.projects,
    name: opts.filter,
  });
  return project ? [project] : [];
}

function filterPruneRuntimeProjects(opts: {
  readonly runtime: readonly RuntimeProject[];
  readonly filter: string | null;
}): readonly RuntimeProject[] {
  const matching = opts.filter
    ? opts.runtime.filter(
        (project) =>
          normalizeProjectName(project.project.split("--")[0] ?? "") ===
          opts.filter
      )
    : opts.runtime;
  const bases = new Map<string, string>();
  for (const project of matching) {
    const base = project.project.split("--")[0] ?? "";
    const name = normalizeProjectName(base);
    if (!name) {
      continue;
    }
    const previous = bases.get(name);
    if (previous !== undefined && previous !== base) {
      throw new AmbiguousProjectNameError(name);
    }
    bases.set(name, base);
  }
  return matching;
}

function readNumberField(opts: {
  readonly json: Record<string, unknown>;
  readonly key: string;
}): number {
  const value = opts.json[opts.key];
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function readStringField(opts: {
  readonly json: Record<string, unknown>;
  readonly key: string;
}): string | null {
  const value = opts.json[opts.key];
  if (typeof value !== "string") {
    return null;
  }
  return value.length > 0 ? value : null;
}

function readRepairOutcomeField(opts: {
  readonly json: Record<string, unknown>;
  readonly key: string;
}): "stabilized" | "manual_action_required" | null {
  const value = opts.json[opts.key];
  return value === "stabilized" || value === "manual_action_required"
    ? value
    : null;
}

export const __testOnlyProjectsCommand = {
  overlayAutostartPolicy,
  buildRuntimeRecoveryNotice,
  runNativeStatus,
  filterPruneRegistryProjects,
  filterPruneRuntimeProjects,
  collectPruneWorktreeCandidates,
  parseDaemonRuntimeRecoveryMeta,
  applyPrune,
  listedRunningCount,
  inspectProjectViewRoutes,
  inspectSerializedStatusRowRoutes,
};

/**
 * Force-remove containers by id. Output is captured (not inherited) so
 * `--json` code paths keep stdout reserved for the result envelope.
 */
async function removeContainerIds(ids: readonly string[]): Promise<void> {
  if (ids.length === 0) {
    return;
  }
  const unique = [...new Set(ids)];
  const chunks = chunkArray(unique, 50);
  for (const chunk of chunks) {
    const result = await exec(["docker", "rm", "-f", ...chunk], {
      stdin: "ignore",
    });
    if (result.exitCode !== 0) {
      break;
    }
  }
}

function formatServicesCell(opts: {
  readonly definedCount: number | null;
  readonly runningCount: number | null;
  readonly runtimeOk: boolean;
}): string {
  if (opts.definedCount === null) {
    if (opts.runtimeOk && opts.runningCount !== null) {
      return `${opts.runningCount}/—`;
    }
    return "—/—";
  }
  if (opts.runtimeOk && opts.runningCount !== null) {
    return `${opts.runningCount}/${opts.definedCount}`;
  }
  return `—/${opts.definedCount}`;
}

function chunkArray<T>(input: readonly T[], size: number): T[][] {
  if (size <= 0) {
    return [Array.from(input)];
  }
  const out: T[][] = [];
  for (let i = 0; i < input.length; i += size) {
    out.push(input.slice(i, i + size));
  }
  return out;
}
