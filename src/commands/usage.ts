import { resolve } from "node:path";
import type { CommandArgs, CommandHandlerFor } from "../cli/command.ts";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { optJson, optPath, optProject } from "../cli/options.ts";
import { resolveRegisteredProjectOption } from "../cli/project-selector.ts";
import { GLOBAL_CLOUDFLARE_DIR_NAME } from "../constants.ts";
import { readControlPlaneConfig } from "../control-plane/sdk/config.ts";
import { resolveDaemonPaths } from "../daemon/paths.ts";
import { readDaemonPid } from "../daemon/process.ts";
import { emitCliResult, errorResult, okResult } from "../lib/cli-result.ts";
import { resolveComposeProjectName } from "../lib/compose-project-name.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import {
  type HostCommandRecord,
  type ObservedProcess,
  observeHostCommand,
  readHostCommandRecords,
  readObservedProcesses,
  reconcileHostCommandRecords,
} from "../lib/host-command-observation.ts";
import { parseJsonLines } from "../lib/json-lines.ts";
import { MACHINE_SCHEMAS } from "../lib/machine-output.ts";
import { MissingProjectContextError } from "../lib/missing-project-error.ts";
import {
  findProjectContext,
  readProjectConfig,
  sanitizeProjectSlug,
} from "../lib/project.ts";
import type {
  RuntimeContainer,
  RuntimeProject,
} from "../lib/runtime-projects.ts";
import { readRuntimeProjects } from "../lib/runtime-projects.ts";
import { exec } from "../lib/shell.ts";
import { display } from "../ui/display.ts";

/** Regex to parse ps output line: pid, cpu%, rss, command. */
const PROCESS_LINE_PATTERN = /^(\d+)\s+([\d.]+)\s+(\d+)\s+(.*)$/;

/** Regex to extract numeric percent value (e.g., "12.5%"). */
const PERCENT_PATTERN = /-?\d+(?:\.\d+)?/;

/** Regex to parse byte value with optional unit (e.g., "1.5 GiB"). */
const BYTES_PATTERN = /^(-?\d+(?:\.\d+)?)\s*([A-Za-z]+)?$/;

const optIncludeGlobal = defineOption({
  name: "includeGlobal",
  type: "boolean",
  long: "--include-global",
  description:
    "Include global infra projects under ~/.hack (e.g. logging stack)",
} as const);

const optWatch = defineOption({
  name: "watch",
  type: "boolean",
  long: "--watch",
  description: "Refresh usage continuously",
} as const);

const optInterval = defineOption({
  name: "interval",
  type: "number",
  long: "--interval",
  description: "Refresh interval (ms) for --watch",
} as const);

const optNoHost = defineOption({
  name: "noHost",
  type: "boolean",
  long: "--no-host",
  description: "Skip host process metrics",
} as const);

const optDetails = defineOption({
  name: "details",
  type: "boolean",
  long: "--details",
  description: "Show per-container usage and mount types",
} as const);

const optByService = defineOption({
  name: "byService",
  type: "boolean",
  long: "--by-service",
  description:
    "With --json, report one project's usage per service (use --path or --project)",
} as const);

/** Schema id of `hack usage --json --by-service`; see docs/reference/usage-by-service.md. */
export const USAGE_BY_SERVICE_SCHEMA = MACHINE_SCHEMAS.usageByService;

const options = [
  optProject,
  optPath,
  optByService,
  optDetails,
  optIncludeGlobal,
  optWatch,
  optInterval,
  optNoHost,
  optJson,
] as const;
const positionals = [] as const;

const spec = defineCommand({
  name: "usage",
  summary: "Show resource usage across running projects",
  group: "Global",
  options,
  positionals,
  subcommands: [],
  expandInRootHelp: true,
} as const);

type UsageArgs = CommandArgs<typeof options, typeof positionals>;

const handleUsage: CommandHandlerFor<typeof spec> = async ({
  ctx,
  args,
}): Promise<number> => {
  if (args.options.watch && args.options.json) {
    throw new CliUsageError("--json is not supported with --watch.");
  }
  if (args.options.byService) {
    return await runUsageByService({ cwd: ctx.cwd, options: args.options });
  }
  if (args.options.path !== undefined) {
    throw new CliUsageError("--path is supported only with --by-service.");
  }

  const filter = resolveUsageFilter({ projectOpt: args.options.project });
  const includeGlobal = args.options.includeGlobal === true;
  const includeHost = args.options.noHost !== true;
  const controlPlane = await readControlPlaneConfig({});
  const usageConfig = controlPlane.config.usage;
  const watchIntervalMs = resolveIntervalMs({
    cliValue: args.options.interval,
    configValue: usageConfig.watchIntervalMs,
  });

  if (args.options.watch) {
    await runUsageWatch({
      filter,
      includeGlobal,
      includeHost,
      intervalMs: watchIntervalMs,
      historySize: usageConfig.historySize,
      details: args.options.details === true,
    });
    return 0;
  }

  return await runUsageOnce({
    args,
    filter,
    includeGlobal,
    includeHost,
  });
};

export const usageCommand = withHandler(spec, handleUsage);

type HostProcessSample = {
  readonly name: string;
  readonly pid: number;
  readonly cpuPercent: number | null;
  readonly memBytes: number | null;
};

type DockerStatsSample = {
  readonly containerId: string | null;
  readonly cpuPercent: number | null;
  readonly memUsedBytes: number | null;
  readonly memLimitBytes: number | null;
  readonly memPercent: number | null;
  readonly netInputBytes: number | null;
  readonly netOutputBytes: number | null;
  readonly blockInputBytes: number | null;
  readonly blockOutputBytes: number | null;
  readonly ioCounterErrorBytes?: {
    readonly netInput: number | null;
    readonly netOutput: number | null;
    readonly blockInput: number | null;
    readonly blockOutput: number | null;
  };
  readonly pids: number | null;
};

type UsageProjectRow = {
  readonly project: string;
  readonly cpuPercent: number | null;
  readonly memUsedBytes: number | null;
  readonly memLimitBytes: number | null;
  readonly memPercent: number | null;
  readonly netInputBytes: number | null;
  readonly netOutputBytes: number | null;
  readonly blockInputBytes: number | null;
  readonly blockOutputBytes: number | null;
  readonly pids: number | null;
  readonly containers: number;
};

