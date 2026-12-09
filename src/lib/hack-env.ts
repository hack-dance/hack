import { dirname, resolve } from "node:path";
import {
  PROJECT_ENV_CONTRACT_FILENAME,
  PROJECT_ENV_FILENAME,
} from "../constants.ts";
import { readControlPlaneConfig } from "../control-plane/sdk/config.ts";
import { parseDotEnv, serializeGeneratedDotEnv } from "./env.ts";
import { withEnvLayerLock } from "./env-layer-lock.ts";
import { envParseDiagnostic } from "./env-parse-diagnostic.ts";
import { readOptionalTextFile } from "./fs.ts";
import { ensureHackGitInfoExclude } from "./git-info-exclude.ts";
import { getString, isRecord } from "./guards.ts";
import {
  readPrivateEnvFile,
  writePrivateEnvFileIfChanged,
} from "./private-env-file.ts";
import { readProjectDefaultEnvConfig } from "./project.ts";
import type { SecretStoreDescriptor } from "./secret-store.ts";
import {
  resolveSecretStore,
  resolveSecretStoreDescriptor,
  SecretStoreKeyUnavailableError,
} from "./secret-store.ts";

/**
 * Text of a legacy `.hack/.env` or `.hack/.env.<overlay>` file, or null when
 * it is absent. Read without following a symlink (HACK-2165): resolution and
 * inspection (`hack env list`) refuse a redirected file before reading it, as
 * mutations already did, so a link to a dotenv file outside the project is
 * never parsed or printed.
 */
async function readLegacyDotenvText(path: string): Promise<string | null> {
  return await readPrivateEnvFile({ envFile: path });
}

export const HACK_ENV_VERSION = 1 as const;
const HACK_ENV_KEY_PATTERN = /^[A-Z_][A-Z0-9_]*$/;

export type HackEnvSource = "plain_env" | "keychain";

export type HackEnvMutationSourceValidationResult =
  | {
      readonly ok: true;
    }
  | {
      readonly ok: false;
      readonly kind: "contract_parse_error";
      readonly contractPath: string;
      readonly parseError: string;
      readonly message: string;
    }
  | {
      readonly ok: false;
      readonly kind: "source_mismatch";
      readonly contractPath: string;
      readonly expectedSource: HackEnvSource;
      readonly attemptedSource: HackEnvSource;
      readonly message: string;
    };

export type HackEnvVar = {
  readonly key: string;
  readonly required: boolean;
  readonly source: HackEnvSource;
  readonly services: readonly string[] | null;
  readonly description?: string;
};

export type HackEnvContract = {
  readonly $schema?: string;
  readonly version: typeof HACK_ENV_VERSION;
  readonly vars: readonly HackEnvVar[];
};

export type HackEnvReadResult = {
  readonly path: string;
  readonly exists: boolean;
  readonly contract: HackEnvContract;
  readonly parseError?: string;
};

type HackEnvContractParseResult =
  | {
      readonly ok: true;
      readonly contract: HackEnvContract;
    }
  | {
      readonly ok: false;
      readonly error: string;
    };

type HackEnvVarParseResult =
  | {
      readonly ok: true;
      readonly value: HackEnvVar;
    }
  | {
      readonly ok: false;
      readonly error: string;
    };

export type HackEnvValueState = {
  readonly key: string;
  readonly required: boolean;
  readonly source: HackEnvSource;
  readonly services: readonly string[] | null;
  readonly value: string | null;
  readonly resolvedFrom:
    | "dotenv"
    | "process"
    | "keychain"
    | "portable_backend"
    | null;
};

export type HackEnvResolveResult = {
  readonly contractPath: string;
  readonly contractExists: boolean;
  readonly contractParseError?: string;
  readonly envPath: string;
  readonly envExists: boolean;
  readonly envSelection: HackEnvSelection;
  readonly contract: HackEnvContract;
  readonly storage: HackEnvStorageSummary;
  readonly values: readonly HackEnvValueState[];
  readonly missingRequired: readonly HackEnvValueState[];
  readonly warnings: readonly HackEnvWarning[];
  readonly envForCompose: Readonly<Record<string, string>>;
};

export function selectHackEnvValues(opts: {
  readonly resolved: HackEnvResolveResult;
  readonly serviceName?: string | null;
}): Record<string, string> {
  const serviceName = opts.serviceName?.trim() ?? "";
  const out: Record<string, string> = {};

  for (const valueState of opts.resolved.values) {
    if (valueState.value === null) {
      continue;
    }

    const matchesService =
      serviceName.length === 0
        ? valueState.services === null
        : valueState.services === null ||
          valueState.services.includes(serviceName);
    if (!matchesService) {
      continue;
    }

    out[valueState.key] = valueState.value;
  }

  return out;
}

