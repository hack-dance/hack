import { createHash } from "node:crypto";
import { dirname, join } from "node:path";
import { ClosedCliError } from "./cli-result.ts";
import { withComposeEnvReferences } from "./compose-env-fingerprint.ts";
import { COMPOSE_ENV_REFERENCE_PREFIX } from "./compose-managed-env.ts";
import {
  composeIncludesOtherProjects,
  composeModelUsesOmittedValues,
} from "./compose-omission-probe.ts";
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
  forgetExternalEnvValuesOfThisCommand,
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
 * Wherever a reference-backed variable is left out it is set to the empty
 * string, not removed: the command runners add the caller's own environment
 * underneath, and a variable of the same name in the user's shell must not
 * stand in for the project's value.
 *
 * `up`, `restart` and `run` resolve every reference of the whole Compose
 * graph once, in {@link prepareComposeReferenceDelivery}, before they record,
 * write or start anything. Every later step reads those values from memory
 * and refuses if the selection it finds differs from the one that was
 * resolved. Every other Compose command starts no provider.
 */

/** Variable name to reference text, per `global` and per scope. */
type ReferencesByScope = Readonly<
  Record<string, Readonly<Record<string, string>>>
>;

/**
 * The bare `host` scope describes host overrides; it is not a Compose
 * service unless the Compose file has a service of that name.
 */
const HOST_SCOPE = "host";

/**
 * The references of every map a Compose command could deliver: `global`,
 * each Compose service, and each other scope the env layers declare. A
 * scope that is not a service of the project's own Compose file may still
 * be one Compose starts (a service of an included file), so it is never
 * dropped here: its references are resolved, checked and required like any
 * service's.
 */
function composeReferences(opts: {
  readonly entries: ProjectEnvExternalEntries;
  readonly serviceNames: readonly string[];
}): ReferencesByScope {
  const services = new Set(opts.serviceNames);
  const found: Record<string, Readonly<Record<string, string>>> = {};
  for (const name of Object.keys(opts.entries.compose).sort((left, right) =>
    left.localeCompare(right)
  )) {
    if (name === HOST_SCOPE && !services.has(name)) {
      continue;
    }
    const references = opts.entries.compose[name];
    if (references && Object.keys(references).length > 0) {
      found[name] = references;
    }
  }
  return found;
}

function hostReferences(
  entries: ProjectEnvExternalEntries
): Readonly<Record<string, string>> {
  return Object.hasOwn(entries.host, "global")
    ? (entries.host.global ?? {})
    : {};
}

function sorted(names: Iterable<string>): string[] {
  return [...new Set(names)].sort((left, right) => left.localeCompare(right));
}

function referenceNames(references: ReferencesByScope): string[] {
  return sorted(Object.values(references).flatMap((map) => Object.keys(map)));
}