type ContainerUsageRow = DockerStatsSample & {
  readonly project: string;
  readonly service: string;
  readonly name: string;
  readonly mounts: RuntimeContainer["mounts"];
  readonly configuredMemoryLimitBytes: number | null;
  readonly startedAt: string | null;
};

type UsageReport = {
  readonly containerDetails?: readonly ContainerUsageRow[];
  readonly projects: readonly UsageProjectRow[];
  readonly total: UsageProjectRow | null;
};

type HostUsageRow = {
  readonly name: string;
  readonly cpuPercent: number | null;
  readonly memBytes: number | null;
  readonly processes: number;
  readonly pids: readonly number[];
};

type HostUsageReport = {
  readonly rows: readonly HostUsageRow[];
  readonly total: HostUsageRow | null;
};

type ContainerIndex = {
  readonly containerById: ReadonlyMap<string, RuntimeContainer>;
  readonly containerIds: readonly string[];
  readonly projectByContainer: ReadonlyMap<string, string>;
};

type UsageSnapshot = {
  readonly report: UsageReport;
  readonly host: HostUsageReport;
  readonly errors: readonly string[];
  readonly timestamp: Date;
};

async function runUsageWatch(opts: {
  readonly filter: string | null;
  readonly includeGlobal: boolean;
  readonly includeHost: boolean;
  readonly intervalMs: number;
  readonly historySize: number;
  readonly details: boolean;
}): Promise<void> {
  let running = true;
  const cpuHistory: Array<number | null> = [];
  const memHistory: Array<number | null> = [];
  const onSigint = () => {
    running = false;
  };
  process.on("SIGINT", onSigint);

  try {
    while (running) {
      const snapshot = await resolveUsageSnapshot({
        filter: opts.filter,
        includeGlobal: opts.includeGlobal,
        includeHost: opts.includeHost,
      });

      const totalCpu = snapshot.report.total?.cpuPercent ?? null;
      const totalMem = snapshot.report.total?.memPercent ?? null;
      pushHistory(cpuHistory, totalCpu, opts.historySize);
      pushHistory(memHistory, totalMem, opts.historySize);

      const output = renderUsageSnapshot({
        snapshot,
        details: opts.details,
        intervalMs: opts.intervalMs,
        cpuHistory,
        memHistory,
      });
      clearScreen();
      process.stdout.write(output);
      if (!output.endsWith("\n")) {
        process.stdout.write("\n");
      }
      if (!running) {
        break;
      }
      await sleep({ ms: opts.intervalMs });
    }
  } finally {
    process.off("SIGINT", onSigint);
  }
}

async function resolveUsageSnapshot(opts: {
  readonly filter: string | null;
  readonly includeGlobal: boolean;
  readonly includeHost: boolean;
}): Promise<UsageSnapshot> {
  const runtimeResult = await readRuntimeProjects({
    includeGlobal: opts.includeGlobal,
  });
  const runtime = runtimeResult.ok ? runtimeResult.runtime : [];
  const filtered = opts.filter
    ? runtime.filter(
        (project) =>
          project.project === opts.filter ||
          project.project.startsWith(`${opts.filter}--`)
      )
    : runtime;
  const index = buildContainerIndex({ projects: filtered });
  const host = opts.includeHost
    ? await readHostUsage({ filter: opts.filter })
    : { rows: [], total: null };
  const errors: string[] = [];
  if (!runtimeResult.ok) {
    errors.push(runtimeResult.error ?? "Docker runtime is not responding.");
  }

  let report: UsageReport = { projects: [], total: null };
  if (index.containerIds.length > 0) {
    const stats = await readDockerStats({ containerIds: index.containerIds });
    if (stats.ok) {
      report = buildUsageReport({
        projects: filtered,
        samples: stats.samples,
        index,
      });
    } else {
      errors.push(stats.error);
    }
  }

  return {
    report,
    host,
    errors,
    timestamp: new Date(),
  };
}

function formatContainerMounts(mounts: RuntimeContainer["mounts"]): string {
  return (
    mounts.map((mount) => `${mount.type}:${mount.destination}`).join(", ") ||
    "none"
  );
}

function appendContainerDetails(
  lines: string[],
  snapshot: UsageSnapshot
): void {
  if (snapshot.report.containerDetails?.length) {
    lines.push(
      "",
      "Containers",
      renderTable({
        columns: ["Container", "CPU", "Memory", "PIDs", "Mounts"],
        rows: snapshot.report.containerDetails.map((row) => [
          row.name,
          formatPercent({ percent: row.cpuPercent }),
          formatBytesMaybe({ bytes: row.memUsedBytes }),
          String(row.pids ?? "n/a"),
          formatContainerMounts(row.mounts),
        ]),
      })
    );
  }
}

function appendUsageErrors(lines: string[], errors: readonly string[]): void {
  if (errors.length > 0) {
    lines.push("", "Errors:", ...errors.map((error) => `- ${error}`));
  }
}