export type HackEnvSelection = {
  readonly requestedEnv: string | null;
  readonly defaultEnv: string | null;
  readonly effectiveEnv: string | null;
  readonly overlayPath: string | null;
  readonly overlayExists: boolean;
};

export type HackEnvWarning = {
  readonly kind: "overlay_plaintext_ignored_for_secret_contract";
  readonly key: string;
  readonly overlayPath: string;
  readonly services: readonly string[] | null;
  readonly message: string;
};

export type HackEnvPortableStateSummary = {
  readonly status: "not_configured" | "backend_bundle";
  readonly trustModel: "local_only" | "encrypted_backend_bundle";
  readonly message: string;
};

export type HackEnvStorageSummary = {
  readonly contract: {
    readonly path: string;
    readonly trustModel: "committed_no_values";
  };
  readonly localPlaintext: {
    readonly path: string;
    readonly exists: boolean;
    readonly trustModel: "unenforced_plaintext_file";
    readonly mirroredToBackend: boolean;
    readonly fallback: {
      readonly enabled: true;
      readonly source: "process_env";
      readonly trustModel: "ambient_process_env";
    };
  };
  readonly localSecrets: SecretStoreDescriptor & {
    readonly trustModel: "local_secret_backend" | "local_secret_backend_shim";
  };
  readonly portableState: HackEnvPortableStateSummary;
};

const CONTRACT_UNREADABLE = "the file can't be read";

export async function readHackEnvContract(opts: {
  readonly projectDir: string;
}): Promise<HackEnvReadResult> {
  const path = resolve(opts.projectDir, PROJECT_ENV_CONTRACT_FILENAME);
  const read = await readOptionalTextFile(path);
  if (read.kind === "absent") {
    return { path, exists: false, contract: defaultHackEnvContract() };
  }
  // A contract that can't be opened isn't a project without one: callers that took it
  // for absent created layers that bypass .hack/.env, or ignored its scopes.
  if (read.kind === "unreadable") {
    return {
      path,
      exists: true,
      contract: defaultHackEnvContract(),
      parseError: CONTRACT_UNREADABLE,
    };
  }
  const { text } = read;

  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    const message = envParseDiagnostic({ format: "JSON", text });
    return {
      path,
      exists: true,
      contract: defaultHackEnvContract(),
      parseError: message,
    };
  }

  const contract = parseHackEnvContract(parsed);
  if (!contract.ok) {
    return {
      path,
      exists: true,
      contract: defaultHackEnvContract(),
      parseError: contract.error,
    };
  }

  return { path, exists: true, contract: contract.contract };
}

/**
 * Read one declared legacy value using the existing backend and precedence.
 * Only this key (overlay, then base fallback) is requested from the backend.
 * A backend's sealed bundle may internally require whole-bundle decryption.
 */
export async function resolveHackEnvValue(opts: {
  readonly projectDir: string;
  readonly projectName: string;
  readonly envName?: string | null;
  readonly scope?: string;
  readonly key: string;
}): Promise<string | null> {
  const read = await readHackEnvContract({ projectDir: opts.projectDir });
  if (read.parseError) {
    throw new Error("Invalid env contract");
  }
  const scope = opts.scope ?? "global";
  const contractVar = read.contract.vars.find(
    (entry) =>
      entry.key === opts.key &&
      (entry.services === null ||
        (scope !== "global" && entry.services.includes(scope)))
  );
  if (!contractVar) {
    return null;
  }
  const runtimeConfig = await readHackEnvRuntimeConfig(opts);
  const selection = await resolveHackEnvSelection(opts);
  const needsStore =
    contractVar.source === "keychain" || runtimeConfig.storePlaintextInBackend;
  const secretStore = needsStore
    ? await resolveSecretStore({ ...opts, allowKeyProvisioning: false })
    : { get: async () => null };
  const baseText = await readLegacyDotenvText(
    resolve(opts.projectDir, PROJECT_ENV_FILENAME)
  );
  const overlayText =
    selection.overlayPath === null
      ? null
      : await readLegacyDotenvText(selection.overlayPath);
  const state = await resolveHackEnvValueState({
    contractVar,
    preserveEmpty: true,
    storePlaintextInBackend: runtimeConfig.storePlaintextInBackend,
    effectiveEnvName: selection.effectiveEnv,
    baseDotenv: baseText === null ? {} : parseDotEnv(baseText),
    overlayDotenv: overlayText === null ? {} : parseDotEnv(overlayText),
    secretStore,
  });
  return state.value;
}

export type ProcessOnlyContractValue = {
  readonly key: string;
  readonly services: readonly string[] | null;
  /** Overlays that supply the key themselves, so they don't take the process value. */
  readonly overlaysWithOwnValue: readonly string[];
  /**
   * The process sets the key, and a mirrored backend that could also hold it has no
   * key available, so whether the base takes it from the process is unknown. A
   * caller that must not write a shell value has to treat this as if it did.
   */
  readonly undetermined: boolean;
};

