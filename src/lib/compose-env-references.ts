import { dirname, join } from "node:path";
import { ClosedCliError } from "./cli-result.ts";
import { withComposeEnvReferences } from "./compose-env-fingerprint.ts";
import { composeModelUsesOmittedValues } from "./compose-omission-probe.ts";
import { isDockerTransportName } from "./docker-helper-environment.ts";
import { readTextFile } from "./fs.ts";
import {
  isProjectEnvControlName,
  type ProjectEnvExternalEntries,
  type ProjectEnvResolvedConfig,
  ProjectEnvSourceUnavailableError,
  resolveProjectEnvConfig,
  resolveProjectEnvExternalEntries,
} from "./project-env-config.ts";
import {
  externalEnvValuesOfThisCommand,
  resolveExternalEnvValuesOnce,
} from "./secret-source-resolution.ts";

/**
 * External secret references in Compose commands (HACK-2882).
 *
 * A resolved external value goes to exactly one place here: the environment
 * of a Compose service, through the generated `HACK_ENV_*` delivery names in
 * the environment of the `docker compose` child. It is left out of:
 *
 * - the values Hack exports under their own names for the project's own
 *   Compose files to interpolate, on every command, so `up`, `ps`, `logs`
 *   and `down` all give Compose the same input and none of them depends on
 *   a provider;
 * - the environment of lifecycle commands and other host processes (not
 *   delivered there yet);
 * - every stored digest (see `withComposeEnvReferences`).
 *
 * `up`, `restart` and `run` resolve every reference of the whole Compose
 * graph once, in {@link prepareComposeReferenceDelivery}, before they record,
 * write or start anything. Every later step reads those values from memory.
 * Every other Compose command starts no provider.
 */

/** Variable name to reference text, per `global` and per Compose service. */
type ReferencesByService = Readonly<
  Record<string, Readonly<Record<string, string>>>
>;

/**
 * The references each Compose service would receive: its own map when the
 * env layers give it one, and `global` for the services without one.
 */
function composeReferences(opts: {
  readonly entries: ProjectEnvExternalEntries;
  readonly serviceNames: readonly string[];
}): ReferencesByService {
  const found: Record<string, Readonly<Record<string, string>>> = {};
  for (const name of ["global", ...opts.serviceNames]) {
    if (Object.hasOwn(opts.entries.compose, name)) {
      const references = opts.entries.compose[name];
      if (references && Object.keys(references).length > 0) {
        found[name] = references;
      }
    }
  }
  return found;
}

function referenceNames(references: ReferencesByService): string[] {
  return [
    ...new Set(Object.values(references).flatMap((map) => Object.keys(map))),
  ].sort((left, right) => left.localeCompare(right));
}

/**
 * Refuse a reference that would supply a setting of Docker, Compose or Hack,
 * or a variable Hack passes to Docker for transport. Leaving such a value
 * out would change which engine or project a command addresses, and
 * resolving it would put a provider between the user and `hack down`.
 */
function assertReferencesAreNotSettings(names: readonly string[]): void {
  const settings = names.filter(
    (name) => isProjectEnvControlName(name) || isDockerTransportName(name)
  );
  if (settings.length > 0) {
    throw new ClosedCliError(
      `Refusing to use ${settings.join(", ")}: ${settings.length === 1 ? "it is a setting" : "they are settings"} that Docker, Compose or Hack reads (a name that starts with DOCKER_, COMPOSE_, BUILDKIT_, BUILDX_ or HACK_, or a variable Hack passes to Docker), and an external secret reference may not supply one. Store it as an ordinary value, or give the secret another name. No provider was contacted and nothing was started.`
    );
  }
}

function providerOf(reference: string): string {
  const separator = reference.indexOf(":");
  return separator > 0 ? reference.slice(0, separator) : "unknown";
}

function without(
  env: Readonly<Record<string, string>>,
  names: Readonly<Record<string, string>> | undefined
): Readonly<Record<string, string>> {
  if (names === undefined) {
    return env;
  }
  return Object.fromEntries(
    Object.entries(env).filter(([name]) => !Object.hasOwn(names, name))
  );
}

/** `env` with an empty value for each reference it holds no value for. */
function withPlaceholders(
  env: Readonly<Record<string, string>>,
  references: Readonly<Record<string, string>> | undefined
): Readonly<Record<string, string>> {
  if (references === undefined) {
    return env;
  }
  const placeholders: Record<string, string> = {};
  for (const name of Object.keys(references)) {
    if (!Object.hasOwn(env, name)) {
      placeholders[name] = "";
    }
  }
  return { ...placeholders, ...env };
}

/** How a Compose command treats references it holds no value for. */
export type ComposeReferenceMode =
  /** A command that starts services: every reference must have its value. */
  | "deliver"
  /** A command that only addresses the project: references are left out. */
  | "omit";

