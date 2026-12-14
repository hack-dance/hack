import { currentLauncherCommand } from "./candidate-launcher.ts";
import { HackCliError } from "./cli-result.ts";
import type { NativeConfigDiagnostic } from "./native-config-compiler.ts";
import {
  nativeConfigDiagnosticLines,
  nativeConfigDiagnosticsDetail,
} from "./native-config-diagnostics.ts";
import { validateNativeProject } from "./native-project-validation.ts";

/**
 * The project file's diagnostics, or undefined when it validates or the check
 * itself could not run (an unknown fact is not reported).
 */
async function projectFileDiagnostics(
  projectRoot: string
): Promise<readonly NativeConfigDiagnostic[] | undefined> {
  try {
    const result = await validateNativeProject({ startDir: projectRoot });
    return result.ok || result.diagnostics.length === 0
      ? undefined
      : result.diagnostics;
  } catch {
    return;
  }
}

/**
 * `hack ps`, `hack down`, `hack exec` and the other commands that read a
 * saved start, for a native-format project on the Compose backend that has
 * none (HACK-3020). It says that nothing is running and which command starts
 * the project. When the project file does not validate, it also prints the
 * diagnostics `hack config validate` prints, since `hack up` would refuse it
 * too. The code stays `E_PROJECT_NOT_FOUND`, the code of a missing saved
 * start; `--json` adds `detail.reason` and, for an invalid file,
 * `detail.diagnostics`.
 */
export async function nativeComposeNotStartedError(opts: {
  readonly projectRoot: string;
  readonly instance: string | null;
}): Promise<HackCliError> {
  const up = currentLauncherCommand(
    opts.instance === null ? ["up"] : ["up", "--branch", opts.instance]
  );
  const diagnostics = await projectFileDiagnostics(opts.projectRoot);
  const message = diagnostics
    ? `Nothing is running: this project has not been started on the Compose backend, and its project file does not validate:\n${nativeConfigDiagnosticLines(diagnostics)}\nFix the file, check it with ${currentLauncherCommand(["config", "validate"])}, then run ${up}.`
    : `Nothing is running: this project has not been started on the Compose backend. Run ${up} to start it.`;
  return new HackCliError({
    code: "E_PROJECT_NOT_FOUND",
    message,
    detail: {
      reason: "not_started",
      ...(diagnostics
        ? { diagnostics: nativeConfigDiagnosticsDetail(diagnostics) }
        : {}),
    },
  });
}
