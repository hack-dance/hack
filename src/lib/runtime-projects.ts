import { resolve } from "node:path";
import {
  HACK_PROJECT_DIR_PRIMARY,
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
  PROJECT_ENV_FILENAME,
} from "../constants.ts";
import { HackCliError } from "./cli-result.ts";
import { resolveGlobalHackDir } from "./config-paths.ts";
import { pathExists } from "./fs.ts";
import { getString, isRecord } from "./guards.ts";
import { parseJsonLines } from "./json-lines.ts";
import { readLifecycleState } from "./lifecycle-runtime.ts";
import { inspectLifecycleSupervisor } from "./lifecycle-supervisor.ts";
import { nativeComposeRuntimeCheckoutRoot } from "./native-compose-listing.ts";
import {
  createOperationTimings,
  type OperationTimings,
} from "./operation-timings.ts";
import {
  assertLegacyProjectInputFamily,
  inspectProjectInputsAtRoot,
  ProjectInputSelectionError,
} from "./project-input-selection.ts";
import type { ServiceMemberEvidence } from "./project-state.ts";
import { upsertProjectRegistration } from "./projects-registry.ts";
import { readContainerState } from "./runtime-service-state.ts";
import { exec, findExecutableInPath } from "./shell.ts";

export type RuntimeContainer = {
  /** Fresh inspect evidence only; cached static metadata never proves current health/exit. */
  readonly observation?: ServiceMemberEvidence | null;
  /** A health transition needs confirmation before ps can imply running. */
  readonly healthUnconfirmed?: boolean;
  readonly id: string;
  readonly project: string;
  readonly service: string;
  readonly state: string;
  readonly status: string;
  readonly name: string;
  readonly ports: string;
  readonly workingDir: string | null;
  readonly image: string | null;
  /** Applied Docker hard limit. Zero is unlimited, null is unknown. */
  readonly configuredMemoryLimitBytes?: number | null;
  readonly labels: Readonly<Record<string, string>> | null;
  readonly mounts: readonly RuntimeContainerMount[];
  readonly networks: readonly RuntimeContainerNetwork[];
};

export type RuntimeContainerMount = {
  readonly type: string;
  readonly name?: string | null;
  readonly source: string;
  readonly destination: string;
  readonly mode: string;
  readonly rw: boolean | null;
};

export type RuntimeContainerNetwork = {
  readonly name: string;
  readonly ipAddress: string | null;
  readonly gateway: string | null;
  readonly aliases: readonly string[];
};

export type RuntimeService = {
  readonly service: string;
  readonly containers: readonly RuntimeContainer[];
};

export type RuntimeProject = {
  readonly project: string;
  readonly workingDir: string | null;
  readonly services: ReadonlyMap<string, RuntimeService>;
  readonly isGlobal: boolean;
};

export type RuntimeProjectsResult =
  | {
      readonly ok: true;
      readonly runtime: readonly RuntimeProject[];
      readonly error: null;
      readonly checkedAtMs: number;
    }
  | {
      readonly ok: false;
      readonly code?: "E_TIMEOUT" | "E_DOCKER_UNAVAILABLE";
      readonly runtime: readonly RuntimeProject[];
      readonly error: string;
      readonly checkedAtMs: number;
    };

export type ContainerInspectData = {
  /** An intentional cache hit is distinct from an attempted, failed inspect. */
  readonly cacheOnly?: true;
  readonly observation?: ServiceMemberEvidence | null;
  readonly labels: Record<string, string>;
  readonly image: string | null;
  readonly configuredMemoryLimitBytes?: number | null;
  readonly mounts: readonly RuntimeContainerMount[];
  readonly networks: readonly RuntimeContainerNetwork[];
};

export type RuntimeInspectCacheDiagnostics = {
  readonly inspectCalls: number;
  readonly inspectIds: number;
  readonly cacheHits: number;
  readonly cacheMisses: number;
  readonly fullRefreshes: number;
};

export interface RuntimeInspectCache {
  readonly entries: Map<string, ContainerInspectData>;
  readonly pendingHealth: Set<string>;
  readonly diagnostics: {
    inspectCalls: number;
    inspectIds: number;
    cacheHits: number;
    cacheMisses: number;
    fullRefreshes: number;
  };
}

