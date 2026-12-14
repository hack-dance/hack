import { cancel } from "@clack/prompts";
import {
  ClosedCliError,
  emitCliResult,
  errorResult,
  errorResultFromUnknown,
  HackCliError,
} from "../lib/cli-result.ts";
import { beginComposeBuildWarnings } from "../lib/compose-build-privacy.ts";
import {
  isExplicitlyNonInteractive,
  setNoInteractiveFlag,
} from "../lib/interactivity.ts";
import { closeLifecycleProgress } from "../lib/lifecycle-progress.ts";
import { resolveLogsFollow } from "../lib/logs-follow.ts";
import { reserveStdoutForMachineOutput } from "../lib/machine-stdout.ts";
import {
  MissingProjectContextError,
  UnregisteredProjectError,
} from "../lib/missing-project-error.ts";
import { LegacyComposeAdoptionSelectionError } from "../lib/native-compose-adoption-marker.ts";
import {
  isNativeDetachedOwnerProcess,
  nativeDetachedUpFailure,
} from "../lib/native-detached-up.ts";
import { canPrintPathSelector } from "../lib/printed-shell-command.ts";
import { ProjectEnvValueDecryptError } from "../lib/project-env-decrypt-error.ts";
import {
  ENGINE_CONFIG_KEY,
  type EngineSelection,
  runtimeEngineScope,
  STANDARD_REASONS,
  standardNativeIdentity,
} from "../lib/runtime-engine.ts";
import { logger, setLoggerBackendOverride } from "../ui/logger.ts";
import {
  startRefusalBlocker,
  writeStartBlocker,
} from "../ui/start-refusal-output.ts";
import {
  activateCandidate,
  candidateScope,
  takeCandidate,
} from "./candidate-engine.ts";
import {
  type AnyCommandSpec,
  CliUsageError,
  collectAllowedOptionNames,
  collectUnionOptionNames,
  hackOwnedArgv,
  hasHandler,
  parseCliArgv,
  parseOptionsForCommand,
  parsePositionalsForCommand,
  resolveCommand,
  scannedCommandPath,
} from "./command.ts";
import { resolveRequestedEnvName } from "./env-selection.ts";
import { printHelpForPath } from "./help.ts";
import { optEnv, optProject } from "./options.ts";
import {
  parseProjectSelectorOption,
  UnknownProjectUsageError,
  unknownProjectMessage,
} from "./project-selector.ts";
import {
  resolveCliEngine,
  selectEngineProject,
  standardInvocationMode,
} from "./runtime-engine-selection.ts";
import {
  type SelectedRegistration,
  selectedRegistration,
} from "./selected-checkout.ts";
import { CLI_SPEC } from "./spec.ts";

function isTruthyEnv(value: string | undefined): boolean {
  const v = (value ?? "").trim().toLowerCase();
  return v === "1" || v === "true" || v === "yes" || v === "on";
}