function renderUsageSnapshot(opts: {
  readonly snapshot: UsageSnapshot;
  readonly intervalMs: number;
  readonly cpuHistory: readonly (number | null)[];
  readonly memHistory: readonly (number | null)[];
  readonly details: boolean;
}): string {
  const lines: string[] = [];
  lines.push(
    `hack usage --watch (interval ${opts.intervalMs}ms)  ${opts.snapshot.timestamp.toISOString()}`
  );
  appendUsageErrors(lines, opts.snapshot.errors);

  if (opts.snapshot.report.projects.length > 0) {
    lines.push("");
    lines.push("Projects");
    lines.push(
      renderTable({
        columns: ["Project", "CPU", "Memory", "PIDs", "Containers"],
        rows: opts.snapshot.report.projects.map((project) => [
          project.project,
          formatPercent({ percent: project.cpuPercent }),
          formatMemoryLabel({
            used: project.memUsedBytes,
            limit: project.memLimitBytes,
            percent: project.memPercent,
          }),
          project.pids !== null ? String(project.pids) : "n/a",
          String(project.containers),
        ]),
      })
    );
  } else {
    lines.push("");
    lines.push("Projects: none");
  }

  if (opts.details) {
    appendContainerDetails(lines, opts.snapshot);
  }
  if (opts.snapshot.host.rows.length > 0) {
    lines.push("");
    lines.push("Host processes");
    lines.push(
      renderTable({
        columns: ["Host", "CPU", "Memory", "PIDs", "Processes"],
        rows: opts.snapshot.host.rows.map((row) => [
          row.name,
          formatPercent({ percent: row.cpuPercent }),
          formatBytesMaybe({ bytes: row.memBytes }),
          row.pids.length > 0 ? row.pids.join(",") : "n/a",
          String(row.processes),
        ]),
      })
    );
  } else if (opts.snapshot.report.projects.length === 0) {
    lines.push("");
    lines.push("Host processes: none");
  }

  if (opts.snapshot.report.total || opts.snapshot.host.total) {
    lines.push("");
    lines.push("Totals");
    if (opts.snapshot.report.total) {
      lines.push(
        `Containers: CPU ${formatPercent({ percent: opts.snapshot.report.total.cpuPercent })} | Memory ${formatMemoryLabel(
          {
            used: opts.snapshot.report.total.memUsedBytes,
            limit: opts.snapshot.report.total.memLimitBytes,
            percent: opts.snapshot.report.total.memPercent,
          }
        )} | PIDs ${opts.snapshot.report.total.pids ?? "n/a"}`
      );
    }
    if (opts.snapshot.host.total) {
      lines.push(
        `Host: CPU ${formatPercent({ percent: opts.snapshot.host.total.cpuPercent })} | Memory ${formatBytesMaybe(
          {
            bytes: opts.snapshot.host.total.memBytes,
          }
        )} | Processes ${opts.snapshot.host.total.processes}`
      );
    }
  }

  if (opts.cpuHistory.length > 0 || opts.memHistory.length > 0) {
    lines.push("");
    lines.push("Trends (most recent right)");
    if (opts.cpuHistory.length > 0) {
      lines.push(
        `CPU: ${renderSparkline({ values: opts.cpuHistory })} ${formatPercent({
          percent: opts.cpuHistory.at(-1) ?? null,
        })}`
      );
    }
    if (opts.memHistory.length > 0) {
      lines.push(
        `MEM: ${renderSparkline({ values: opts.memHistory })} ${formatPercent({
          percent: opts.memHistory.at(-1) ?? null,
        })}`
      );
    }
  }

  return lines.join("\n");
}

function renderTable(opts: {
  readonly columns: readonly string[];
  readonly rows: readonly (readonly string[])[];
}): string {
  const widths = opts.columns.map((col, i) => {
    const cellMax = Math.max(
      0,
      ...opts.rows.map((row) => (row[i] ?? "").length)
    );
    return Math.max(col.length, cellMax);
  });
  const pad = (value: string, width: number) =>
    value.length >= width ? value : value + " ".repeat(width - value.length);
  const header = opts.columns
    .map((col, i) => pad(col, widths[i] ?? col.length))
    .join("  ");
  const sep = widths.map((width) => "-".repeat(Math.max(1, width))).join("  ");
  const body = opts.rows.map((row) =>
    row.map((cell, i) => pad(cell, widths[i] ?? 0)).join("  ")
  );
  return [header, sep, ...body].join("\n");
}

function renderSparkline(opts: {
  readonly values: readonly (number | null)[];
}): string {
  const symbols = [" ", ".", "-", "=", "#"];
  return opts.values
    .map((value) => {
      if (value === null || !Number.isFinite(value)) {
        return " ";
      }
      const clamped = Math.max(0, Math.min(100, value));
      const idx = Math.round((clamped / 100) * (symbols.length - 1));
      return symbols[idx] ?? " ";
    })
    .join("");
}

function pushHistory(
  target: Array<number | null>,
  value: number | null,
  maxSize: number
): void {
  target.push(value);
  if (target.length > maxSize) {
    target.splice(0, target.length - maxSize);
  }
}

function clearScreen(): void {
  process.stdout.write("\x1b[2J\x1b[H");
}

async function sleep(opts: { readonly ms: number }): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, opts.ms));
}

function resolveIntervalMs(opts: {
  readonly cliValue: number | undefined;
  readonly configValue: number;
}): number {
  const raw = opts.cliValue ?? opts.configValue;
  if (!Number.isFinite(raw) || raw <= 0) {
    return 2000;
  }
  return Math.max(250, Math.floor(raw));
}

async function readHostUsage(opts: {
  readonly filter: string | null;
}): Promise<HostUsageReport> {
  const trackedPids = await resolveTrackedPids(opts);
  const samples = await readHostProcessSamples({ trackedPids });
  return buildHostUsageReport({ samples });
}

async function resolveTrackedPids(opts: {
  readonly filter: string | null;
}): Promise<Map<number, string | null>> {
  const tracked = new Map<number, string | null>();
  const daemonPaths = resolveDaemonPaths({});
  const daemonPid = await readDaemonPid({ pidPath: daemonPaths.pidPath });
  if (daemonPid) {
    tracked.set(daemonPid, "hackd");
  }
  const cloudflaredPid = await readPidFile({
    path: resolve(
      resolveGlobalHackDir(),
      GLOBAL_CLOUDFLARE_DIR_NAME,
      "cloudflared.pid"
    ),
  });
  if (cloudflaredPid) {
    tracked.set(cloudflaredPid, "cloudflared");
  }
  const rawRecords = await readHostCommandRecords({ reconcile: false });
  const snapshot = await readObservedProcesses();
  const records = await reconcileHostCommandRecords({
    records: rawRecords,
    snapshot,
  });
  for (const [pid, name] of collectTrackedHostPids({
    records,
    snapshot,
    filter: opts.filter,
  })) {
    tracked.set(pid, name);
  }
  return tracked;
}

function collectTrackedHostPids(opts: {
  readonly records: readonly HostCommandRecord[];
  readonly snapshot: readonly ObservedProcess[] | null;
  readonly filter: string | null;
}): Map<number, string | null> {
  const tracked = new Map<number, string | null>();
  const parents = new Map(
    (opts.snapshot ?? []).map((row) => [row.pid, row.ppid])
  );
  const records = [...opts.records].sort(
    (left, right) =>
      processDepth(right.child.pid, parents) -
      processDepth(left.child.pid, parents)
  );
  for (const record of records) {
    if (record.status !== "running") {
      continue;
    }
    const included =
      opts.filter === null ||
      record.project === opts.filter ||
      record.project.startsWith(`${opts.filter}--`);
    const observed = observeHostCommand(record, opts.snapshot);
    for (const pid of observed.observedPids) {
      if (tracked.has(pid)) {
        continue;
      }
      // Inner command roots take precedence over their enclosing command trees.
      // A null entry also excludes known foreign commands from generic host heuristics.
      tracked.set(
        pid,
        included ? `host:${record.project}:${record.executable}` : null
      );
    }
  }
  return tracked;
}

