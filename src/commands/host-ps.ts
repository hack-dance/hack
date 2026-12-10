import { resolve } from "node:path";
import { defineCommand, withHandler } from "../cli/command.ts";
import { optJson, optProject } from "../cli/options.ts";
import {
  type ObservedProcess,
  observeHostCommand,
  readHostCommandRecords,
  readObservedProcesses,
  reconcileHostCommandRecords,
} from "../lib/host-command-observation.ts";
import {
  type LifecycleStateEntry,
  readLifecycleState,
} from "../lib/lifecycle-runtime.ts";
import { inspectLifecycleSupervisor } from "../lib/lifecycle-supervisor.ts";
import { resolvePersistedLifecycleProcessGroupIds } from "../lib/project-lifecycle-processes.ts";
import { inspectLifecycleSession } from "../lib/project-lifecycle-sessions.ts";
import {
  type ProjectsRegistry,
  readProjectsRegistry,
} from "../lib/projects-registry.ts";
import { getMuxBackends } from "../mux/mux-resolver.ts";
import { display } from "../ui/display.ts";

const spec = defineCommand({
  name: "ps",
  summary:
    "Inspect host command lifetimes, CPU and lifecycle ownership (read-only)",
  group: "Integrations",
  options: [optProject, optJson],
  positionals: [],
  subcommands: [],
} as const);

export const hostPsCommand = withHandler(spec, async ({ args }) => {
  const [rawRecords, registry] = await Promise.all([
    readHostCommandRecords({ reconcile: false }),
    readProjectsRegistry(),
  ]);
  const snapshot = await readObservedProcesses();
  const records = await reconcileHostCommandRecords({
    records: rawRecords,
    snapshot,
  });
  const filter = args.options.project;
  const commands = records
    .filter((record) => !filter || record.project === filter)
    .map((record) => observeHostCommand(record, snapshot));
  const lifecycle = await readLifecycleObservations({
    registry,
    filter,
    snapshot,
  });
  if (args.options.json) {
    process.stdout.write(
      `${JSON.stringify({ generatedAt: new Date().toISOString(), snapshotAvailable: snapshot !== null, commands, lifecycle }, null, 2)}\n`
    );
    return 0;
  }
  await display.table({
    columns: [
      "Project",
      "Executable",
      "PID",
      "Lifetime",
      "State",
      "Elapsed (s)",
      "CPU (s)",
      "PGID",
    ],
    rows: commands.map((row) => [
      row.project,
      row.executable,
      row.child.pid,
      row.lifetime,
      row.status,
      (row.elapsedMs / 1000).toFixed(1),
      formatCpuSeconds(row.liveCpuTimeMs ?? row.cpuTimeMs),
      row.processGroupId ?? "shared",
    ]),
  });
  if (lifecycle.length) {
    await display.table({
      columns: ["Project", "Session", "Lifetime", "Ownership"],
      rows: lifecycle.map((row) => [
        String(row.project),
        String(row.session),
        "persistent",
        String(row.ownership),
      ]),
    });
  }
  return 0;
});

