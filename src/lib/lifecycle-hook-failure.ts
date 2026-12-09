import type { HackErrorCode } from "./cli-result.ts";

/**
 * Reserved exit code a lifecycle hook (for example `up.before`) may exit with
 * to tell Hack and calling agents that a person must act (such as renewing an
 * expired SSO/cloud login) before retrying. Hack maps this exit code to
 * `E_LIFECYCLE_HUMAN_REQUIRED`, surfaces the hook's hint from stderr, and
 * stops `up` / `restart` immediately without retrying or continuing.
 *
 * 80 sits above BSD sysexits (64-78) and well below shell/signal exits (126+).
 */
export const LIFECYCLE_HUMAN_ACTION_EXIT_CODE = 80 as const;

/** Maximum number of trailing stderr lines retained for a failed hook. */
export const LIFECYCLE_STDERR_TAIL_LINES = 10 as const;

/** Maximum characters retained per stderr tail line. */
export const LIFECYCLE_STDERR_LINE_CHARS = 500 as const;

/** Maximum trailing non-empty stderr lines combined into a default hint. */
const MAX_DEFAULT_HINT_LINES = 3;

const EXPLICIT_HINT_PATTERN = /^\s*hack_hint\s*:\s*(.+)$/i;
const ANSI_ESCAPE_PATTERN =
  /\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;
const CONTROL_CHAR_PATTERN = /[\x00-\x08\x0b-\x1f\x7f]/g;

export type LifecycleHookFailureInfo = {
  readonly phaseTitle: string;
  readonly hookName: string;
  readonly exitCode: number;
  readonly humanActionRequired: boolean;
  readonly stderrTail: readonly string[];
  readonly hint: string | null;
};

/** Remove terminal control sequences and carriage returns from one hook line. */
export function sanitizeLifecycleStderrLine(line: string): string {
  return line
    .replace(ANSI_ESCAPE_PATTERN, "")
    .replaceAll("\r", "")
    .replace(CONTROL_CHAR_PATTERN, "")
    .slice(0, LIFECYCLE_STDERR_LINE_CHARS);
}

/** Bounded ring buffer of a hook's trailing stderr lines. */
export function createLifecycleStderrTailBuffer(opts?: {
  readonly maxLines?: number;
}): {
  readonly push: (line: string) => void;
  readonly lines: () => readonly string[];
} {
  const maxLines = opts?.maxLines ?? LIFECYCLE_STDERR_TAIL_LINES;
  const buffer: string[] = [];
  return {
    push(rawLine: string) {
      const cleaned = sanitizeLifecycleStderrLine(rawLine);
      if (cleaned.trim().length === 0) {
        return;
      }
      buffer.push(cleaned);
      if (buffer.length > maxLines) {
        buffer.shift();
      }
    },
    lines() {
      return [...buffer];
    },
  };
}

/**
 * Extract only an explicit `HACK_HINT: <text>` line from a hook's stderr tail.
 * Used by native-engine paths that must omit raw hook stderr while still
 * allowing a hook author to surface an explicit human-action hint on exit 80.
 */
export function extractExplicitLifecycleHookHint(
  stderrTail: readonly string[]
): string | null {
  let explicitHint: string | null = null;
  for (const line of stderrTail) {
    const match = EXPLICIT_HINT_PATTERN.exec(line);
    const body = match?.[1]?.trim();
    if (body) {
      explicitHint = body;
    }
  }
  return explicitHint
    ? explicitHint.slice(0, LIFECYCLE_STDERR_LINE_CHARS)
    : null;
}

/**
 * Derive an actionable human hint from a hook's trailing stderr lines.
 *
 * If the hook emitted one or more `HACK_HINT: <text>` lines on stderr, the
 * last such line wins. Otherwise the last few non-empty stderr lines are
 * joined cleanly so existing hooks that print a sign-in command work out of
 * the box.
 */
export function extractLifecycleHookHint(
  stderrTail: readonly string[]
): string | null {
  const explicitHint = extractExplicitLifecycleHookHint(stderrTail);
  if (explicitHint) {
    return explicitHint;
  }
  const nonEmpty = stderrTail
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  if (nonEmpty.length === 0) {
    return null;
  }
  return nonEmpty
    .slice(-MAX_DEFAULT_HINT_LINES)
    .join(" | ")
    .slice(0, LIFECYCLE_STDERR_LINE_CHARS);
}

export function isHumanActionLifecycleExitCode(exitCode: number): boolean {
  return exitCode === LIFECYCLE_HUMAN_ACTION_EXIT_CODE;
}

