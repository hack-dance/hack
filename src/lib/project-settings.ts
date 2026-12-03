import { resolve } from "node:path";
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
  const bytes = await readNativeConfigInput({ path });
  const document = parseImportDocument({
    text: new TextDecoder().decode(bytes),
    document: "config",
  });
  const value: unknown = document.value;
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