export async function readLifecycleObservations({
  registry,
  filter,
  snapshot,
}: {
  readonly registry: ProjectsRegistry;
  readonly filter: string | undefined;
  readonly snapshot: readonly ObservedProcess[] | null;
}): Promise<Record<string, unknown>[]> {
  const lifecycle: Record<string, unknown>[] = [];
  const directories = new Map<
    string,
    { readonly root: string; readonly name: string }
  >();
  for (const project of registry.projects.filter(
    (project) => !filter || project.name === filter
  )) {
    directories.set(project.projectDir, {
      root: project.repoRoot,
      name: project.name,
    });
    for (const worktree of project.worktrees ?? []) {
      directories.set(resolve(worktree.path, project.projectDirName), {
        root: worktree.path,
        name: project.name,
      });
    }
  }
  for (const [projectDir, project] of directories) {
    const projectRoot = project.root;
    let entries: readonly LifecycleStateEntry[];
    try {
      entries = await readLifecycleState({ projectDir });
    } catch {
      lifecycle.push({
        project: project.name,
        projectRoot,
        session: null,
        ownership: "unknown",
        status: "unknown",
        reason: "state_unreadable",
        attention: "state_unreadable",
      });
      continue;
    }
    for (const entry of entries) {
      lifecycle.push(
        await observeLifecycleEntry({
          entry,
          projectDir,
          projectRoot,
          snapshot,
        })
      );
    }
  }
  return lifecycle;
}
async function observeLifecycleEntry({
  entry,
  projectDir,
  projectRoot,
  snapshot,
}: {
  readonly entry: LifecycleStateEntry;
  readonly projectDir: string;
  readonly projectRoot: string;
  readonly snapshot: readonly ObservedProcess[] | null;
}): Promise<Record<string, unknown>> {
  if (entry.backend === "supervisor") {
    return await observeSupervisorLifecycleEntry({
      entry,
      projectDir,
      projectRoot,
    });
  }
  const backends = getMuxBackends();
  const backend = backends.get(entry.backend);
  const inspection = backend
    ? await inspectLifecycleSession({
        backend,
        entry,
        expectedSessionName: entry.sessionName,
        expectedProjectRoot: projectRoot,
        expectedDefinitionHash: entry.definitionHash ?? "",
      }).catch(() => null)
    : null;
  const owned =
    inspection?.classification === "owned-healthy" ||
    inspection?.classification === "owned-stale" ||
    inspection?.classification === "legacy-owned";
  const groups =
    owned && snapshot
      ? resolvePersistedLifecycleProcessGroupIds({
          lifecycleEntry: entry,
          snapshot,
        })
      : [];
  const members =
    snapshot?.filter((row) => groups.includes(row.processGroupId)) ?? [];
  return {
    project: entry.projectName,
    projectRoot,
    branch: entry.branch,
    session: entry.sessionName,
    backend: entry.backend,
    lifetime: "persistent",
    ownership: inspection?.classification ?? "unknown",
    definitionSource: "persisted",
    processGroupIds: groups,
    observedPids: members.map((row) => row.pid),
    liveCpuTimeMs:
      owned && snapshot
        ? members.reduce((sum, row) => sum + row.cpuTimeMs, 0)
        : null,
    liveRssBytes:
      owned && snapshot
        ? members.reduce((sum, row) => sum + row.rssBytes, 0)
        : null,
    elapsedMs: members.length
      ? Math.max(...members.map((row) => row.elapsedMs))
      : null,
    attention: lifecycleAttention(inspection?.classification),
  };
}

/** Read native session ownership without interpreting it as a mux session. */
export async function observeSupervisorLifecycleEntry(opts: {
  readonly entry: LifecycleStateEntry;
  readonly projectDir: string;
  readonly projectRoot: string;
  readonly inspect?: typeof inspectLifecycleSupervisor;
}): Promise<Record<string, unknown>> {
  const base = {
    project: opts.entry.projectName,
    projectRoot: opts.projectRoot,
    branch: opts.entry.branch,
    session: opts.entry.sessionName,
    backend: "supervisor",
    lifetime: "persistent",
    definitionSource: "persisted",
    // The generic host snapshot does not include session IDs, so it cannot
    // qualify every group or descendant after a command changes groups.
    processGroupIds: [],
    observedPids: [],
    liveCpuTimeMs: null,
    liveRssBytes: null,
    elapsedMs: null,
  };
  if (!opts.entry.ownershipToken) {
    return { ...base, ownership: "unknown", attention: "ownership_unverified" };
  }
  try {
    const receipt = await (opts.inspect ?? inspectLifecycleSupervisor)({
      projectDir: opts.projectDir,
      composeProject: opts.entry.composeProject,
      ownershipToken: opts.entry.ownershipToken,
    });
    if (
      receipt.outcome !== "observed" ||
      receipt.unknownProcessNames.length > 0
    ) {
      return {
        ...base,
        ownership: "unknown",
        attention: "ownership_unverified",
      };
    }
    const live = new Set(receipt.liveProcessNames);
    return {
      ...base,
      ownership: live.size > 0 ? "owned-healthy" : "absent",
      sessionIds: receipt.processes
        .filter((process) => live.has(process.name))
        .map((process) => process.processGroupId),
      attention: live.size > 0 ? null : "session_absent_review_state",
    };
  } catch {
    return { ...base, ownership: "unknown", attention: "ownership_unverified" };
  }
}

function lifecycleAttention(classification: string | undefined): string | null {
  if (classification === "absent") {
    return "session_absent_review_state";
  }
  return classification === "foreign" ? "ownership_unverified" : null;
}

function formatCpuSeconds(value: number | null): string {
  return value === null ? "n/a" : (value / 1000).toFixed(2);
}
