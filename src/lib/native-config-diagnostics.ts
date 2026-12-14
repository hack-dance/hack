import { currentLauncherCommand } from "./candidate-launcher.ts";
import {
  NativeConfigCompilerError,
  type NativeConfigDiagnostic,
} from "./native-config-compiler.ts";

/** At most this many diagnostics are printed in a lifecycle refusal. */
const PRINTED_DIAGNOSTICS = 10;

/**
 * One compiler diagnostic as `hack config validate` prints it: the document
 * role, the code, the JSON-quoted pointer, line and column, and the message.
 * The pointer is JSON-quoted, so a control character in an authored key is
 * escaped. Diagnostics carry no configuration values.
 */
export function formatNativeConfigDiagnostic(
  diagnostic: NativeConfigDiagnostic
): string {
  return `${diagnostic.document ? `${diagnostic.document} ` : ""}${diagnostic.code} ${JSON.stringify(diagnostic.pointer || "/")} (${diagnostic.line}:${diagnostic.column}): ${diagnostic.message}`;
}

/** The machine-readable copy of each diagnostic (`error.detail.diagnostics`). */
export function nativeConfigDiagnosticsDetail(
  diagnostics: readonly NativeConfigDiagnostic[]
): readonly NativeConfigDiagnostic[] {
  return diagnostics.map((diagnostic) => ({
    ...(diagnostic.document ? { document: diagnostic.document } : {}),
    code: diagnostic.code,
    pointer: diagnostic.pointer,
    line: diagnostic.line,
    column: diagnostic.column,
    message: diagnostic.message,
  }));
}

/**
 * The diagnostic lines a lifecycle refusal prints, indented, at most
 * {@link PRINTED_DIAGNOSTICS} of them, then a line that counts the rest.
 */
export function nativeConfigDiagnosticLines(
  diagnostics: readonly NativeConfigDiagnostic[]
): string {
  const shown = diagnostics
    .slice(0, PRINTED_DIAGNOSTICS)
    .map((diagnostic) => `  ${formatNativeConfigDiagnostic(diagnostic)}`);
  const rest = diagnostics.length - shown.length;
  if (rest > 0) {
    shown.push(
      `  ... and ${rest} more; ${currentLauncherCommand(["config", "validate"])} lists them all.`
    );
  }
  return shown.join("\n");
}

/**
 * The project file does not validate, found by a command that starts or runs
 * something (HACK-3020). The message prints the compiler's diagnostics, the
 * lines `hack config validate` prints, and the commands to run next; the
 * diagnostics are kept for `error.detail.diagnostics` in `--json` output.
 */
export class NativeConfigInvalidError extends NativeConfigCompilerError {
  readonly diagnostics: readonly NativeConfigDiagnostic[];

  constructor(diagnostics: readonly NativeConfigDiagnostic[]) {
    super(
      "E_CONFIG_INVALID",
      `The project file does not validate, so nothing was started or changed:\n${nativeConfigDiagnosticLines(diagnostics)}\nFix the file, check it with ${currentLauncherCommand(["config", "validate"])}, then run the command again.`
    );
    this.name = "NativeConfigInvalidError";
    this.diagnostics = nativeConfigDiagnosticsDetail(diagnostics);
  }
}
