import { HackCliError } from "./cli-result.ts";
import {
  COMPOSE_STARTUP_TIMEOUT_ENV,
  resolveComposeStartupTimeoutMs,
} from "./compose-startup-budget.ts";
import { isRecord } from "./guards.ts";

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

/** The host variable is set for this invocation, so it wins over the project. */
export function nativeStartTimeoutEnvWins(
  env: Readonly<Record<string, string | undefined>>
): boolean {
  const raw = env[COMPOSE_STARTUP_TIMEOUT_ENV];
  return raw !== undefined && raw !== "";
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
