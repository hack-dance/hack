import { AsyncLocalStorage } from "node:async_hooks";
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
 * Names whose value selects which Docker engine or Compose project a command
 * acts on. If one of them is encrypted, omitting it could make `down` or
 * `logs` act on the wrong engine or project, so the key stays required.
 */
const TARGET_SELECTING_NAMES: ReadonlySet<string> = new Set([
  "DOCKER_HOST",
  "DOCKER_CONTEXT",
  "DOCKER_CONFIG",
  "DOCKER_TLS",
  "DOCKER_TLS_VERIFY",
  "DOCKER_CERT_PATH",
  "DOCKER_API_VERSION",
  "DOCKER_CUSTOM_HEADERS",
  "SSH_AUTH_SOCK",
  "COMPOSE_PROJECT_NAME",
  "COMPOSE_PROFILES",
  "COMPOSE_FILE",
]);

/**
 * Refuse, as when no key is found, if an omitted encrypted name selects the
 * engine or the Compose project. The refusal names the variable, never a value.
 */
export function assertOmittedEncryptedNamesAreSafe(opts: {
  readonly command: EncryptedEnvOmissionCommand;
  readonly omitted: readonly string[];
}): void {
  const selecting = opts.omitted.filter((name) =>
    TARGET_SELECTING_NAMES.has(name)
  );
  if (selecting.length > 0) {
    throw new ProjectEnvKeyMissingError(
      `hack ${opts.command} needs the project env key here: ${selecting.join(", ")} ${selecting.length === 1 ? "is" : "are"} encrypted and ${selecting.length === 1 ? "selects" : "select"} the Docker engine or Compose project. Set HACK_ENV_SECRET_KEY to the project's key, or copy .hack.secret.key into this checkout.`
    );
  }
}