function processDepth(
  pid: number,
  parents: ReadonlyMap<number, number>
): number {
  const seen = new Set<number>();
  let current = pid;
  while (current > 0 && !seen.has(current)) {
    seen.add(current);
    current = parents.get(current) ?? 0;
  }
  return seen.size;
}

async function readHostProcessSamples(opts: {
  readonly trackedPids: Map<number, string | null>;
}): Promise<HostProcessSample[]> {
  const res = await exec(["ps", "-axo", "pid=,pcpu=,rss=,command="], {
    stdin: "ignore",
  });
  if (res.exitCode !== 0) {
    return [];
  }

  const lines = res.stdout
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  const samples: HostProcessSample[] = [];

  for (const line of lines) {
    const match = line.match(PROCESS_LINE_PATTERN);
    if (!match) {
      continue;
    }
    const pid = Number.parseInt(match[1] ?? "", 10);
    if (!Number.isFinite(pid)) {
      continue;
    }
    const cpuPercent = Number.parseFloat(match[2] ?? "");
    const rssKb = Number.parseInt(match[3] ?? "", 10);
    const command = match[4] ?? "";

    const trackedName = opts.trackedPids.has(pid)
      ? opts.trackedPids.get(pid)
      : resolveHostProcessKind({ command });
    if (!trackedName) {
      continue;
    }

    samples.push({
      name: trackedName,
      pid,
      cpuPercent: Number.isFinite(cpuPercent) ? cpuPercent : null,
      memBytes: Number.isFinite(rssKb) ? rssKb * 1024 : null,
    });
  }

  return samples;
}

function resolveHostProcessKind(opts: {
  readonly command: string;
}): string | null {
  const normalized = opts.command.replaceAll(/\s+/g, " ").toLowerCase();
  if (normalized.includes("cloudflared")) {
    return "cloudflared";
  }
  if (normalized.includes("tailscaled")) {
    return "tailscaled";
  }
  if (normalized.includes(" hack tui")) {
    return "hack tui";
  }
  if (normalized.includes(" hack remote")) {
    return "hack remote";
  }
  if (normalized.includes(" hack logs")) {
    return "log-stream";
  }
  if (normalized.includes(" log-pipe")) {
    return "log-stream";
  }
  return null;
}

function buildHostUsageReport(opts: {
  readonly samples: readonly HostProcessSample[];
}): HostUsageReport {
  if (opts.samples.length === 0) {
    return { rows: [], total: null };
  }

  const grouped = new Map<
    string,
    { cpu: number[]; mem: number[]; pids: number[] }
  >();
  for (const sample of opts.samples) {
    const existing = grouped.get(sample.name) ?? { cpu: [], mem: [], pids: [] };
    if (sample.cpuPercent !== null) {
      existing.cpu.push(sample.cpuPercent);
    }
    if (sample.memBytes !== null) {
      existing.mem.push(sample.memBytes);
    }
    existing.pids.push(sample.pid);
    grouped.set(sample.name, existing);
  }

  const rows: HostUsageRow[] = [];
  for (const [name, bucket] of grouped.entries()) {
    const cpuPercent = sumNullable(bucket.cpu);
    const memBytes = sumNullable(bucket.mem);
    rows.push({
      name,
      cpuPercent,
      memBytes,
      processes: bucket.pids.length,
      pids: bucket.pids,
    });
  }

  rows.sort((a, b) => a.name.localeCompare(b.name));

  const totalCpu = sumNullable(rows.map((row) => row.cpuPercent));
  const totalMem = sumNullable(rows.map((row) => row.memBytes));
  const totalProcesses = rows.reduce((sum, row) => sum + row.processes, 0);
  const totalPids = rows.flatMap((row) => row.pids);

  return {
    rows,
    total: {
      name: "host",
      cpuPercent: totalCpu,
      memBytes: totalMem,
      processes: totalProcesses,
      pids: totalPids,
    },
  };
}

async function readPidFile(opts: {
  readonly path: string;
}): Promise<number | null> {
  const file = Bun.file(opts.path);
  if (!(await file.exists())) {
    return null;
  }
  const text = await file.text();
  const value = Number.parseInt(text.trim(), 10);
  return Number.isFinite(value) ? value : null;
}

function sumNullable(values: readonly (number | null)[]): number | null {
  let total = 0;
  let count = 0;
  for (const value of values) {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      continue;
    }
    total += value;
    count += 1;
  }
  return count === 0 ? null : total;
}

function buildContainerIndex(opts: {
  projects: readonly RuntimeProject[];
}): ContainerIndex {
  const projectByContainer = new Map<string, string>();
  const containerById = new Map<string, RuntimeContainer>();
  const containerIds: string[] = [];
  for (const project of opts.projects) {
    for (const service of project.services.values()) {
      for (const container of service.containers) {
        if (
          !container.id ||
          container.state !== "running" ||
          container.labels?.["hack.lifecycle.process"] === "true"
        ) {
          continue;
        }
        containerIds.push(container.id);
        containerById.set(container.id, container);
        containerById.set(container.id.slice(0, 12), container);
        projectByContainer.set(container.id, project.project);
        if (container.id.length >= 12) {
          projectByContainer.set(container.id.slice(0, 12), project.project);
        }
      }
    }
  }
  return {
    containerById,
    containerIds: [...new Set(containerIds)],
    projectByContainer,
  };
}

async function readDockerStats(opts: {
  containerIds: readonly string[];
}): Promise<
  | { ok: true; samples: DockerStatsSample[]; sampledAtUnixMs: number }
  | { ok: false; error: string }
> {
  const res = await exec(
    [
      "docker",
      "stats",
      "--no-stream",
      "--format",
      "{{json .}}",
      ...opts.containerIds,
    ],
    { stdin: "ignore" }
  );
  const sampledAtUnixMs = Date.now();
  if (res.exitCode !== 0) {
    return { ok: false, error: res.stderr.trim() || "docker stats failed" };
  }

  const samples = parseDockerStatsOutput({ output: res.stdout });
  if (samples.length === 0) {
    return { ok: false, error: "docker stats returned no samples" };
  }
  return { ok: true, samples, sampledAtUnixMs };
}