export function createRuntimeInspectCache(): RuntimeInspectCache {
  return {
    entries: new Map(),
    pendingHealth: new Set(),
    diagnostics: {
      inspectCalls: 0,
      inspectIds: 0,
      cacheHits: 0,
      cacheMisses: 0,
      fullRefreshes: 0,
    },
  };
}

export function getRuntimeInspectCacheDiagnostics(opts: {
  readonly cache: RuntimeInspectCache;
}): RuntimeInspectCacheDiagnostics {
  return { ...opts.cache.diagnostics };
}

export function countRunningServices(runtime: RuntimeProject | null): number {
  if (!runtime) {
    return 0;
  }
  let count = 0;
  for (const svc of runtime.services.values()) {
    const running = svc.containers.some((c) => c.state === "running");
    if (running) {
      count += 1;
    }
  }
  return count;
}

export function filterRuntimeProjects(opts: {
  readonly runtime: readonly RuntimeProject[];
  readonly includeGlobal: boolean;
}): readonly RuntimeProject[] {
  if (opts.includeGlobal) {
    return opts.runtime;
  }
  return opts.runtime.filter((project) => !project.isGlobal);
}

// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: Runtime project discovery merges compose state, daemon state, and lifecycle state in one read path.
export async function readRuntimeProjects(opts: {
  readonly includeGlobal: boolean;
  readonly inspectCache?: RuntimeInspectCache;
  readonly forceInspect?: boolean;
  readonly inventoryOnly?: boolean;
  readonly readOnlyLifecycle?: boolean;
  readonly profiler?: OperationTimings;
}): Promise<RuntimeProjectsResult> {
  const profiler = opts.profiler ?? createOperationTimings();
  const checkedAtMs = Date.now();
  if (!findExecutableInPath("docker")) {
    return {
      ok: false,
      runtime: [],
      error: "docker is not installed or not on PATH",
      checkedAtMs,
    };
  }

  let res: Awaited<ReturnType<typeof exec>>;
  try {
    res = await profiler.measure("docker_list_ms", () =>
      exec(
        [
          "docker",
          "ps",
          "-a",
          "--no-trunc",
          "--filter",
          "label=com.docker.compose.project",
          "--format",
          "json",
        ],
        {
          stdin: "ignore",
          ...(opts.inventoryOnly ? { timeoutMs: 15_000 } : {}),
        }
      )
    );
  } catch (error: unknown) {
    return {
      ok: false,
      runtime: [],
      error: error instanceof Error ? error.message : "docker ps failed",
      checkedAtMs,
    };
  }
  if (res.exitCode !== 0) {
    return {
      ok: false,
      runtime: [],
      ...(opts.inventoryOnly
        ? {
            code:
              res.exitCode === 124
                ? ("E_TIMEOUT" as const)
                : ("E_DOCKER_UNAVAILABLE" as const),
          }
        : {}),
      error: formatDockerError({
        exitCode: res.exitCode,
        stdout: res.stdout,
        stderr: res.stderr,
      }),
      checkedAtMs,
    };
  }

  const baseRows = parseJsonLines(res.stdout);
  const ids = baseRows
    .map((row) => getString(row, "ID") ?? getString(row, "Id") ?? "")
    .filter((id) => id.length > 0);
  const inspectById = opts.inventoryOnly
    ? new Map<string, ContainerInspectData>()
    : await profiler.measure("docker_inspect_ms", async () =>
        opts.inspectCache
          ? await readCachedContainerInspectData({
              cache: opts.inspectCache,
              forceInspect: opts.forceInspect ?? true,
              listed: new Map(
                baseRows.map((row) => [
                  getString(row, "ID") ?? getString(row, "Id") ?? "",
                  {
                    state: getString(row, "State"),
                    health: getString(row, "HealthStatus"),
                  },
                ])
              ),
              ids,
            })
          : await readContainerInspectData({ ids })
      );

  const globalRoot = resolveGlobalHackDir();

  const containers: RuntimeContainer[] = [];
  for (const row of baseRows) {
    const id = getString(row, "ID") ?? getString(row, "Id") ?? "";
    const state = getString(row, "State") ?? "";
    const status = getString(row, "Status") ?? "";
    const name = getString(row, "Names") ?? "";
    const ports = getString(row, "Ports") ?? "";
    const inspect = id.length > 0 ? inspectById.get(id) : undefined;
    const labelsRaw = getString(row, "Labels");
    const labels =
      inspect?.labels ??
      (labelsRaw ? parseLabelString({ raw: labelsRaw }) : {});
    const project = labels["com.docker.compose.project"] ?? null;
    const service = labels["com.docker.compose.service"] ?? null;
    const oneoff =
      (labels["com.docker.compose.oneoff"] ?? "").toLowerCase() === "true";
    if (!(project && service) || oneoff) {
      continue;
    }

    const workingDir = labels["com.docker.compose.project.working_dir"] ?? null;
    const isGlobal =
      globalRoot.length > 0 && workingDir
        ? workingDir.startsWith(globalRoot)
        : false;
    if (isGlobal && !opts.includeGlobal) {
      continue;
    }

    const observation =
      inspect?.observation?.state === state ? inspect.observation : null;
    const healthUnconfirmed =
      state === "running" &&
      !opts.inventoryOnly &&
      !inspect?.cacheOnly &&
      (!observation ||
        (!observation.health &&
          needsHealthCheck(getString(row, "HealthStatus"))));
    containers.push({
      observation: healthUnconfirmed ? null : observation,
      ...(healthUnconfirmed ? { healthUnconfirmed } : {}),
      id,
      project,
      service,
      state,
      status,
      name,
      ports,
      workingDir,
      image: inspect?.image ?? null,
      configuredMemoryLimitBytes: inspect?.configuredMemoryLimitBytes ?? null,
      labels: Object.keys(labels).length > 0 ? labels : null,
      mounts: inspect?.mounts ?? [],
      networks: inspect?.networks ?? [],
    });
  }

  const byProject = new Map<
    string,
    {
      project: string;
      workingDir: string | null;
      byService: Map<string, RuntimeContainer[]>;
      isGlobal: boolean;
    }
  >();
  for (const c of containers) {
    const workingDir = c.workingDir;
    const isGlobal =
      globalRoot.length > 0 && workingDir
        ? workingDir.startsWith(globalRoot)
        : false;
    const key = opts.inventoryOnly
      ? JSON.stringify([c.project, workingDir])
      : c.project;
    const p = byProject.get(key) ?? {
      project: c.project,
      workingDir,
      byService: new Map(),
      isGlobal,
    };
    const arr = p.byService.get(c.service) ?? [];
    p.byService.set(c.service, [...arr, c]);
    byProject.set(key, p);
  }

  const out: RuntimeProject[] = [];
  for (const value of byProject.values()) {
    const services = new Map<string, RuntimeService>();
    for (const [service, containersByService] of value.byService.entries()) {
      services.set(service, { service, containers: containersByService });
    }
    out.push({
      project: value.project,
      workingDir: value.workingDir,
      services,
      isGlobal: value.isGlobal,
    });
  }

  const runtimeWithLifecycle = opts.inventoryOnly
    ? out
    : await profiler.measure("lifecycle_ms", () =>
        addLifecycleProcessServices({
          runtime: out,
          readOnly: opts.readOnlyLifecycle,
        })
      );

  return {
    ok: true,
    runtime: runtimeWithLifecycle.sort((a, b) =>
      a.project.localeCompare(b.project)
    ),
    error: null,
    checkedAtMs,
  };
}