/** One stable text for a selection of references, to compare two of them. */
function selectionText(references: ReferencesByScope): string {
  return JSON.stringify(
    Object.keys(references)
      .sort((left, right) => left.localeCompare(right))
      .map((scope) => [
        scope,
        Object.entries(references[scope] ?? {}).sort(([left], [right]) =>
          left.localeCompare(right)
        ),
      ])
  );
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

/** `env` with each of `names` set to the empty string. */
function blanked(
  env: Readonly<Record<string, string>>,
  names: Iterable<string>
): Readonly<Record<string, string>> {
  const out: Record<string, string> = { ...env };
  for (const name of names) {
    out[name] = "";
  }
  return out;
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
  // value is delivered, and composeReferenceView refuses a delivering
  // command whose selection is not the one it resolved. References only
  // host processes hold stay out without refusing the command.
  return { external: "omit", externalValues: externalEnvValuesOfThisCommand() };
}

/**
 * The selection of references this command resolved, as
 * {@link selectionText}. `null` until a delivering command has prepared;
 * the text of an empty selection when it prepared and found none.
 */
let resolvedSelection: string | null = null;

const CHANGED =
  "The project's env files or Compose inputs changed while this command was running, so the external secret references it resolved at its start no longer match what it would deliver. Run the command again. No service was started with a missing or misplaced value.";

/**
 * The env sets of one Compose command, split by where they may go.
 *
 * - `interpolationEnv`: `global` values under their own names, for the
 *   project's own Compose files. Every reference-backed variable is the
 *   empty string in it.
 * - `globalEnv`, `serviceEnv`: what the generated override delivers. A
 *   reference without a value (mode `omit`) is present as the empty string,
 *   so the generated file names the same delivery variables on every
 *   command and Compose finds each one set.
 * - `hostEnv`: `global` values for lifecycle commands and other host
 *   processes; reference-backed variables are the empty string.
 * - `hostOmitted`: the names blanked in `hostEnv`.
 * - `hasReferences`: some delivered map holds a reference.
 * - `fingerprintEnv(service)`: the service's values, marked so its
 *   fingerprint hashes reference text and never a resolved value.
 *
 * Throws when a reference names a setting, and in mode `deliver` when the
 * references found now are not exactly the ones the command resolved at its
 * start: it never prepared, or the env layers changed after it did.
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
  readonly hostOmitted: readonly string[];
  readonly hasReferences: boolean;
  readonly fingerprintEnv: (
    service: string
  ) => Readonly<Record<string, string>>;
} {
  const { resolved } = opts;
  const references = composeReferences({
    entries: resolved.externalEntries,
    serviceNames: opts.serviceNames,
  });
  const names = referenceNames(references);
  assertReferencesAreNotSettings(names);
  if (opts.mode === "deliver") {
    const values = externalEnvValuesOfThisCommand();
    const unresolved = Object.values(references).some((map) =>
      Object.values(map).some((reference) => !values.has(reference))
    );
    const expected = resolvedSelection ?? selectionText({});
    if (unresolved || selectionText(references) !== expected) {
      throw new ClosedCliError(CHANGED);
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
  // Own names Compose may substitute: a reference in `global`, and a name
  // that is a reference for some service and has no ordinary global value.
  const blankOwnNames = names.filter(
    (name) =>
      (globalReferences !== undefined &&
        Object.hasOwn(globalReferences, name)) ||
      !Object.hasOwn(resolved.globalEnv, name)
  );
  const hostOmitted = sorted(
    Object.keys(hostReferences(resolved.externalEntries))
  );
  return {
    interpolationEnv: blanked(resolved.globalEnv, blankOwnNames),
    globalEnv: withPlaceholders(resolved.globalEnv, globalReferences),
    serviceEnv,
    hostEnv: blanked(opts.hostEnv, hostOmitted),
    hostOmitted,
    hasReferences: names.length > 0,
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

const DELIVERY_REFERENCE = new RegExp(
  `\\$\\{(${COMPOSE_ENV_REFERENCE_PREFIX}[A-Za-z0-9_]+)\\}`,
  "g"
);

/**
 * Every generated delivery variable a Compose command without values must
 * set to the empty string: the ones this command's own override names for
 * a reference (`rendered`, the names with an empty value), and every one a
 * stored override file names that `env` does not set. A stored file can be
 * older than the current env layers, and a name left unset would take a
 * value of that name from the caller's environment.
 */
export function emptyDeliveryNames(opts: {
  readonly rendered: Readonly<Record<string, string>> | undefined;
  readonly storedOverrideText: string | null | undefined;
  readonly env: Readonly<Record<string, string>>;
}): Readonly<Record<string, string>> {
  const out: Record<string, string> = {};
  for (const [name, value] of Object.entries(opts.rendered ?? {})) {
    if (value === "") {
      out[name] = "";
    }
  }
  for (const match of (opts.storedOverrideText ?? "").matchAll(
    DELIVERY_REFERENCE
  )) {
    const name = match[1];
    if (name !== undefined && !Object.hasOwn(opts.env, name)) {
      out[name] = "";
    }
  }
  return out;
}

type SelectionInputs = {
  readonly references: ReferencesByScope;
  readonly hostNames: readonly string[];
  /** The values Compose is given to read its own files with. */
  readonly interpolationEnv: Readonly<Record<string, string>>;
  readonly composeText: string;
  /** The project's Compose file, exactly as read; `null` when absent. */
  readonly composeFileText: string | null;
  /**
   * Digest of everything else that decides what is selected and delivered.
   * The Compose file is kept apart because Hack itself may rewrite it.
   */
  readonly digest: string;
};

/**
 * Read everything that decides which references are selected and where
 * their values go: the env layers (every value, with references and
 * unreadable encrypted values left out), the Compose file and the `.env`
 * beside it, and the project config. `null` when the project has no env
 * layers. A layer that cannot be read (a wrong key, damaged ciphertext)
 * throws here, so the command stops with that error before it prepares
 * anything. The digest is compared in memory and never stored.
 */
async function readSelectionInputs(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile: string;
  readonly configFile: string;
  readonly envName?: string | null;
  readonly serviceNames: readonly string[];
}): Promise<SelectionInputs | null> {
  const resolved = await resolveProjectEnvConfig({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
    serviceNames: opts.serviceNames,
    external: "omit",
    // The command itself asks for the key later, in its usual place.
    encrypted: "omit-without-key",
  });
  if (resolved === null) {
    return null;
  }
  const [compose, dotenv, config] = await Promise.all([
    readTextFile(opts.composeFile),
    readTextFile(join(dirname(opts.composeFile), ".env")),
    readTextFile(opts.configFile),
  ]);
  const references = composeReferences({
    entries: resolved.externalEntries,
    serviceNames: opts.serviceNames,
  });
  const digest = createHash("sha256")
    .update(
      JSON.stringify([
        selectionText(references),
        selectionText(resolved.externalEntries.host),
        [...opts.serviceNames],
        resolved.selection,
        resolved.globalEnv,
        resolved.serviceEnv,
        resolved.hostTargetEnv,
        dotenv,
        config,
      ])
    )
    .digest("hex");
  return {
    references,
    hostNames: sorted(Object.keys(hostReferences(resolved.externalEntries))),
    interpolationEnv: blanked(resolved.globalEnv, referenceNames(references)),
    composeText: `${compose ?? ""}\n${dotenv ?? ""}`,
    composeFileText: compose,
    digest,
  };
}

