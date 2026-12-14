import { lstat, readdir } from "node:fs/promises";
import { isAbsolute, join } from "node:path";
import { YAML } from "bun";
import {
  resolveComposeCommandTarget,
  resolveEffectiveBranchIdentityForCommand,
} from "../commands/project.ts";
import {
  containerOwnership,
  listDockerProjectContainers,
} from "../lib/compose-instance-stop.ts";
import { internalOverrideStorePath } from "../lib/compose-internal-override-store.ts";
import { isComposeProjectName } from "../lib/compose-project-name.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import { DATA_BACKUP_VOLUME_NAME } from "../lib/data-backup-format.ts";
import {
  COMPOSE_PROJECT_LABEL,
  plainLocalVolume,
  planDeclaredVolumes,
} from "../lib/data-backup-volumes.ts";
import {
  createProjectDockerExec,
  projectDockerTransportCommand,
  readDockerDaemonIdentity,
} from "../lib/docker-helper-environment.ts";
import { isRecord } from "../lib/guards.ts";
import { inspectLegacyComposeAdoptionSelection } from "../lib/native-compose-adoption-marker.ts";
import { openSavedNativeComposeGenerationStoreIfPresent } from "../lib/native-compose-generation.ts";
import { withProcessDeadline } from "../lib/process-deadline.ts";
import { buildProjectContext, readProjectConfig } from "../lib/project.ts";
import type { ProjectInputSelection } from "../lib/project-input-selection.ts";
import { exec } from "../lib/shell.ts";

export type ComposeEvidence = "present" | "absent" | "unknown";
export type EngineProjectOptions = {
  readonly branch?: string;
  readonly env?: string;
  readonly target?: string;
  readonly expectComposeProject?: string;
};

/**
 * Evidence for engine selection only. Never authorizes a mutation, adoption
 * or migration. An empty listing applies only to the selected daemon and copy.
 */
export async function observeComposeProject(
  selected: ProjectInputSelection,
  options: EngineProjectOptions,
  fallback: "none" | "inspect" | "start" = "none"
): Promise<ComposeEvidence> {
  try {
    const { projectRoot } = selected;
    const adoption = await inspectLegacyComposeAdoptionSelection({
      projectRoot,
    });
    if (adoption === "pending") {
      return "unknown";
    }
    // Authored Compose uses the caller's Docker transport. Legacy starts
    // below must use the selected launch's transport, including its overlay.
    if (
      fallback === "start" &&
      selected.kind === "native" &&
      !(await reachableCompose(projectRoot, {}))
    ) {
      return "unknown";
    }
    if (adoption === "active" || adoption === "prepared") {
      // A prepared legacy adoption may not yet have a stable Docker target.
      return fallback === "start" && selected.kind !== "native"
        ? "unknown"
        : "present";
    }
    if (selected.kind === "native") {
      // Authored Compose uses the raw instance and a checkout-bound receipt.
      // A stopped receipt still identifies the engine that holds its data.
      const store = await openSavedNativeComposeGenerationStoreIfPresent({
        projectRoot,
        instance: options.branch ?? null,
      });
      if (!store) {
        return "absent";
      }
      await store.close();
      return "present";
    }
    const directory = selected.composeDirectories[0];
    if (selected.kind !== "legacy" || !directory) {
      return "unknown";
    }
    const project = buildProjectContext(projectRoot, directory);
    const cfg = await readProjectConfig(project);
    if (cfg.parseError || options.expectComposeProject !== undefined) {
      return "unknown";
    }
    const { branch } = await resolveEffectiveBranchIdentityForCommand({
      project,
      branchOption: options.branch,
      quiet: true,
    });
    const executeDocker = boundedInventory(createProjectDockerExec());
    const target = await resolveComposeCommandTarget({
      project,
      cfg,
      branch,
      options,
      readOnly: true,
      executeProjectDocker: executeDocker,
    });
    const composeProject = target.composeProjectName ?? target.base;
    if (!(target.selected && isComposeProjectName(composeProject))) {
      return "unknown";
    }
    if (
      fallback === "start" &&
      !(await reachableCompose(project.projectDir, target.selected.env))
    ) {
      return "unknown";
    }
    if (target.selected.hasSavedLaunch) {
      return "present";
    }
    const { env } = target.selected;
    return await withProcessDeadline(Date.now() + 5000, () =>
      observeDockerCopy({
        cwd: project.projectDir,
        branch,
        composeFile: project.composeFile,
        env,
        executeDocker,
        composeProject,
        allowForeign: fallback === "none",
      })
    );
  } catch {
    // Never return raw Docker output, paths, config values or provider errors.
    return "unknown";
  }
}