export async function autoRegisterRuntimeHackProjects(opts: {
  readonly runtime: readonly RuntimeProject[];
}): Promise<void> {
  for (const p of opts.runtime) {
    const nativeRoot = await nativeComposeRuntimeCheckoutRoot(p);
    if (nativeRoot) {
      await autoRegisterNativeFormatProject(nativeRoot);
      continue;
    }
    const wd = p.workingDir ?? "";
    const dirName = resolveProjectDirName(wd);
    if (!dirName) {
      continue;
    }

    const projectDir = wd;
    const repoRoot = resolve(projectDir, "..");
    const selection = await inspectProjectInputsAtRoot({
      projectRoot: repoRoot,
    });
    if (selection.kind === "native" || selection.kind === "conflict") {
      continue;
    }
    const composeFile = resolve(projectDir, PROJECT_COMPOSE_FILENAME);
    if (!(await pathExists(composeFile))) {
      continue;
    }

    try {
      await assertLegacyProjectInputFamily({ projectRoot: repoRoot });
      await upsertProjectRegistration({
        project: {
          projectRoot: repoRoot,
          projectDirName: dirName,
          projectDir,
          composeFile,
          envFile: resolve(projectDir, PROJECT_ENV_FILENAME),
          configFile: resolve(projectDir, PROJECT_CONFIG_FILENAME),
        },
      });
    } catch (error: unknown) {
      if (!(error instanceof ProjectInputSelectionError)) {
        throw error;
      }
    }
  }
}

