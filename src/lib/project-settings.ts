import { resolve } from "node:path";
import {
  type ComposeServiceActivation,
  composeServiceActivation,
} from "./compose-service-activation.ts";
import { isRecord } from "./guards.ts";
import { readNativeConfigInput } from "./native-config-compiler.ts";
import { parseImportDocument } from "./native-config-import-parser.ts";
import {
  type ProjectConfig,
  parseProjectConfigRecord,
  readProjectConfigFiles,
} from "./project.ts";
import type { ProjectInputSelection } from "./project-input-selection.ts";

/**
 * Project settings that the legacy `hack.config.json` and the native project
 * document both carry under the same top-level keys (HACK-2854). Values have
 * the same meaning in either format.
 */
export const PROJECT_SETTINGS_KEYS = [
  "name",
  "open",
  "runtime",
  "min_cli_version",
  "dev_host",
  "internal",
  "oauth",
  "sessions",
  "logs",
  "tools",
  "requires",
  "native",
  "localDirectories",
] as const;

/** The parsed settings, in the `ProjectConfig` shape every reader already uses. */
export type ProjectSettings = Pick<
  ProjectConfig,
  | "name"
  | "open"
  | "runtimeEngineSetting"
  | "prerequisites"
  | "devHost"
  | "internal"
  | "oauth"
  | "sessions"
  | "logs"
  | "native"
  | "localDirectories"
  | "localDirectoriesError"
  | "ownership"
  | "configPath"
  | "parseError"
>;

export type ProjectSettingsRead = {
  /** Which format the settings came from. */
  readonly format: "legacy" | "native";
  readonly settings: ProjectSettings;
};

function pick(config: ProjectConfig): ProjectSettings {
  return {
    ...(config.name === undefined ? {} : { name: config.name }),
    ...(config.open === undefined ? {} : { open: config.open }),
    ...(config.runtimeEngineSetting === undefined
      ? {}
      : { runtimeEngineSetting: config.runtimeEngineSetting }),
    ...(config.prerequisites === undefined
      ? {}
      : { prerequisites: config.prerequisites }),
    ...(config.devHost === undefined ? {} : { devHost: config.devHost }),
    ...(config.internal === undefined ? {} : { internal: config.internal }),
    ...(config.oauth === undefined ? {} : { oauth: config.oauth }),
    ...(config.sessions === undefined ? {} : { sessions: config.sessions }),
    ...(config.logs === undefined ? {} : { logs: config.logs }),
    ...(config.native === undefined ? {} : { native: config.native }),
    ...(config.localDirectories === undefined
      ? {}
      : { localDirectories: config.localDirectories }),
    ...(config.localDirectoriesError === undefined
      ? {}
      : { localDirectoriesError: config.localDirectoriesError }),
    ownership: config.ownership,
    ...(config.configPath === undefined
      ? {}
      : { configPath: config.configPath }),
    ...(config.parseError === undefined
      ? {}
      : { parseError: config.parseError }),
  };
}

/**
 * Settings from a native project document. Only the settings keys are passed
 * to the shared legacy parser, so native workload keys can never be read as
 * legacy configuration. The bytes come from the bounded native reader; a
 * document that is not a JSON object yields `parseError`, as in legacy.
 */
export async function readNativeProjectSettings(
  path: string
): Promise<ProjectSettings> {
  return nativeSettingsFromDocument(await readNativeDocument(path), path);
}

async function readNativeDocument(path: string): Promise<unknown> {
  const bytes = await readNativeConfigInput({ path });
  return parseImportDocument({
    text: new TextDecoder().decode(bytes),
    document: "config",
  }).value;
}

function nativeSettingsFromDocument(
  value: unknown,
  path: string
): ProjectSettings {
  if (!isRecord(value)) {
    return pick(parseProjectConfigRecord(value, path));
  }
  const settings: Record<string, unknown> = {};
  for (const key of PROJECT_SETTINGS_KEYS) {
    if (Object.hasOwn(value, key)) {
      settings[key] = value[key];
    }
  }
  return pick(parseProjectConfigRecord(settings, path));
}

/** What the project listing reads from a native project document (HACK-3022). */
export type NativeProjectListing = {
  readonly settings: ProjectSettings;
  /** Declared service names, sorted. */
  readonly services: readonly string[];
  /** Declared job names, sorted. A job's containers are not service state. */
  readonly jobs: readonly string[];
  /** Service profiles and required dependencies, for the project state. */
  readonly activation: ComposeServiceActivation;
};

/**
 * Settings and workload names of a native project document, from one bounded
 * read. Null when the file cannot be read, is not a JSON object, or has a
 * `services` or `jobs` value that is not an object. This is not validation:
 * `hack config validate` (the compiler) stays the authority on the file.
 */
export async function readNativeProjectListing(
  path: string
): Promise<NativeProjectListing | null> {
  let value: unknown;
  try {
    value = await readNativeDocument(path);
  } catch {
    return null;
  }
  if (!isRecord(value)) {
    return null;
  }
  const services = value.services ?? {};
  const jobs = value.jobs ?? {};
  if (!(isRecord(services) && isRecord(jobs))) {
    return null;
  }
  return {
    settings: nativeSettingsFromDocument(value, path),
    services: Object.keys(services).sort(),
    jobs: Object.keys(jobs).sort(),
    activation: composeServiceActivation({
      services: nativeActivationServices(services),
    }),
  };
}

/**
 * The activation reader takes Compose shapes. A native `depends_on` entry is
 * `{ service, condition }` or `{ job, condition }`, always required; only the
 * service entries are dependencies of a listed service.
 */
function nativeActivationServices(
  services: Record<string, unknown>
): Record<string, unknown> {
  const translated: Record<string, unknown> = Object.create(null);
  for (const [name, service] of Object.entries(services)) {
    translated[name] = isRecord(service)
      ? {
          profiles: service.profiles,
          depends_on: Array.isArray(service.depends_on)
            ? service.depends_on.flatMap((dependency) =>
                isRecord(dependency) && typeof dependency.service === "string"
                  ? [dependency.service]
                  : []
              )
            : [],
        }
      : service;
  }
  return translated;
}

/**
 * The one settings accessor for a selected project, in either format. A
 * conflict or an empty selection has no settings (`null`); callers keep
 * their existing refusal for those.
 */
export async function readProjectSettings(
  selected: ProjectInputSelection | null
): Promise<ProjectSettingsRead | null> {
  if (selected?.kind === "native") {
    return {
      format: "native",
      settings: await readNativeProjectSettings(selected.nativeFile),
    };
  }
  const directory = selected?.composeDirectories[0];
  if (selected?.kind === "legacy" && directory) {
    return {
      format: "legacy",
      settings: pick(
        await readProjectConfigFiles(resolve(selected.projectRoot, directory))
      ),
    };
  }
  return null;
}