function parseDockerStatsOutput(opts: {
  readonly output: string;
}): DockerStatsSample[] {
  const samples: DockerStatsSample[] = [];

  for (const line of splitDockerStatsLines({ output: opts.output })) {
    const sample = parseDockerStatsSampleLine({ line });
    if (!sample) {
      continue;
    }
    samples.push(sample);
  }

  return samples;
}

function splitDockerStatsLines(opts: { readonly output: string }): string[] {
  return opts.output
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

function parseDockerStatsSampleLine(opts: {
  readonly line: string;
}): DockerStatsSample | null {
  const parsed = tryParseDockerStatsJson({ line: opts.line });
  if (!parsed) {
    return null;
  }

  const containerId = getString(parsed, "ID") ?? getString(parsed, "Container");
  const cpuPercent = parsePercent({
    value: typeof parsed.CPUPerc === "string" ? parsed.CPUPerc : null,
  });
  const memPercent = parsePercent({
    value: typeof parsed.MemPerc === "string" ? parsed.MemPerc : null,
  });
  const netIo = parseIoPair({
    value: typeof parsed.NetIO === "string" ? parsed.NetIO : null,
  });
  const blockIo = parseIoPair({
    value: typeof parsed.BlockIO === "string" ? parsed.BlockIO : null,
  });
  const memUsageRaw =
    typeof parsed.MemUsage === "string" ? parsed.MemUsage : null;
  const memUsage = parseMemUsage({ raw: memUsageRaw });

  const pids = parseDockerStatsPids({
    value: typeof parsed.PIDs === "string" ? parsed.PIDs : null,
  });

  return {
    containerId,
    cpuPercent,
    memUsedBytes: memUsage.usedBytes,
    memLimitBytes: memUsage.limitBytes,
    memPercent,
    netInputBytes: netIo.input?.bytes ?? null,
    netOutputBytes: netIo.output?.bytes ?? null,
    blockInputBytes: blockIo.input?.bytes ?? null,
    blockOutputBytes: blockIo.output?.bytes ?? null,
    ioCounterErrorBytes: {
      netInput: netIo.input?.errorBytes ?? null,
      netOutput: netIo.output?.errorBytes ?? null,
      blockInput: blockIo.input?.errorBytes ?? null,
      blockOutput: blockIo.output?.errorBytes ?? null,
    },
    pids,
  };
}

function tryParseDockerStatsJson(opts: {
  readonly line: string;
}): Record<string, unknown> | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(opts.line);
  } catch {
    return null;
  }
  return isRecord(parsed) ? parsed : null;
}

function parseMemUsage(opts: { readonly raw: string | null }): {
  readonly usedBytes: number | null;
  readonly limitBytes: number | null;
} {
  if (!opts.raw) {
    return { usedBytes: null, limitBytes: null };
  }

  const [usedRaw = "", limitRaw = ""] = opts.raw
    .split("/")
    .map((part) => part.trim());
  return {
    usedBytes: parseBytes({ value: usedRaw.length > 0 ? usedRaw : null }),
    limitBytes: parseBytes({ value: limitRaw.length > 0 ? limitRaw : null }),
  };
}

function parseDockerStatsPids(opts: {
  readonly value: string | null;
}): number | null {
  const parsed = opts.value ? Number.parseInt(opts.value, 10) : Number.NaN;
  return Number.isFinite(parsed) ? parsed : null;
}

function resolveUsageFilter(opts: {
  readonly projectOpt: unknown;
}): string | null {
  return typeof opts.projectOpt === "string"
    ? sanitizeProjectSlug(opts.projectOpt)
    : null;
}

async function runUsageOnce(opts: {
  readonly args: UsageArgs;
  readonly filter: string | null;
  readonly includeGlobal: boolean;
  readonly includeHost: boolean;
}): Promise<number> {
  const runtimeResult = await readRuntimeProjects({
    includeGlobal: opts.includeGlobal,
  });
  const runtime = runtimeResult.ok ? runtimeResult.runtime : [];
  const filtered = opts.filter
    ? runtime.filter(
        (project) =>
          project.project === opts.filter ||
          project.project.startsWith(`${opts.filter}--`)
      )
    : runtime;
  const index = buildContainerIndex({ projects: filtered });
  const hostReport = opts.includeHost
    ? await readHostUsage({ filter: opts.filter })
    : { rows: [], total: null };
  const stats =
    index.containerIds.length === 0
      ? { ok: true as const, samples: [], sampledAtUnixMs: null }
      : await readDockerStats({ containerIds: index.containerIds });

  if (!runtimeResult.ok) {
    return await renderRuntimeUnavailable({
      args: opts.args,
      runtimeError: runtimeResult.error ?? "Docker runtime is not responding.",
      hostReport,
    });
  }

  if (!stats.ok) {
    return await renderStatsError({
      args: opts.args,
      error: stats.error,
      runtimeOk: runtimeResult.ok,
      runtimeError: runtimeResult.error,
      hostReport,
    });
  }

  const report = buildUsageReport({
    projects: filtered,
    samples: stats.samples,
    index,
    startsAfterSample:
      opts.args.options.json === true && opts.args.options.details === true
        ? await readSampleStartTimes({ samples: stats.samples, index })
        : undefined,
  });

  if (report.projects.length === 0 && hostReport.rows.length === 0) {
    return await renderNoSamples({
      args: opts.args,
      runtimeOk: runtimeResult.ok,
      runtimeError: runtimeResult.error,
    });
  }

  return await renderUsageSuccess({
    args: opts.args,
    report,
    sampledAtUnixMs: stats.sampledAtUnixMs,
    hostReport,
    runtimeOk: runtimeResult.ok,
    runtimeError: runtimeResult.error,
  });
}

async function renderRuntimeUnavailable(opts: {
  readonly args: UsageArgs;
  readonly runtimeError: string;
  readonly hostReport: HostUsageReport;
}): Promise<number> {
  if (opts.args.options.json === true) {
    writeJson({
      payload: {
        projects: [],
        total: null,
        host: opts.hostReport.rows,
        host_total: opts.hostReport.total,
        runtime_ok: false,
        runtime_error: opts.runtimeError,
      },
    });
    return 1;
  }

  await display.panel({
    title: "Runtime unavailable",
    tone: "error",
    lines: [opts.runtimeError],
  });
  await renderHostUsageTable({ hostReport: opts.hostReport });
  return 1;
}

