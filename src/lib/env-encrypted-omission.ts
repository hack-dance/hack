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
 * Whether leaving `name` undecrypted could change which engine or Compose
 * project a command acts on: any Docker transport variable (the shared list
 * in docker-helper-environment.ts), any `COMPOSE_*` control (project name,
 * profiles, files, env files, ...), or a variable the Compose file's `name:`
 * interpolates.
 */
function selectsTarget(opts: {
  readonly name: string;
  readonly composeNameVariables: ReadonlySet<string>;
}): boolean {
  return (
    isDockerTransportName(opts.name) ||
    opts.name.startsWith("COMPOSE_") ||
    opts.composeNameVariables.has(opts.name)
  );
}

/**
 * Refuse, as when no key is found, if an omitted encrypted name could select
 * the engine or the Compose project. The refusal names variables, never values.
 */
export function assertOmittedEncryptedNamesAreSafe(opts: {
  readonly command: EncryptedEnvOmissionCommand;
  readonly omitted: readonly string[];
  readonly composeNameVariables: readonly string[];
}): void {
  const composeNameVariables = new Set(opts.composeNameVariables);
  const selecting = opts.omitted.filter((name) =>
    selectsTarget({ name, composeNameVariables })
  );
  if (selecting.length > 0) {
    throw new ProjectEnvKeyMissingError(
      `hack ${opts.command} needs the project env key here: ${selecting.join(", ")} ${selecting.length === 1 ? "is" : "are"} encrypted and can select the Docker engine or Compose project. Set HACK_ENV_SECRET_KEY to the project's key, or copy .hack.secret.key into this checkout.`
    );
  }
}