/** Check the daemon and plugin without loading project interpolation values.
 * This is a pre-dispatch observation, never an authorization to retry. */
export async function reachableCompose(
  cwd: string,
  env: Readonly<Record<string, string>>
): Promise<boolean> {
  const identity = await readDockerDaemonIdentity({
    cwd,
    env,
    executeDocker: boundedInventory(createProjectDockerExec()),
  });
  if (identity.kind !== "verified") {
    return false;
  }
  const transport = await projectDockerTransportCommand(
    ["compose", "version", "--short"],
    { cwd, overrides: env }
  );
  if (!transport) {
    return false;
  }
  try {
    const result = await exec(transport.argv, {
      cwd,
      env: transport.env,
      unsetEnvKeys: Object.keys(process.env),
      stdin: "ignore",
      timeoutMs: 1500,
      maxStdoutBytes: 256,
      maxStderrBytes: 256,
    });
    return (
      result.exitCode === 0 &&
      !result.stderr &&
      COMPOSE_VERSION.test(result.stdout.trim())
    );
  } finally {
    await transport.release?.();
  }
}

const COMPOSE_VERSION = /^v?(?:[2-9]|[1-9]\d+)\.\d+\.\d+(?:[-+][\w.+-]+)?$/;

type Copy = {
  readonly allowForeign: boolean;
  readonly cwd: string;
  readonly branch: string | null;
  readonly composeFile: string;
  readonly composeProject: string;
  readonly env: Readonly<Record<string, string>>;
  readonly executeDocker: typeof exec;
};

// A warning, partial capture or invalid path encoding cannot prove absence.
function boundedInventory(executeDocker: typeof exec): typeof exec {
  return async (argv, opts) => {
    // Dynamic Compose name expansion requires the project's interpolation
    // environment. Selection must never pass those values to a plugin.
    if (argv[1] === "compose") {
      return { exitCode: 1, stdout: "", stderr: "" };
    }
    const result = await executeDocker(argv, {
      ...opts,
      maxStdoutBytes: opts?.maxStdoutBytes ?? 256 * 1024,
      maxStderrBytes: 4096,
    });
    return {
      ...result,
      stdout: new TextDecoder("utf-8", { fatal: true }).decode(
        Buffer.from(result.stdout, "latin1")
      ),
      exitCode: result.stderr ? 1 : result.exitCode,
    };
  };
}

async function observeDockerCopy(copy: Copy): Promise<ComposeEvidence> {
  const before = await readDockerDaemonIdentity(copy);
  if (before.kind !== "verified") {
    return "unknown";
  }
  const listing = await listDockerProjectContainers({
    ...copy,
    timeoutMs: 1500,
  });
  if (!listing.ok) {
    return "unknown";
  }
  const owners = new Set(
    listing.containers.map((container) =>
      container.workingDir && isAbsolute(container.workingDir)
        ? containerOwnership({ container, projectDir: copy.cwd })
        : "unknown"
    )
  );
  if (owners.has("unknown") || owners.size > 1) {
    return "unknown";
  }
  if (!copy.allowForeign && owners.has("foreign")) {
    return "unknown";
  }
  if (owners.has("owned")) {
    return "present";
  }
  const volumes = await observeVolumes(copy);
  if (volumes !== "absent") {
    // Volumes carry a project label but no checkout directory.
    return owners.has("foreign") ? "unknown" : volumes;
  }
  const after = await readDockerDaemonIdentity(copy);
  return after.kind === "verified" && after.id === before.id
    ? "absent"
    : "unknown";
}