async function renderStatsError(opts: {
  readonly args: UsageArgs;
  readonly error: string;
  readonly runtimeOk: boolean;
  readonly runtimeError: string | null;
  readonly hostReport: HostUsageReport;
}): Promise<number> {
  if (opts.args.options.json === true) {
    writeJson({
      payload: {
        projects: [],
        total: null,
        host: opts.hostReport.rows,
        host_total: opts.hostReport.total,
        error: opts.error,
        runtime_ok: opts.runtimeOk,
        runtime_error: opts.runtimeError,
      },
    });
    return 1;
  }

  await display.panel({
    title: "Usage",
    tone: "error",
    lines: [opts.error],
  });
  await renderHostUsageTable({ hostReport: opts.hostReport });
  return 1;
}

async function renderNoSamples(opts: {
  readonly args: UsageArgs;
  readonly runtimeOk: boolean;
  readonly runtimeError: string | null;
}): Promise<number> {
  if (opts.args.options.json === true) {
    writeJson({
      payload: {
        projects: [],
        total: null,
        host: [],
        host_total: null,
        warning: "no_usage_samples",
        runtime_ok: opts.runtimeOk,
        runtime_error: opts.runtimeError,
      },
    });
    return 0;
  }

  await display.panel({
    title: "Usage",
    tone: "info",
    lines: ["No running containers or host processes found."],
  });
  return 0;
}

async function renderUsageSuccess(opts: {
  readonly args: UsageArgs;
  readonly report: UsageReport;
  readonly sampledAtUnixMs: number | null;
  readonly hostReport: HostUsageReport;
  readonly runtimeOk: boolean;
  readonly runtimeError: string | null;
}): Promise<number> {
  if (opts.args.options.json === true) {
    writeJson({
      payload: {
        ...(opts.args.options.details
          ? {
              containers: opts.report.containerDetails ?? [],
              sampledAtUnixMs: opts.sampledAtUnixMs,
            }
          : {}),
        projects: opts.report.projects,
        total: opts.report.total,
        host: opts.hostReport.rows,
        host_total: opts.hostReport.total,
        runtime_ok: opts.runtimeOk,
        runtime_error: opts.runtimeError,
      },
    });
    return 0;
  }

  if (opts.args.options.details) {
    await display.table({
      columns: ["Container", "CPU", "Memory", "PIDs", "Mounts"],
      rows: (opts.report.containerDetails ?? []).map((row) => [
        row.name,
        formatPercent({ percent: row.cpuPercent }),
        formatBytesMaybe({ bytes: row.memUsedBytes }),
        row.pids ?? "n/a",
        formatContainerMounts(row.mounts),
      ]),
    });
  }
  await renderProjectUsageTable({ report: opts.report });
  await renderHostUsageTable({ hostReport: opts.hostReport });
  await renderTotalUsagePanels({
    report: opts.report,
    hostReport: opts.hostReport,
  });
  return 0;
}

function writeJson(opts: { readonly payload: unknown }): void {
  process.stdout.write(`${JSON.stringify(opts.payload, null, 2)}\n`);
}

async function renderProjectUsageTable(opts: {
  readonly report: UsageReport;
}): Promise<void> {
  if (opts.report.projects.length === 0) {
    return;
  }

  await display.table({
    columns: ["Project", "CPU", "Memory", "PIDs", "Containers"],
    rows: opts.report.projects.map((project) => [
      project.project,
      formatPercent({ percent: project.cpuPercent }),
      formatMemoryLabel({
        used: project.memUsedBytes,
        limit: project.memLimitBytes,
        percent: project.memPercent,
      }),
      project.pids !== null ? String(project.pids) : "n/a",
      String(project.containers),
    ]),
  });
}

async function renderHostUsageTable(opts: {
  readonly hostReport: HostUsageReport;
}): Promise<void> {
  if (opts.hostReport.rows.length === 0) {
    return;
  }

  await display.table({
    columns: ["Host", "CPU", "Memory", "PIDs", "Processes"],
    rows: opts.hostReport.rows.map((row) => [
      row.name,
      formatPercent({ percent: row.cpuPercent }),
      formatBytesMaybe({ bytes: row.memBytes }),
      row.pids.length > 0 ? row.pids.join(",") : "n/a",
      String(row.processes),
    ]),
  });
}

async function renderTotalUsagePanels(opts: {
  readonly report: UsageReport;
  readonly hostReport: HostUsageReport;
}): Promise<void> {
  if (opts.report.total) {
    await display.panel({
      title: "Total",
      tone: "info",
      lines: [
        `CPU: ${formatPercent({ percent: opts.report.total.cpuPercent })}`,
        `Memory: ${formatMemoryLabel({
          used: opts.report.total.memUsedBytes,
          limit: opts.report.total.memLimitBytes,
          percent: opts.report.total.memPercent,
        })}`,
        `PIDs: ${opts.report.total.pids ?? "n/a"}`,
        `Containers: ${opts.report.total.containers}`,
      ],
    });
  }

  if (opts.hostReport.total) {
    await display.panel({
      title: "Host total",
      tone: "info",
      lines: [
        `CPU: ${formatPercent({ percent: opts.hostReport.total.cpuPercent })}`,
        `Memory: ${formatBytesMaybe({ bytes: opts.hostReport.total.memBytes })}`,
        `Processes: ${opts.hostReport.total.processes}`,
      ],
    });
  }
}

async function readSampleStartTimes(opts: {
  readonly samples: readonly DockerStatsSample[];
  readonly index: ContainerIndex;
}): Promise<ReadonlyMap<string, string>> {
  const ids = new Set<string>();
  for (const sample of opts.samples) {
    const container = sample.containerId
      ? opts.index.containerById.get(sample.containerId)
      : undefined;
    if (container?.observation?.startedAt) {
      ids.add(container.id);
    }
  }
  if (ids.size === 0) {
    return new Map();
  }
  // Certify the container run around the sample, without asking for full
  // inspect data again. Failure leaves the point usable without I/O rates.
  const result = await exec(
    [
      "docker",
      "inspect",
      "--type",
      "container",
      "--format",
      '{"id":{{json .Id}},"startedAt":{{json .State.StartedAt}}}',
      ...ids,
    ],
    { stdin: "ignore", timeoutMs: 3000 }
  ).catch(() => null);
  return parseSampleStartTimes({ output: result?.stdout ?? "", ids });
}