/**
 * Contract values the base env may take from this process's environment. It never
 * generates or copies key material. A key the process doesn't set, or that the base
 * file sets, can't come from the process, so only a key the process sets alone
 * reads the backend, and only when plaintext values are mirrored there. Only a
 * missing backend key counts as undetermined: any other failure, such as a corrupt
 * store or an incomplete config, propagates, so nothing is written either way.
 */
export async function findProcessOnlyContractValues(opts: {
  readonly projectDir: string;
  readonly projectName: string;
  readonly overlayNames: readonly string[];
}): Promise<readonly ProcessOnlyContractValue[]> {
  const { contract } = await readHackEnvContract({
    projectDir: opts.projectDir,
  });
  const baseText = await readLegacyDotenvText(
    resolve(opts.projectDir, PROJECT_ENV_FILENAME)
  );
  const baseDotenv = baseText === null ? {} : parseDotEnv(baseText);
  const candidates = contract.vars.filter(
    (contractVar) =>
      contractVar.source !== "keychain" &&
      isPresentEnvValue(process.env[contractVar.key]) &&
      !isPresentEnvValue(baseDotenv[contractVar.key])
  );
  if (candidates.length === 0) {
    return [];
  }
  const { storePlaintextInBackend } = await readHackEnvRuntimeConfig({
    projectDir: opts.projectDir,
  });
  const overlays: {
    readonly name: string;
    readonly dotenv: Readonly<Record<string, string>>;
  }[] = [];
  for (const name of opts.overlayNames) {
    const text = await readLegacyDotenvText(
      resolveEnvFilePath({ projectDir: opts.projectDir, envName: name })
    );
    overlays.push({ name, dotenv: text === null ? {} : parseDotEnv(text) });
  }

  let secretStore: {
    readonly get: (input: { readonly key: string }) => Promise<string | null>;
  } = { get: async () => null };
  if (storePlaintextInBackend) {
    try {
      secretStore = await resolveSecretStore({
        projectName: opts.projectName,
        projectDir: opts.projectDir,
        allowKeyProvisioning: false,
      });
    } catch (error: unknown) {
      if (!(error instanceof SecretStoreKeyUnavailableError)) {
        throw error;
      }
      return candidates.map((contractVar) => ({
        key: contractVar.key,
        services: contractVar.services,
        // A backend value can't be seen here, but an overlay's file still can.
        overlaysWithOwnValue: overlays
          .filter((overlay) =>
            isPresentEnvValue(overlay.dotenv[contractVar.key])
          )
          .map((overlay) => overlay.name),
        undetermined: true,
      }));
    }
  }
  const resolvedFrom = async (input: {
    readonly contractVar: HackEnvVar;
    readonly envName: string | null;
    readonly overlayDotenv: Readonly<Record<string, string>>;
  }) =>
    (
      await resolveHackEnvValueState({
        contractVar: input.contractVar,
        storePlaintextInBackend,
        effectiveEnvName: input.envName,
        baseDotenv,
        overlayDotenv: input.overlayDotenv,
        secretStore,
      })
    ).resolvedFrom;

  const found: ProcessOnlyContractValue[] = [];
  for (const contractVar of candidates) {
    const fromBase = await resolvedFrom({
      contractVar,
      envName: null,
      overlayDotenv: {},
    });
    if (fromBase !== "process") {
      continue;
    }
    const overlaysWithOwnValue: string[] = [];
    for (const overlay of overlays) {
      const fromOverlay = await resolvedFrom({
        contractVar,
        envName: overlay.name,
        overlayDotenv: overlay.dotenv,
      });
      if (fromOverlay !== "process") {
        overlaysWithOwnValue.push(overlay.name);
      }
    }
    found.push({
      key: contractVar.key,
      services: contractVar.services,
      overlaysWithOwnValue,
      undetermined: false,
    });
  }
  return found;
}