export function lifecycleHookErrorCode(exitCode: number): HackErrorCode {
  return isHumanActionLifecycleExitCode(exitCode)
    ? "E_LIFECYCLE_HUMAN_REQUIRED"
    : "E_LIFECYCLE_FAILED";
}

/** Build a hint-only failure record for native paths that omit raw stderr. */
export function buildHintOnlyLifecycleHookFailure(opts: {
  readonly phaseTitle: string;
  readonly exitCode: number;
  readonly hint: string;
}): LifecycleHookFailureInfo {
  return {
    phaseTitle: opts.phaseTitle,
    hookName: "",
    exitCode: opts.exitCode,
    humanActionRequired: isHumanActionLifecycleExitCode(opts.exitCode),
    stderrTail: [],
    hint: opts.hint,
  };
}

export function buildLifecycleHookFailureInfo(opts: {
  readonly phaseTitle: string;
  readonly hookName: string;
  readonly exitCode: number;
  readonly stderrTail: readonly string[];
}): LifecycleHookFailureInfo {
  const humanActionRequired = isHumanActionLifecycleExitCode(opts.exitCode);
  return {
    phaseTitle: opts.phaseTitle,
    hookName: opts.hookName,
    exitCode: opts.exitCode,
    humanActionRequired,
    stderrTail: opts.stderrTail,
    hint: extractLifecycleHookHint(opts.stderrTail),
  };
}

export function formatLifecycleHookErrorMessage(opts: {
  readonly fallbackMessage: string;
  readonly failure?: LifecycleHookFailureInfo;
}): string {
  const { failure } = opts;
  if (!failure) {
    return opts.fallbackMessage;
  }
  if (failure.humanActionRequired) {
    const base = `${failure.phaseTitle} (${failure.hookName}) requires human action (exit ${failure.exitCode}); do not retry automatically.`;
    return failure.hint ? `${base} ${failure.hint}` : base;
  }
  if (failure.stderrTail.length === 0) {
    return opts.fallbackMessage;
  }
  return `${opts.fallbackMessage}\nLast stderr:\n${failure.stderrTail.join("\n")}`;
}

export function buildLifecycleHookErrorDetail(opts: {
  readonly exitCode: number;
  readonly failure?: LifecycleHookFailureInfo;
  readonly phase?: string;
  readonly hint?: string | null;
}): Record<string, unknown> {
  const humanActionRequired =
    opts.failure?.humanActionRequired ??
    isHumanActionLifecycleExitCode(opts.exitCode);
  const hint = opts.hint ?? opts.failure?.hint ?? null;
  return {
    exitCode: opts.exitCode,
    ...(opts.phase ? { phase: opts.phase } : {}),
    ...(opts.failure?.hookName ? { hook: opts.failure.hookName } : {}),
    ...(humanActionRequired
      ? { humanActionRequired: true, retryable: false }
      : {}),
    ...(hint ? { hint } : {}),
    ...(opts.failure && opts.failure.stderrTail.length > 0
      ? { stderrTail: [...opts.failure.stderrTail] }
      : {}),
  };
}

/**
 * Build the coded error payload for native lifecycle hooks (`before` and
 * `after`) while preserving the native values-omitted contract: raw stderr is
 * never echoed, and only an explicit `HACK_HINT:` line on exit 80 is surfaced.
 */
export function buildNativeLifecycleHookErrorPayload(opts: {
  readonly phase: "before" | "after";
  readonly phaseLabel: string;
  readonly exitCode: number;
  readonly stderrTail?: readonly string[];
  readonly defaultFailedMessage: string;
}): {
  readonly code: HackErrorCode;
  readonly message: string;
  readonly detail?: Record<string, unknown>;
} {
  const code = lifecycleHookErrorCode(opts.exitCode);
  if (!isHumanActionLifecycleExitCode(opts.exitCode)) {
    return {
      code,
      message: opts.defaultFailedMessage,
    };
  }
  const explicitHint = opts.stderrTail
    ? extractExplicitLifecycleHookHint(opts.stderrTail)
    : null;
  const message = explicitHint
    ? `${opts.phaseLabel} requires human action (exit ${opts.exitCode}); do not retry automatically. ${explicitHint}`
    : `${opts.phaseLabel} requires human action (exit ${opts.exitCode}); values omitted.`;
  return {
    code,
    message,
    detail: buildLifecycleHookErrorDetail({
      exitCode: opts.exitCode,
      phase: opts.phase,
      ...(explicitHint ? { hint: explicitHint } : {}),
    }),
  };
}