const OVERRIDE = /^(?:docker-)?compose(?:\..+)?\.override\.ya?ml$/i;

// The start path may generate files and resolve secrets. Never run it for a
// selection read. Without a project label, a base-only model cannot exclude
// an unlabelled volume named only in a second file.
async function hasAdditionalInputs(copy: Copy): Promise<boolean> {
  const { cwd, branch, env } = copy;
  if (
    env.COMPOSE_FILE ||
    process.env.COMPOSE_FILE ||
    env.COMPOSE_ENV_FILES ||
    process.env.COMPOSE_ENV_FILES
  ) {
    return true;
  }
  const optional = async (path: string) => {
    try {
      return await lstat(path);
    } catch (error) {
      if (isRecord(error) && error.code === "ENOENT") {
        return null;
      }
      throw error;
    }
  };
  if (
    await optional(
      internalOverrideStorePath({
        hackHome: resolveGlobalHackDir(),
        projectDir: cwd,
        branch,
      })
    )
  ) {
    return true;
  }
  for (const path of [
    cwd,
    join(cwd, ".internal"),
    ...(branch ? [join(cwd, ".branch")] : []),
  ]) {
    const info = await optional(path);
    if (!info) {
      continue;
    }
    if (!info.isDirectory()) {
      return true;
    }
    const relevant =
      path === join(cwd, ".branch")
        ? (name: string) =>
            name === `compose.${branch}.override.yml` ||
            name === `compose.${branch}.runtime.override.yml`
        : (name: string) => OVERRIDE.test(name);
    if ((await readdir(path)).some(relevant)) {
      return true;
    }
  }
  return false;
}

async function observeVolumes(copy: Copy): Promise<ComposeEvidence> {
  const { composeProject, cwd, env } = copy;
  const list = async (filter: string, format: string) => {
    const result = await copy.executeDocker(
      ["docker", "volume", "ls", "--filter", filter, "--format", format],
      {
        cwd,
        env: { ...env },
        stdin: "ignore",
        timeoutMs: 1500,
        maxStdoutBytes: 65_536,
        maxStderrBytes: 4096,
      }
    );
    return result.exitCode === 0 ? result.stdout.trim() : null;
  };
  // A project label survives down, even for a volume no longer declared.
  const labels = await list(
    `label=${COMPOSE_PROJECT_LABEL}=${composeProject}`,
    `{{json (.Label "${COMPOSE_PROJECT_LABEL}")}}`
  );
  if (labels === null) {
    return "unknown";
  }
  if (labels) {
    return labels
      .split("\n")
      .every((line) => JSON.parse(line) === composeProject)
      ? "present"
      : "unknown";
  }
  // Pre-existing volumes may lack labels. Only accept a negative result for
  // static, local declarations, including explicit volume names.
  const model: unknown = YAML.parse(await Bun.file(copy.composeFile).text());
  if (
    !(isRecord(model) && isRecord(model.services)) ||
    model.include !== undefined ||
    Object.values(model.services).some(
      (service) => !isRecord(service) || service.extends !== undefined
    ) ||
    (await hasAdditionalInputs(copy))
  ) {
    return "unknown";
  }
  const plan = planDeclaredVolumes({ ...model, name: composeProject });
  if (plan.external.length || !plan.declared.every(plainLocalVolume)) {
    return "unknown";
  }
  for (const { name } of plan.declared) {
    // Docker's name filter can match substrings. Only a full name collides.
    const matches = await list(`name=${name}`, "{{.Name}}");
    if (
      matches === null ||
      (matches !== "" &&
        matches
          .split("\n")
          .some((row) => !DATA_BACKUP_VOLUME_NAME.test(row) || row === name))
    ) {
      return "unknown";
    }
  }
  return "absent";
}