export async function resolveHackEnv(opts: {
  readonly projectDir: string;
  readonly projectName: string;
  readonly envName?: string | null;
  /** Read-only migration planning must never provision or copy backend key material. */
  readonly allowKeyProvisioning?: boolean;
}): Promise<HackEnvResolveResult> {
  const read = await readHackEnvContract({ projectDir: opts.projectDir });
  const contract = read.contract;
  const runtimeConfig = await readHackEnvRuntimeConfig({
    projectDir: opts.projectDir,
  });
  const envSelection = await resolveHackEnvSelection({
    projectDir: opts.projectDir,
    envName: opts.envName,
  });

  const envPath = resolve(opts.projectDir, PROJECT_ENV_FILENAME);
  const envText = await readLegacyDotenvText(envPath);
  const envExists = envText !== null;
  const baseDotenv = envText ? parseDotEnv(envText) : {};
  const overlayText =
    envSelection.overlayPath === null
      ? null
      : await readLegacyDotenvText(envSelection.overlayPath);
  const overlayDotenv = overlayText ? parseDotEnv(overlayText) : {};
  const warnings = collectOverlayPlaintextWarnings({
    contract,
    overlayPath: envSelection.overlayPath,
    overlayDotenv,
  });
  const needsSecretStore =
    runtimeConfig.storePlaintextInBackend ||
    contract.vars.some((contractVar) => contractVar.source === "keychain");
  const secretStoreDescriptor = needsSecretStore
    ? (
        await resolveSecretStore({
          projectName: opts.projectName,
          projectDir: opts.projectDir,
          allowKeyProvisioning: opts.allowKeyProvisioning,
        })
      ).descriptor
    : await resolveSecretStoreDescriptor({
        projectName: opts.projectName,
        projectDir: opts.projectDir,
      });
  const secretStore = needsSecretStore
    ? await resolveSecretStore({
        projectName: opts.projectName,
        projectDir: opts.projectDir,
        allowKeyProvisioning: opts.allowKeyProvisioning,
      })
    : createUnusedSecretStore({
        descriptor: secretStoreDescriptor,
      });

  const envForCompose: Record<string, string> = {};
  const values: HackEnvValueState[] = [];
  for (const contractVar of contract.vars) {
    const valueState = await resolveHackEnvValueState({
      contractVar,
      storePlaintextInBackend: runtimeConfig.storePlaintextInBackend,
      effectiveEnvName: envSelection.effectiveEnv,
      baseDotenv,
      overlayDotenv,
      secretStore,
    });
    values.push(valueState);
    if (valueState.value !== null) {
      envForCompose[valueState.key] = valueState.value;
    }
  }

  const missingRequired = values.filter((v) => v.required && v.value === null);
  return {
    contractPath: read.path,
    contractExists: read.exists,
    ...(read.parseError ? { contractParseError: read.parseError } : {}),
    envPath,
    envExists,
    envSelection,
    contract,
    storage: {
      contract: {
        path: read.path,
        trustModel: "committed_no_values",
      },
      localPlaintext: {
        path: envPath,
        exists: envExists,
        trustModel: "unenforced_plaintext_file",
        mirroredToBackend: runtimeConfig.storePlaintextInBackend,
        fallback: {
          enabled: true,
          source: "process_env",
          trustModel: "ambient_process_env",
        },
      },
      localSecrets: {
        ...secretStoreDescriptor,
        trustModel:
          secretStoreDescriptor.mode === "shim"
            ? "local_secret_backend_shim"
            : "local_secret_backend",
      },
      portableState: {
        ...describePortableState({
          storePlaintextInBackend: runtimeConfig.storePlaintextInBackend,
          localSecrets: {
            ...secretStoreDescriptor,
            trustModel:
              secretStoreDescriptor.mode === "shim"
                ? "local_secret_backend_shim"
                : "local_secret_backend",
          },
        }),
      },
    },
    values,
    missingRequired,
    warnings,
    envForCompose,
  };
}

function createUnusedSecretStore(opts: {
  readonly descriptor: SecretStoreDescriptor;
}): {
  readonly descriptor: SecretStoreDescriptor;
  readonly get: (input: { readonly key: string }) => Promise<string | null>;
} {
  return {
    descriptor: opts.descriptor,
    get: async (_input) => null,
  };
}

export async function inspectHackEnvOverlayWarnings(opts: {
  readonly projectDir: string;
  readonly envName?: string | null;
}): Promise<readonly HackEnvWarning[]> {
  const read = await readHackEnvContract({ projectDir: opts.projectDir });
  const overlayPath =
    opts.envName === null
      ? null
      : resolveEnvFilePath({
          projectDir: opts.projectDir,
          envName: opts.envName,
        });
  const overlayText =
    overlayPath === null ? null : await readLegacyDotenvText(overlayPath);
  const overlayDotenv = overlayText ? parseDotEnv(overlayText) : {};
  return collectOverlayPlaintextWarnings({
    contract: read.contract,
    overlayPath,
    overlayDotenv,
  });
}

export async function readHackEnvRuntimeConfig(opts: {
  readonly projectDir: string;
}): Promise<{
  readonly storePlaintextInBackend: boolean;
}> {
  const controlPlane = await readControlPlaneConfig({
    projectDir: opts.projectDir,
  });
  return {
    storePlaintextInBackend:
      controlPlane.config.secrets.storePlaintextInBackend,
  };
}