/**
 * A running native-format project started by `hack up` without `hack init`
 * (HACK-3022) is registered like a Compose-format one: only a checkout whose
 * `.hack/hack.config.json` is in the native format, through the registry's
 * native-format guard. A root project file (`hack.project.json`) is not
 * registered; it stays reachable from its own folder.
 */
async function autoRegisterNativeFormatProject(root: string): Promise<void> {
  const projectDir = resolve(root, HACK_PROJECT_DIR_PRIMARY);
  const configFile = resolve(projectDir, PROJECT_CONFIG_FILENAME);
  const selection = await inspectProjectInputsAtRoot({ projectRoot: root });
  if (!(selection.kind === "native" && selection.nativeFile === configFile)) {
    return;
  }
  try {
    await upsertProjectRegistration({
      project: {
        projectRoot: root,
        projectDirName: HACK_PROJECT_DIR_PRIMARY,
        projectDir,
        composeFile: resolve(projectDir, PROJECT_COMPOSE_FILENAME),
        envFile: resolve(projectDir, PROJECT_ENV_FILENAME),
        configFile,
      },
      inputFamily: "native",
    });
  } catch (error: unknown) {
    // The file changed between the check and the guard; leave it unlisted.
    if (
      !(
        error instanceof ProjectInputSelectionError ||
        (error instanceof HackCliError && error.code === "E_CONFIG_INVALID")
      )
    ) {
      throw error;
    }
  }
}

type LifecycleActivity = {
  readonly sessionActive: boolean;
  readonly runningWindows: ReadonlySet<string> | null;
  readonly unknownWindows?: ReadonlySet<string>;
};

// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: Lifecycle pseudo-services are derived from several runtime sources in one normalization step.
export async function addLifecycleProcessServices(opts: {
  readonly runtime: readonly RuntimeProject[];
  readonly readOnly?: boolean;
}): Promise<RuntimeProject[]> {
  if (opts.runtime.length === 0) {
    return [];
  }

  const stateByWorkingDir = new Map<
    string,
    Awaited<ReturnType<typeof readLifecycleState>>
  >();
  const unreadable = new Set<string>();
  for (const runtime of opts.runtime) {
    const workingDir = runtime.workingDir;
    if (!workingDir || stateByWorkingDir.has(workingDir)) {
      continue;
    }
    try {
      const state = await readLifecycleState({
        projectDir: workingDir,
        readOnly: opts.readOnly,
      });
      stateByWorkingDir.set(workingDir, state);
    } catch {
      unreadable.add(workingDir);
    }
  }

  const tmuxWindowsBySession = new Map<string, ReadonlySet<string> | null>();
  let zellijSessions: ReadonlySet<string> | null = null;

  const out: RuntimeProject[] = [];
  for (const runtime of opts.runtime) {
    const workingDir = runtime.workingDir;
    if (!workingDir) {
      out.push(runtime);
      continue;
    }
    if (unreadable.has(workingDir)) {
      const services = new Map(runtime.services);
      const service = "lifecycle-state";
      const existing = services.get(service);
      services.set(service, {
        service,
        containers: [
          ...(existing?.containers ?? []),
          {
            id: `lifecycle-state-${runtime.project}`,
            project: runtime.project,
            service,
            state: "unknown",
            status: "Unknown (lifecycle: state_unreadable)",
            name: `${runtime.project}-lifecycle-state`,
            ports: "",
            workingDir,
            image: null,
            labels: {
              "hack.lifecycle.process": "true",
              "hack.lifecycle.error": "state_unreadable",
            },
            mounts: [],
            networks: [],
          },
        ],
      });
      out.push({ ...runtime, services });
      continue;
    }
    const state = stateByWorkingDir.get(workingDir) ?? [];
    const entry = state.find((item) => item.composeProject === runtime.project);
    if (!entry) {
      out.push(runtime);
      continue;
    }

    const activity =
      entry.backend === "supervisor"
        ? await readSupervisorLifecycleActivity({
            entry,
            projectDir: workingDir,
          })
        : await resolveLifecycleActivity({
            backend: entry.backend,
            sessionName: entry.sessionName,
            tmuxWindowsBySession,
            getZellijSessions: async () => {
              if (zellijSessions) {
                return zellijSessions;
              }
              zellijSessions = await readZellijSessionNames();
              return zellijSessions;
            },
          });

    const services = new Map(runtime.services);
    for (const process of entry.processes) {
      const running =
        activity.runningWindows !== null
          ? activity.runningWindows.has(process.windowName)
          : activity.sessionActive;
      const unknown = activity.unknownWindows?.has(process.windowName) === true;
      const observedState = running ? "running" : "exited";
      const stateValue = unknown ? "unknown" : observedState;
      const statusByState = {
        unknown: "Unknown (lifecycle)",
        running: "Up (lifecycle)",
        exited: "Exited (lifecycle)",
      };
      const status = statusByState[stateValue];
      const id = `lifecycle-${runtime.project}-${sanitizeLifecycleToken(process.name)}`;
      const syntheticContainer: RuntimeContainer = {
        id,
        project: runtime.project,
        service: process.name,
        state: stateValue,
        status,
        name: `${runtime.project}-lifecycle-${process.windowName}`,
        ports: "",
        workingDir,
        image: null,
        labels: {
          "hack.lifecycle.process": "true",
          "hack.lifecycle.session": entry.sessionName,
          "hack.lifecycle.backend": entry.backend,
          "hack.lifecycle.window": process.windowName,
          "hack.lifecycle.log_path": process.logPath,
        },
        mounts: [],
        networks: [],
      };
      const existing = services.get(process.name);
      if (existing) {
        services.set(process.name, {
          service: process.name,
          containers: [...existing.containers, syntheticContainer],
        });
      } else {
        services.set(process.name, {
          service: process.name,
          containers: [syntheticContainer],
        });
      }
    }

    out.push({
      ...runtime,
      services,
    });
  }

  return out;
}

