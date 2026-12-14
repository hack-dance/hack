import { dirname, resolve } from "node:path";
import { nativePlatformRefusal } from "../backends/native-beta.ts";
import { installedNativeAvailable } from "../backends/native-runtime-client.ts";
import type { CliContext, CommandHandlerFor } from "../cli/command.ts";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { optJson, optPath, optProject } from "../cli/options.ts";
import {
  parseProjectSelectorOption,
  resolveRegisteredProjectOption,
  UnknownProjectUsageError,
} from "../cli/project-selector.ts";
import {
  readProjectEngine,
  resolveCliEngine,
  selectEngineProject,
} from "../cli/runtime-engine-selection.ts";
import {
  GLOBAL_ONLY_EXTENSION_IDS,
  PROJECT_CONFIG_FILENAME,
  PROJECT_CONFIG_LEGACY_FILENAME,
} from "../constants.ts";
import {
  emitCliResult,
  errorResult,
  HackCliError,
  okResult,
} from "../lib/cli-result.ts";
import { readGlobalConfig } from "../lib/config.ts";
import { resolveGlobalConfigPath } from "../lib/config-paths.ts";
import {
  DEFAULT_DOMAIN_CONFIG_KEY,
  parseDefaultDomain,
} from "../lib/default-domain.ts";
import { withEnvLayerLock } from "../lib/env-layer-lock.ts";
import {
  ensureDir,
  readTextFile,
  writeTextFileAtomicIfChanged,
  writeTextFileIfChanged,
} from "../lib/fs.ts";
import {
  LOGGING_ENABLED_CONFIG_KEY,
  parseLoggingEnabled,
} from "../lib/global-logging.ts";
import { isRecord } from "../lib/guards.ts";
import {
  HOST_CA_BUNDLE_CONFIG_KEY,
  parseHostCaBundleSetting,
} from "../lib/host-ca-bundle.ts";
import { MissingProjectContextError } from "../lib/missing-project-error.ts";
import {
  compileNativeConfig,
  readNativeConfigInput,
} from "../lib/native-config-compiler.ts";
import type { ProjectContext } from "../lib/project.ts";
import {
  findProjectContext,
  findProjectContextAtRoot,
} from "../lib/project.ts";
import {
  assertLegacyProjectDirectory,
  type ProjectInputSelection,
  ProjectInputSelectionError,
} from "../lib/project-input-selection.ts";
import { upsertProjectRegistration } from "../lib/projects-registry.ts";
import {
  PROXY_BIND_CONFIG_KEY,
  parseProxyBindAddress,
} from "../lib/proxy-bind.ts";
import {
  ENGINE_CONFIG_KEY,
  ENGINE_DATA_NOTICE,
  parseRuntimeEngine,
  type RuntimeEngine,
  readEngineSetting,
  standardNativeIdentity,
} from "../lib/runtime-engine.ts";
import { parseSessionsMuxMode } from "../mux/mux-config.ts";
import { logger } from "../ui/logger.ts";
import { configAdoptCommand } from "./config-adopt.ts";
import { configApplyCommand, configShowCommand } from "./config-editor.ts";
import { configImportCommand } from "./config-import.ts";
import { configPlanCommand } from "./config-plan.ts";
import { configValidateCommand } from "./config-validate.ts";

type ConfigReadResult =
  | {
      readonly ok: true;
      readonly path: string;
      readonly value: Record<string, unknown>;
      readonly text?: string | null;
    }
  | { readonly ok: false; readonly error: string };

const configSpec = defineCommand({
  name: "config",
  summary: "Read/write legacy config or validate native project configuration",
  group: "Project",
  options: [],
  positionals: [],
  subcommands: [],
} as const);

const optGlobal = defineOption({
  name: "global",
  type: "boolean",
  long: "--global",
  description: "Read/write global ~/.hack/hack.config.json",
} as const);

