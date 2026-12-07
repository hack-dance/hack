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
  /**
   * `hack down --remove-data` (HACK-3019). `down` takes it, with `--yes` to
   * confirm, so neither is refused there; `--yes` without it still is.
   */
  readonly removeData?: boolean;
};

/** The flags `hack down --remove-data` takes on the Compose backend. */
const DOWN_REMOVE_DATA_FLAGS: ReadonlySet<string> = new Set([
  "--remove-data",
  "--yes",
]);

/** `hack down --recover --remove-data`: a recovery stop keeps data. */
export const DOWN_RECOVER_REMOVE_DATA_REFUSAL =
  "hack down: --recover keeps the project's data; it cannot be combined with --remove-data.";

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
  given: NativeComposeOptionRefusalInput
): string | null {
  let input = given;
  if (input.operation === "down" && input.removeData) {
    if (input.recover) {
      return DOWN_RECOVER_REMOVE_DATA_REFUSAL;
    }
    const refusedOptions = (input.refusedOptions ?? []).filter(
      (name) => !DOWN_REMOVE_DATA_FLAGS.has(name)
    );
    input = {
      ...input,
      refusedOptions,
      unsupportedOptions: refusedOptions.length > 0,
    };
  }
  if (input.unsupportedOptions || input.refusedOptions?.length) {
    return refusedOptionsLine(input);
  }
  if (input.services?.length) {
    return `hack ${input.operation} <service> acts on one service, which a native-format project does not support yet. Run hack ${input.operation} for the whole project.`;
  }
  if (input.operation === "logs" && input.logFormat === "pretty") {
    return `hack logs: --pretty is ${NOT_YET}. Run hack logs for plain lines or hack logs --json for records.`;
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

/**
 * `hack up --wait` without `-d` or `--json` on the Compose backend, in either
 * configuration format: `docker compose up --wait` runs detached, so an
 * attached `up` cannot take it.
 */
export const UP_WAIT_ON_COMPOSE_REFUSAL =
  "On the Compose backend, --wait needs -d (or --json): docker compose up --wait runs detached.";

/**
 * The usage error for `hack up` with these flags on the Compose backend, or
 * undefined when they are accepted. `--json` implies a detached start.
 */
export function composeUpWaitRefusal(flags: {
  readonly wait?: boolean;
  readonly detach?: boolean;
  readonly json?: boolean;
}): string | undefined {
  return flags.wait && !(flags.detach || flags.json)
    ? UP_WAIT_ON_COMPOSE_REFUSAL
    : undefined;
}

/**
 * {@link composeUpWaitRefusal} as the dispatch option of a native-format
 * project: raised there only when the backend is Compose.
 */
export function composeUpUsageRefusal(
  flags: Parameters<typeof composeUpWaitRefusal>[0]
): { readonly composeUsageRefusal?: string } {
  const refusal = composeUpWaitRefusal(flags);
  return refusal === undefined ? {} : { composeUsageRefusal: refusal };
}