/** Native observations alone qualify supervisor service liveness. */
export async function readSupervisorLifecycleActivity(opts: {
  readonly entry: Awaited<ReturnType<typeof readLifecycleState>>[number];
  readonly projectDir: string;
  readonly inspect?: typeof inspectLifecycleSupervisor;
}): Promise<LifecycleActivity> {
  const unknown = () => ({
    sessionActive: false,
    runningWindows: new Set<string>(),
    unknownWindows: new Set(
      opts.entry.processes.map((process) => process.windowName)
    ),
  });
  if (!opts.entry.ownershipToken) {
    return unknown();
  }
  try {
    const receipt = await (opts.inspect ?? inspectLifecycleSupervisor)({
      projectDir: opts.projectDir,
      composeProject: opts.entry.composeProject,
      ownershipToken: opts.entry.ownershipToken,
    });
    if (receipt.outcome !== "observed") {
      return unknown();
    }
    return {
      sessionActive: receipt.liveProcessNames.length > 0,
      runningWindows: new Set(
        opts.entry.processes
          .filter((process) => receipt.liveProcessNames.includes(process.name))
          .map((process) => process.windowName)
      ),
      unknownWindows: new Set(
        opts.entry.processes
          .filter((process) =>
            receipt.unknownProcessNames.includes(process.name)
          )
          .map((process) => process.windowName)
      ),
    };
  } catch {
    return unknown();
  }
}

async function resolveLifecycleActivity(opts: {
  readonly backend: "tmux" | "zellij";
  readonly sessionName: string;
  readonly tmuxWindowsBySession: Map<string, ReadonlySet<string> | null>;
  readonly getZellijSessions: () => Promise<ReadonlySet<string>>;
}): Promise<LifecycleActivity> {
  if (opts.backend === "tmux") {
    let windows = opts.tmuxWindowsBySession.get(opts.sessionName);
    if (windows === undefined) {
      windows = await readTmuxWindowNames({ sessionName: opts.sessionName });
      opts.tmuxWindowsBySession.set(opts.sessionName, windows);
    }
    return {
      sessionActive: windows !== null,
      runningWindows: windows,
    };
  }

  const sessions = await opts.getZellijSessions();
  const active = sessions.has(opts.sessionName);
  return {
    sessionActive: active,
    runningWindows: null,
  };
}