export async function validateHackEnvMutationSource(input: {
  readonly projectDir: string;
  readonly key: string;
  readonly attemptedSource: HackEnvSource;
}): Promise<HackEnvMutationSourceValidationResult> {
  const contract = await readHackEnvContract({ projectDir: input.projectDir });
  if (contract.exists && contract.parseError) {
    return {
      ok: false,
      kind: "contract_parse_error",
      contractPath: contract.path,
      parseError: contract.parseError,
      message: buildHackEnvMalformedContractMessage({
        key: input.key,
        contractPath: contract.path,
        parseError: contract.parseError,
      }),
    };
  }
  const contractVar =
    contract.contract.vars.find((entry) => entry.key === input.key) ?? null;
  if (!contractVar || contractVar.source === input.attemptedSource) {
    return { ok: true };
  }

  return {
    ok: false,
    kind: "source_mismatch",
    contractPath: contract.path,
    expectedSource: contractVar.source,
    attemptedSource: input.attemptedSource,
    message: buildHackEnvMutationSourceMismatchMessage({
      key: input.key,
      contractPath: contract.path,
      expectedSource: contractVar.source,
      attemptedSource: input.attemptedSource,
    }),
  };
}

export function resolveEnvFilePath(opts: {
  readonly projectDir: string;
  readonly envName?: string | null;
}): string {
  const envName = opts.envName?.trim() ?? "";
  const fileName =
    envName.length > 0
      ? `${PROJECT_ENV_FILENAME}.${envName}`
      : PROJECT_ENV_FILENAME;
  return resolve(opts.projectDir, fileName);
}

export function resolveEnvSecretKey(opts: {
  readonly key: string;
  readonly envName?: string | null;
}): string {
  const envName = opts.envName?.trim() ?? "";
  return envName.length > 0 ? `env.${envName}.${opts.key}` : opts.key;
}

/**
 * Sets one key in a project dotenv file (`.hack/.env` or `.hack/.env.<name>`)
 * with a private atomic write. Before writing, best-effort, it keeps the project dir's
 * machine-local files out of `git status` through the repository's
 * `info/exclude` (see `ensureHackGitInfoExclude`); it never writes the
 * working tree for that.
 *
 * Concurrency: the read, merge and write run under the file's env layer lock
 * (`withEnvLayerLock`), so concurrent sets and removals of different keys all
 * survive; a writer that waits longer than the bounded wait refuses closed
 * without writing.
 */
export async function upsertDotEnvValue(opts: {
  readonly envFile: string;
  readonly key: string;
  readonly value: string;
  /** Bounded wait for the layer lock; tests only. */
  readonly layerLockTimeoutMs?: number;
}): Promise<{ readonly changed: boolean }> {
  // Refuse a symlinked file or `.hack` before the lock creates anything.
  await readPrivateEnvFile({ envFile: opts.envFile });
  return await withEnvLayerLock({
    layerPath: opts.envFile,
    timeoutMs: opts.layerLockTimeoutMs,
    run: async () => {
      const existingText =
        (await readPrivateEnvFile({ envFile: opts.envFile })) ?? "";
      const env = parseDotEnv(existingText);
      const nextEnv: Record<string, string> = {
        ...env,
        [opts.key]: opts.value,
      };
      const nextText = serializeDotEnvStable(nextEnv);
      // After the read, so a refused (for example symlinked) file never spawns git.
      await ensureHackGitInfoExclude({ projectDir: dirname(opts.envFile) });
      return await writePrivateEnvFileIfChanged({
        envFile: opts.envFile,
        text: nextText,
      });
    },
  });
}

/** Removes one key from a project dotenv file; locked like {@link upsertDotEnvValue}. */
export async function removeDotEnvKey(opts: {
  readonly envFile: string;
  readonly key: string;
  /** Bounded wait for the layer lock; tests only. */
  readonly layerLockTimeoutMs?: number;
}): Promise<{ readonly changed: boolean }> {
  const preflight = await readPrivateEnvFile({ envFile: opts.envFile });
  if (preflight === null || !(opts.key in parseDotEnv(preflight))) {
    // Nothing to remove: take no lock and create nothing.
    return { changed: false };
  }
  return await withEnvLayerLock({
    layerPath: opts.envFile,
    timeoutMs: opts.layerLockTimeoutMs,
    run: async () => {
      const existingText =
        (await readPrivateEnvFile({ envFile: opts.envFile })) ?? "";
      const env = parseDotEnv(existingText);
      if (!(opts.key in env)) {
        return { changed: false };
      }
      const nextEnv: Record<string, string> = {};
      for (const [key, value] of Object.entries(env)) {
        if (key === opts.key) {
          continue;
        }
        nextEnv[key] = value;
      }
      const nextText = serializeDotEnvStable(nextEnv);
      return await writePrivateEnvFileIfChanged({
        envFile: opts.envFile,
        text: nextText,
      });
    },
  });
}

export function resolveKeychainServiceName(opts: {
  readonly projectName: string;
}): string {
  return `hack-${opts.projectName}`;
}

function defaultHackEnvContract(): HackEnvContract {
  return { version: HACK_ENV_VERSION, vars: [] };
}