const configGetOptions = [optPath, optProject, optGlobal, optJson] as const;
const configGetPositionals = [{ name: "key", required: true }] as const;

const configSetOptions = [optPath, optProject, optGlobal, optJson] as const;
const configSetPositionals = [
  { name: "key", required: true },
  { name: "value", required: true },
] as const;

const configGetSpec = defineCommand({
  name: "get",
  summary: "Read a config value",
  description:
    "Use runtime.engine --json to read the configured and active engine. Native is an Apple Silicon preview.",
  group: "Project",
  options: configGetOptions,
  positionals: configGetPositionals,
  subcommands: [],
} as const);

const configSetSpec = defineCommand({
  name: "set",
  summary: "Update a config value",
  description:
    "Set runtime.engine to compose or native (Apple Silicon preview). Stop running projects on the old engine first. Volumes and images stay with their original engine.",
  group: "Project",
  options: configSetOptions,
  positionals: configSetPositionals,
  subcommands: [],
} as const);

const handleConfigGet: CommandHandlerFor<typeof configGetSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const key = (args.positionals.key ?? "").trim();
  if (key === ENGINE_CONFIG_KEY) {
    const selected = await engineConfigTarget(ctx, args.options);
    const data = await engineConfigData(selected);
    if (args.options.json) {
      emitCliResult({ result: okResult({ data }) });
    } else {
      process.stdout.write(`${data.configured ?? data.engine}\n`);
    }
    return 0;
  }
  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    globalOpt: args.options.global === true,
    touchRegistration: false,
  });

  if (key.length === 0) {
    throw new CliUsageError("Missing required argument: key");
  }

  const parsedKey = normalizeControlPlaneExtensionPath({
    path: parseKeyPath({ raw: key }),
  });
  if (parsedKey.length === 0) {
    throw new CliUsageError("Invalid config key.");
  }

  const read = await readConfigObject({ target: project });
  if (!read.ok) {
    return configReadError(read.error, args.options.json);
  }

  const value = getPathValue({ target: read.value, path: parsedKey });
  if (value === undefined) {
    return configReadError(`Key not found: ${key}`, args.options.json);
  }

  if (args.options.json) {
    emitCliResult({ result: okResult({ data: { value } }) });
    return 0;
  }
  if (typeof value === "string") {
    process.stdout.write(`${value}\n`);
    return 0;
  }

  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`);
  return 0;
};

const handleConfigSet: CommandHandlerFor<typeof configSetSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const key = (args.positionals.key ?? "").trim();
  if (key === ENGINE_CONFIG_KEY) {
    const value = parseRuntimeEngine(
      parseValue({ raw: args.positionals.value ?? "" })
    );
    if (!value) {
      throw new CliUsageError("runtime.engine must be compose or native.");
    }
    const selected = await engineConfigTarget(ctx, args.options);
    const changed = await writeEngineSetting(
      selected,
      args.options.project,
      value
    );
    if (args.options.json) {
      emitCliResult({
        result: okResult({
          data: {
            ...(await engineConfigData(selected)),
            changed,
            notice: ENGINE_DATA_NOTICE,
          },
        }),
      });
    } else {
      process.stdout.write(
        `${changed ? "Updated runtime.engine." : "No changes needed."} ${ENGINE_DATA_NOTICE} Start the project on the selected engine when ready.\n`
      );
    }
    return 0;
  }
  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    globalOpt: args.options.global === true,
    touchRegistration: false,
  });

  if (key.length === 0) {
    throw new CliUsageError("Missing required argument: key");
  }
  const parsedKey = normalizeControlPlaneExtensionPath({
    path: parseKeyPath({ raw: key }),
  });
  if (parsedKey.length === 0) {
    throw new CliUsageError("Invalid config key.");
  }

  const valueRaw = (args.positionals.value ?? "").trim();
  const value = parseConfigSetValue({
    target: project,
    path: parsedKey,
    raw: valueRaw,
  });

  const globalOnlyKey = resolveGlobalOnlyKey({ path: parsedKey });
  if (globalOnlyKey && project.scope === "project") {
    const message = `Key ${globalOnlyKey} is global-only. Re-run with --global.`;
    if (args.options.json) {
      return configReadError(message, true);
    }
    logger.error({ message });
    logger.info({
      message: `Fix: hack config set --global '${key}' ${valueRaw}`,
    });
    return 1;
  }

  const write = () =>
    updateConfigValue(project, parsedKey, value, args.options.json);
  if (project.scope === "global") {
    return await write();
  }
  await assertLegacyProjectDirectory({
    projectDir: project.project.projectDir,
  });
  return await withEnvLayerLock({
    layerPath: project.project.configFile,
    run: write,
  });
};

async function updateConfigValue(
  project: ConfigTarget,
  parsedKey: readonly string[],
  value: unknown,
  json: boolean | undefined
): Promise<number> {
  const read = await readConfigJsonForSet({ target: project });
  if (!read.ok) {
    return configReadError(read.error, json);
  }

  const update = setPathValue({ target: read.value, path: parsedKey, value });
  if (update.error) {
    return configReadError(update.error, json);
  }
  pruneLegacyControlPlaneExtensionEntry({
    target: read.value,
    path: parsedKey,
  });

  const nextText = `${JSON.stringify(read.value, null, 2)}\n`;
  if (project.scope === "global") {
    await ensureDir(dirname(read.path));
  } else {
    await assertLegacyProjectDirectory({
      projectDir: project.project.projectDir,
    });
  }
  const result = await writeTextFileIfChanged(read.path, nextText);

  if (result.changed && project.scope === "project") {
    await touchProjectRegistration(project.project);
  }

  if (json) {
    emitCliResult({ result: okResult({ data: { changed: result.changed } }) });
    return 0;
  }
  logger.success({
    message: result.changed ? `Updated ${read.path}` : "No changes needed.",
  });
  return 0;
}

type EngineConfigOptions = {
  readonly path?: string;
  readonly project?: string;
  readonly global?: boolean;
};

async function engineConfigTarget(
  ctx: CliContext,
  options: EngineConfigOptions
): Promise<ProjectInputSelection | null> {
  if (options.global) {
    if (options.path || options.project !== undefined) {
      throw new CliUsageError("Use --global without --path or --project.");
    }
    return null;
  }
  const selected = await selectEngineProject({ cwd: ctx.cwd, ...options });
  if (selected?.kind === "conflict") {
    throw new ProjectInputSelectionError("conflict");
  }
  if (!selected) {
    if (options.project !== undefined) {
      await resolveRegisteredProjectOption({ projectOpt: options.project });
    }
    throw new MissingProjectContextError();
  }
  return selected;
}

async function engineConfigData(selected: ProjectInputSelection | null) {
  const configured = selected
    ? await readProjectEngine(selected)
    : parseRuntimeEngine(await readGlobalConfig({ path: ENGINE_CONFIG_KEY }));
  let installed: boolean | undefined;
  const effective = await resolveCliEngine({
    selectProject: selected ? async () => selected : undefined,
    onStandardBundle: (available) => {
      installed = available;
    },
  });
  if (standardNativeIdentity !== undefined && installed === undefined) {
    const { standardBundleInstalled } = await import(
      "../lib/standard-native-bundle.ts"
    );
    installed = await standardBundleInstalled(standardNativeIdentity);
  }
  return {
    ...effective,
    configured: configured ?? null,
    native_available: installed ?? installedNativeAvailable(),
    native_preview: true,
  };
}

// Selection already checked both registries. Recheck just the selected
// directory, never a caller-only registry or a newly discovered ancestor.
async function engineWriteTarget(
  selected: ProjectInputSelection | null,
  projectOpt: string | undefined
): Promise<ConfigTarget> {
  if (!selected) {
    return { scope: "global", path: resolveGlobalConfigPath() };
  }
  const projectDirName = selected.composeDirectories[0];
  const project =
    projectDirName &&
    (await findProjectContextAtRoot({
      projectRoot: selected.projectRoot,
      projectDirName,
    }));
  if (project) {
    return { scope: "project", project };
  }
  if (projectOpt !== undefined) {
    throw new UnknownProjectUsageError(
      parseProjectSelectorOption({ projectOpt })
    );
  }
  throw new MissingProjectContextError();
}

async function writeEngineSetting(
  selected: ProjectInputSelection | null,
  projectOpt: string | undefined,
  engine: RuntimeEngine
): Promise<boolean> {
  if (engine === "native") {
    const reason = nativePlatformRefusal({
      platform: process.platform,
      arch: process.arch,
      env: process.env,
    });
    if (reason) {
      throw new HackCliError({
        code: "E_UNSUPPORTED_PLATFORM",
        message: reason,
      });
    }
  }
  if (selected?.kind === "native") {
    return await writeAuthoredEngine(selected.nativeFile, engine);
  }
  const target = await engineWriteTarget(selected, projectOpt);
  const read = await readConfigJsonForSet({ target });
  if (!read.ok) {
    throw new CliUsageError(read.error);
  }
  const before = read.text;
  if (readEngineSetting(read.value) === engine) {
    return false;
  }
  const update = setPathValue({
    target: read.value,
    path: ["runtime", "engine"],
    value: engine,
  });
  if (update.error) {
    throw new CliUsageError(update.error);
  }
  if (!selected) {
    await ensureDir(dirname(read.path));
  }
  return (
    await writeTextFileAtomicIfChanged(
      read.path,
      `${JSON.stringify(read.value, null, 2)}\n`,
      {
        expectedExisting: before,
        ...(target.scope === "project"
          ? {
              validatePath: () =>
                assertLegacyProjectDirectory({
                  projectDir: target.project.projectDir,
                }),
            }
          : {}),
      }
    )
  ).changed;
}

async function writeAuthoredEngine(
  path: string,
  engine: RuntimeEngine
): Promise<boolean> {
  const bytes = await readNativeConfigInput({ path });
  const previous = await compileNativeConfig({ input: bytes });
  if (!previous.ok) {
    throw new CliUsageError(
      "Validate and fix the native project file before setting its engine."
    );
  }
  const text = new TextDecoder().decode(bytes);
  const read = parseJsonObject({ text, path });
  if (!read.ok) {
    throw new CliUsageError("Cannot parse the native project file.");
  }
  if (readEngineSetting(read.value) === engine) {
    return false;
  }
  const update = setPathValue({
    target: read.value,
    path: ["runtime", "engine"],
    value: engine,
  });
  if (update.error) {
    throw new CliUsageError(update.error);
  }
  const next = `${JSON.stringify(read.value, null, 2)}\n`;
  if (
    !(await compileNativeConfig({ input: new TextEncoder().encode(next) })).ok
  ) {
    throw new CliUsageError(
      "Cannot validate the updated engine in the native project file."
    );
  }
  return (
    await writeTextFileAtomicIfChanged(path, next, {
      expectedExisting: text,
      noFollowTarget: true,
    })
  ).changed;
}

function configReadError(message: string, json: boolean | undefined): number {
  if (json) {
    emitCliResult({
      result: errorResult({ code: "E_CONFIG_INVALID", message }),
    });
  } else {
    logger.error({ message });
  }
  return 1;
}

export const configCommand = defineCommand({
  ...configSpec,
  subcommands: [
    withHandler(configGetSpec, handleConfigGet),
    withHandler(configSetSpec, handleConfigSet),
    configShowCommand,
    configValidateCommand,
    configApplyCommand,
    configPlanCommand,
    configImportCommand,
    configAdoptCommand,
  ],
} as const);

type ConfigTarget =
  | { readonly scope: "global"; readonly path: string }
  | { readonly scope: "project"; readonly project: ProjectContext };

function parseConfigSetValue(opts: {
  readonly target: ConfigTarget;
  readonly path: readonly string[];
  readonly raw: string;
}): unknown {
  const value = parseValue({ raw: opts.raw });
  if (opts.path.join(".") === "sessions.mux") {
    const mode = parseSessionsMuxMode(value);
    if (!mode) {
      throw new CliUsageError("sessions.mux must be auto, tmux, or none.");
    }
    return mode;
  }
  if (opts.path.join(".") === PROXY_BIND_CONFIG_KEY) {
    return parseGlobalProxyBind({ target: opts.target, value });
  }
  if (opts.path.join(".") === HOST_CA_BUNDLE_CONFIG_KEY) {
    return parseGlobalHostCaBundle({ target: opts.target, value });
  }
  if (opts.path.join(".") === LOGGING_ENABLED_CONFIG_KEY) {
    if (opts.target.scope === "project") {
      throw new CliUsageError(
        `${LOGGING_ENABLED_CONFIG_KEY} is global-only. Re-run with --global.`
      );
    }
    try {
      return parseLoggingEnabled(value);
    } catch (error) {
      throw new CliUsageError(
        error instanceof Error
          ? error.message
          : `Invalid ${LOGGING_ENABLED_CONFIG_KEY}`
      );
    }
  }
  if (opts.path.join(".") !== DEFAULT_DOMAIN_CONFIG_KEY) {
    return value;
  }
  if (opts.target.scope === "project") {
    throw new CliUsageError(
      "default_domain is global-only. Use --global for new projects, or --dev-host during this project's init."
    );
  }
  try {
    return parseDefaultDomain(value);
  } catch (error) {
    throw new CliUsageError(
      error instanceof Error ? error.message : "Invalid default_domain"
    );
  }
}

/** Stored as `off`, `auto` or an absolute path; the file is checked at `hack up`. */
function parseGlobalHostCaBundle(opts: {
  readonly target: ConfigTarget;
  readonly value: unknown;
}): string {
  if (opts.target.scope === "project") {
    throw new CliUsageError(
      `${HOST_CA_BUNDLE_CONFIG_KEY} is global-only. Re-run with --global.`
    );
  }
  try {
    const setting = parseHostCaBundleSetting(opts.value);
    return setting.mode === "path" ? setting.path : setting.mode;
  } catch (error) {
    throw new CliUsageError(
      error instanceof Error
        ? error.message
        : `Invalid ${HOST_CA_BUNDLE_CONFIG_KEY}`
    );
  }
}

function parseGlobalProxyBind(opts: {
  readonly target: ConfigTarget;
  readonly value: unknown;
}): string {
  if (opts.target.scope === "project") {
    throw new CliUsageError(
      `${PROXY_BIND_CONFIG_KEY} is global-only. Re-run with --global.`
    );
  }
  try {
    return parseProxyBindAddress(opts.value);
  } catch (error) {
    throw new CliUsageError(
      error instanceof Error
        ? error.message
        : `Invalid ${PROXY_BIND_CONFIG_KEY}`
    );
  }
}
async function resolveProjectForArgs(opts: {
  readonly ctx: CliContext;
  readonly pathOpt: string | undefined;
  readonly projectOpt: string | undefined;
  readonly globalOpt: boolean;
  readonly touchRegistration: boolean;
}): Promise<ConfigTarget> {
  if (opts.globalOpt) {
    if (opts.pathOpt || opts.projectOpt !== undefined) {
      throw new CliUsageError("Use --global without --path or --project.");
    }
    return { scope: "global", path: resolveGlobalConfigPath() };
  }

  if (opts.pathOpt && opts.projectOpt !== undefined) {
    throw new CliUsageError("Use either --path or --project (not both).");
  }

  if (opts.projectOpt !== undefined) {
    const fromRegistry = await resolveRegisteredProjectOption({
      projectOpt: opts.projectOpt,
    });
    if (opts.touchRegistration) {
      await touchProjectRegistration(fromRegistry);
    }
    return { scope: "project", project: fromRegistry };
  }

  const startDir = opts.pathOpt
    ? resolve(opts.ctx.cwd, opts.pathOpt)
    : opts.ctx.cwd;
  const project = await requireProjectContext(startDir);
  if (opts.touchRegistration) {
    await touchProjectRegistration(project);
  }
  return { scope: "project", project };
}

async function requireProjectContext(
  startDir: string
): Promise<ProjectContext> {
  const ctx = await findProjectContext(startDir);
  if (!ctx) {
    throw new MissingProjectContextError();
  }
  return ctx;
}

async function touchProjectRegistration(
  project: ProjectContext
): Promise<void> {
  const outcome = await upsertProjectRegistration({ project });
  if (outcome.status === "conflict") {
    logger.warn({
      message: [
        `Project name conflict: "${outcome.conflictName}" is already registered at ${outcome.existing.repoRoot}`,
        `Incoming project dir: ${outcome.incoming.projectDir}`,
        "Tip: rename one project (hack.config.json name) to keep names unique.",
      ].join("\n"),
    });
  }
}

async function readConfigObject(opts: {
  readonly target: ConfigTarget;
}): Promise<ConfigReadResult> {
  if (opts.target.scope === "global") {
    const jsonText = await readTextFile(opts.target.path);
    if (jsonText === null) {
      return {
        ok: false,
        error: `Missing global config at ${opts.target.path}. Run: hack config set --global <key> <value>`,
      };
    }
    const parsed = parseJsonObject({ text: jsonText, path: opts.target.path });
    return parsed.ok
      ? { ok: true, path: opts.target.path, value: parsed.value }
      : parsed;
  }

  const jsonPath = resolve(
    opts.target.project.projectDir,
    PROJECT_CONFIG_FILENAME
  );
  await assertLegacyProjectDirectory({
    projectDir: opts.target.project.projectDir,
  });
  const jsonText = await readTextFile(jsonPath);
  if (jsonText !== null) {
    const parsed = parseJsonObject({ text: jsonText, path: jsonPath });
    return parsed.ok
      ? { ok: true, path: jsonPath, value: parsed.value }
      : parsed;
  }

  const tomlPath = resolve(
    opts.target.project.projectDir,
    PROJECT_CONFIG_LEGACY_FILENAME
  );
  const tomlText = await readTextFile(tomlPath);
  if (tomlText !== null) {
    let parsed: unknown;
    try {
      parsed = Bun.TOML.parse(tomlText);
    } catch (error: unknown) {
      const message = error instanceof Error ? error.message : "Invalid TOML";
      return { ok: false, error: `Failed to parse ${tomlPath}: ${message}` };
    }
    if (!isRecord(parsed)) {
      return { ok: false, error: `Expected ${tomlPath} to be an object.` };
    }
    return { ok: true, path: tomlPath, value: parsed };
  }

  return {
    ok: false,
    error: `Missing ${PROJECT_CONFIG_FILENAME}. Run: hack init`,
  };
}

async function readConfigJsonForSet(opts: {
  readonly target: ConfigTarget;
}): Promise<ConfigReadResult> {
  if (opts.target.scope === "global") {
    const jsonText = await readTextFile(opts.target.path);
    if (jsonText === null) {
      return { ok: true, path: opts.target.path, value: {}, text: null };
    }
    const parsed = parseJsonObject({ text: jsonText, path: opts.target.path });
    if (!parsed.ok) {
      return parsed;
    }
    return {
      ok: true,
      path: opts.target.path,
      value: parsed.value,
      text: jsonText,
    };
  }

  const jsonPath = resolve(
    opts.target.project.projectDir,
    PROJECT_CONFIG_FILENAME
  );
  await assertLegacyProjectDirectory({
    projectDir: opts.target.project.projectDir,
  });
  const jsonText = await readTextFile(jsonPath);
  if (jsonText === null) {
    const tomlPath = resolve(
      opts.target.project.projectDir,
      PROJECT_CONFIG_LEGACY_FILENAME
    );
    const tomlText = await readTextFile(tomlPath);
    if (tomlText !== null) {
      return {
        ok: false,
        error: `Legacy config found at ${tomlPath}. Convert to ${PROJECT_CONFIG_FILENAME} to use config set.`,
      };
    }
    return {
      ok: false,
      error: `Missing ${PROJECT_CONFIG_FILENAME}. Run: hack init`,
    };
  }

  const parsed = parseJsonObject({ text: jsonText, path: jsonPath });
  if (!parsed.ok) {
    return parsed;
  }
  return { ok: true, path: jsonPath, value: parsed.value, text: jsonText };
}

function parseJsonObject(opts: {
  readonly text: string;
  readonly path: string;
}):
  | { readonly ok: true; readonly value: Record<string, unknown> }
  | { readonly ok: false; readonly error: string } {
  let parsed: unknown;
  try {
    parsed = JSON.parse(opts.text);
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : "Invalid JSON";
    return { ok: false, error: `Failed to parse ${opts.path}: ${message}` };
  }

  if (!isRecord(parsed)) {
    return { ok: false, error: `Expected ${opts.path} to be an object.` };
  }

  return { ok: true, value: parsed };
}

function parseKeyPath(opts: { readonly raw: string }): readonly string[] {
  const parts: string[] = [];
  let buffer = "";
  let state: ParseKeyState = {
    escaped: false,
    inBracket: false,
    quote: null,
  };

  const pushBuffer = () => {
    const trimmed = buffer.trim();
    if (trimmed.length > 0) {
      parts.push(trimmed);
    }
    buffer = "";
  };

  for (let i = 0; i < opts.raw.length; i += 1) {
    const ch = opts.raw[i] ?? "";
    const result = state.inBracket
      ? handleBracketChar({ ch, buffer, state })
      : handleRootChar({ ch, buffer, state });
    buffer = result.buffer;
    state = result.state;
    if (result.push) {
      pushBuffer();
    }
  }

  if (state.escaped) {
    buffer += "\\";
  }
  if (buffer.length > 0) {
    pushBuffer();
  }

  return parts;
}

type ParseKeyState = {
  readonly escaped: boolean;
  readonly inBracket: boolean;
  readonly quote: '"' | "'" | null;
};

type ParseKeyStep = {
  readonly buffer: string;
  readonly state: ParseKeyState;
  readonly push: boolean;
};

function handleBracketChar(opts: {
  readonly ch: string;
  readonly buffer: string;
  readonly state: ParseKeyState;
}): ParseKeyStep {
  const { ch } = opts;
  const { buffer, state } = opts;
  if (state.escaped) {
    return {
      buffer: buffer + ch,
      state: { ...state, escaped: false },
      push: false,
    };
  }
  if (ch === "\\") {
    return { buffer, state: { ...state, escaped: true }, push: false };
  }
  if (state.quote) {
    if (ch === state.quote) {
      return { buffer, state: { ...state, quote: null }, push: false };
    }
    return { buffer: buffer + ch, state, push: false };
  }
  if (ch === "'" || ch === '"') {
    return { buffer, state: { ...state, quote: ch }, push: false };
  }
  if (ch === "]") {
    return { buffer, state: { ...state, inBracket: false }, push: true };
  }
  return { buffer: buffer + ch, state, push: false };
}

function handleRootChar(opts: {
  readonly ch: string;
  readonly buffer: string;
  readonly state: ParseKeyState;
}): ParseKeyStep {
  const { ch } = opts;
  const { buffer, state } = opts;
  if (state.escaped) {
    return {
      buffer: buffer + ch,
      state: { ...state, escaped: false },
      push: false,
    };
  }
  if (ch === "\\") {
    return { buffer, state: { ...state, escaped: true }, push: false };
  }
  if (ch === ".") {
    return { buffer, state, push: true };
  }
  if (ch === "[") {
    const hasBuffer = buffer.trim().length > 0;
    return {
      buffer,
      state: { ...state, inBracket: true },
      push: hasBuffer,
    };
  }
  return { buffer: buffer + ch, state, push: false };
}

function resolveGlobalOnlyKey(opts: {
  readonly path: readonly string[];
}): string | null {
  if (opts.path[0] !== "controlPlane") {
    return null;
  }
  const section = opts.path[1];
  if (section === "gateway") {
    const key = opts.path[2];
    if (key === "allowWrites" || key === "bind" || key === "port") {
      return `controlPlane.gateway.${key}`;
    }
    return null;
  }
  if (section === "extensions") {
    const extensionId = opts.path[2];
    if (!extensionId) {
      return null;
    }
    const globalOnlyExtensions = new Set(GLOBAL_ONLY_EXTENSION_IDS);
    if (
      globalOnlyExtensions.has(
        extensionId as (typeof GLOBAL_ONLY_EXTENSION_IDS)[number]
      )
    ) {
      return `controlPlane.extensions["${extensionId}"]`;
    }
  }
  return null;
}

function getPathValue(opts: {
  readonly target: Record<string, unknown>;
  readonly path: readonly string[];
}): unknown {
  let current: unknown = opts.target;
  for (const key of opts.path) {
    if (!isRecord(current)) {
      return undefined;
    }
    current = current[key];
    if (current === undefined) {
      return undefined;
    }
  }
  return current;
}

function setPathValue(opts: {
  readonly target: Record<string, unknown>;
  readonly path: readonly string[];
  readonly value: unknown;
}): { readonly error?: string } {
  let current: Record<string, unknown> = opts.target;
  for (let i = 0; i < opts.path.length - 1; i += 1) {
    const key = opts.path[i] ?? "";
    const existing = current[key];
    if (existing === undefined) {
      const next: Record<string, unknown> = {};
      current[key] = next;
      current = next;
      continue;
    }
    if (!isRecord(existing)) {
      return {
        error: `Cannot set ${opts.path.join(".")}: ${opts.path.slice(0, i + 1).join(".")} is not an object.`,
      };
    }
    current = existing;
  }

  const lastKey = opts.path.at(-1) ?? "";
  current[lastKey] = opts.value;
  return {};
}

function parseValue(opts: { readonly raw: string }): unknown {
  const trimmed = opts.raw.trim();
  if (trimmed.length === 0) {
    return "";
  }
  try {
    return JSON.parse(trimmed);
  } catch {
    return opts.raw;
  }
}

function normalizeControlPlaneExtensionPath(opts: {
  readonly path: readonly string[];
}): readonly string[] {
  const [root, second, ...rest] = opts.path;
  if (root !== "controlPlane") {
    return opts.path;
  }
  if (second === "extensions") {
    return opts.path;
  }
  if (!second?.startsWith("dance.hack.") || rest.length === 0) {
    return opts.path;
  }
  return ["controlPlane", "extensions", second, ...rest];
}

function pruneLegacyControlPlaneExtensionEntry(opts: {
  readonly target: Record<string, unknown>;
  readonly path: readonly string[];
}): void {
  const [root, section, extensionId] = opts.path;
  if (root !== "controlPlane" || section !== "extensions") {
    return;
  }
  if (!extensionId?.startsWith("dance.hack.")) {
    return;
  }
  const controlPlane = opts.target.controlPlane;
  if (!isRecord(controlPlane)) {
    return;
  }
  if (!(extensionId in controlPlane)) {
    return;
  }
  delete controlPlane[extensionId];
}