async function readTmuxWindowNames(opts: {
  readonly sessionName: string;
}): Promise<ReadonlySet<string> | null> {
  if (!findExecutableInPath("tmux")) {
    return null;
  }

  let result: Awaited<ReturnType<typeof exec>>;
  try {
    result = await exec(
      ["tmux", "list-windows", "-t", opts.sessionName, "-F", "#{window_name}"],
      {
        stdin: "ignore",
      }
    );
  } catch {
    return null;
  }
  if (result.exitCode !== 0) {
    return null;
  }
  const names = new Set(
    result.stdout
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line.length > 0)
  );
  return names;
}

async function readZellijSessionNames(): Promise<ReadonlySet<string>> {
  if (!findExecutableInPath("zellij")) {
    return new Set<string>();
  }

  let result: Awaited<ReturnType<typeof exec>>;
  try {
    result = await exec(["zellij", "list-sessions", "--no-formatting"], {
      stdin: "ignore",
    });
  } catch {
    return new Set<string>();
  }
  if (result.exitCode !== 0) {
    return new Set<string>();
  }
  const names = new Set<string>();
  const lines = result.stdout
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  for (const line of lines) {
    if (line.includes("(EXITED")) {
      continue;
    }
    const boundaries = [line.indexOf(" ["), line.indexOf(" (")].filter(
      (index) => index > 0
    );
    const end = boundaries.length > 0 ? Math.min(...boundaries) : line.length;
    const name = line.slice(0, end).trim();
    if (name.length > 0) {
      names.add(name);
    }
  }
  return names;
}

function sanitizeLifecycleToken(value: string): string {
  const trimmed = value.trim().toLowerCase();
  const cleaned = trimmed.replaceAll(/[^a-z0-9_.-]+/g, "-");
  return cleaned.length > 0 ? cleaned : "process";
}

export function serializeRuntimeProject(
  runtime: RuntimeProject
): Record<string, unknown> {
  return {
    project: runtime.project,
    working_dir: runtime.workingDir ?? null,
    services: [...runtime.services.values()].map((service) => ({
      service: service.service,
      containers: service.containers.map((container) => ({
        id: container.id,
        state: container.state,
        status: container.status,
        name: container.name,
        ports: container.ports,
        working_dir: container.workingDir ?? null,
        started_at: container.observation?.startedAt ?? null,
        image: container.image,
        labels: container.labels,
        mounts: container.mounts.map((mount) => ({
          type: mount.type,
          name: mount.name ?? null,
          source: mount.source,
          destination: mount.destination,
          mode: mount.mode,
          rw: mount.rw,
        })),
        networks: container.networks.map((network) => ({
          name: network.name,
          ip_address: network.ipAddress,
          gateway: network.gateway,
          aliases: network.aliases,
        })),
      })),
    })),
  };
}

export async function readContainerLabels(opts: {
  readonly ids: readonly string[];
}): Promise<Map<string, Record<string, string>>> {
  const inspectById = await readContainerInspectData({ ids: opts.ids });
  const labelsById = new Map<string, Record<string, string>>();
  for (const [id, detail] of inspectById.entries()) {
    labelsById.set(id, detail.labels);
  }
  return labelsById;
}

// Request only fields used by the runtime model; Docker must not return env values or command arguments.
export const RUNTIME_INSPECT_FORMAT =
  '{"Id":{{json .Id}},"Config":{"Labels":{{json .Config.Labels}},"Image":{{json .Config.Image}}},"State":{"Status":{{json .State.Status}},"ExitCode":{{json .State.ExitCode}},"StartedAt":{{json .State.StartedAt}},"Health":{{with index .State "Health"}}{"Status":{{json .Status}}}{{else}}null{{end}}},"Memory":{{json .HostConfig.Memory}},"Mounts":{{json .Mounts}},"Tmpfs":{{json (index .HostConfig "Tmpfs")}},"NetworkSettings":{"Networks":{{json .NetworkSettings.Networks}}}}';