// Docker can print complete lines for survivors and still exit nonzero
// when another requested container disappeared.
function parseSampleStartTimes(opts: {
  readonly output: string;
  readonly ids: ReadonlySet<string>;
}): ReadonlyMap<string, string> {
  const starts = new Map<string, string>();
  for (const row of parseJsonLines(opts.output)) {
    const id = getString(row, "id");
    const startedAt = getString(row, "startedAt");
    if (id && startedAt) {
      const shortId = id.slice(0, 12);
      if (opts.ids.has(id)) {
        starts.set(id, startedAt);
      }
      if (opts.ids.has(shortId)) {
        starts.set(shortId, startedAt);
      }
    }
  }
  return starts;
}

function buildUsageReport(opts: {
  readonly projects: readonly RuntimeProject[];
  readonly samples: readonly DockerStatsSample[];
  readonly index: ContainerIndex;
  readonly startsAfterSample?: ReadonlyMap<string, string>;
}): UsageReport {
  const projectSamples = new Map<string, DockerStatsSample[]>();
  for (const sample of opts.samples) {
    if (!sample.containerId) {
      continue;
    }
    const project = opts.index.projectByContainer.get(sample.containerId);
    if (!project) {
      continue;
    }
    const existing = projectSamples.get(project) ?? [];
    projectSamples.set(project, [...existing, sample]);
  }

  const projects: UsageProjectRow[] = [];
  for (const project of opts.projects) {
    const samples = projectSamples.get(project.project) ?? [];
    if (samples.length === 0) {
      continue;
    }
    const aggregate = aggregateDockerStats({ samples });
    if (!aggregate) {
      continue;
    }
    projects.push({
      project: project.project,
      containers: samples.length,
      ...aggregate,
    });
  }

  const totalAggregate = aggregateDockerStats({ samples: opts.samples });
  const total = totalAggregate
    ? {
        project: "total",
        containers: opts.samples.length,
        ...totalAggregate,
      }
    : null;

  const containerDetails = opts.samples.flatMap((sample) => {
    const container = sample.containerId
      ? opts.index.containerById.get(sample.containerId)
      : null;
    const startedAt = container?.observation?.startedAt;
    return container
      ? [
          {
            ...sample,
            project: container.project,
            service: container.service,
            name: container.name,
            mounts: container.mounts,
            configuredMemoryLimitBytes:
              container.configuredMemoryLimitBytes ?? null,
            startedAt:
              startedAt &&
              opts.startsAfterSample?.get(container.id) === startedAt
                ? startedAt
                : null,
          },
        ]
      : [];
  });
  return {
    projects,
    total,
    containerDetails,
  };
}

function aggregateDockerStats(opts: {
  readonly samples: readonly DockerStatsSample[];
}): Omit<UsageProjectRow, "project" | "containers"> | null {
  if (opts.samples.length === 0) {
    return null;
  }

  const cpuPercent = sumNullable(
    opts.samples.map((sample) => sample.cpuPercent)
  );
  const memUsedBytes = sumNullable(
    opts.samples.map((sample) => sample.memUsedBytes)
  );
  const memLimitBytes = sumNullable(
    opts.samples.map((sample) => sample.memLimitBytes)
  );
  const netInputBytes = sumNullable(
    opts.samples.map((sample) => sample.netInputBytes)
  );
  const netOutputBytes = sumNullable(
    opts.samples.map((sample) => sample.netOutputBytes)
  );
  const blockInputBytes = sumNullable(
    opts.samples.map((sample) => sample.blockInputBytes)
  );
  const blockOutputBytes = sumNullable(
    opts.samples.map((sample) => sample.blockOutputBytes)
  );
  const pids = sumNullable(opts.samples.map((sample) => sample.pids));
  const memPercent =
    memUsedBytes !== null && memLimitBytes !== null && memLimitBytes > 0
      ? (memUsedBytes / memLimitBytes) * 100
      : null;

  return {
    cpuPercent,
    memUsedBytes,
    memLimitBytes,
    memPercent,
    netInputBytes,
    netOutputBytes,
    blockInputBytes,
    blockOutputBytes,
    pids,
  };
}

function parsePercent(opts: { readonly value: string | null }): number | null {
  if (!opts.value) {
    return null;
  }
  const match = opts.value.trim().match(PERCENT_PATTERN);
  if (!match) {
    return null;
  }
  const parsed = Number.parseFloat(match[0]);
  return Number.isFinite(parsed) ? parsed : null;
}

type ByteReading = { readonly bytes: number; readonly errorBytes: number };

function parseIoPair(opts: { readonly value: string | null }): {
  readonly input: ByteReading | null;
  readonly output: ByteReading | null;
} {
  const [inputRaw = "", outputRaw = ""] = opts.value?.split("/") ?? [];
  return {
    input: parseByteReading(inputRaw),
    output: parseByteReading(outputRaw),
  };
}

function parseBytes(opts: { readonly value: string | null }): number | null {
  return parseByteReading(opts.value ?? "")?.bytes ?? null;
}

function parseByteReading(raw: string): ByteReading | null {
  const match = raw.trim().match(BYTES_PATTERN);
  if (!match) {
    return null;
  }
  const digits = match[1] ?? "";
  const value = Number.parseFloat(digits);
  if (!Number.isFinite(value)) {
    return null;
  }
  const unitRaw = (match[2] ?? "B").trim();
  const unit = unitRaw.toLowerCase();
  const multiplier = getByteUnitMultiplier(unit);
  if (multiplier === null) {
    return null;
  }
  const decimals = digits.split(".")[1]?.length ?? 0;
  // Docker may trim trailing zeroes. Use the printed precision as a
  // conservative rounding bound and allow for rounding to whole bytes.
  const errorBytes =
    multiplier === 1 && decimals === 0
      ? 0
      : Math.ceil(multiplier / 10 ** decimals / 2);
  return { bytes: value * multiplier, errorBytes };
}

/**
 * Returns the multiplier for a given byte unit string.
 * @param unit - Lowercase unit string (e.g., "b", "kb", "mib", "gib")
 * @returns The multiplier value or null if the unit is unknown
 */
function getByteUnitMultiplier(unit: string): number | null {
  switch (unit) {
    case "b":
      return 1;
    case "kb":
      return 1000;
    case "kib":
      return 1024;
    case "mb":
      return 1_000_000;
    case "mib":
      return 1_048_576;
    case "gb":
      return 1_000_000_000;
    case "gib":
      return 1_073_741_824;
    case "tb":
      return 1_000_000_000_000;
    case "tib":
      return 1_099_511_627_776;
    default:
      return null;
  }
}