function parseHackEnvContract(value: unknown): HackEnvContractParseResult {
  if (!isRecord(value)) {
    return { ok: false, error: "Contract root must be an object." };
  }
  if ("$schema" in value && typeof value.$schema !== "string") {
    return { ok: false, error: 'Field "$schema" must be a string.' };
  }
  const versionRaw = value.version;
  const version = typeof versionRaw === "number" ? versionRaw : null;
  if (version !== HACK_ENV_VERSION) {
    return {
      ok: false,
      error: `Field "version" must be ${HACK_ENV_VERSION}.`,
    };
  }

  const varsRaw = value.vars;
  if (!Array.isArray(varsRaw)) {
    return { ok: false, error: 'Field "vars" must be an array.' };
  }

  const vars: HackEnvVar[] = [];
  for (const [index, entry] of varsRaw.entries()) {
    const parsed = parseHackEnvVar({ value: entry });
    if (!parsed.ok) {
      return {
        ok: false,
        error: `Field "vars[${index}]" is invalid: ${parsed.error}`,
      };
    }
    vars.push(parsed.value);
  }

  return {
    ok: true,
    contract: {
      $schema: getString(value, "$schema") ?? undefined,
      version: HACK_ENV_VERSION,
      vars,
    },
  };
}

function parseHackEnvVar(input: {
  readonly value: unknown;
}): HackEnvVarParseResult {
  if (!isRecord(input.value)) {
    return { ok: false, error: "Expected an object." };
  }
  const key = getString(input.value, "key");
  if (!(key && HACK_ENV_KEY_PATTERN.test(key))) {
    return {
      ok: false,
      error:
        'Field "key" must be an uppercase snake-case env var name (for example "DATABASE_URL").',
    };
  }

  if ("required" in input.value && typeof input.value.required !== "boolean") {
    return {
      ok: false,
      error: 'Field "required" must be a boolean when provided.',
    };
  }
  const required = input.value.required === true;

  const sourceRaw = getString(input.value, "source");
  if (
    "source" in input.value &&
    sourceRaw !== "plain_env" &&
    sourceRaw !== "keychain"
  ) {
    return {
      ok: false,
      error: 'Field "source" must be "plain_env" or "keychain" when provided.',
    };
  }
  const source: HackEnvSource =
    sourceRaw === "keychain" ? "keychain" : "plain_env";

  const servicesRaw = input.value.services;
  if (
    servicesRaw !== undefined &&
    servicesRaw !== null &&
    !Array.isArray(servicesRaw)
  ) {
    return {
      ok: false,
      error:
        'Field "services" must be null or an array of non-empty strings when provided.',
    };
  }
  let services: readonly string[] | null = null;
  if (Array.isArray(servicesRaw)) {
    const parsedServices: string[] = [];
    for (const [index, service] of servicesRaw.entries()) {
      if (
        typeof service !== "string" ||
        service.length === 0 ||
        service.trim() !== service
      ) {
        return {
          ok: false,
          error: `Field "services[${index}]" must be a non-empty string without surrounding whitespace.`,
        };
      }
      parsedServices.push(service);
    }
    services = parsedServices;
  }

  if (
    "description" in input.value &&
    typeof input.value.description !== "string"
  ) {
    return {
      ok: false,
      error: 'Field "description" must be a string when provided.',
    };
  }
  const description = getString(input.value, "description");

  return {
    ok: true,
    value: {
      key,
      required,
      source,
      services,
      ...(description !== undefined ? { description } : {}),
    },
  };
}

function serializeDotEnvStable(env: Record<string, string>): string {
  const sortedEnv: Record<string, string> = {};
  for (const key of Object.keys(env).sort((a, b) => a.localeCompare(b))) {
    const value = env[key];
    if (typeof value === "string") {
      sortedEnv[key] = value;
    }
  }
  return serializeGeneratedDotEnv(sortedEnv);
}

function buildHackEnvMutationSourceMismatchMessage(input: {
  readonly key: string;
  readonly contractPath: string;
  readonly expectedSource: HackEnvSource;
  readonly attemptedSource: HackEnvSource;
}): string {
  if (input.expectedSource === "keychain") {
    return `Env key "${input.key}" is declared as source "keychain" in ${input.contractPath}. Use "hack env set --secret ${input.key}=…" or update the contract source before writing. Hack will not write this key to plaintext compatibility storage.`;
  }

  return `Env key "${input.key}" is declared as source "plain_env" in ${input.contractPath}. Use "hack env set ${input.key}=…" or update the contract source before writing. Hack will not write this key through the secret backend until the contract source changes.`;
}

function describeContractProblem(parseError: string): string {
  return parseError === CONTRACT_UNREADABLE
    ? "can't be read"
    : `is malformed (${parseError})`;
}