async function readContainerInspectData(opts: {
  readonly ids: readonly string[];
}): Promise<Map<string, ContainerInspectData>> {
  if (opts.ids.length === 0) {
    return new Map();
  }

  const res = await exec(
    ["docker", "inspect", "--format", RUNTIME_INSPECT_FORMAT, ...opts.ids],
    {
      stdin: "ignore",
    }
  );

  let parsed: unknown;
  try {
    parsed = JSON.parse(res.stdout);
  } catch {
    parsed = parseJsonLines(res.stdout);
  }
  if (isRecord(parsed)) {
    parsed = [parsed];
  }
  if (!Array.isArray(parsed)) {
    return new Map();
  }

  const out = new Map<string, ContainerInspectData>();
  for (const item of parsed) {
    if (!isRecord(item)) {
      continue;
    }

    const id = getString(item, "Id") ?? "";
    if (id.length === 0) {
      continue;
    }

    const config = item.Config;
    const labels = parseInspectLabels(config);
    const image = parseInspectImage(config);
    const mounts = parseInspectMounts(item.Mounts, item.Tmpfs);
    const networks = parseInspectNetworks(item.NetworkSettings);

    const detail: ContainerInspectData = {
      observation: readContainerState(item.State),
      labels,
      image,
      configuredMemoryLimitBytes: parseInspectMemoryLimit(item.Memory),
      mounts,
      networks,
    };
    out.set(id, detail);
    if (id.length >= 12) {
      out.set(id.slice(0, 12), detail);
    }
  }

  return out;
}

/** Health can change without a new ID or a change in Docker's running state.
 * The list and prior inspect only select IDs. Only a fresh inspect supplies
 * health, exit codes and start times to the project view. */
function needsHealthCheck(health: string | null | undefined): boolean {
  return health === "starting" || health === "unhealthy";
}

type ListedContainers = ReadonlyMap<
  string,
  { readonly state: string | undefined; readonly health: string | undefined }
>;

async function readCachedContainerInspectData(opts: {
  readonly cache: RuntimeInspectCache;
  readonly forceInspect: boolean;
  readonly listed: ListedContainers;
  readonly ids: readonly string[];
}): Promise<Map<string, ContainerInspectData>> {
  const currentIds = new Set(opts.ids);
  for (const cachedId of opts.cache.entries.keys()) {
    if (!currentIds.has(cachedId)) {
      opts.cache.entries.delete(cachedId);
    }
  }

  if (opts.forceInspect) {
    opts.cache.diagnostics.fullRefreshes += 1;
  }
  const missingIds = opts.ids.filter((id) => !opts.cache.entries.has(id));
  // Consume this batch before awaiting inspect. New events during that read
  // must survive for the next refresh, including events for the same ID.
  const changed = new Set(opts.cache.pendingHealth);
  opts.cache.pendingHealth.clear();
  const idsToInspect = opts.forceInspect
    ? opts.ids
    : opts.ids.filter((id) => {
        const previous = opts.cache.entries.get(id)?.observation;
        const current = opts.listed.get(id);
        return (
          changed.has(id) ||
          previous?.state !== "running" ||
          current?.state !== "running" ||
          needsHealthCheck(previous.health) ||
          needsHealthCheck(current.health)
        );
      });
  opts.cache.diagnostics.cacheHits += opts.forceInspect
    ? 0
    : opts.ids.length - idsToInspect.length;
  opts.cache.diagnostics.cacheMisses += missingIds.length;

  if (idsToInspect.length > 0) {
    opts.cache.diagnostics.inspectCalls += 1;
    opts.cache.diagnostics.inspectIds += idsToInspect.length;
    const inspected = await readContainerInspectData({ ids: idsToInspect });
    reconcileInspectEvidence({
      cache: opts.cache,
      inspected,
      changed,
      listed: opts.listed,
      ids: idsToInspect,
    });
  }

  const out = new Map<string, ContainerInspectData>();
  for (const id of opts.ids) {
    const detail = opts.cache.entries.get(id);
    if (detail) {
      out.set(
        id,
        idsToInspect.includes(id)
          ? detail
          : { ...detail, cacheOnly: true, observation: null }
      );
    }
  }
  return out;
}

function resolveProjectDirName(workingDir: string): ".hack" | ".dev" | null {
  if (workingDir.endsWith("/.hack")) {
    return ".hack";
  }
  if (workingDir.endsWith("/.dev")) {
    return ".dev";
  }
  return null;
}

function parseInspectLabels(config: unknown): Record<string, string> {
  if (!isRecord(config)) {
    return {};
  }
  const labels = config.Labels;
  if (!isRecord(labels)) {
    return {};
  }

  const out: Record<string, string> = {};
  for (const [key, value] of Object.entries(labels)) {
    if (typeof value === "string") {
      out[key] = value;
    }
  }
  return out;
}