export async function runCli(argv: readonly string[]): Promise<number> {
  // Only Hack's own argv selects the JSON error envelope: a child command's
  // `--json` (as in `hack run web tool --json`) belongs to the child.
  const jsonRequested = hackOwnedArgv(CLI_SPEC, argv).includes("--json");
  if (jsonRequested) {
    // Stdout then carries only Hack's envelope or ndjson; whatever Hack runs
    // for the command writes to stderr (HACK-2311).
    reserveStdoutForMachineOutput();
  }
  // Set once argument parsing succeeded and the handler owns the request.
  let engine: EngineSelection | undefined;
  let handlerPath: readonly string[] | undefined;
  let startSelector:
    | { readonly path?: string; readonly project?: string }
    | undefined;
  try {
    const cli = CLI_SPEC;
    const allowUnknownOptions = shouldAllowUnknownOptions({
      cli,
      argv,
    });
    const parsed = parseCliArgv(cli, argv, { allowUnknownOptions });

    setNoInteractiveFlag({
      enabled: parsed.values["no-interactive"] === true,
    });

    const helpFlag = parsed.values.help === true;
    const versionFlag = parsed.values.version === true;

    if (versionFlag) {
      process.stdout.write(`${cli.name} v${cli.version}\n`);
      return 0;
    }

    const resolved = resolveCommand(cli, parsed.positionals);

    if (helpFlag) {
      await printHelpForPath(cli, parsed.positionals, {
        showExperimental: parsed.values.all === true,
      });
      return 0;
    }

    if (!resolved.command) {
      // No command matched; show root help.
      await printHelpForPath(cli, []);
      return parsed.positionals.length === 0 ? 1 : 1;
    }

    validateResolvedCommandOptions({
      cli,
      command: resolved.command,
      parsedValues: parsed.values,
    });

    // If the resolved command has no handler, it acts as a namespace.
    if (!hasHandler(resolved.command)) {
      const pathTokens = resolved.path.map((c) => c.name);
      await printHelpForPath(cli, pathTokens);
      return 1;
    }

    const opts = parseOptionsForCommand(
      resolved.command.options,
      parsed.values
    );
    validateSharedEnvSelection({
      command: resolved.command,
      parsedValues: parsed.values,
    });
    validateSharedProjectSelection({
      command: resolved.command,
      parsedValues: parsed.values,
    });
    const pos = parsePositionalsForCommand(
      resolved.command.positionals,
      resolved.remainingPositionals
    );

    maybeWarnExperimentalCommand({
      path: resolved.path,
      jsonRequested: parsed.values.json === true,
    });

    handlerPath = resolved.path.map((command) => command.name);
    if (handlerPath[0] === "up") {
      startSelector = {
        path: typeof opts.path === "string" ? opts.path : undefined,
        project: typeof opts.project === "string" ? opts.project : undefined,
      };
    }
    beginComposeBuildWarnings(opts.json === true);
    const handler = resolved.command.handler;
    const cwd = process.cwd();
    const selection = await prepareInvocation(
      { handlerPath, cwd, opts },
      pos.key
    );
    engine = selection.engine;
    if (
      engine?.engine_reason &&
      engine.engine === "compose" &&
      opts.plan !== true &&
      !jsonRequested &&
      START_COMMANDS.has(handlerPath.join(" "))
    ) {
      process.stderr.write(`${STANDARD_REASONS[engine.engine_reason]}\n`);
    }
    const invoke = () =>
      handler({
        ctx: { cwd, cli },
        args: {
          options: opts,
          positionals: pos,
          raw: { argv, positionals: resolved.remainingPositionals },
        },
      });
    if (selection.settings) {
      return await candidateScope.run(selection.settings, invoke);
    }
    const dispatch = () =>
      engine ? runtimeEngineScope.run(engine, invoke) : invoke();
    return await (selection.registration
      ? selectedRegistration.run(selection.registration, dispatch)
      : dispatch());
  } catch (error: unknown) {
    const sensitiveError = resolveSensitiveOutputError(argv);
    if (sensitiveError !== undefined) {
      // Never echo parser/backend errors: these may contain values or ciphertext.
      process.stderr.write(`${sensitiveError}\n`);
      return 1;
    }
    await nativeDetachedUpFailure(error);
    return await handleRunCliError({
      error,
      jsonRequested,
      handlerPath,
      usagePath: handlerPath ?? usagePathFromArgv(CLI_SPEC, argv),
      startSelector,
      logFollowJson:
        jsonRequested &&
        (engine?.engine ?? process.env.HACK_RUNTIME_BACKEND) === "native" &&
        isFollowLogs(argv),
    });
  }
}

const START_COMMANDS = new Set([
  "up",
  "restart",
  "run",
  "global up",
  "global install",
]);

const PROJECT_ENGINE_COMMANDS = new Set([
  "up",
  "down",
  "restart",
  "ps",
  "run",
  "exec",
  "logs",
  "open",
  "pull",
  "status",
  "doctor",
  "exec-sessions",
  "use",
  "dev",
  "branch",
  "config adopt",
]);