/**
 * Resolve every external reference the project's Compose services receive,
 * once, before the command records, writes or starts anything. Later steps
 * of the command read the values from memory (see
 * {@link composeReferenceResolveOptions}).
 *
 * Before any provider runs it refuses, with nothing changed:
 * - a reference that names a setting, or a variable the project config
 *   names as an input of a host helper (`hostControlNames`);
 * - a reference-backed variable the project's own Compose files use, since
 *   Hack never gives Compose that value to interpolate and the file would
 *   silently get an empty string;
 * - a Compose file that names a generated `HACK_ENV_*` delivery variable;
 * - an unattended start.
 *
 * A provider can wait a long time for an approval. Everything that decides
 * the selection is read before the first provider call and checked again
 * after the last, and once more just before Compose starts anything
 * ({@link assertComposeReferenceInputsUnchanged}); if anything differs, the
 * values are discarded and the command stops. Later steps also require
 * exactly the selection that was resolved (see {@link composeReferenceView}).
 *
 * `warn` receives one line when host commands will run without a
 * reference-backed value.
 */
export async function prepareComposeReferenceDelivery(
  opts: PrepareOptions
): Promise<void> {
  // Key-free and value-free: a project with no reference stops here, at the
  // cost of one read of its env files. Unreadable files are the resolver's
  // to report, in its usual place.
  const entries = await resolveProjectEnvExternalEntries({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
    serviceNames: opts.serviceNames,
  }).catch(() => null);
  if (
    entries === null ||
    (Object.keys(entries.compose).length === 0 &&
      Object.keys(entries.host).length === 0)
  ) {
    resolvedSelection = selectionText({});
    return;
  }
  if (
    Object.hasOwn(entries.compose, HOST_SCOPE) &&
    !opts.serviceNames.includes(HOST_SCOPE) &&
    composeIncludesOtherProjects((await readTextFile(opts.composeFile)) ?? "")
  ) {
    // An included file could define a service named `host`; then this
    // reference is that service's, and Hack cannot see it.
    throw new ClosedCliError(
      `hack ${opts.command} cannot deliver external secret references here: the \`host\` scope holds a reference and ${opts.composeFile} includes other Compose files, which could define a service named host. Hack cannot tell whether that reference is for host processes or for such a service. Move the reference to the service's own scope under another name, or store it as an ordinary or encrypted value. No provider was contacted and nothing was started.`
    );
  }
  const before = await readSelectionInputs(opts);
  if (before === null) {
    resolvedSelection = selectionText({});
    return;
  }
  const { references, hostNames } = before;
  const names = referenceNames(references);
  assertReferencesAreNotSettings(names);
  const control = sorted([...names, ...hostNames]).filter((name) =>
    opts.hostControlNames.includes(name)
  );
  if (control.length > 0) {
    throw new ClosedCliError(
      `Refusing to use ${control.join(", ")}: the project config names ${control.length === 1 ? "it" : "them"} as an input of a shared host helper (lifecycle.sharedHelpers), and host processes do not receive external secret references. Store ${control.length === 1 ? "it" : "them"} as an ordinary or encrypted value. No provider was contacted and nothing was started.`
    );
  }
  if (opts.runsHostCommands && hostNames.length > 0) {
    opts.warn(hostOmissionWarning(hostNames));
  }
  resolvedSelection = selectionText(references);
  if (names.length === 0) {
    return;
  }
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
  const verdict = await composeFilesVerdict({
    composeFile: opts.composeFile,
    names,
    inputs: before,
  });
  if (verdict !== "clean") {
    throw new ClosedCliError(composeFilesRefusal({ ...opts, names, verdict }));
  }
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
  prepared = {
    opts,
    names,
    digest: before.digest,
    composeFileText: before.composeFileText,
  };
  await assertComposeReferenceInputsUnchanged();
}