/** The options a Compose command passes to `resolveProjectEnvConfig`. */
export function composeReferenceResolveOptions(): {
  readonly external: "omit";
  readonly externalValues: ReadonlyMap<string, string>;
} {
  // `omit`, with the values this command resolved: a reference that has a
  // value is delivered, and composeReferenceView refuses the ones a
  // delivering command still lacks. References only host processes hold
  // stay out without refusing the command.
  return { external: "omit", externalValues: externalEnvValuesOfThisCommand() };
}

/**
 * The env sets of one Compose command, split by where they may go.
 *
 * - `interpolationEnv`: `global` values under their own names, for the
 *   project's own Compose files. Never holds a reference-backed variable.
 * - `globalEnv`, `serviceEnv`: what the generated override delivers. A
 *   reference without a value (mode `omit`) is present as the empty string,
 *   so the generated file names the same delivery variables on every
 *   command and Compose finds each one set.
 * - `hostEnv`: `global` values for lifecycle commands and other host
 *   processes, without reference-backed variables.
 * - `fingerprintEnv(service)`: the service's values, marked so its
 *   fingerprint hashes reference text and never a resolved value.
 *
 * Throws when a reference names a setting, and in mode `deliver` when a
 * service's reference has no value: the command did not resolve it, or the
 * env layers changed after it did.
 */
export function composeReferenceView(opts: {
  readonly resolved: ProjectEnvResolvedConfig;
  readonly serviceNames: readonly string[];
  readonly mode: ComposeReferenceMode;
  readonly hostEnv: Readonly<Record<string, string>>;
}): {
  readonly interpolationEnv: Readonly<Record<string, string>>;
  readonly globalEnv: Readonly<Record<string, string>>;
  readonly serviceEnv: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
  readonly hostEnv: Readonly<Record<string, string>>;
  readonly fingerprintEnv: (
    service: string
  ) => Readonly<Record<string, string>>;
} {
  const { resolved } = opts;
  const references = composeReferences({
    entries: resolved.externalEntries,
    serviceNames: opts.serviceNames,
  });
  const hostReferences = Object.hasOwn(resolved.externalEntries.host, "global")
    ? resolved.externalEntries.host.global
    : undefined;
  assertReferencesAreNotSettings(referenceNames(references));
  if (opts.mode === "deliver") {
    const values = externalEnvValuesOfThisCommand();
    const missing = new Set<string>();
    for (const map of Object.values(references)) {
      for (const [key, reference] of Object.entries(map)) {
        if (!values.has(reference)) {
          missing.add(key);
        }
      }
    }
    if (missing.size > 0) {
      // Every delivering command resolves first, so this is a reference
      // that appeared, or changed, after that step. Never start without it.
      throw new ClosedCliError(
        `The project's env layers changed while this command was running: ${[...missing].sort((left, right) => left.localeCompare(right)).join(", ")} ${missing.size === 1 ? "is an external secret reference" : "are external secret references"} this command did not resolve at its start. Run the command again. No service was started with a missing value.`
      );
    }
  }
  const globalReferences = Object.hasOwn(references, "global")
    ? references.global
    : undefined;
  const serviceEnv: Record<string, Readonly<Record<string, string>>> = {};
  for (const [service, env] of Object.entries(resolved.serviceEnv)) {
    serviceEnv[service] = withPlaceholders(
      env,
      Object.hasOwn(references, service) ? references[service] : undefined
    );
  }
  return {
    interpolationEnv: without(resolved.globalEnv, globalReferences),
    globalEnv: withPlaceholders(resolved.globalEnv, globalReferences),
    serviceEnv,
    hostEnv: without(opts.hostEnv, hostReferences),
    fingerprintEnv: (service) => {
      const own = Object.hasOwn(resolved.serviceEnv, service);
      // A copy, so the mark belongs to this service's set alone.
      return withComposeEnvReferences(
        { ...(own ? resolved.serviceEnv[service] : resolved.globalEnv) },
        Object.hasOwn(references, own ? service : "global")
          ? references[own ? service : "global"]
          : undefined
      );
    },
  };
}

