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
 * Whether a stand-in for `name` could change which engine or Compose project
 * a command acts on before Compose even reads its file: any Docker transport
 * variable (the shared list in docker-helper-environment.ts) or any
 * `COMPOSE_*` control.
 */
function selectsTarget(name: string): boolean {
  return isDockerTransportName(name) || name.startsWith("COMPOSE_");
}

/**
 * Refuse, as when no key is found, if an omitted encrypted value could change
 * what the command acts on: a target-selecting variable, or any value the
 * project's Compose model uses (`modelCheck` from
 * composeModelUsesOmittedValues; anything but `clean` refuses). Names only,
 * never values.
 */
export async function assertOmittedEncryptedNamesAreSafe(opts: {
  readonly command: EncryptedEnvOmissionCommand;
  readonly omitted: readonly string[];
  readonly modelCheck: () => Promise<"clean" | "uses" | "unknown">;
  /** COMPOSE_ENV_FILES or COMPOSE_FILE points Compose at other files. */
  readonly composeInputsRedirected: boolean;
}): Promise<void> {
  if (opts.omitted.length === 0) {
    return;
  }
  const fix =
    "Set HACK_ENV_SECRET_KEY to the project's key, or copy .hack.secret.key into this checkout.";
  const selecting = opts.omitted.filter(selectsTarget);
  if (selecting.length > 0) {
    throw new ProjectEnvKeyMissingError(
      `hack ${opts.command} needs the project env key here: ${selecting.join(", ")} ${selecting.length === 1 ? "is" : "are"} encrypted and can select the Docker engine or Compose project. ${fix}`
    );
  }
  if (opts.composeInputsRedirected) {
    throw new ProjectEnvKeyMissingError(
      `hack ${opts.command} needs the project env key here: COMPOSE_ENV_FILES or COMPOSE_FILE makes Compose read other files, which may use the encrypted ${opts.omitted.join(", ")}. ${fix}`
    );
  }
  const check = await opts.modelCheck();
  if (check !== "clean") {
    throw new ProjectEnvKeyMissingError(
      check === "uses"
        ? `hack ${opts.command} needs the project env key here: the project's Compose files use an encrypted value (one of ${opts.omitted.join(", ")}). ${fix}`
        : `hack ${opts.command} needs the project env key here: Hack could not confirm that the project's Compose files do not use the encrypted ${opts.omitted.join(", ")}. ${fix}`
    );
  }
}