type Invocation = {
  readonly handlerPath: readonly string[];
  readonly cwd: string;
  readonly opts: Readonly<Record<string, unknown>>;
  readonly onRegistration?: (selection: SelectedRegistration) => void;
};

async function prepareInvocation(input: Invocation, configKey: unknown) {
  const { handlerPath } = input;
  if (standardNativeIdentity !== undefined && isNativeDetachedOwnerProcess()) {
    const engine = runtimeEngineScope.getStore();
    if (engine?.engine !== "native") {
      throw new ClosedCliError("Missing detached native engine decision.");
    }
    return { engine, settings: undefined };
  }
  // As with the exact stdio fast path, leave selection to each tool's CLI.
  if (handlerPath.join(" ") === "mcp serve") {
    return { engine: undefined, settings: undefined };
  }
  const candidate = takeCandidate();
  // The engine setting selects the home, so it must be readable before
  // binding. Other global settings belong to the home that consumes them.
  if (
    candidate &&
    handlerPath[0] === "config" &&
    (handlerPath[1] === "validate" ||
      stringOption(configKey)?.trim() === ENGINE_CONFIG_KEY)
  ) {
    return { settings: candidate, engine: undefined };
  }
  let registration: SelectedRegistration | undefined;
  const engine = await (candidate
    ? candidateScope.run(candidate, () =>
        resolveInvocationEngine({
          ...input,
          onRegistration: (selection) => {
            registration = selection;
          },
        })
      )
    : resolveInvocationEngine(input));
  if (candidate) {
    await activateCandidate(candidate, engine?.engine ?? "native");
  }
  // Keep the usual registry and daemon path when the selected home
  // already knows this checkout.
  return {
    engine,
    registration:
      registration?.missingFrom === engine?.engine ? registration : undefined,
    settings: undefined,
  };
}

function selectsImplicitProject(command: string, opts: Invocation["opts"]) {
  if (!candidateScope.getStore() && standardNativeIdentity === undefined) {
    return false;
  }
  // A machine-wide listing has no single project. Offline observation must
  // never connect to Docker, even for a named project.
  return (
    command === "init" ||
    (command === "projects" &&
      (opts.project !== undefined || opts.branch !== undefined) &&
      (opts.observe !== true || opts.runtime === true))
  );
}

function stringOption(value: unknown) {
  return typeof value === "string" ? value : undefined;
}

/** Discover project settings only for commands that own runtime selection. */
async function resolveInvocationEngine(
  input: Invocation
): Promise<EngineSelection | undefined> {
  const { handlerPath, cwd, opts } = input;
  const command = handlerPath.join(" ");
  const root = handlerPath[0] ?? "";
  if (standardNativeIdentity !== undefined && !candidateScope.getStore()) {
    const mode = standardInvocationMode(command, opts);
    if (mode === "host") {
      return;
    }
    if (mode === "native") {
      // Like the native subcommands, these target the native runtime even
      // when the project normally uses Compose or needs mapping recovery.
      return { engine: "native", engine_source: "default" };
    }
  }
  if (
    (PROJECT_ENGINE_COMMANDS.has(command) ||
      selectsImplicitProject(command, opts) ||
      root === "files" ||
      root === "data") &&
    opts.disk !== true
  ) {
    const recovery = command === "config adopt" && opts.recover === true;
    return await resolveCliEngine({
      starting: START_COMMANDS.has(command),
      defaultEngine:
        command === "config adopt" || opts.expectComposeProject !== undefined
          ? "compose"
          : undefined,
      options: {
        branch: stringOption(opts.branch),
        env: stringOption(opts.env),
        target: stringOption(opts.target),
        expectComposeProject: stringOption(opts.expectComposeProject),
      },
      selectProject:
        opts.machine === true || recovery
          ? undefined
          : async () => {
              try {
                return await selectEngineProject({
                  cwd,
                  path: stringOption(opts.path),
                  project: stringOption(opts.project),
                  onRegistration: input.onRegistration,
                });
              } catch (error: unknown) {
                // Doctor and config adopt own pending-adoption diagnostics
                // when engine discovery cannot select a safe project config.
                if (
                  (root === "doctor" || command === "config adopt") &&
                  error instanceof LegacyComposeAdoptionSelectionError &&
                  error.kind === "adoption"
                ) {
                  return null;
                }
                throw error;
              }
            },
    });
  }
  if (
    ["global", "init", "projects"].includes(root) ||
    (candidateScope.getStore() &&
      ["config get", "config set"].includes(command))
  ) {
    const starting = START_COMMANDS.has(command) && opts.plan !== true;
    const selection = await resolveCliEngine({ starting });
    if (
      standardNativeIdentity !== undefined &&
      starting &&
      root === "global" &&
      selection.engine === "native"
    ) {
      throw new CliUsageError(
        `Use hack native setup for native. For the shared Compose proxy, run HACK_RUNTIME_BACKEND=compose hack ${command}.`
      );
    }
    return selection;
  }
  return undefined;
}

