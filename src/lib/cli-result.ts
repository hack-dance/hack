import type { StartBlocker } from "../ui/start-refusal-output.ts";

/**
 * Machine-readable CLI result envelope.
 *
 * New structured `--json` contracts print one envelope object to stdout:
 * `{ok: true, data}` on success or `{ok: false, error: {code, message,
 * detail?}}` on failure. New HACK-2218 successes also carry `data.schema`.
 * Errors exit nonzero. Published legacy and streaming formats are inventoried
 * in docs/reference/machine-readable-output.md and are not silently wrapped.
 */

/**
 * Stable machine-readable error codes for `--json` output, in registry order.
 *
 * Codes are part of the CLI contract: add new ones as failure sites are
 * wired up, never repurpose existing ones. Generated agent references (the
 * `hack-diagnose` error-code reference) render from this list, and a drift
 * test fails when the two diverge.
 */
export const HACK_ERROR_CODES = [
  "E_DOCKER_UNAVAILABLE",
  "E_GLOBAL_INFRA_DOWN",
  // The opt-in global logging stack is off (HACK-2468).
  "E_LOGGING_OFF",
  // `hack global up`: a global container did not become ready, or stopped.
  "E_GLOBAL_NOT_READY",
  "E_GLOBAL_STOPPED",
  "E_CONFIG_PARSE",
  "E_CONFIG_INVALID",
  "E_CONFLICT",
  "E_LAYER_READ_ONLY",
  "E_MIN_CLI_VERSION_REQUIRED",
  "E_INVALID_MIN_CLI_VERSION",
  "E_CLI_VERSION_TOO_OLD",
  "E_INVALID_PREREQUISITE",
  "E_UNKNOWN_PREREQUISITE",
  "E_INVALID_HOST_TOOL",
  "E_UNKNOWN_HOST_TOOL",
  "E_INVALID_REMOTE",
  "E_REMOTE_START_UNSUPPORTED",
  "E_UNKNOWN_REMOTE_TARGET",
  "E_PREREQUISITE_TOOL_MISSING",
  "E_PREREQUISITE_CHECK_TIMEOUT",
  "E_PREREQUISITE_CHECK_FAILED",
  "E_PROJECT_NOT_FOUND",
  "E_NATIVE_PROJECT_CONFLICT",
  "E_NATIVE_PROJECT_UNSUPPORTED",
  "E_NATIVE_COMPOSE_PROXY_ACCESS",
  "E_NATIVE_RUN_MAPPING_FOREIGN_HOME",
  "E_SERVICE_NOT_FOUND",
  "E_COMPOSE_FAILED",
  "E_COMPOSE_OUTPUT_INVALID",
  "E_STARTUP_INCOMPLETE",
  // Native: a service's own process exited during startup (HACK-2194).
  "E_SERVICE_EXITED",
  "E_NATIVE_STILL_STARTING",
  "E_NATIVE_START_OUTCOME_UNKNOWN",
  "E_DOWN_INCOMPLETE",
  // A command that needs the project stopped found its containers running.
  "E_PROJECT_RUNNING",
  // `hack data import`: the backup directory is not a complete, intact export.
  "E_BACKUP_INVALID",
  // `hack data import`: a target volume holds data or belongs to something else.
  "E_DATA_TARGET_CONFLICT",
  "E_RECOVERY_REQUIRED",
  "E_PLAN_REFUSED",
  "E_PLAN_INCOMPLETE",
  "E_NATIVE_SETUP_REQUIRED",
  "E_UNSUPPORTED_PLATFORM",
  "E_DEPENDENCY_BOOTSTRAP_FAILED",
  "E_STARTUP_TIMEOUT",
  "E_CANCELLED",
  "E_LIFECYCLE_FAILED",
  // A lifecycle hook exited with the reserved human-action exit code (80) (HACK-3244).
  "E_LIFECYCLE_HUMAN_REQUIRED",
  "E_ENV_KEY_MISSING",
  // A winning env entry is an external secret reference that this command
  // cannot resolve (HACK-2882).
  "E_ENV_SOURCE_UNAVAILABLE",
  "E_ENV_TOO_LARGE",
  "E_PERMISSION",
  "E_NO_SPACE",
  "E_PATH_CONFLICT",
  "E_DATA_CLEANUP_RECORD",
  "E_PROJECT_EXISTS",
  "E_LOCKED",
  "E_INTERACTIVE_REQUIRED",
  "E_COMMAND_NOT_FOUND",
  "E_RESULT_EXPIRED",
  "E_CURSOR_EXPIRED",
  "E_CAPTURE_DISABLED",
  "E_ADMISSION_LIMIT",
  "E_REQUEST_CONFLICT",
  "E_JOURNAL_VERSION",
  "E_DAEMON_SERVICE",
  "E_USAGE",
  "E_UNEXPECTED",
] as const;

