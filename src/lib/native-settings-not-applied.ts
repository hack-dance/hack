import { inspectProjectInputsAtRoot } from "./project-input-selection.ts";
import {
  type ProjectSettings,
  readProjectSettings,
} from "./project-settings.ts";

/**
 * Project settings a native-format project accepts and validates but does
 * not apply yet (HACK-2854). The rule is "a setting is either applied or
 * reported, never silently ignored": until each is applied, `up`, `restart`
 * and `config validate` say so in one line per setting. Each setting's
 * application PR removes it here. Legacy projects never reach this.
 */
const NOT_APPLIED: readonly {
  readonly key: string;
  readonly set: (settings: ProjectSettings) => boolean;
}[] = [
  { key: "internal", set: (settings) => settings.internal !== undefined },
  { key: "oauth", set: (settings) => settings.oauth !== undefined },
  { key: "logs", set: (settings) => settings.logs !== undefined },
  {
    key: "native.startTimeoutSeconds",
    set: (settings) => settings.native?.startTimeoutSeconds !== undefined,
  },
];

export type NativeSettingsBackend = "compose" | "native";

/** The settings a native-format document sets that are not applied yet. */
export function nativeSettingsNotApplied(
  settings: ProjectSettings
): readonly string[] {
  return NOT_APPLIED.filter((entry) => entry.set(settings)).map(
    (entry) => entry.key
  );
}

/** One line per setting, naming the backend that does not apply it. */
export function nativeSettingsNotAppliedLines(opts: {
  readonly settings: ProjectSettings;
  readonly backend: NativeSettingsBackend;
}): readonly string[] {
  const engine =
    opts.backend === "compose" ? "the Compose backend" : "the native engine";
  return nativeSettingsNotApplied(opts.settings).map(
    (key) =>
      `${key} is set, not applied by ${engine} for a native-format project yet.`
  );
}

/**
 * Report the not-applied settings of the native-format project at
 * `projectRoot`. Silent for a legacy project or when the settings cannot be
 * read (the command's own read reports that).
 */
export async function warnNativeSettingsNotApplied(opts: {
  readonly projectRoot: string;
  readonly backend: NativeSettingsBackend;
  readonly warn: (line: string) => void;
}): Promise<void> {
  const read = await inspectProjectInputsAtRoot({
    projectRoot: opts.projectRoot,
  })
    .then(readProjectSettings)
    .catch(() => null);
  if (read?.format !== "native") {
    return;
  }
  for (const line of nativeSettingsNotAppliedLines({
    settings: read.settings,
    backend: opts.backend,
  })) {
    opts.warn(line);
  }
}