/**
 * Hack itself rewrote the project's Compose file (it adds OAuth alias
 * labels during `up` and `restart`). Accept exactly that rewrite: only when
 * the file was still the one the references were resolved for. The next
 * {@link assertComposeReferenceInputsUnchanged} then requires the file to
 * be exactly `after`, and checks the Compose model again. Any other change
 * still stops the command.
 */
export function acceptOwnComposeFileRewrite(opts: {
  readonly before: string;
  readonly after: string;
}): void {
  if (prepared !== null && prepared.composeFileText === opts.before) {
    prepared = { ...prepared, composeFileText: opts.after };
  }
}

type PrepareOptions = {
  readonly command: "up" | "restart" | "run";
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile: string;
  readonly configFile: string;
  readonly envName?: string | null;
  readonly serviceNames: readonly string[];
  /** The project configures lifecycle commands or shared host helpers. */
  readonly runsHostCommands: boolean;
  /** Variables the project config names as inputs of host helpers. */
  readonly hostControlNames: readonly string[];
  /** An unattended start (login autostart): refuse instead of resolving. */
  readonly unattended: boolean;
  readonly warn: (message: string) => void;
};

/** What this command resolved references for; `null` when it resolved none. */
let prepared: {
  readonly opts: PrepareOptions;
  readonly names: readonly string[];
  readonly digest: string;
  readonly composeFileText: string | null;
} | null = null;