const DELIVERY_NAME_IN_COMPOSE = /\$\{?HACK_ENV_/;

/**
 * Resolve every external reference the project's Compose services receive,
 * once, before the command records, writes or starts anything. Later steps
 * of the command read the values from memory (see
 * {@link composeReferenceResolveOptions}).
 *
 * Before any provider runs it refuses, with nothing changed:
 * - a reference that names a setting;
 * - a reference-backed variable the project's own Compose files use, since
 *   Hack never gives Compose that value to interpolate and the file would
 *   silently get an empty string;
 * - a Compose file that names a generated `HACK_ENV_*` delivery variable.
 *
 * A project with no reference pays one read of its env layers and nothing
 * else. `warn` receives one line when host commands will run without a
 * reference-backed value.
 */
export async function prepareComposeReferenceDelivery(opts: {
  readonly command: "up" | "restart" | "run";
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile: string;
  readonly envName?: string | null;
  readonly serviceNames: readonly string[];
  /** The project configures lifecycle commands or shared host helpers. */
  readonly runsHostCommands: boolean;
  /** An unattended start (login autostart): refuse instead of resolving. */
  readonly unattended: boolean;
  readonly warn: (message: string) => void;
}): Promise<void> {
  const entries = await resolveProjectEnvExternalEntries({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
    serviceNames: opts.serviceNames,
  }).catch(() => null);
  if (entries === null) {
    // No layers, or layers the resolver will report in its usual place.
    return;
  }
  const references = composeReferences({
    entries,
    serviceNames: opts.serviceNames,
  });
  const names = referenceNames(references);
  const hostNames = Object.keys(
    Object.hasOwn(entries.host, "global") ? (entries.host.global ?? {}) : {}
  ).sort((left, right) => left.localeCompare(right));
  if (opts.runsHostCommands && hostNames.length > 0) {
    opts.warn(
      `Lifecycle commands and other host processes of this project do not receive external secret references yet: ${hostNames.join(", ")} ${hostNames.length === 1 ? "is" : "are"} left out of their environment.`
    );
  }
  if (names.length === 0) {
    return;
  }
  assertReferencesAreNotSettings(names);
  if (opts.unattended) {
    // Nobody is there to approve a provider prompt, so none is started.
    const pairs = new Map<string, { key: string; provider: string }>();
    for (const map of Object.values(references)) {
      for (const [key, reference] of Object.entries(map)) {
        const provider = providerOf(reference);
        pairs.set(`${key}\u0000${provider}`, { key, provider });
      }
    }
    throw new ProjectEnvSourceUnavailableError([...pairs.values()]);
  }
  await assertComposeFilesDoNotUseReferences({ ...opts, names });
  const distinct = new Map<
    string,
    { key: string; provider: string; reference: string }
  >();
  for (const map of Object.values(references)) {
    for (const [key, reference] of Object.entries(map)) {
      if (!distinct.has(reference)) {
        distinct.set(reference, {
          key,
          provider: providerOf(reference),
          reference,
        });
      }
    }
  }
  await resolveExternalEnvValuesOnce({
    projectRoot: opts.projectRoot,
    references: [...distinct.values()],
  });
}

async function assertComposeFilesDoNotUseReferences(opts: {
  readonly command: "up" | "restart" | "run";
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile: string;
  readonly envName?: string | null;
  readonly serviceNames: readonly string[];
  readonly names: readonly string[];
}): Promise<void> {
  const fix =
    "A service receives an external secret reference in its environment only; Hack never gives the value to Compose to substitute into a Compose file. Remove the use from the Compose file, or store the variable as an ordinary or encrypted value. No provider was contacted and nothing was started.";
  const cwd = dirname(opts.composeFile);
  const [compose, dotenv] = await Promise.all([
    readTextFile(opts.composeFile),
    readTextFile(join(cwd, ".env")),
  ]);
  if (DELIVERY_NAME_IN_COMPOSE.test(`${compose ?? ""}\n${dotenv ?? ""}`)) {
    throw new ClosedCliError(
      `hack ${opts.command} cannot deliver external secret references here: ${opts.composeFile} or the .env beside it names a HACK_ENV_* variable, which Hack generates to deliver values. ${fix}`
    );
  }
  // The values Compose is given to read its files with: no reference, and
  // no key demanded here (the command itself asks for the key later).
  const view = await resolveProjectEnvConfig({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
    serviceNames: opts.serviceNames,
    external: "omit",
    encrypted: "omit-without-key",
  });
  const env = view?.globalEnv ?? {};
  const redirected = ["COMPOSE_ENV_FILES", "COMPOSE_FILE"].some(
    (name) => Boolean(env[name]?.trim()) || Boolean(process.env[name]?.trim())
  );
  const check = redirected
    ? "unknown"
    : await composeModelUsesOmittedValues({
        composeFile: opts.composeFile,
        env,
        omitted: opts.names,
      });
  if (check === "uses") {
    throw new ClosedCliError(
      `hack ${opts.command} cannot deliver external secret references here: the project's Compose files use one of ${opts.names.join(", ")} themselves (${opts.composeFile}, a file it extends, or the .env beside it). ${fix}`
    );
  }
  if (check === "unknown") {
    throw new ClosedCliError(
      `hack ${opts.command} cannot deliver external secret references here: Hack could not confirm that the project's Compose files do not use ${opts.names.join(", ")} themselves (the Compose file includes other projects, COMPOSE_FILE or COMPOSE_ENV_FILES points Compose at other files, or Compose could not list the model's variables). ${fix}`
    );
  }
}