function parseInspectImage(config: unknown): string | null {
  if (!isRecord(config)) {
    return null;
  }
  return getString(config, "Image") ?? null;
}

function parseInspectMemoryLimit(value: unknown): number | null {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0
    ? value
    : null;
}

function parseInspectMounts(
  raw: unknown,
  tmpfs: unknown
): RuntimeContainerMount[] {
  const mounts: RuntimeContainerMount[] = [];
  for (const value of Array.isArray(raw) ? raw : []) {
    if (!isRecord(value)) {
      continue;
    }
    const source = getString(value, "Source") ?? "";
    const destination = getString(value, "Destination") ?? "";
    const type = getString(value, "Type") ?? "";
    if (!destination || (!source && type !== "tmpfs")) {
      continue;
    }
    const rwValue = value.RW;
    mounts.push({
      type,
      name: getString(value, "Name") ?? null,
      source,
      destination,
      mode: getString(value, "Mode") ?? "",
      rw: typeof rwValue === "boolean" ? rwValue : null,
    });
  }
  return [...mounts, ...inspectTmpfsOnlyMounts(tmpfs, mounts)];
}

// Compose's tmpfs shorthand can appear only in HostConfig.Tmpfs.
function inspectTmpfsOnlyMounts(
  tmpfs: unknown,
  mounts: readonly RuntimeContainerMount[]
): RuntimeContainerMount[] {
  if (!isRecord(tmpfs)) {
    return [];
  }
  const destinations = new Set(mounts.map((mount) => mount.destination));
  return Object.entries(tmpfs).flatMap(([destination, mode]) =>
    destination && typeof mode === "string" && !destinations.has(destination)
      ? [{ type: "tmpfs", source: "", destination, mode, rw: null }]
      : []
  );
}

function parseInspectNetworks(raw: unknown): RuntimeContainerNetwork[] {
  if (!isRecord(raw)) {
    return [];
  }
  const networks = raw.Networks;
  if (!isRecord(networks)) {
    return [];
  }

  const out: RuntimeContainerNetwork[] = [];
  for (const [name, value] of Object.entries(networks)) {
    if (!isRecord(value)) {
      continue;
    }
    const aliasesRaw = value.Aliases;
    const aliases = Array.isArray(aliasesRaw)
      ? aliasesRaw.filter((alias): alias is string => typeof alias === "string")
      : [];
    out.push({
      name,
      ipAddress: getString(value, "IPAddress") ?? null,
      gateway: getString(value, "Gateway") ?? null,
      aliases,
    });
  }
  return out;
}

function parseLabelString(opts: {
  readonly raw: string;
}): Record<string, string> {
  const out: Record<string, string> = {};
  for (const part of opts.raw.split(",")) {
    const idx = part.indexOf("=");
    if (idx <= 0) {
      continue;
    }
    const key = part.slice(0, idx).trim();
    const value = part.slice(idx + 1).trim();
    if (key.length === 0) {
      continue;
    }
    out[key] = value;
  }
  return out;
}

function formatDockerError(opts: {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}): string {
  const stderr = opts.stderr.trim();
  if (stderr.length > 0) {
    return stderr;
  }
  const stdout = opts.stdout.trim();
  if (stdout.length > 0) {
    return stdout;
  }
  return `docker ps failed (exit ${opts.exitCode})`;
}

/** Failed reinspection can retain static labels, never a previous health result. */
function reconcileInspectEvidence(opts: {
  readonly cache: RuntimeInspectCache;
  readonly inspected: ReadonlyMap<string, ContainerInspectData>;
  readonly changed: ReadonlySet<string>;
  readonly listed: ListedContainers;
  readonly ids: readonly string[];
}): void {
  for (const id of opts.ids) {
    const detail = opts.inspected.get(id);
    const previous = opts.cache.entries.get(id);
    const current = opts.listed.get(id);
    const metadata = detail ?? previous;
    const retryHealth =
      current?.state === "running" &&
      (detail?.observation?.state !== current.state ||
        !detail.observation.health) &&
      (opts.changed.has(id) ||
        previous?.observation?.health ||
        needsHealthCheck(current.health));
    if (retryHealth) {
      opts.cache.pendingHealth.add(id);
    }
    if (metadata) {
      opts.cache.entries.set(
        id,
        detail && !retryHealth ? detail : { ...metadata, observation: null }
      );
    }
  }
}