export function isFollowLogs(argv: readonly string[]): boolean {
  try {
    const parsed = parseCliArgv(CLI_SPEC, argv, { allowUnknownOptions: true });
    // The same decision `hack logs` makes (HACK-2938).
    return (
      resolveCommand(CLI_SPEC, parsed.positionals).command?.name === "logs" &&
      resolveLogsFollow({
        follow: parsed.values.follow === true,
        noFollow: parsed.values["no-follow"] === true,
        explicitlyNonInteractive:
          parsed.values["no-interactive"] === true ||
          isExplicitlyNonInteractive(),
      })
    );
  } catch {
    // A missing option value can defeat even permissive parsing. The direct
    // command spelling is still unambiguous; do not infer it from option values.
    return (
      argv[0] === "logs" &&
      resolveLogsFollow({
        follow: argv.includes("--follow") || argv.includes("-f"),
        noFollow: argv.includes("--no-follow"),
        explicitlyNonInteractive:
          argv.includes("--no-interactive") || isExplicitlyNonInteractive(),
      })
    );
  }
}

/** Recover command identity even when strict parsing rejected its arguments. */
function resolveSensitiveOutputError(
  argv: readonly string[]
): string | undefined {
  try {
    const parsed = parseCliArgv(CLI_SPEC, argv, { allowUnknownOptions: true });
    return resolveCommand(CLI_SPEC, parsed.positionals).command
      ?.sensitiveOutputError;
  } catch {
    return undefined;
  }
}

/**
 * A started `--progress` stream must still end with one compact envelope
 * line; the global pretty envelope would break the ndjson stream.
 */
function closeProgressStreamOnError(error: unknown): boolean {
  return closeLifecycleProgress({
    result:
      error instanceof CliUsageError
        ? errorResult({ code: "E_USAGE", message: error.message })
        : errorResultFromUnknown({ error }),
  });
}

/**
 * Maps a top-level CLI failure to its exit path. Under `--json`, stdout
 * stays a single parseable envelope for every error class (usage errors
 * included — they emit E_USAGE and skip the printed help); the human-readable
 * message still reaches stderr.
 *
 * Without `--json`, known errors ({@link HackCliError}, {@link ClosedCliError})
 * print their closed message only, plus the stack when `HACK_DEBUG=1`. Any
 * other exception is unexpected and always prints its stack.
 *
 * A usage error found while parsing arguments prints the help, since the
 * arguments themselves were wrong. Once a command handler owns the request
 * (`handlerPath` is set), a {@link CliUsageError} it throws is a refusal of a
 * well-formed request: it prints the message and a one-line pointer to the
 * command's help, never the full help. The message is written to stderr
 * directly: the default clack logger would otherwise put it on stdout, so
 * hosts without gum (hosted macOS CI) would show only the generic help hint
 * on stderr.
 */
