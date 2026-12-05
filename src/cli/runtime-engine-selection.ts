import { resolve } from "node:path";
import { HackCliError } from "../lib/cli-result.ts";
import { readGlobalConfig } from "../lib/config.ts";
import {
  discoverProjectInputs,
  inspectProjectInputsAtRoot,
  type ProjectInputSelection,
} from "../lib/project-input-selection.ts";
import {
  readNativeProjectSettings,
  readProjectSettings,
} from "../lib/project-settings.ts";
import {
  readProjectsRegistry,
  selectRegisteredProjectByName,
} from "../lib/projects-registry.ts";
import {
  ENGINE_CONFIG_KEY,
  type EngineSelection,
  parseRuntimeEngine,
  type RuntimeEngine,
  selectRuntimeEngine,
} from "../lib/runtime-engine.ts";
import { CliUsageError } from "./command.ts";
import { parseProjectSelectorOption } from "./project-selector.ts";

export async function selectEngineProject(opts: {
  readonly cwd: string;
  readonly path?: string;
  readonly project?: string;
}): Promise<ProjectInputSelection | null> {
  if (opts.project === undefined) {
    return await discoverProjectInputs({
      startDir: opts.path ? resolve(opts.cwd, opts.path) : opts.cwd,
    });
  }
  if (opts.path) {
    throw new CliUsageError("Use either --path or --project (not both).");
  }
  const { name } = parseProjectSelectorOption({ projectOpt: opts.project });
  const registry = await readProjectsRegistry();
  const registered = selectRegisteredProjectByName({
    projects: registry.projects,
    name,
  });
  if (!registered) {
    return null;
  }
  const selected = await inspectProjectInputsAtRoot({
    projectRoot: registered.repoRoot,
  });
  return {
    ...selected,
    composeDirectories: selected.composeDirectories.filter(
      (directory) => directory === registered.projectDirName
    ),
  };
}

export function requireEngineValue(value: unknown): RuntimeEngine | undefined {
  if (value === undefined) {
    return undefined;
  }
  const engine = parseRuntimeEngine(value);
  if (engine === undefined) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: "runtime.engine must be compose or native.",
    });
  }
  return engine;
}

export async function readAuthoredProjectEngine(
  path: string
): Promise<RuntimeEngine | undefined> {
  const settings = await readNativeProjectSettings(path);
  return requireEngineValue(settings.runtimeEngineSetting);
}

export async function readProjectEngine(
  selected: ProjectInputSelection | null
): Promise<RuntimeEngine | undefined> {
  const read = await readProjectSettings(selected);
  return requireEngineValue(read?.settings.runtimeEngineSetting);
}

export async function resolveCliEngine(opts: {
  readonly selectProject?: () => Promise<ProjectInputSelection | null>;
  readonly availability?: Parameters<
    typeof selectRuntimeEngine
  >[0]["availability"];
}): Promise<EngineSelection> {
  const environment = process.env.HACK_RUNTIME_BACKEND;
  if (parseRuntimeEngine(environment?.trim())) {
    return selectRuntimeEngine({ environment });
  }
  const project = opts.selectProject
    ? await readProjectEngine(await opts.selectProject())
    : undefined;
  if (project) {
    return selectRuntimeEngine({ project });
  }
  const global = requireEngineValue(
    await readGlobalConfig({ path: ENGINE_CONFIG_KEY })
  );
  return selectRuntimeEngine({ global, availability: opts.availability });
}
