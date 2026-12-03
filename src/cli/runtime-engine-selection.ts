import { resolve } from "node:path";
import { HackCliError } from "../lib/cli-result.ts";
import { readGlobalConfig } from "../lib/config.ts";
import { readNativeConfigInput } from "../lib/native-config-compiler.ts";
import { parseImportDocument } from "../lib/native-config-import-parser.ts";
import { readProjectConfigFiles } from "../lib/project.ts";
import {
  discoverProjectInputs,
  inspectProjectInputsAtRoot,
  type ProjectInputSelection,
} from "../lib/project-input-selection.ts";
import {
  readProjectsRegistry,
  selectRegisteredProjectByName,
} from "../lib/projects-registry.ts";
import {
  ENGINE_CONFIG_KEY,
  type EngineSelection,
  parseRuntimeEngine,
  type RuntimeEngine,
  readEngineSetting,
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
  const bytes = await readNativeConfigInput({ path });
  const authored = parseImportDocument({
    text: new TextDecoder().decode(bytes),
    document: "config",
  });
  return requireEngineValue(readEngineSetting(authored.value));
}

export async function readProjectEngine(
  selected: ProjectInputSelection | null
): Promise<RuntimeEngine | undefined> {
  if (selected?.kind === "native") {
    return await readAuthoredProjectEngine(selected.nativeFile);
  }
  const directory = selected?.composeDirectories[0];
  if (selected?.kind === "legacy" && directory) {
    const config = await readProjectConfigFiles(
      resolve(selected.projectRoot, directory)
    );
    return requireEngineValue(config.runtimeEngineSetting);
  }
  return undefined;
}

export async function resolveCliEngine(opts: {
  readonly selectProject?: () => Promise<ProjectInputSelection | null>;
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
  return selectRuntimeEngine({ global });
}