function formatBytes(opts: { readonly bytes: number }): string {
  if (!Number.isFinite(opts.bytes)) {
    return "n/a";
  }
  const sign = opts.bytes < 0 ? "-" : "";
  let value = Math.abs(opts.bytes);
  const units = ["B", "KiB", "MiB", "GiB", "TiB"] as const;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  const digits = value >= 10 || idx === 0 ? 0 : 1;
  return `${sign}${value.toFixed(digits)} ${units[idx] ?? "B"}`;
}

function formatBytesMaybe(opts: { readonly bytes: number | null }): string {
  if (opts.bytes === null || !Number.isFinite(opts.bytes)) {
    return "n/a";
  }
  return formatBytes({ bytes: opts.bytes });
}

function formatPercent(opts: { readonly percent: number | null }): string {
  if (opts.percent === null || !Number.isFinite(opts.percent)) {
    return "n/a";
  }
  return `${opts.percent.toFixed(1)}%`;
}

function formatMemoryLabel(opts: {
  readonly used: number | null;
  readonly limit: number | null;
  readonly percent: number | null;
}): string {
  if (opts.used === null || opts.limit === null) {
    return "n/a";
  }
  return `${formatBytes({ bytes: opts.used })} / ${formatBytes({ bytes: opts.limit })} (${formatPercent({ percent: opts.percent })})`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function getString(value: Record<string, unknown>, key: string): string | null {
  const raw = value[key];
  return typeof raw === "string" ? raw.trim() : null;
}

export const __testOnlyUsage = {
  buildContainerIndex,
  buildUsageReport,
  collectTrackedHostPids,
  buildHostUsageReport,
  buildServiceUsageRows,
  parseDockerStatsSampleLine,
  parseSampleStartTimes,
};

type UsageServiceRow = {
  /** Compose project of the instance: the base name, or `<base>--<branch>`. */
  readonly composeProject: string;
  readonly service: string;
  readonly containers: number;
  readonly cpuPercent: number | null;
  readonly memUsedBytes: number | null;
  readonly memLimitBytes: number | null;
};

/**
 * `hack usage --json --by-service`: one project's running Compose services,
 * each summed over its containers (replicas), as the standard envelope with
 * {@link USAGE_BY_SERVICE_SCHEMA}. A project with nothing running is an empty
 * list, not an error. The Docker runtime being unreachable is
 * `E_DOCKER_UNAVAILABLE`. Branch instances are separate rows.
 */
async function runUsageByService(opts: {
  readonly cwd: string;
  readonly options: UsageArgs["options"];
}): Promise<number> {
  const { options } = opts;
  if (options.json !== true) {
    throw new CliUsageError("--by-service requires --json.");
  }
  if (options.path !== undefined && options.project !== undefined) {
    throw new CliUsageError("Use either --path or --project (not both).");
  }
  if (options.details || options.includeGlobal || options.noHost) {
    throw new CliUsageError(
      "--by-service does not combine with --details, --include-global or --no-host."
    );
  }
  const project = await resolveByServiceProject({
    cwd: opts.cwd,
    path: options.path,
    project: options.project,
  });

  const runtimeResult = await readRuntimeProjects({ includeGlobal: false });
  if (!runtimeResult.ok) {
    emitCliResult({
      result: errorResult({
        code: "E_DOCKER_UNAVAILABLE",
        message: runtimeResult.error ?? "Docker runtime is not responding.",
      }),
    });
    return 1;
  }
  const instances = runtimeResult.runtime.filter(
    (runtime) =>
      runtime.project === project || runtime.project.startsWith(`${project}--`)
  );
  const index = buildContainerIndex({ projects: instances });
  const stats =
    index.containerIds.length === 0
      ? { ok: true as const, samples: [] }
      : await readDockerStats({ containerIds: index.containerIds });
  if (!stats.ok) {
    emitCliResult({
      result: errorResult({
        code: "E_DOCKER_UNAVAILABLE",
        message: `Container usage could not be read: ${stats.error}`,
      }),
    });
    return 1;
  }

  emitCliResult({
    result: okResult({
      data: {
        schema: USAGE_BY_SERVICE_SCHEMA,
        project,
        backend: "compose",
        services: buildServiceUsageRows({
          samples: stats.samples,
          index,
        }),
      },
    }),
  });
  return 0;
}

async function resolveByServiceProject(opts: {
  readonly cwd: string;
  readonly path: string | undefined;
  readonly project: string | undefined;
}): Promise<string> {
  // Same selection and Compose-name precedence as `hack up`: a registered
  // project for --project, otherwise the project at --path or the cwd.
  const context =
    opts.project === undefined
      ? await findProjectContext(resolve(opts.cwd, opts.path ?? "."))
      : await resolveRegisteredProjectOption({ projectOpt: opts.project });
  if (!context) {
    throw new MissingProjectContextError();
  }
  const cfg = await readProjectConfig(context);
  return await resolveComposeProjectName({ project: context, cfg });
}

/** Sum samples per (Compose project, service), sorted for stable output. */
function buildServiceUsageRows(opts: {
  readonly samples: readonly DockerStatsSample[];
  readonly index: Pick<ContainerIndex, "containerById">;
}): UsageServiceRow[] {
  const groups = new Map<
    string,
    { composeProject: string; service: string; samples: DockerStatsSample[] }
  >();
  for (const sample of opts.samples) {
    const container = sample.containerId
      ? opts.index.containerById.get(sample.containerId)
      : undefined;
    if (!container) {
      continue;
    }
    const key = `${container.project}\u0000${container.service}`;
    const group = groups.get(key) ?? {
      composeProject: container.project,
      service: container.service,
      samples: [],
    };
    group.samples.push(sample);
    groups.set(key, group);
  }
  return [...groups.values()]
    .map((group) => ({
      composeProject: group.composeProject,
      service: group.service,
      containers: group.samples.length,
      cpuPercent: sumNullable(group.samples.map((sample) => sample.cpuPercent)),
      memUsedBytes: sumNullable(
        group.samples.map((sample) => sample.memUsedBytes)
      ),
      memLimitBytes: sumNullable(
        group.samples.map((sample) => sample.memLimitBytes)
      ),
    }))
    .sort(
      (a, b) =>
        a.composeProject.localeCompare(b.composeProject) ||
        a.service.localeCompare(b.service)
    );
}
