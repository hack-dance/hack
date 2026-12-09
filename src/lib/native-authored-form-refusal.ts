import { nativeAuthoredExecOptions } from "../backends/native-authored-exec-options.ts";
import { nativeAuthoredLogsOptions } from "../backends/native-authored-project-logs.ts";
import type { NativeComposeCommandOptions } from "./native-compose-command.ts";

/**
 * The wording of a refused native-format request on the native engine
 * (HACK-3003): the flag or form the command does not take, instead of the
 * list of forms that are supported. Pure. The form checks in
 * `native-authored-command.ts` decide whether a request is refused; this only
 * says why, and falls back to "this form" for a combination it cannot name.
 */

/** The request fields a form check reads. */
export type NativeAuthoredForm = Pick<
  NativeComposeCommandOptions,
  | "operation"
  | "json"
  | "detach"
  | "recover"
  | "profiles"
  | "overlay"
  | "services"
  | "service"
  | "command"
  | "workdir"
  | "follow"
  | "tail"
  | "logFormat"
  | "unsupportedOptions"
>;

const NOT_YET =
  "not supported for a native-format project on the native engine yet";

/** Closes every refusal: the form checks run before any other work. */
export const NATIVE_AUTHORED_FORM_REFUSED_NO_WORK =
  "This request ran no input or runtime operation.";

type Command = NativeAuthoredForm["operation"] | "down --recover";

/** The flags each command takes for a native-format project on the native engine. */
const TAKES: Readonly<Record<Command, readonly string[]>> = {
  up: ["--profile", "--env"],
  restart: ["--profile", "--env", "--json"],
  down: ["--json"],
  "down --recover": ["--json", "--recover"],
  ps: ["--json"],
  logs: ["--json", "--tail", "--follow", "--no-follow"],
  exec: ["--workdir"],
  run: ["--workdir"],
};

function followFlag(follow: boolean | undefined): string | undefined {
  if (follow === undefined) {
    return;
  }
  return follow ? "--follow" : "--no-follow";
}

/** The flags the request carries, as typed on the command line. */
function givenFlags(form: NativeAuthoredForm): string[] {
  const flags: readonly (string | false | undefined)[] = [
    form.json === true && "--json",
    form.detach === true && "--detach",
    form.recover === true && "--recover",
    form.profiles !== undefined && "--profile",
    form.overlay !== undefined && "--env",
    form.workdir !== undefined && "--workdir",
    form.tail !== undefined && "--tail",
    followFlag(form.follow),
    // `hack logs --pretty`; `--json` is named by its own flag.
    form.logFormat === "pretty" && "--pretty",
  ];
  return flags.filter((flag): flag is string => typeof flag === "string");
}

function joined(names: readonly string[]): string {
  if (names.length <= 1) {
    return names[0] ?? "";
  }
  return `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
}

function commandProblem(
  form: NativeAuthoredForm,
  operation: "exec" | "run"
): string | undefined {
  if (form.services !== undefined) {
    return `a list of services is ${NOT_YET}`;
  }
  return nativeAuthoredExecOptions(form.service, form.command, form.workdir)
    ? undefined
    : `it needs one service and a command, as in hack ${operation} <service> -- <command>, and --workdir must be an absolute path`;
}

function logsProblem(form: NativeAuthoredForm): string | undefined {
  if (form.services !== undefined || form.command !== undefined) {
    return `more than one service, or a command, is ${NOT_YET}`;
  }
  if (typeof form.service !== "string") {
    return "it needs one service, as in hack logs <service>";
  }
  return nativeAuthoredLogsOptions(
    form.service,
    form.tail ?? 200,
    form.follow !== false
  )
    ? undefined
    : "the service name is not valid, or --tail is outside 1 to 1000 (0 to 1000 with --follow)";
}

/** Start, stop, recovery and status act on the whole project. */
function wholeProjectProblem(
  form: NativeAuthoredForm,
  command: Command
): string | undefined {
  const starts = form.operation === "up" || form.operation === "restart";
  if (starts && form.services?.length) {
    return `chosen services are ${NOT_YET}. Run hack ${command} for the whole project`;
  }
  // Stopping, recovery and status take no service list at all.
  const serviceList = starts ? false : form.services !== undefined;
  if (serviceList || form.service !== undefined || form.command !== undefined) {
    return `it acts on the whole project; a service or a command is ${NOT_YET}`;
  }
  return;
}

/** A positional the command does not take, or its missing one. */
function argumentProblem(
  form: NativeAuthoredForm,
  command: Command
): string | undefined {
  if (form.operation === "exec" || form.operation === "run") {
    return commandProblem(form, form.operation);
  }
  if (form.operation === "logs") {
    return logsProblem(form);
  }
  return wholeProjectProblem(form, command);
}

/**
 * Why `form` is refused on `platform`, as one sentence that names the flag or
 * form, followed by {@link NATIVE_AUTHORED_FORM_REFUSED_NO_WORK}.
 */
export function nativeAuthoredFormRefusalMessage(
  form: NativeAuthoredForm,
  platform: NodeJS.Platform
): string {
  const command: Command =
    form.operation === "down" && form.recover === true
      ? "down --recover"
      : form.operation;
  const close = (reason: string) =>
    `hack ${command}: ${reason}. ${NATIVE_AUTHORED_FORM_REFUSED_NO_WORK}`;
  if (platform !== "darwin") {
    return close(
      "a native-format project runs on the native engine on macOS only"
    );
  }
  const refused = givenFlags(form).filter(
    (flag) => !TAKES[command].includes(flag)
  );
  if (refused.length > 0) {
    return close(
      `${joined(refused)} ${refused.length === 1 ? "is" : "are"} ${NOT_YET}`
    );
  }
  if (form.unsupportedOptions) {
    return close(`an option given here is ${NOT_YET}`);
  }
  return close(argumentProblem(form, command) ?? `this form is ${NOT_YET}`);
}
