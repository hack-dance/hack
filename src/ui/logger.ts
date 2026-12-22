export type LogLevel = "debug" | "info" | "warn" | "error" | "success" | "step";

export type LogFieldValue = string | number | boolean;
export type LogFields = Readonly<Record<string, LogFieldValue>>;

export interface LogInput {
  readonly message: string;
  readonly fields?: LogFields;
}

export interface Logger {
  debug(input: LogInput): void;
  info(input: LogInput): void;
  warn(input: LogInput): void;
  error(input: LogInput): void;
  success(input: LogInput): void;
  step(input: LogInput): void;
}

// Machine commands reserve stdout for their result. Older clients can still
// select the console stream explicitly while there is one plain renderer.
let diagnosticsOnly = false;
export function setLoggerBackendOverride(opts: {
  readonly backend: "console" | null;
}): void {
  diagnosticsOnly = opts.backend === "console";
}

function formatFieldsInline(fields: LogFields | undefined): string {
  if (!fields) {
    return "";
  }
  const parts: string[] = [];
  for (const key of Object.keys(fields).sort()) {
    parts.push(`${key}=${String(fields[key])}`);
  }
  return parts.length > 0 ? ` (${parts.join(", ")})` : "";
}

let problemSink: ((message: string) => void) | null = null;

/**
 * Records the warning and error messages logged until `stop` is called, so
 * a `--json` handler whose steps report failures through the logger can put
 * the last one in its error envelope. The lines are still logged as usual
 * (to stderr under the `console` backend). One capture at a time.
 */
export function captureLoggedProblems(): {
  readonly last: () => string | null;
  readonly stop: () => void;
} {
  let last: string | null = null;
  const sink = (message: string) => {
    last = message;
  };
  problemSink = sink;
  return {
    last: () => last,
    stop: () => {
      if (problemSink === sink) {
        problemSink = null;
      }
    },
  };
}

/**
 * Debug lines are for diagnosing Hack itself: they print only with
 * `HACK_DEBUG=1`, the same switch that shows stacks for closed errors
 * (HACK-2938). Without it the console backend printed `DEBUG: ...` into
 * ordinary command output.
 */
function debugEnabled(): boolean {
  const value = (process.env.HACK_DEBUG ?? "").trim().toLowerCase();
  return value === "1" || value === "true" || value === "yes" || value === "on";
}

export const logger: Logger = (() => {
  const emit = (level: LogLevel, input: LogInput) => {
    if (level === "debug" && !debugEnabled()) {
      return;
    }
    if (problemSink && (level === "warn" || level === "error")) {
      problemSink(input.message);
    }
    const destination = process.env.HACK_LOGGER?.trim().toLowerCase();
    const diagnostic =
      diagnosticsOnly ||
      destination === "plain" ||
      destination === "console" ||
      level === "warn" ||
      level === "error" ||
      level === "debug";
    const stream = diagnostic ? process.stderr : process.stdout;
    const prefix = diagnostic ? `${level.toUpperCase()}: ` : "";
    stream.write(
      `${prefix + input.message + formatFieldsInline(input.fields)}\n`
    );
  };

  return {
    debug: (input) => emit("debug", input),
    info: (input) => emit("info", input),
    warn: (input) => emit("warn", input),
    error: (input) => emit("error", input),
    success: (input) => emit("success", input),
    step: (input) => emit("step", input),
  } satisfies Logger;
})();
