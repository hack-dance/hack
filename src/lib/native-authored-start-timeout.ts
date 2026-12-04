import { HackCliError } from "./cli-result.ts";
import {
  COMPOSE_STARTUP_TIMEOUT_ENV,
  resolveComposeStartupTimeoutMs,
} from "./compose-startup-budget.ts";
import { isRecord } from "./guards.ts";
import {
  NativeConfigCompilerError,
  readNativeConfigInput,
} from "./native-config-compiler.ts";
import { inspectProjectInputsAtRoot } from "./project-input-selection.ts";

/**
 * `native.startTimeoutSeconds` for a native-format project on the native
 * engine (HACK-2854): the whole-start deadline of `up` and `restart`.
 *
 * Precedence: `HACK_COMPOSE_STARTUP_TIMEOUT_MS` on the invocation, then
 * `native.startTimeoutSeconds`, then the existing default. The native engine
 * bounds a native-format start at 300 s, so a project value above that
 * refuses and names the cap; it never falls back. The schema still allows
 * 60–600, which the legacy native graph budget uses. Stop and recovery keep
 * their own budget.
 */
export const NATIVE_AUTHORED_START_TIMEOUT_KEY = "native.startTimeoutSeconds";
export const NATIVE_AUTHORED_START_TIMEOUT_CAP_SECONDS = 300;

/** The authored value when it is a whole number; anything else is the compiler's to refuse. */
export function authoredNativeStartTimeoutSeconds(
  document: unknown
): number | undefined {
  if (!(isRecord(document) && isRecord(document.native))) {
    return undefined;
  }
  const value = document.native.startTimeoutSeconds;
  return typeof value === "number" && Number.isSafeInteger(value)
    ? value
    : undefined;
}

/**
 * The value in the exact authored bytes the compiler reads. Plain JSON, with
 * no import-parser node limit, so a document the compiler accepts is never
 * read as unset; anything unparsable is left to the compiler to refuse.
 */
export function nativeStartTimeoutSecondsFromInput(
  input: Uint8Array
): number | undefined {
  try {
    return authoredNativeStartTimeoutSeconds(
      JSON.parse(new TextDecoder().decode(input))
    );
  } catch {
    return undefined;
  }
}

/** The value of the native-format project at `projectRoot`; undefined for a legacy project. */
export async function readNativeStartTimeoutSeconds(
  projectRoot: string
): Promise<number | undefined> {
  const selected = await inspectProjectInputsAtRoot({ projectRoot }).catch(
    () => null
  );
  if (selected?.kind !== "native") {
    return undefined;
  }
  return nativeStartTimeoutSecondsFromInput(
    await readNativeConfigInput({ path: selected.nativeFile })
  );
}

/**
 * The detached launcher's own check, so `up -d` and a detached restart refuse
 * with the cap message before an owner starts (its output is not shown).
 */
export async function assertNativeAuthoredStartTimeoutWithinCap(opts: {
  readonly projectRoot: string;
  readonly env: Readonly<Record<string, string | undefined>>;
}): Promise<void> {
  if (nativeStartTimeoutEnvWins(opts.env)) {
    return;
  }
  // An unreadable project is the owner's to report, with its own error.
  const projectSeconds = await readNativeStartTimeoutSeconds(
    opts.projectRoot
  ).catch(() => undefined);
  resolveNativeAuthoredStartupTimeoutMs({ env: opts.env, projectSeconds });
}

/**
 * After the start compiled its input: the value it compiled must be the one
 * the budget was chosen from. `expected` undefined means the host variable
 * chose the budget, so the project value is not consulted.
 */
export function assertCompiledNativeStartTimeout(opts: {
  readonly expected: number | null | undefined;
  readonly compiled: number | undefined;
}): void {
  if (
    opts.expected !== undefined &&
    (opts.compiled ?? null) !== opts.expected
  ) {
    // Inside the start, only a compiler code crosses its fixed diagnostics.
    throw new NativeConfigCompilerError(
      "E_CONFIG_INPUT",
      `${NATIVE_AUTHORED_START_TIMEOUT_KEY} changed while this command read it; nothing was started. Run it again.`
    );
  }
}

/** The host variable is set for this invocation, so it wins over the project. */
export function nativeStartTimeoutEnvWins(
  env: Readonly<Record<string, string | undefined>>
): boolean {
  // As the host budget reads it: any value, even an empty or invalid one, is
  // the host's (an invalid one refuses with E_USAGE there).
  return env[COMPOSE_STARTUP_TIMEOUT_ENV] !== undefined;
}

function overCap(seconds: number): string {
  return `${NATIVE_AUTHORED_START_TIMEOUT_KEY} is ${seconds} seconds; a native-format project on the native engine supports at most ${NATIVE_AUTHORED_START_TIMEOUT_CAP_SECONDS} seconds.`;
}

/** The start budget in milliseconds; see the module notes for precedence. */
export function resolveNativeAuthoredStartupTimeoutMs(opts: {
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly projectSeconds: number | undefined;
}): number {
  if (
    nativeStartTimeoutEnvWins(opts.env) ||
    opts.projectSeconds === undefined
  ) {
    return resolveComposeStartupTimeoutMs({ env: opts.env });
  }
  if (opts.projectSeconds > NATIVE_AUTHORED_START_TIMEOUT_CAP_SECONDS) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: `${overCap(opts.projectSeconds)} Lower it, or set ${COMPOSE_STARTUP_TIMEOUT_ENV} for one invocation.`,
    });
  }
  return opts.projectSeconds * 1000;
}

/** `config validate` and `up` lines for the native engine; none when unset. */
export function nativeAuthoredStartTimeoutLines(opts: {
  readonly document: unknown;
  readonly env: Readonly<Record<string, string | undefined>>;
}): readonly string[] {
  const seconds = authoredNativeStartTimeoutSeconds(opts.document);
  if (seconds === undefined) {
    return [];
  }
  if (nativeStartTimeoutEnvWins(opts.env)) {
    return [
      `${NATIVE_AUTHORED_START_TIMEOUT_KEY} is set, but ${COMPOSE_STARTUP_TIMEOUT_ENV} wins for this invocation.`,
    ];
  }
  return seconds > NATIVE_AUTHORED_START_TIMEOUT_CAP_SECONDS
    ? [`${overCap(seconds)} hack up refuses it.`]
    : [];
}