export async function handleRunCliError(opts: {
  readonly error: unknown;
  readonly jsonRequested: boolean;
  readonly handlerPath?: readonly string[];
  /**
   * The deepest command the arguments named, when parsing failed before a
   * handler took the request: its help is printed instead of the root help.
   */
  readonly usagePath?: readonly string[];
  readonly logFollowJson?: boolean;
  readonly startSelector?: {
    readonly path?: string;
    readonly project?: string;
  };
}): Promise<number> {
  const { error, jsonRequested } = opts;
  if (opts.logFollowJson) {
    // Pre-session failures have no stream to end. Keep stdout empty so every
    // emitted line remains an event; never append the global pretty envelope.
    const result =
      error instanceof CliUsageError
        ? errorResult({ code: "E_USAGE", message: error.message })
        : errorResultFromUnknown({ error });
    process.stderr.write(`${JSON.stringify(result)}\n`);
    return 1;
  }
  if (jsonRequested && closeProgressStreamOnError(error)) {
    return 1;
  }
  if (error instanceof CliUsageError) {
    if (jsonRequested) {
      // Envelope only: the message is inside it, and logger backends may
      // write to stdout on some hosts, corrupting the parseable output.
      emitCliResult({
        result: errorResult({ code: "E_USAGE", message: error.message }),
      });
      return 1;
    }
    if (
      opts.startSelector?.project &&
      error instanceof UnknownProjectUsageError
    ) {
      writeStartBlocker({
        thing: "project",
        problem: "selected project not registered",
        which: error.message,
      });
      return 1;
    }
    // Do not use the UI logger here: clack writes errors to stdout.
    process.stderr.write(`ERROR: ${error.message}\n`);
    if (opts.handlerPath === undefined) {
      // The arguments were wrong: show the help of the command they named
      // (HACK-2938), and the root help only when they named none.
      await printHelpForPath(CLI_SPEC, opts.usagePath ?? []);
    } else {
      process.stderr.write(`${usageHint(opts.handlerPath)}\n`);
    }
    return 1;
  }

  if (jsonRequested) {
    emitCliResult({ result: errorResultFromUnknown({ error }) });
    return 1;
  }

  // HACK-2759: `hack exec` and `hack run` write the command's own output to
  // stdout, so their errors go to stderr. The UI logger cannot be used as is:
  // clack writes errors to stdout.
  const commandOutput =
    opts.handlerPath?.[0] === "exec" || opts.handlerPath?.[0] === "run";
  if (commandOutput) {
    setLoggerBackendOverride({ backend: "console" });
  }

  if (error instanceof HackCliError) {
    writeCodedRefusal(error, opts.handlerPath, opts.startSelector);
    if (error.detail !== undefined) {
      // Loaded only for a detailed error, off the ordinary CLI start path.
      const { nativeComposeEffectRefusalSummary } = await import(
        "../lib/native-compose-effect-diagnostics.ts"
      );
      const summary = nativeComposeEffectRefusalSummary(error.detail);
      if (summary) {
        logger.error({ message: summary });
      }
    }
    logDebugStack(error);
    return 1;
  }

  if (error instanceof ClosedCliError) {
    // A known refusal: its message is the whole report. A stack would only
    // repeat it with internal frames.
    logger.error({ message: error.message });
    if (error instanceof ProjectEnvValueDecryptError) {
      logger.error({ message: error.hint });
    }
    logDebugStack(error);
    return 1;
  }

  // Unexpected exceptions keep their stack: it is the only lead to the bug.
  const message = error instanceof Error ? error.message : "Unknown error";
  if (commandOutput) {
    process.stderr.write(`ERROR: ${message}\n`);
  } else {
    cancel(message);
  }
  if (error instanceof Error && error.stack) {
    logger.error({ message: error.stack });
  }
  return 1;
}

const REFUSAL_LINE_BREAK = /\r\n|[\r\n]/;

/**
 * Text form of a coded refusal. `up` gets the start blocker or its code-based
 * guidance. `restart` reaches the same native start refusals (HACK-2541), so it
 * renders an explicit blocker too, but never the code-based guidance, which
 * would print `hack up` as the next step.
 */