function buildHackEnvMalformedContractMessage(input: {
  readonly key: string;
  readonly contractPath: string;
  readonly parseError: string;
}): string {
  return `Env contract ${input.contractPath} ${describeContractProblem(input.parseError)}. Fix or remove the contract file before writing "${input.key}". Hack will not fall back to the default contract while mutation-source validation cannot trust the declared storage rules.`;
}

function describePortableState(input: {
  readonly storePlaintextInBackend: boolean;
  readonly localSecrets: HackEnvStorageSummary["localSecrets"];
}): HackEnvPortableStateSummary {
  if (!input.storePlaintextInBackend) {
    return {
      status: "not_configured",
      trustModel: "local_only",
      message:
        "Project env values are not portable across machines by default. Portable encrypted bundles are not configured yet.",
    };
  }

  if (input.localSecrets.backend === "encrypted_file") {
    return {
      status: "backend_bundle",
      trustModel: "encrypted_backend_bundle",
      message:
        "Plaintext and secret env values are bundled in the encrypted backend. Share the encrypted file and key to move the full env set across machines.",
    };
  }

  if (input.localSecrets.backend === "cloud") {
    return {
      status: "backend_bundle",
      trustModel: "encrypted_backend_bundle",
      message:
        "Plaintext and secret env values are bundled in the backend, but cloud mode still uses a local encrypted-file shim today.",
    };
  }

  return {
    status: "backend_bundle",
    trustModel: "local_only",
    message:
      "Plaintext and secret env values are bundled in the keychain backend, but that backend remains machine-local.",
  };
}

function collectOverlayPlaintextWarnings(input: {
  readonly contract: HackEnvContract;
  readonly overlayPath: string | null;
  readonly overlayDotenv: Readonly<Record<string, string>>;
}): HackEnvWarning[] {
  if (input.overlayPath === null) {
    return [];
  }

  const varsByKey = new Map(
    input.contract.vars.map((contractVar) => [contractVar.key, contractVar])
  );
  const warnings: HackEnvWarning[] = [];

  for (const key of Object.keys(input.overlayDotenv).sort()) {
    const contractVar = varsByKey.get(key);
    if (contractVar?.source !== "keychain") {
      continue;
    }
    const overlayName = resolveOverlayNameFromPath({
      overlayPath: input.overlayPath,
    });
    warnings.push({
      kind: "overlay_plaintext_ignored_for_secret_contract",
      key,
      overlayPath: input.overlayPath,
      services: contractVar.services,
      message: `Selected overlay ${input.overlayPath} contains plaintext ${key}, but ${key} is declared as source "keychain" in .hack/hack.env.json. That plaintext overlay value is ignored. Use "hack env set --env ${overlayName} --secret ${key}=…" instead.`,
    });
  }

  return warnings;
}

function resolveOverlayNameFromPath(input: {
  readonly overlayPath: string;
}): string {
  const suffix = input.overlayPath.split(`${PROJECT_ENV_FILENAME}.`)[1] ?? "";
  return suffix.trim() || "<env>";
}

async function resolveHackEnvSelection(opts: {
  readonly projectDir: string;
  readonly envName?: string | null;
}): Promise<HackEnvSelection> {
  const requestedEnv = opts.envName === undefined ? undefined : opts.envName;
  const defaultEnv = await readProjectDefaultEnvConfig({
    projectDir: opts.projectDir,
  });
  const effectiveEnv = requestedEnv === undefined ? defaultEnv : requestedEnv;
  const overlayPath =
    effectiveEnv === null
      ? null
      : resolveEnvFilePath({
          projectDir: opts.projectDir,
          envName: effectiveEnv,
        });
  const overlayExists =
    overlayPath === null
      ? false
      : (await readLegacyDotenvText(overlayPath)) !== null;

  return {
    requestedEnv: requestedEnv ?? null,
    defaultEnv,
    effectiveEnv,
    overlayPath,
    overlayExists,
  };
}

/** Legacy injection treats empty plaintext as unset; explicit get preserves it. */
function isPresentEnvValue(
  value: unknown,
  preserveEmpty = false
): value is string {
  return typeof value === "string" && (preserveEmpty || value.length > 0);
}

async function resolveSecretValue(opts: {
  readonly secretStore: {
    readonly get: (input: { readonly key: string }) => Promise<string | null>;
  };
  readonly key: string;
  readonly envName?: string | null;
  readonly preserveEmpty?: boolean;
}): Promise<string | null> {
  if (opts.envName) {
    const overlayValue = await opts.secretStore.get({
      key: resolveEnvSecretKey({
        key: opts.key,
        envName: opts.envName,
      }),
    });
    if (isPresentEnvValue(overlayValue, opts.preserveEmpty)) {
      return overlayValue;
    }
  }

  return await opts.secretStore.get({ key: opts.key });
}

