import { resolve } from "node:path";
import { GLOBAL_PROJECTS_REGISTRY_FILENAME } from "../constants.ts";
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
  standardNativeIdentity,
} from "../lib/runtime-engine.ts";
import { candidateScope } from "./candidate-engine.ts";
import { CliUsageError } from "./command.ts";
import type { EngineProjectOptions } from "./compose-project-evidence.ts";
import { parseProjectSelectorOption } from "./project-selector.ts";
import type { SelectedRegistration } from "./selected-checkout.ts";

export async function selectEngineProject(opts: {
  readonly cwd: string;
  readonly path?: string;
  readonly project?: string;
  readonly onRegistration?: (selection: SelectedRegistration) => void;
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
  const lookup = async (registryPath?: string) =>
    selectRegisteredProjectByName({
      projects: (await readProjectsRegistry({ registryPath })).projects,
      name,
    });
  const caller = await lookup();
  const home = candidateScope.getStore()?.cliHome;
  const managed = home
    ? await lookup(resolve(home, GLOBAL_PROJECTS_REGISTRY_FILENAME))
    : null;
  if (
    caller &&
    managed &&
    (caller.repoRoot !== managed.repoRoot ||
      caller.projectDirName !== managed.projectDirName)
  ) {
    throw new CliUsageError(
      "The caller and candidate homes register different checkouts. Select the checkout by path."
    );
  }
  const registered = caller ?? managed;
  if (!registered) {
    return null;
  }
  if (home && !(caller && managed)) {
    opts.onRegistration?.({
      name,
      project: registered,
      missingFrom: caller ? "native" : "compose",
    });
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

/** Classify commands before even looking for a checkout or a Docker context. */
export function standardInvocationMode(
  command: string,
  opts: Readonly<Record<string, unknown>>
): "host" | "native" | "select" {
  if (
    command === "dev" ||
    (command === "projects" &&
      opts.observe === true &&
      opts.runtime !== true) ||
    (command === "doctor" && opts.installChecks === true)
  ) {
    return "host";
  }
  if (
    command === "doctor" &&
    (opts.nativePreflight === true ||
      opts.nativeCleanup !== undefined ||
      opts.nativeRunMapping !== undefined)
  ) {
    return "native";
  }
  return "select";
}

export async function resolveCliEngine(opts: {
  readonly selectProject?: () => Promise<ProjectInputSelection | null>;
  readonly options?: EngineProjectOptions;
  readonly starting?: boolean;
  /** Reuse the implicit bundle read for config output. Pins skip this read. */
  readonly onStandardBundle?: (available: boolean) => void;
  /** Platform default supplied by the caller, after checking availability. */
  readonly defaultEngine?: RuntimeEngine;
}): Promise<EngineSelection> {
  const environment = process.env.HACK_RUNTIME_BACKEND;
  if (parseRuntimeEngine(environment?.trim())) {
    return selectRuntimeEngine({ environment });
  }
  const selected = await opts.selectProject?.();
  const project = selected ? await readProjectEngine(selected) : undefined;
  if (project) {
    return selectRuntimeEngine({ project });
  }
  const global = requireEngineValue(
    await readGlobalConfig({ path: ENGINE_CONFIG_KEY })
  );
  if (
    !(global || opts.defaultEngine || candidateScope.getStore()) &&
    standardNativeIdentity !== undefined
  ) {
    const { resolveStandardEngine } = await import("./standard-engine.ts");
    return await resolveStandardEngine({
      identity: standardNativeIdentity,
      selected,
      options: opts.options,
      starting: opts.starting,
      onStandardBundle: opts.onStandardBundle,
    });
  }
  const choice = selectRuntimeEngine({
    global,
    defaultEngine:
      opts.defaultEngine ?? (candidateScope.getStore() ? "native" : undefined),
  });
  if (
    !selected ||
    choice.engine_source !== "default" ||
    choice.engine !== "native"
  ) {
    return choice;
  }
  const { observeComposeProject } = await import(
    "./compose-project-evidence.ts"
  );
  const evidence = await observeComposeProject(selected, opts.options ?? {});
  if (evidence === "unknown") {
    throw new HackCliError({
      code: "E_COMPOSE_FAILED",
      message:
        "Cannot determine whether this project has existing Compose data. Check Docker and the selected project, or select an engine explicitly.",
    });
  }
  return evidence === "present"
    ? { engine: "compose", engine_source: "default" }
    : choice;
}