function writeCodedRefusal(
  error: HackCliError,
  handlerPath: readonly string[] | undefined,
  selection: Parameters<typeof selectedProjectBlocker>[1]
): void {
  if (handlerPath?.[0] === "up") {
    writeUpRefusal(error, selection);
  } else if (handlerPath?.[0] === "restart" && error.startBlocker) {
    writeStartBlocker(error.startBlocker);
  } else {
    logger.error({ message: `${error.code}: ${error.message}` });
  }
}

function writeUpRefusal(
  error: HackCliError,
  selection: Parameters<typeof selectedProjectBlocker>[1]
): void {
  const blocker =
    error.startBlocker ?? selectedProjectBlocker(error, selection);
  if (blocker) {
    writeStartBlocker(blocker);
    return;
  }
  const guidance = startRefusalBlocker(error.code);
  if (!guidance) {
    logger.error({ message: `${error.code}: ${error.message}` });
    return;
  }
  const [firstLine, ...remaining] = error.message.split(REFUSAL_LINE_BREAK);
  writeStartBlocker({
    ...guidance,
    problem: `${error.code}: ${firstLine ?? ""}`,
  });
  if (remaining.length > 0) {
    logger.error({ message: remaining.join("\n") });
  }
}

function selectedProjectBlocker(
  error: HackCliError,
  selection: { readonly path?: string; readonly project?: string } | undefined
) {
  if (
    error instanceof UnregisteredProjectError &&
    selection?.project !== undefined
  ) {
    const selector = parseProjectSelectorOption({
      projectOpt: selection.project,
    });
    if (!selector.canonical) {
      return { thing: "project", problem: unknownProjectMessage(selector) };
    }
    return {
      thing: "project",
      problem:
        "selected project not registered · use a registered project name",
      which: JSON.stringify(selector.name),
    };
  }
  if (
    error instanceof MissingProjectContextError &&
    selection?.path !== undefined
  ) {
    return {
      thing: "project",
      problem:
        "no project found at the selected path · use a configured project path",
      which: canPrintPathSelector(selection.path)
        ? JSON.stringify(selection.path)
        : undefined,
    };
  }
}

/** One-line pointer to a command's help, printed after a handler refusal. */
/**
 * The command path argv names, for the help shown after a parse error. It
 * uses the parser's own scan, so an option value is never read as a command.
 */
export function usagePathFromArgv(
  cli: typeof CLI_SPEC,
  argv: readonly string[]
): readonly string[] {
  return scannedCommandPath(cli, argv);
}

export function usageHint(path: readonly string[]): string {
  return `See \`${["hack", ...path].join(" ")} --help\` for usage.`;
}

/** The `at` lines of a stack, without its leading `Name: message` text. */
const STACK_FRAME_LINE = /^\s+at /;

/**
 * Known errors show their stack only on request (`HACK_DEBUG=1`), and only its
 * frames: the message was just printed, so the stack's own copy of it (which
 * starts `HackCliError: ...`) would print the refusal a second time
 * (HACK-3054). A stack with no frames prints nothing.
 */
function logDebugStack(error: Error): void {
  if (!(isTruthyEnv(process.env.HACK_DEBUG) && error.stack)) {
    return;
  }
  const frames = error.stack
    .split("\n")
    .filter((line) => STACK_FRAME_LINE.test(line));
  if (frames.length > 0) {
    logger.error({
      message: `${error.name} stack (HACK_DEBUG=1):\n${frames.join("\n")}`,
    });
  }
}

/**
 * One-line stderr warning when an experimental (Beta-group) command is
 * invoked. Suppressed under `--json` output and when the user acknowledged
 * the experimental surface via `HACK_EXPERIMENTAL_ACK=1`.
 */
