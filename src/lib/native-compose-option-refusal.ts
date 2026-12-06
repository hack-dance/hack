/**
 * Usage refusals for a native-format project on the Compose backend.
 *
 * Pure: each refusal names the option it refuses and, where one exists, the
 * command to run instead. The caller raises the returned line as a usage
 * error before any project, engine or state work.
 */

export type NativeComposeRefusalOperation =
  | "up"
  | "restart"
  | "down"
  | "ps"
  | "logs"
  | "exec"
  | "run";

export type NativeComposeOptionRefusalInput = {
  readonly operation: NativeComposeRefusalOperation;
  /** Flags the command line gave that this path does not take, as typed. */
  readonly refusedOptions?: readonly string[];
  /** Set by callers that cannot name their flags; `refusedOptions` wins. */
  readonly unsupportedOptions?: boolean;
  readonly services?: readonly string[];
  readonly logFormat?: "json" | "pretty" | "plain";
  readonly overlay?: string | null;
  readonly profiles?: readonly string[];
  readonly recover?: boolean;
};

const NOT_YET =
  "not supported for a native-format project on the Compose backend yet";

/** The flags of `flags` that were given: any truthy value counts. */
export function givenOptionNames(
  flags: Readonly<Record<string, unknown>>
): string[] {
  return Object.entries(flags)
    .filter(([, value]) => Boolean(value))
    .map(([name]) => name);
}

function joined(names: readonly string[]): string {
  if (names.length <= 1) {
    return names[0] ?? "";
  }
  return `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
}

function refusedOptionsLine(input: NativeComposeOptionRefusalInput): string {
  const names = [...new Set(input.refusedOptions ?? [])];
  if (names.length === 0) {
    return `hack ${input.operation}: an option given here is ${NOT_YET}.`;
  }
  return `hack ${input.operation}: ${joined(names)} ${
    names.length === 1 ? "is" : "are"
  } ${NOT_YET}.`;
}

function savedSelectionLine(
  input: NativeComposeOptionRefusalInput,
  names: readonly string[]
): string {
  return `hack ${input.operation}: ${joined(names)} ${
    names.length === 1 ? "is" : "are"
  } set when the project starts. Run hack up or hack restart with ${
    names.length === 1 ? "it" : "them"
  }; hack ${input.operation} uses the selection the project started with.`;
}

/**
 * The first refusal that applies, or null when the options are accepted.
 * `up`, `restart` and `run` prepare a new start and may take `--env` and
 * `--profile`; the other operations act on the started project.
 */
export function nativeComposeOptionRefusal(
  input: NativeComposeOptionRefusalInput
): string | null {
  if (input.unsupportedOptions || input.refusedOptions?.length) {
    return refusedOptionsLine(input);
  }
  if (input.services?.length) {
    return `hack ${input.operation} <service> acts on one service, which a native-format project does not support yet. Run hack ${input.operation} for the whole project.`;
  }
  if (
    input.operation === "logs" &&
    input.logFormat !== undefined &&
    input.logFormat !== "plain"
  ) {
    return `hack logs: --${input.logFormat} is ${NOT_YET}. Run hack logs for plain lines.`;
  }
  const prepares =
    input.operation === "up" ||
    input.operation === "restart" ||
    input.operation === "run";
  if (!prepares) {
    const names = givenOptionNames({
      "--env": input.overlay !== undefined,
      "--profile": input.profiles?.length,
    });
    if (names.length > 0) {
      return savedSelectionLine(input, names);
    }
  }
  if (input.recover && input.operation !== "down") {
    return `hack ${input.operation}: --recover is only supported by hack down for a native-format project.`;
  }
  return null;
}
