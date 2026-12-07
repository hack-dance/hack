import { isRecord } from "./guards.ts";
import { nativeAuthoredStartTimeoutLines } from "./native-authored-start-timeout.ts";
import { readNativeConfigInput } from "./native-config-compiler.ts";
import { parseImportDocument } from "./native-config-import-parser.ts";
import { inspectProjectInputsAtRoot } from "./project-input-selection.ts";

/**
 * Project settings a native-format project accepts and validates but does
 * not apply yet (HACK-2854). The rule is "a setting is either applied or
 * reported, never silently ignored": until each is applied, `up`, `restart`
 * and `config validate` say so in one line per setting. Each setting's
 * application PR removes it here. Legacy projects never reach this.
 *
 * Presence is read from the authored document, not the parsed settings: the
 * shared parser drops explicit defaults such as `oauth: { enabled: false }`,
 * and an authored value is reported even when it matches a default.
 */
export type NativeSettingsBackend = "compose" | "native";

const NOT_APPLIED: readonly {
  readonly key: string;
  readonly set: (document: Record<string, unknown>) => boolean;
  /** Backends that do not apply it; the native engine applies the start timeout. */
  readonly backends: readonly NativeSettingsBackend[];
}[] = [
  {
    key: "internal",
    set: (document) => Object.hasOwn(document, "internal"),
    backends: ["compose", "native"],
  },
  {
    key: "logs",
    set: (document) => Object.hasOwn(document, "logs"),
    backends: ["compose", "native"],
  },
  {
    key: "native.startTimeoutSeconds",
    set: (document) =>
      isRecord(document.native) &&
      Object.hasOwn(document.native, "startTimeoutSeconds"),
    backends: ["compose"],
  },
];

/** The settings a native-format document sets that the backend does not apply yet. */
export function nativeSettingsNotApplied(
  document: Record<string, unknown>,
  backend: NativeSettingsBackend
): readonly string[] {
  return NOT_APPLIED.filter(
    (entry) => entry.backends.includes(backend) && entry.set(document)
  ).map((entry) => entry.key);
}

/** One line per setting, naming the backend that does not apply it. */
export function nativeSettingsNotAppliedLines(opts: {
  readonly document: Record<string, unknown>;
  readonly backend: NativeSettingsBackend;
}): readonly string[] {
  const engine =
    opts.backend === "compose" ? "the Compose backend" : "the native engine";
  return nativeSettingsNotApplied(opts.document, opts.backend).map(
    (key) =>
      `${key} is set, not applied by ${engine} for a native-format project yet.`
  );
}

/**
 * Report the not-applied settings of the native-format project at
 * `projectRoot`. Silent for a legacy project or when the document cannot be
 * read (the command's own read reports that).
 */
export async function warnNativeSettingsNotApplied(opts: {
  readonly projectRoot: string;
  readonly backend: NativeSettingsBackend;
  readonly warn: (line: string) => void;
  readonly env?: Readonly<Record<string, string | undefined>>;
}): Promise<void> {
  const document = await readNativeFormatDocument(opts.projectRoot);
  if (!document) {
    return;
  }
  const lines = [
    ...nativeSettingsNotAppliedLines({ document, backend: opts.backend }),
    ...(opts.backend === "native"
      ? nativeAuthoredStartTimeoutLines({
          document,
          env: opts.env ?? process.env,
        })
      : []),
  ];
  for (const line of lines) {
    opts.warn(line);
  }
}

/**
 * The authored document of the native-format project at `projectRoot`, or
 * null for a legacy project or one that cannot be read (the command's own
 * read reports that).
 */
export async function readNativeFormatDocument(
  projectRoot: string
): Promise<Record<string, unknown> | null> {
  const document = await inspectProjectInputsAtRoot({ projectRoot })
    .then(async (selected) =>
      selected?.kind === "native"
        ? parseImportDocument({
            text: new TextDecoder().decode(
              await readNativeConfigInput({ path: selected.nativeFile })
            ),
            document: "config",
          }).value
        : null
    )
    .catch(() => null);
  return isRecord(document) ? document : null;
}