async function resolveHackEnvValueState(opts: {
  readonly contractVar: HackEnvVar;
  readonly preserveEmpty?: boolean;
  readonly storePlaintextInBackend: boolean;
  readonly effectiveEnvName: string | null;
  readonly baseDotenv: Readonly<Record<string, string>>;
  readonly overlayDotenv: Readonly<Record<string, string>>;
  readonly secretStore: {
    readonly get: (input: { readonly key: string }) => Promise<string | null>;
  };
}): Promise<HackEnvValueState> {
  if (opts.contractVar.source === "keychain") {
    return await resolveSecretBackedValueState({
      contractVar: opts.contractVar,
      preserveEmpty: opts.preserveEmpty,
      secretStore: opts.secretStore,
      envName: opts.effectiveEnvName,
    });
  }

  return await resolvePlaintextValueState({
    contractVar: opts.contractVar,
    preserveEmpty: opts.preserveEmpty,
    storePlaintextInBackend: opts.storePlaintextInBackend,
    envName: opts.effectiveEnvName,
    baseDotenv: opts.baseDotenv,
    overlayDotenv: opts.overlayDotenv,
    secretStore: opts.secretStore,
  });
}

async function resolveSecretBackedValueState(opts: {
  readonly contractVar: HackEnvVar;
  readonly preserveEmpty?: boolean;
  readonly secretStore: {
    readonly get: (input: { readonly key: string }) => Promise<string | null>;
  };
  readonly envName: string | null;
}): Promise<HackEnvValueState> {
  const value = await resolveSecretValue({
    secretStore: opts.secretStore,
    key: opts.contractVar.key,
    envName: opts.envName,
    preserveEmpty: opts.preserveEmpty,
  });
  return {
    key: opts.contractVar.key,
    required: opts.contractVar.required,
    source: opts.contractVar.source,
    services: opts.contractVar.services,
    value,
    resolvedFrom: value === null ? null : "keychain",
  };
}

async function resolvePlaintextValueState(opts: {
  readonly contractVar: HackEnvVar;
  readonly preserveEmpty?: boolean;
  readonly storePlaintextInBackend: boolean;
  readonly envName: string | null;
  readonly baseDotenv: Readonly<Record<string, string>>;
  readonly overlayDotenv: Readonly<Record<string, string>>;
  readonly secretStore: {
    readonly get: (input: { readonly key: string }) => Promise<string | null>;
  };
}): Promise<HackEnvValueState> {
  if (opts.storePlaintextInBackend && opts.envName) {
    const fromOverlayPortableBackend = await opts.secretStore.get({
      key: resolveEnvSecretKey({
        key: opts.contractVar.key,
        envName: opts.envName,
      }),
    });
    if (isPresentEnvValue(fromOverlayPortableBackend, opts.preserveEmpty)) {
      return {
        key: opts.contractVar.key,
        required: opts.contractVar.required,
        source: opts.contractVar.source,
        services: opts.contractVar.services,
        value: fromOverlayPortableBackend,
        resolvedFrom: "portable_backend",
      };
    }
  }

  const fromOverlayDotenv = opts.overlayDotenv[opts.contractVar.key] ?? null;
  if (isPresentEnvValue(fromOverlayDotenv, opts.preserveEmpty)) {
    return {
      key: opts.contractVar.key,
      required: opts.contractVar.required,
      source: opts.contractVar.source,
      services: opts.contractVar.services,
      value: fromOverlayDotenv,
      resolvedFrom: "dotenv",
    };
  }

  if (opts.storePlaintextInBackend) {
    const fromBasePortableBackend = await opts.secretStore.get({
      key: opts.contractVar.key,
    });
    if (isPresentEnvValue(fromBasePortableBackend, opts.preserveEmpty)) {
      return {
        key: opts.contractVar.key,
        required: opts.contractVar.required,
        source: opts.contractVar.source,
        services: opts.contractVar.services,
        value: fromBasePortableBackend,
        resolvedFrom: "portable_backend",
      };
    }
  }

  const fromBaseDotenv = opts.baseDotenv[opts.contractVar.key] ?? null;
  if (isPresentEnvValue(fromBaseDotenv, opts.preserveEmpty)) {
    return {
      key: opts.contractVar.key,
      required: opts.contractVar.required,
      source: opts.contractVar.source,
      services: opts.contractVar.services,
      value: fromBaseDotenv,
      resolvedFrom: "dotenv",
    };
  }

  const fromProcess = process.env[opts.contractVar.key];
  if (isPresentEnvValue(fromProcess, opts.preserveEmpty)) {
    return {
      key: opts.contractVar.key,
      required: opts.contractVar.required,
      source: opts.contractVar.source,
      services: opts.contractVar.services,
      value: fromProcess,
      resolvedFrom: "process",
    };
  }

  return {
    key: opts.contractVar.key,
    required: opts.contractVar.required,
    source: opts.contractVar.source,
    services: opts.contractVar.services,
    value: null,
    resolvedFrom: null,
  };
}