function maybeWarnExperimentalCommand(opts: {
  readonly path: readonly AnyCommandSpec[];
  readonly jsonRequested: boolean;
}): void {
  const experimental = opts.path.find((command) => command.group === "Beta");
  if (!experimental) {
    return;
  }
  if (opts.jsonRequested) {
    return;
  }
  if (isTruthyEnv(process.env.HACK_EXPERIMENTAL_ACK)) {
    return;
  }

  const invocation = opts.path.map((command) => command.name).join(" ");
  process.stderr.write(
    `Warning: \`hack ${invocation}\` is experimental and unsupported; behavior may change or break. Set HACK_EXPERIMENTAL_ACK=1 to silence this warning.\n`
  );
}

function isExtensionDispatch(opts: {
  readonly argv: readonly string[];
}): boolean {
  for (const token of opts.argv) {
    if (token === "--") {
      continue;
    }
    if (token.startsWith("-")) {
      continue;
    }
    return token === "x";
  }
  return false;
}

function shouldAllowUnknownOptions(opts: {
  readonly cli: typeof CLI_SPEC;
  readonly argv: readonly string[];
}): boolean {
  if (isExtensionDispatch({ argv: opts.argv })) {
    return true;
  }

  const firstCommandToken = opts.argv.find(
    (token) => token !== "--" && !token.startsWith("-")
  );
  if (!firstCommandToken) {
    return false;
  }

  const command = opts.cli.commands.find(
    (entry) => entry.name === firstCommandToken
  );
  return allowsUnknownOptions({ command: command ?? null });
}

function validateResolvedCommandOptions(opts: {
  readonly cli: typeof CLI_SPEC;
  readonly command: AnyCommandSpec;
  readonly parsedValues: Record<string, unknown>;
}): void {
  if (
    opts.command.name === "x" ||
    allowsUnknownOptions({ command: opts.command })
  ) {
    return;
  }

  const unionOptNames = collectUnionOptionNames(opts.cli);
  const unknownOptions = Object.keys(opts.parsedValues).filter(
    (key) => !unionOptNames.has(key)
  );
  if (unknownOptions.length > 0) {
    throw new CliUsageError(
      `Unknown option(s): ${unknownOptions.map((option) => `--${option}`).join(", ")}`
    );
  }

  const allowedForCommand = collectAllowedOptionNames(opts.cli, opts.command);
  const disallowed = Object.keys(opts.parsedValues).filter(
    (key) => !allowedForCommand.has(key)
  );
  if (disallowed.length > 0) {
    throw new CliUsageError(
      `Option(s) not valid for "${opts.command.name}": ${disallowed.map((option) => `--${option}`).join(", ")}`
    );
  }
}

/**
 * Refuse an unusable shared `--env` value before the handler runs, so no
 * command discovers a project, migrates or reads files, or starts a child
 * process with it. The refusal is fixed text that never includes the value.
 */
function validateSharedEnvSelection(opts: {
  readonly command: AnyCommandSpec;
  readonly parsedValues: Record<string, unknown>;
}): void {
  if (!opts.command.options.includes(optEnv)) {
    return;
  }
  const value = opts.parsedValues[optEnv.name];
  if (typeof value === "string") {
    resolveRequestedEnvName({ envOption: value });
  }
}

/**
 * Refuse a malformed shared `--project` value before the handler runs, so no
 * command reads the registry, discovers a project or starts a child process
 * with a value-bearing argument. The refusal is fixed text that never
 * includes the argument or a slug derived from it.
 */
function validateSharedProjectSelection(opts: {
  readonly command: AnyCommandSpec;
  readonly parsedValues: Record<string, unknown>;
}): void {
  if (!opts.command.options.includes(optProject)) {
    return;
  }
  const value = opts.parsedValues[optProject.name];
  if (typeof value === "string") {
    parseProjectSelectorOption({ projectOpt: value });
  }
}

function allowsUnknownOptions(opts: {
  readonly command: AnyCommandSpec | null;
}): boolean {
  return (
    opts.command !== null &&
    "allowUnknownOptions" in opts.command &&
    opts.command.allowUnknownOptions === true
  );
}
