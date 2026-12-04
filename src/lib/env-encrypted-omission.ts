import { AsyncLocalStorage } from "node:async_hooks";
import { isDockerTransportName } from "./docker-helper-environment.ts";
import { ProjectEnvKeyMissingError } from "./project-env-config.ts";

/**
 * Commands that read the project env only to find their engine and Compose
 * project, and never pass a value to a new process: `down` and `logs`
 * (HACK-2939). Inside {@link withEncryptedEnvOmitted} the project execution
 * env resolves encrypted entries as empty strings without a key, so these
 * commands work in a checkout or sandbox that has no `HACK_ENV_SECRET_KEY`.
 */
export type EncryptedEnvOmissionCommand = "down" | "logs";

const scope = new AsyncLocalStorage<EncryptedEnvOmissionCommand>();

export async function withEncryptedEnvOmitted<T>(
  command: EncryptedEnvOmissionCommand,
  run: () => Promise<T>
): Promise<T> {
  return await scope.run(command, run);
}

/** The command that asked for encrypted values to be omitted, if any. */
export function encryptedEnvOmissionCommand():
  | EncryptedEnvOmissionCommand
  | undefined {
  return scope.getStore();
}

/**
 * Whether a stand-in for `name` could change what a command acts on or make
 * Compose reject its file: any Docker transport variable (the shared list in
 * docker-helper-environment.ts), any `COMPOSE_*` control (project name,
 * profiles, files, env files, ...), or any variable the project's Compose file
 * or its `.env` interpolates (its `name:`, a dotenv `COMPOSE_PROJECT_NAME`,
 * typed fields such as ports). Only Hack's own generated override, whose
 * values are plain strings, ever receives the stand-in.
 */
function needsRealValue(opts: {
  readonly name: string;
  readonly interpolatedVariables: ReadonlySet<string>;
}): boolean {
  return (
    isDockerTransportName(opts.name) ||
    opts.name.startsWith("COMPOSE_") ||
    opts.interpolatedVariables.has(opts.name)
  );
}

/**
 * Refuse, as when no key is found, if an omitted encrypted name could select
 * the engine or the Compose project. The refusal names variables, never values.
 */
export function assertOmittedEncryptedNamesAreSafe(opts: {
  readonly command: EncryptedEnvOmissionCommand;
  readonly omitted: readonly string[];
  readonly interpolatedVariables: readonly string[];
  /** COMPOSE_ENV_FILES or COMPOSE_FILE points Compose at other files. */
  readonly composeInputsRedirected?: boolean;
}): void {
  const interpolatedVariables = new Set(opts.interpolatedVariables);
  const selecting = opts.omitted.filter((name) =>
    needsRealValue({ name, interpolatedVariables })
  );
  if (selecting.length > 0) {
    throw new ProjectEnvKeyMissingError(
      `hack ${opts.command} needs the project env key here: ${selecting.join(", ")} ${selecting.length === 1 ? "is" : "are"} encrypted and can select the Docker engine or Compose project, or the Compose file uses ${selecting.length === 1 ? "it" : "them"}. Set HACK_ENV_SECRET_KEY to the project's key, or copy .hack.secret.key into this checkout.`
    );
  }
  // Checked after the named variables, whose message is more specific.
  if (opts.composeInputsRedirected && opts.omitted.length > 0) {
    throw new ProjectEnvKeyMissingError(
      `hack ${opts.command} needs the project env key here: COMPOSE_ENV_FILES or COMPOSE_FILE makes Compose read other files, which may use the encrypted ${opts.omitted.join(", ")}. Set HACK_ENV_SECRET_KEY to the project's key, or copy .hack.secret.key into this checkout.`
    );
  }
}