/** One stable `--json` error code from {@link HACK_ERROR_CODES}. */
export type HackErrorCode = (typeof HACK_ERROR_CODES)[number];

export type CliResultError = {
  readonly code: HackErrorCode;
  readonly message: string;
  readonly detail?: unknown;
};

export type CliOkResult<T> = {
  readonly ok: true;
  readonly data: T;
};

export type CliErrorResult = {
  readonly ok: false;
  readonly error: CliResultError;
};

export type CliResult<T> = CliOkResult<T> | CliErrorResult;

/**
 * Build a success envelope.
 */
export function okResult<T>(opts: { readonly data: T }): CliOkResult<T> {
  return { ok: true, data: opts.data };
}

/**
 * Build an error envelope with a stable error code.
 */
export function errorResult(opts: {
  readonly code: HackErrorCode;
  readonly message: string;
  readonly detail?: unknown;
}): CliErrorResult {
  return {
    ok: false,
    error: {
      code: opts.code,
      message: opts.message,
      ...(opts.detail === undefined ? {} : { detail: opts.detail }),
    },
  };
}

/**
 * Serialize an envelope for stdout with a trailing newline: pretty-printed
 * by default, or as one line with `compact` (the closing line of an ndjson
 * stream such as `--progress`).
 */
export function renderCliResult(opts: {
  readonly result: CliResult<unknown>;
  readonly compact?: boolean;
}): string {
  return `${JSON.stringify(opts.result, null, opts.compact ? undefined : 2)}\n`;
}

type CliResultErrorObserver = (code: HackErrorCode) => void;
let cliResultErrorObserver: CliResultErrorObserver | null = null;

/**
 * Register a process-wide observer called whenever {@link emitCliResult}
 * writes an error envelope. Used by the activity log to record the stable
 * error code without introducing a circular dependency.
 */
export function registerCliResultErrorObserver(
  observer: CliResultErrorObserver | null
): void {
  cliResultErrorObserver = observer;
}

/**
 * Print an envelope to stdout. This is the ONLY thing a `--json` code path
 * should write to stdout.
 */
export function emitCliResult(opts: {
  readonly result: CliResult<unknown>;
}): void {
  if (!opts.result.ok) {
    cliResultErrorObserver?.(opts.result.error.code);
  }
  process.stdout.write(renderCliResult(opts));
}

/**
 * Map an envelope to the CLI exit code (0 on ok, 1 on error).
 */
export function exitCodeForResult(opts: {
  readonly result: CliResult<unknown>;
}): number {
  return opts.result.ok ? 0 : 1;
}

/**
 * Error subclass that carries a stable {@link HackErrorCode} so `--json`
 * handlers (and the top-level CLI catch) can render a structured envelope.
 */
export class HackCliError extends Error {
  readonly code: HackErrorCode;
  readonly detail?: unknown;
  readonly startBlocker?: StartBlocker;

  constructor(opts: {
    readonly code: HackErrorCode;
    readonly message: string;
    readonly detail?: unknown;
    readonly startBlocker?: StartBlocker;
  }) {
    super(opts.message);
    this.name = "HackCliError";
    this.code = opts.code;
    this.detail = opts.detail;
    this.startBlocker = opts.startBlocker;
  }
}

/**
 * Error whose message is a complete, value-free sentence for the user, such
 * as a refusal at the native runtime boundary. It carries no stable `--json`
 * code of its own (the envelope still reports E_UNEXPECTED).
 *
 * Without `--json`, the top-level CLI handler prints only the message; the
 * stack trace is a debugging aid shown only with `HACK_DEBUG=1`. Unexpected
 * exceptions are not closed errors and keep printing their stack.
 */
export class ClosedCliError extends Error {}

/**
 * Convert any thrown value into an error envelope, preserving structured
 * codes from {@link HackCliError} and falling back to E_UNEXPECTED.
 */
export function errorResultFromUnknown(opts: {
  readonly error: unknown;
  readonly fallbackCode?: HackErrorCode;
}): CliErrorResult {
  if (opts.error instanceof HackCliError) {
    return errorResult({
      code: opts.error.code,
      message: opts.error.message,
      detail: opts.error.detail,
    });
  }
  const message =
    opts.error instanceof Error ? opts.error.message : String(opts.error);
  return errorResult({
    code: opts.fallbackCode ?? "E_UNEXPECTED",
    message,
  });
}