/**
 * Stop unless everything the references were resolved for is as it was:
 * the env files, the Compose file, the `.env` beside it and the project
 * config are byte for byte the same, and the Compose model, files it
 * extends included, still uses no reference-backed variable and no
 * generated delivery variable. Otherwise the resolved values are dropped
 * and the command stops.
 *
 * A command calls this after the last provider answered and again as the
 * last thing before Compose starts anything, after its lifecycle hooks
 * have run, since a hook can rewrite a Compose file. It does nothing in a
 * command that resolved no reference. A file changed between this check
 * and Compose reading it is not caught; nothing here locks the files.
 */
export async function assertComposeReferenceInputsUnchanged(): Promise<void> {
  if (prepared === null) {
    return;
  }
  const { opts, names, digest, composeFileText } = prepared;
  const now = await readSelectionInputs(opts);
  const unchanged =
    now !== null &&
    now.digest === digest &&
    now.composeFileText === composeFileText &&
    (await composeFilesVerdict({
      composeFile: opts.composeFile,
      names,
      inputs: now,
    })) === "clean";
  if (!unchanged) {
    forgetExternalEnvValuesOfThisCommand();
    resolvedSelection = null;
    prepared = null;
    throw new ClosedCliError(CHANGED);
  }
}

/** The line a command prints when host commands run without a reference. */
export function hostOmissionWarning(names: readonly string[]): string {
  return `Lifecycle commands and other host processes of this project do not receive external secret references yet: ${names.join(", ")} ${names.length === 1 ? "is" : "are"} set to an empty string in their environment.`;
}

type ComposeFilesVerdict = "clean" | "names-delivery" | "uses" | "unknown";

/**
 * Whether the project's own Compose inputs could substitute a
 * reference-backed variable or a generated delivery variable: `clean` only
 * when Compose's variable list for the whole model, files it extends
 * included, names neither.
 */
async function composeFilesVerdict(opts: {
  readonly composeFile: string;
  readonly names: readonly string[];
  readonly inputs: SelectionInputs;
}): Promise<ComposeFilesVerdict> {
  if (opts.inputs.composeText.includes(COMPOSE_ENV_REFERENCE_PREFIX)) {
    return "names-delivery";
  }
  const env = opts.inputs.interpolationEnv;
  const redirected = ["COMPOSE_ENV_FILES", "COMPOSE_FILE"].some(
    (name) => Boolean(env[name]?.trim()) || Boolean(process.env[name]?.trim())
  );
  return redirected
    ? "unknown"
    : await composeModelUsesOmittedValues({
        composeFile: opts.composeFile,
        env,
        omitted: opts.names,
        omittedPrefix: COMPOSE_ENV_REFERENCE_PREFIX,
      });
}

function composeFilesRefusal(opts: {
  readonly command: "up" | "restart" | "run";
  readonly composeFile: string;
  readonly names: readonly string[];
  readonly verdict: Exclude<ComposeFilesVerdict, "clean">;
}): string {
  const fix =
    "A service receives an external secret reference in its environment only; Hack never gives the value to Compose to substitute into a Compose file. Remove the use from the Compose file, or store the variable as an ordinary or encrypted value. No provider was contacted and nothing was started.";
  const start = `hack ${opts.command} cannot deliver external secret references here:`;
  if (opts.verdict === "names-delivery") {
    return `${start} ${opts.composeFile} or the .env beside it names a ${COMPOSE_ENV_REFERENCE_PREFIX}* variable, which Hack generates to deliver values. ${fix}`;
  }
  if (opts.verdict === "uses") {
    return `${start} the project's Compose files use one of ${opts.names.join(", ")} themselves, or name a ${COMPOSE_ENV_REFERENCE_PREFIX}* variable (${opts.composeFile}, a file it extends, or the .env beside it). ${fix}`;
  }
  return `${start} Hack could not confirm that the project's Compose files do not use ${opts.names.join(", ")} themselves (the Compose file includes other projects, COMPOSE_FILE or COMPOSE_ENV_FILES points Compose at other files, or Compose could not list the model's variables). ${fix}`;
}
