import {
  createCipheriv,
  createDecipheriv,
  createHash,
  randomBytes,
} from "node:crypto";
import { constants } from "node:fs";
import {
  access,
  lstat,
  readdir,
  realpath,
  rm,
  stat,
  unlink,
} from "node:fs/promises";
import {
  basename,
  dirname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from "node:path";
import { YAML } from "bun";
import {
  HACK_PROJECT_DIR_LEGACY,
  HACK_PROJECT_DIR_PRIMARY,
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
  PROJECT_ENV_CONFIG_DEFAULT_FILENAME,
  PROJECT_ENV_CONFIG_FILENAME_PREFIX,
  PROJECT_ENV_CONFIG_FILENAME_SUFFIX,
  PROJECT_ENV_CONTRACT_FILENAME,
  PROJECT_ENV_FILENAME,
  PROJECT_ENV_KEY_FILENAME,
  PROJECT_ENV_LOCAL_SEGMENT,
  PROJECT_ENV_STATE_FILENAME,
} from "../constants.ts";
import {
  HACK_DIR_GITIGNORE_BEGIN_MARKER,
  HACK_DIR_GITIGNORE_END_MARKER,
  HACK_DIR_GITIGNORE_ENTRIES,
} from "../templates.ts";
import { childEnvironment } from "./child-environment.ts";
import { ClosedCliError, HackCliError } from "./cli-result.ts";
import { resolveGlobalConfigPath } from "./config-paths.ts";
import { parseDotEnv, serializeDotEnv } from "./env.ts";
import { withEnvLayerLock } from "./env-layer-lock.ts";
import { readMigrationFile } from "./env-migration-files.ts";
import {
  assertEnvMigrationReadable,
  EnvMigrationPendingError,
} from "./env-migration-state.ts";
import { envParseDiagnostic } from "./env-parse-diagnostic.ts";
import {
  AtomicWriteConflictError,
  closedFileWriteError,
  ensureDir,
  ensureDirForWrite,
  ensureGitignoreEntry,
  ensureRealDirectoryForWrite,
  mergeManagedGitignoreBlock,
  pathExists,
  readAtomicWriteTargetText,
  readOptionalTextFile,
  readTextFile,
  writeTextFile,
  writeTextFileAtomicIfChanged,
  writeTextFileIfChanged,
} from "./fs.ts";
import { ensureHackGitInfoExclude } from "./git-info-exclude.ts";
import {
  resolveGitPrimaryWorktreeRoot,
  resolveGitRepositoryIdentity,
  resolveGitWorktreeDir,
} from "./git-worktree.ts";
import { getRecord, getString, isRecord } from "./guards.ts";
import {
  findProcessOnlyContractValues,
  type HackEnvContract,
  type ProcessOnlyContractValue,
  readHackEnvContract,
  readHackEnvRuntimeConfig,
  resolveEnvFilePath,
  resolveHackEnv,
} from "./hack-env.ts";
import { resolveUserHomeDir } from "./home-dir.ts";
import {
  type LegacyEnvCleanupReceipt,
  legacyEnvCleanupReceipt,
  legacyEnvCleanupReceiptMatches,
} from "./legacy-env-cleanup-receipt.ts";
import { quoteShellWord } from "./logs.ts";
import {
  isOwnedLegacyAdoptionManagedEnvAdmission,
  type LegacyAdoptionManagedEnvAdmission,
} from "./native-compose-adoption-env-inputs.ts";
import {
  NATIVE_CONFIG_INPUT_LIMIT,
  NativeConfigCompilerError,
} from "./native-config-compiler.ts";
import {
  acquireNativeManagedEnvFile,
  assertNativeProjectInputRoot,
} from "./native-project-inputs.ts";
import {
  readPrivateEnvFile,
  writePrivateEnvFileIfChanged,
} from "./private-env-file.ts";
import {
  createPrivateFileExclusive,
  decodeCanonicalBase64,
  publishPrivateFileExclusive,
  type ReplaceablePrivateFileOptions,
  readBoundedPrivateFile,
  readReplaceablePrivateFile,
  replacePrivateFileAtomic,
} from "./private-file.ts";
import { PRIVATE_STAGING_DIRNAME } from "./private-staging.ts";
import { boundedTimeoutMs } from "./process-deadline.ts";
import {
  parseEnvConfigSelection,
  readProjectDefaultEnvConfig,
} from "./project.ts";
import { ProjectEnvValueDecryptError } from "./project-env-decrypt-error.ts";
import {
  decryptProjectEnvValueV2,
  encryptProjectEnvValueV2,
  generateProjectEnvLayerId,
  generateProjectEnvV2KeyText,
  isProjectEnvLayerId,
  type ProjectEnvValueContext,
  projectEnvKeyFormat,
} from "./project-env-envelope.ts";
import {
  currentProjectEnvKeyOverride,
  type ProjectEnvKeyOverride,
} from "./project-env-key-override.ts";
import { assertProjectEnvLayerPath } from "./project-env-layer-path.ts";
import {
  assertEnvLayerProjectDirectory,
  assertEnvLayerProjectInputFamily,
  assertLegacyProjectDirectory,
  assertLegacyProjectInputFamily,
  inspectProjectInputsAtRoot,
  ProjectInputSelectionError,
} from "./project-input-selection.ts";
import {
  ProjectsRegistryLockTimeoutError,
  withProjectsRegistryLock,
} from "./projects-registry-lock.ts";
import {
  type FileSecretStoreListing,
  listFileSecretStoreEntries,
  withEncryptedFileKeyLock,
  withEncryptedStoreMutation,
} from "./secret-store.ts";
import {
  hasPrimaryLocalInputs,
  isNativeManagedLocalTracked,
  readPrimaryLocalFile,
  resolvePrimaryLocalProjectDir,
  resolveVerifiedPrimaryWorktreeRoot,
  resolveVerifiedProjectEnvKeyGitLocation,
  shouldInheritPrimaryLocalInputs,
  validatePrimaryLocalFile,
} from "./worktree-local-config.ts";

const PROJECT_ENV_CONFIG_VERSION = 1 as const;
/** A layer that holds v2 secrets: it carries an `id` and v4 CLIs refuse it. */
const PROJECT_ENV_CONFIG_VERSION_2 = 2 as const;
const PROJECT_ENV_SECRETS_PROVIDER = "project_key" as const;
const NATIVE_ENV_WORKLOAD_PATTERN = /^[a-z0-9][a-z0-9._-]{0,62}$/;
const NATIVE_ENV_OVERLAY_PATTERN = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const PROJECT_ENV_KEY_PATTERN = /^[A-Z_][A-Z0-9_]*$/;
const PROJECT_ENV_SCOPE_PATTERN = /^[a-z0-9][a-z0-9._-]*$/;

/**
 * Fixed refusals for env key and scope arguments.
 *
 * Invariant: these messages never interpolate the rejected argument. A key
 * argument is often a mistyped `KEY=value` or a value pasted into the key
 * position, so echoing any part of it could disclose a secret in terminal
 * output, logs, or CI transcripts.
 */
export const ENV_KEY_INVALID_MESSAGE =
  "Invalid env key: keys must match ^[A-Z_][A-Z0-9_]*$ (for example API_TOKEN). The argument is not shown because it may contain a value.";
export const ENV_KEY_ASSIGNMENT_MESSAGE =
  'Invalid env key: the key argument cannot contain "=". Pass only the key (matching ^[A-Z_][A-Z0-9_]*$) and supply secret values with --value-stdin or the hidden prompt. The argument is not shown because it may contain a value.';
export const ENV_SCOPE_INVALID_MESSAGE =
  'Invalid env scope: scopes must be "global" or match ^[a-z0-9][a-z0-9._-]*$ (usually a compose service name). The argument is not shown because it may contain a value.';
export const ENV_SCOPE_UNKNOWN_MESSAGE =
  "Unknown env scope: the requested scope is not global, a compose service, or a scope in the project env files. The argument is not shown because it may contain a value.";
const UNKNOWN_SCOPE_LIST_LIMIT = 20;
const PROJECT_ENV_SECRET_PREFIX = "v1" as const;
const PROJECT_ENV_ALGORITHM = "aes-256-gcm";
const PROJECT_ENV_IV_BYTES = 12;
const PROJECT_ENV_TAG_BYTES = 16;
/** Decoded ciphertext bound; a value never exceeds its 1 MiB env layer. */
const PROJECT_ENV_CIPHERTEXT_LIMIT = NATIVE_CONFIG_INPUT_LIMIT;
export const PROJECT_ENV_SECRET_KEY_ENV = "HACK_ENV_SECRET_KEY";
export const PROJECT_ENV_HOST_SCOPE = "host" as const;

type ProjectEnvScalar = string | number | boolean;

type ProjectEnvSecretValue = {
  readonly secure: string;
};

/**
 * A reference to a value held in an outside secret store (HACK-2882), such as
 * `op://vault/item/field`. The text before the first `:` names the provider.
 * A reference is not ciphertext: it needs no project key, and writers keep
 * the string exactly.
 */
export type ProjectEnvReferenceValue = {
  readonly ref: string;
};

/**
 * Null is an explicit removal of a value from earlier layers.
 *
 * Three properties of an entry are kept apart:
 * - it needs the project key: only `{ secure }` ({@link isProjectEnvSecretValue});
 * - it is external: only `{ ref }` ({@link isProjectEnvReferenceValue});
 * - it is sensitive, so its value is never shown or treated as plain text:
 *   both ({@link isProjectEnvSensitiveValue}).
 */
export type ProjectEnvStoredValue =
  | ProjectEnvScalar
  | ProjectEnvSecretValue
  | ProjectEnvReferenceValue
  | null;

export type ProjectEnvValuesByScope = Record<
  string,
  Record<string, ProjectEnvStoredValue>
>;

/**
 * One env layer file. Format 2 (`version: 2` with an `id`) is the format of a
 * layer that holds v2 secrets; a format-1 layer never carries an `id`. Every
 * builder that rewrites a layer keeps `version` and `id`.
 */
export type ProjectEnvConfig = {
  readonly version:
    | typeof PROJECT_ENV_CONFIG_VERSION
    | typeof PROJECT_ENV_CONFIG_VERSION_2;
  readonly environment: string;
  readonly secretsprovider: typeof PROJECT_ENV_SECRETS_PROVIDER;
  /** Format 2 only: canonical base64url of 16 random bytes, bound into every v2 value. */
  readonly id?: string;
  readonly values: ProjectEnvValuesByScope;
};

/**
 * The label of a layer read from disk (`default`, `staging`,
 * `staging.local`), bound into its v2 values and never serialized.
 *
 * It is the layer's role as Hack selected it: the file name between
 * `hack.env.` and `.yaml`, except for `hack.env.local.yaml`. That one name is
 * the machine-local base layer in most projects and a shared overlay named
 * `local` in a few (a tracked file, or one whose own text says so). The
 * reader says which it selected: the local base is `default.local`, the same
 * label as `hack.env.default.local.yaml`, and the overlay is `local`. A file
 * that is reclassified therefore stops opening instead of delivering its
 * values under another role. With no role given, that file gets no label.
 */
const projectEnvLayerLabels = new WeakMap<ProjectEnvConfig, string>();
const PROJECT_ENV_LOCAL_BASE_LABEL = `default.${PROJECT_ENV_LOCAL_SEGMENT}`;

function projectEnvLayerLabelFromPath(
  path: string,
  local: boolean | undefined
): string | null {
  const name = basename(path);
  if (
    !(
      name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
      name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
    )
  ) {
    return null;
  }
  const label = name.slice(
    PROJECT_ENV_CONFIG_FILENAME_PREFIX.length,
    -PROJECT_ENV_CONFIG_FILENAME_SUFFIX.length
  );
  if (label.length === 0) {
    return null;
  }
  if (label !== PROJECT_ENV_LOCAL_SEGMENT) {
    return label;
  }
  if (local === undefined) {
    return null;
  }
  return local ? PROJECT_ENV_LOCAL_BASE_LABEL : label;
}

/**
 * `local` is the selected placement: true for a machine-local layer, false
 * for a shared one. It only matters for `hack.env.local.yaml`.
 */
function labelProjectEnvLayer<T extends ProjectEnvConfig>(
  config: T,
  path: string,
  local?: boolean
): T {
  const label = projectEnvLayerLabelFromPath(path, local);
  if (label !== null) {
    projectEnvLayerLabels.set(config, label);
  }
  return config;
}

/** A changed copy of a layer that keeps its format, `id` and file-name label. */
function copyProjectEnvLayer(
  config: ProjectEnvConfig,
  patch: Partial<ProjectEnvConfig>
): ProjectEnvConfig {
  const next = { ...config, ...patch };
  const label = projectEnvLayerLabels.get(config);
  if (label !== undefined) {
    projectEnvLayerLabels.set(next, label);
  }
  return next;
}

/** Where a value lives, for a v2 value. Null for a format-1 or unlabelled layer. */
function projectEnvValueContext(
  config: ProjectEnvConfig | null | undefined,
  scope: string,
  name: string
): ProjectEnvValueContext | null {
  if (
    !config ||
    config.version !== PROJECT_ENV_CONFIG_VERSION_2 ||
    config.id === undefined
  ) {
    return null;
  }
  const layer = projectEnvLayerLabels.get(config);
  return layer === undefined
    ? null
    : { layerId: config.id, layer, scope, name };
}

/**
 * The layer a secret is about to be written to under `keyText`. Under a v2 key
 * a format-1 layer becomes format 2 with a fresh `id`, in the same file
 * replacement that writes its first v2 value. A legacy key changes nothing.
 */
function projectEnvLayerForSecretWrite(
  config: ProjectEnvConfig,
  keyText: string
): ProjectEnvConfig {
  if (
    projectEnvKeyFormat(keyText) !== "v2" ||
    (config.version === PROJECT_ENV_CONFIG_VERSION_2 && config.id !== undefined)
  ) {
    return config;
  }
  return copyProjectEnvLayer(config, {
    version: PROJECT_ENV_CONFIG_VERSION_2,
    id: generateProjectEnvLayerId(),
  });
}

/**
 * Whether an env layer of this project, in this checkout, already holds an
 * encrypted value. It opens nothing, and reads each layer the way runtime
 * reads it (inside the project, a regular file).
 *
 * It fails closed: a layer file that exists but cannot be read or parsed is a
 * refusal, because it may hold ciphertext under the key that is missing.
 *
 * Scope: this checkout only. A key written to the shared location also serves
 * the repository's other checkouts and projects, and those are not inspected
 * here; that needs the exact participant discovery the rotation command
 * brings. Before this check existed, no layer was inspected at all.
 */
async function projectHoldsEnvCiphertext(opts: {
  readonly projectRoot: string;
}): Promise<boolean> {
  for (const directory of [HACK_PROJECT_DIR_PRIMARY, HACK_PROJECT_DIR_LEGACY]) {
    if (
      await directoryHoldsEnvCiphertext({
        projectRoot: opts.projectRoot,
        projectDir: resolve(opts.projectRoot, directory),
      })
    ) {
      return true;
    }
  }
  return false;
}

function envCiphertextCensusRefusal(path: string): ClosedCliError {
  return new ClosedCliError(
    `Refusing to create a project env key: ${path} could not be read or parsed, so Hack cannot tell whether it holds values encrypted under a key this checkout does not have. Fix or remove it, or restore the project's ${PROJECT_ENV_KEY_FILENAME}, and retry; nothing was written.`
  );
}

async function directoryHoldsEnvCiphertext(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<boolean> {
  let names: string[];
  try {
    names = await readdir(opts.projectDir);
  } catch (error: unknown) {
    if (
      isRecord(error) &&
      (error.code === "ENOENT" || error.code === "ENOTDIR")
    ) {
      return false;
    }
    throw envCiphertextCensusRefusal(opts.projectDir);
  }
  for (const name of names) {
    // Compared without case: a case-insensitive file system reaches
    // `HACK.ENV.DEFAULT.YAML` through the name Hack reads.
    const lower = name.toLowerCase();
    if (
      !(
        lower.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        lower.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
      )
    ) {
      continue;
    }
    const path = resolve(opts.projectDir, name);
    // A missing target exposes no ciphertext; a dangling mutation
    // destination may be replaced by the writer. Not an atomic census.
    const target = await stat(path).catch((error: unknown) =>
      isRecord(error) && error.code === "ENOENT" ? null : error
    );
    if (target === null) {
      continue;
    }
    let text: string | null;
    try {
      // The canonical layer read: contained in the project, a regular file.
      text = await readProjectEnvLayerText({
        projectRoot: opts.projectRoot,
        path,
        strictRead: true,
      });
    } catch {
      throw envCiphertextCensusRefusal(path);
    }
    const read = parseProjectEnvConfigText({
      path,
      environment: "default",
      text,
    });
    if (read.parseError !== undefined) {
      throw envCiphertextCensusRefusal(path);
    }
    if (hasSecretEntries({ config: read.config })) {
      return true;
    }
  }
  return false;
}

/** Every secret in a layer with the context its v2 form is bound to. */
function projectEnvLayerSecrets(config: ProjectEnvConfig): {
  readonly scope: string;
  readonly name: string;
  readonly secure: string;
  readonly context: ProjectEnvValueContext | null;
}[] {
  return Object.entries(config.values).flatMap(([scope, scopeValues]) =>
    Object.entries(scopeValues).flatMap(([name, value]) =>
      value !== null && isProjectEnvSecretValue(value)
        ? [
            {
              scope,
              name,
              secure: value.secure,
              context: projectEnvValueContext(config, scope, name),
            },
          ]
        : []
    )
  );
}

export type LegacyComposeEnvFileReference = {
  readonly service: string;
  readonly configuredPath: string;
  readonly resolvedPath: string;
};

export type ProjectEnvSelection = {
  readonly requestedEnv: string | null;
  readonly defaultEnv: string | null;
  readonly effectiveEnv: string | null;
  readonly defaultPath: string;
  readonly overlayPath: string | null;
  readonly overlayExists: boolean;
  readonly localDefaultPath: string;
  readonly localDefaultExists: boolean;
  readonly localOverlayPath: string | null;
  readonly localOverlayExists: boolean;
};

type EffectiveEnvMetadata = Record<
  string,
  Record<
    string,
    {
      readonly scope: string;
      /** Sensitive: an encrypted value or an external reference. */
      readonly secret: boolean;
      /** Present, and true, only for an external reference; names its provider. */
      readonly external?: { readonly provider: string };
    }
  >
>;

/** Names, winning scopes and secret flags only; never carries stored values. */
export type ProjectEnvResolvedMetadata = {
  readonly effectiveMetadata: EffectiveEnvMetadata;
  readonly hostEffectiveMetadata: EffectiveEnvMetadata;
  readonly selection: ProjectEnvSelection;
  readonly files: readonly string[];
  readonly declaredScopes: readonly string[];
  readonly unknownScopes: readonly string[];
};

export type ProjectEnvResolvedConfig = ProjectEnvResolvedMetadata & {
  readonly merged: ProjectEnvConfig;
  readonly globalEnv: Readonly<Record<string, string>>;
  readonly hostEnv: Readonly<Record<string, string>>;
  readonly hostTargetEnv: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
  readonly serviceEnv: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
  /**
   * With `encrypted: "omit-without-key"` and no key: the names left
   * undecrypted in the global and host-global env, which select the engine
   * and Compose project, sorted. Empty otherwise.
   */
  readonly omittedEncrypted: readonly string[];
  /** The external references that win in each delivered map. */
  readonly externalEntries: ProjectEnvExternalEntries;
};

/**
 * The winning external references of each delivered map: variable name to
 * reference text. `compose.global` and `compose[service]` are what Compose
 * services receive; `host.global` and `host[service]` are what host commands
 * and lifecycle processes receive. A map with no reference is absent. This
 * holds stored text only, never a value.
 */
export type ProjectEnvExternalEntries = {
  readonly compose: Readonly<Record<string, Readonly<Record<string, string>>>>;
  readonly host: Readonly<Record<string, Readonly<Record<string, string>>>>;
};

/** Select names and flags with the same scope refusal as value selection. */
export function selectProjectEnvMetadata(opts: {
  readonly resolved: ProjectEnvResolvedMetadata;
  readonly scopeName?: string | null;
}): EffectiveEnvMetadata[string] {
  const scopeName = normalizeProjectEnvScopeName({ scopeName: opts.scopeName });
  const scoped = Object.hasOwn(opts.resolved.effectiveMetadata, scopeName)
    ? opts.resolved.effectiveMetadata[scopeName]
    : undefined;
  if (!scoped) {
    throw new ClosedCliError(
      unknownProjectEnvScopeMessage({
        configuredScopes: Object.keys(opts.resolved.effectiveMetadata),
      })
    );
  }
  return { ...scoped };
}

export function selectProjectEnvValues(opts: {
  readonly resolved: ProjectEnvResolvedConfig;
  readonly scopeName?: string | null;
}): Record<string, string> {
  const scopeName = normalizeProjectEnvScopeName({
    scopeName: opts.scopeName,
  });
  if (scopeName === "global") {
    return { ...opts.resolved.globalEnv };
  }

  const scoped = Object.hasOwn(opts.resolved.serviceEnv, scopeName)
    ? opts.resolved.serviceEnv[scopeName]
    : undefined;
  if (!scoped) {
    throw new ClosedCliError(
      unknownProjectEnvScopeMessage({
        configuredScopes: Object.keys(opts.resolved.serviceEnv),
      })
    );
  }

  return { ...scoped };
}

/**
 * Fixed refusal for a scope that is not configured. It may list scope names
 * taken from the project's compose and env files, but never the requested
 * argument: a mistyped `--service KEY=value` must not be echoed.
 */
export function unknownProjectEnvScopeMessage(opts: {
  readonly configuredScopes: readonly string[];
}): string {
  const configured = [
    "global",
    ...[...new Set(opts.configuredScopes)]
      .filter((scope) => scope !== "global")
      .sort(),
  ];
  const shown = configured.slice(0, UNKNOWN_SCOPE_LIST_LIMIT);
  const more =
    configured.length > shown.length
      ? ` (and ${configured.length - shown.length} more)`
      : "";
  return `${ENV_SCOPE_UNKNOWN_MESSAGE} Configured scopes: ${shown.join(", ")}${more}.`;
}

export function selectProjectEnvValuesForExecutionTarget(opts: {
  readonly resolved: ProjectEnvResolvedConfig;
  readonly scopeName?: string | null;
  readonly target: "host" | "compose";
}): Record<string, string> {
  const selected = selectProjectEnvValues({
    resolved: opts.resolved,
    scopeName: opts.scopeName,
  });
  if (opts.target !== "host") {
    return selected;
  }
  const scopeName = normalizeProjectEnvScopeName({
    scopeName: opts.scopeName,
  });
  const hostTarget = Object.hasOwn(opts.resolved.hostTargetEnv, scopeName)
    ? opts.resolved.hostTargetEnv[scopeName]
    : undefined;
  return { ...(hostTarget ?? selected) };
}

export function isValidProjectEnvScopeName(opts: {
  readonly scopeName: string;
}): boolean {
  return (
    opts.scopeName === "global" ||
    PROJECT_ENV_SCOPE_PATTERN.test(opts.scopeName)
  );
}

export function normalizeProjectEnvScopeName(opts: {
  readonly scopeName?: string | null;
}): string {
  const scopeName = opts.scopeName?.trim() ?? "";
  return scopeName.length === 0 ? "global" : scopeName;
}

/**
 * Returns the normalized scope (`global` when empty), or refuses with the
 * fixed, value-free `ENV_SCOPE_INVALID_MESSAGE` as a `ClosedCliError`.
 */
export function assertValidProjectEnvScopeName(opts: {
  readonly scopeName?: string | null;
}): string {
  const scopeName = normalizeProjectEnvScopeName({
    scopeName: opts.scopeName,
  });
  if (!isValidProjectEnvScopeName({ scopeName })) {
    throw new ClosedCliError(ENV_SCOPE_INVALID_MESSAGE);
  }
  return scopeName;
}

type ProjectEnvConfigReadResult = {
  readonly path: string;
  readonly exists: boolean;
  readonly config: ProjectEnvConfig;
  readonly parseError?: string;
};

type ProjectEnvMutationResult = {
  readonly filePath: string;
  readonly scope: string;
  readonly createdKey: boolean;
  readonly changed: boolean;
  readonly local: boolean;
};

type ProjectEnvStateFile = {
  readonly version: number;
  readonly selectedOverlay: string | null;
  readonly selectedService: string | null;
  readonly generatedAt: string;
  readonly inputs: Readonly<Record<string, string>>;
};

export type ProjectEnvMaterializationInspection = {
  readonly envPath: string;
  readonly statePath: string;
  readonly status: "ok" | "warn";
  readonly message: string;
  readonly issues: readonly string[];
};

function defaultProjectEnvConfig(opts: {
  readonly environment: string;
}): ProjectEnvConfig {
  return {
    version: PROJECT_ENV_CONFIG_VERSION,
    environment: opts.environment,
    secretsprovider: PROJECT_ENV_SECRETS_PROVIDER,
    values: {
      global: {},
    },
  };
}

export function resolveProjectEnvConfigPath(opts: {
  readonly projectDir: string;
  readonly envName: string | null;
}): string {
  if (opts.envName === null) {
    return resolve(opts.projectDir, PROJECT_ENV_CONFIG_DEFAULT_FILENAME);
  }
  return resolve(
    opts.projectDir,
    `${PROJECT_ENV_CONFIG_FILENAME_PREFIX}${opts.envName}${PROJECT_ENV_CONFIG_FILENAME_SUFFIX}`
  );
}

export function resolveProjectEnvLocalConfigPath(opts: {
  readonly projectDir: string;
  readonly envName: string | null;
}): string {
  if (opts.envName === null) {
    return resolve(
      opts.projectDir,
      `${PROJECT_ENV_CONFIG_FILENAME_PREFIX}${PROJECT_ENV_LOCAL_SEGMENT}${PROJECT_ENV_CONFIG_FILENAME_SUFFIX}`
    );
  }
  return resolve(
    opts.projectDir,
    `${PROJECT_ENV_CONFIG_FILENAME_PREFIX}${opts.envName}.${PROJECT_ENV_LOCAL_SEGMENT}${PROJECT_ENV_CONFIG_FILENAME_SUFFIX}`
  );
}

function resolveProjectEnvLegacyCompatibleLocalDefaultConfigPath(opts: {
  readonly projectDir: string;
}): string {
  return resolve(
    opts.projectDir,
    `${PROJECT_ENV_CONFIG_FILENAME_PREFIX}default.${PROJECT_ENV_LOCAL_SEGMENT}${PROJECT_ENV_CONFIG_FILENAME_SUFFIX}`
  );
}

export function resolveProjectEnvKeyPath(opts: {
  readonly projectRoot: string;
}): string {
  return resolve(opts.projectRoot, PROJECT_ENV_KEY_FILENAME);
}

export type ProjectEnvSharedKeyLocation = {
  /** Absolute path of the shared key file under the git common dir (may not exist yet). */
  readonly path: string;
  /** True when the checkout is a linked worktree (worktree git dir differs from the common dir). */
  readonly linkedWorktree: boolean;
};

/**
 * Resolves the shared key LOCATION for the repo family that contains
 * `projectRoot`, regardless of whether the key file exists yet.
 * Returns null when git is unavailable or the path is not a git checkout.
 */
export async function resolveProjectEnvSharedKeyLocation(opts: {
  readonly projectRoot: string;
}): Promise<ProjectEnvSharedKeyLocation | null> {
  const [commonDir, worktreeDir] = await Promise.all([
    resolveGitRepositoryIdentity({
      repoRoot: opts.projectRoot,
    }),
    resolveGitWorktreeDir({
      repoRoot: opts.projectRoot,
    }),
  ]);
  if (!(commonDir && worktreeDir)) {
    return null;
  }
  return {
    path: resolve(commonDir, PROJECT_ENV_KEY_FILENAME),
    linkedWorktree: commonDir !== worktreeDir,
  };
}

export async function resolveProjectEnvSharedKeyPath(opts: {
  readonly projectRoot: string;
}): Promise<string | null> {
  const location = await resolveProjectEnvSharedKeyLocation({
    projectRoot: opts.projectRoot,
  });
  if (!location) {
    return null;
  }
  if (location.linkedWorktree) {
    return location.path;
  }
  return (await pathExists(location.path)) ? location.path : null;
}

/**
 * Ensures the committed, hack-owned `.hack/.gitignore` exists and carries the
 * canonical managed block for machine-local generated files (`.internal/`,
 * `.branch/`, `.env`, `.env.state.json`, `hack.env*.local.yaml`).
 *
 * The file is meant to be committed, so fresh clones and linked worktrees
 * inherit the ignore rules with zero setup. User lines outside the managed
 * markers are preserved; see `mergeManagedGitignoreBlock` for the merge
 * scheme. Called only from explicit commands: `hack init`, `hack doctor
 * --fix`, and machine-local env writes (`hack env set --local`,
 * `hack env hydrate`). Runtime commands never call it; they use
 * `ensureHackGitInfoExclude` so they do not change the working tree.
 *
 * No-follow: the file is read with O_NOFOLLOW and replaced through an
 * exclusive, no-follow temp file and a rename, keeping its mode (0644 when
 * new). A symlinked or non-regular `.gitignore`, or a symlinked project dir,
 * throws {@link HackDirGitignoreRefusalError} before anything is written, so a
 * planted link can never redirect the write outside the project. Ancestors
 * above the project dir are not inspected.
 *
 * Read-only is respected (the same policy as `ensureHackGitInfoExclude` for
 * `info/exclude`): an existing file that needs an update but that the user
 * cannot write (for example mode 0444) is left unchanged instead of being
 * replaced through the rename, which would only need a writable directory.
 * The result then has `readOnly: true` and `changed: false`; nothing throws,
 * so callers decide how to report it. A file that is already current is
 * never probed. See {@link isHackDirGitignoreWritable} for how read-only is
 * decided, including for root.
 */
export async function ensureHackDirGitignore(opts: {
  readonly projectDir: string;
  /** Private same-filesystem staging for snapshot-owned upgrade writes. */
  readonly stagingDirectory?: string;
  /** Last snapshot identity check before atomic publication. */
  readonly beforePublish?: () => Promise<void>;
  /** Test seam; see {@link HackDirGitignoreWriteAccess}. */
  readonly checkWriteAccess?: HackDirGitignoreWriteAccess;
}): Promise<HackDirGitignoreEnsureResult> {
  await assertEnvLayerProjectDirectory({ projectDir: opts.projectDir });
  // Owner-only write, whatever the umask: Hack never creates a group-writable .hack.
  await ensureDirForWrite(opts.projectDir, 0o755);
  await assertEnvLayerProjectDirectory({ projectDir: opts.projectDir });
  const options = hackDirGitignoreFileOptions({ projectDir: opts.projectDir });
  const current = await readReplaceablePrivateFile(options);
  const next = mergeHackDirGitignore({ existing: current?.text ?? null });
  if (current?.text === next) {
    return { changed: false, readOnly: false };
  }
  if (
    current &&
    !(await isHackDirGitignoreWritable({
      path: options.path,
      mode: current.mode,
      checkWriteAccess: opts.checkWriteAccess,
    }))
  ) {
    return { changed: false, readOnly: true };
  }
  await replacePrivateFileAtomic({
    ...options,
    staging:
      opts.stagingDirectory === undefined
        ? undefined
        : { directory: opts.stagingDirectory },
    text: next,
    mode: current ? current.mode & 0o777 : 0o644,
    beforeRename: opts.beforePublish,
  });
  return { changed: true, readOnly: false };
}

/**
 * Outcome of {@link ensureHackDirGitignore}. `readOnly` is true only when an
 * existing file lacked the managed block and was left unchanged because the
 * user cannot write it.
 */
export type HackDirGitignoreEnsureResult = {
  readonly changed: boolean;
  readonly readOnly: boolean;
};

/** Error codes that mean the user may not write the file. */
const HACK_DIR_GITIGNORE_READ_ONLY_CODES: ReadonlySet<string> = new Set([
  "EACCES",
  "EPERM",
  "EROFS",
]);

/**
 * Write-permission probe for an existing `.hack/.gitignore`: resolves when the
 * user may write the path, rejects with the `access(2)` error otherwise.
 * Production uses `access(path, W_OK)`. Tests inject a probe that always
 * resolves to model root, whose `access(2)` ignores mode bits.
 */
export type HackDirGitignoreWriteAccess = (path: string) => Promise<void>;

const accessHackDirGitignoreForWrite: HackDirGitignoreWriteAccess = (path) =>
  access(path, constants.W_OK);

/** Permission bits that grant write access to owner, group or others. */
const ANY_WRITE_PERMISSION_BITS = 0o222;

/**
 * Whether the user may write the existing `.hack/.gitignore`.
 *
 * Policy: a file with no write permission bit at all (for example mode 0444)
 * is read-only for every user, root included. `access(2)` alone cannot decide
 * this, because it grants root write access whatever the mode, so a 0444 file
 * would be replaced under `sudo` or in a root container. `mode` is the one the
 * caller read with the file. When some write bit is set, `access(2)` decides,
 * so a file that only another user or group may write stays read-only for
 * this user.
 *
 * Only a permission check: `access(2)` resolves a final symlink, but the
 * caller has just read the path as a regular file without following links,
 * and the write that this gates refuses a symlink again on its own. So a link
 * swapped in between can only skip the write, never redirect it. A file that
 * vanished counts as writable (the replace recreates it).
 */
async function isHackDirGitignoreWritable(opts: {
  readonly path: string;
  readonly mode: number;
  readonly checkWriteAccess?: HackDirGitignoreWriteAccess;
}): Promise<boolean> {
  if ((opts.mode & ANY_WRITE_PERMISSION_BITS) === 0) {
    return false;
  }
  const checkWriteAccess =
    opts.checkWriteAccess ?? accessHackDirGitignoreForWrite;
  try {
    await checkWriteAccess(opts.path);
    return true;
  } catch (error: unknown) {
    if (!(isRecord(error) && typeof error.code === "string")) {
      throw error;
    }
    if (error.code === "ENOENT") {
      return true;
    }
    if (HACK_DIR_GITIGNORE_READ_ONLY_CODES.has(error.code)) {
      return false;
    }
    throw error;
  }
}

/** Fixed, value-free warning for a read-only, outdated `.hack/.gitignore`. */
export const HACK_DIR_GITIGNORE_READ_ONLY_WARNING =
  ".hack/.gitignore is read-only and lacks Hack's current managed block, so Hack left it unchanged. Make it writable (chmod u+w .hack/.gitignore), then run 'hack doctor --fix' and commit it.";

/**
 * {@link ensureHackDirGitignore} for machine-local env writes (`hack env set
 * --local`, `hack env hydrate`). A read-only file does not fail the command:
 * it is left unchanged and reported once with
 * {@link HACK_DIR_GITIGNORE_READ_ONLY_WARNING}. Refusals still throw.
 *
 * The warning is written straight to stderr as `WARN: <message>` (like the
 * env key warnings), never through the UI logger: its clack backend prints to
 * stdout, and `hack env hydrate --json` must keep stdout pure JSON.
 */
async function ensureHackDirGitignoreForLocalEnvWrite(opts: {
  readonly projectDir: string;
}): Promise<void> {
  const result = await ensureHackDirGitignore({ projectDir: opts.projectDir });
  if (result.readOnly) {
    process.stderr.write(`WARN: ${HACK_DIR_GITIGNORE_READ_ONLY_WARNING}\n`);
  }
}

/** Fixed, value-free message of {@link HackDirGitignoreRefusalError}. */
export const HACK_DIR_GITIGNORE_REFUSAL =
  "Refused .hack/.gitignore access: the file or its .hack directory is a symlink or not a regular file. Replace it with a regular file or directory and retry.";

/**
 * Refusal to read or write `.hack/.gitignore` through a symlink or a
 * non-regular entry (for example a directory). Names no path or contents.
 * Closed with `E_PATH_CONFLICT`: the CLI prints it as one `CODE: message`
 * line, never with a stack, and `--json` reports the same code.
 */
export class HackDirGitignoreRefusalError extends HackCliError {
  constructor() {
    super({ code: "E_PATH_CONFLICT", message: HACK_DIR_GITIGNORE_REFUSAL });
    this.name = "HackDirGitignoreRefusalError";
  }
}

function hackDirGitignoreFileOptions(opts: {
  readonly projectDir: string;
}): ReplaceablePrivateFileOptions {
  return {
    path: resolve(opts.projectDir, ".gitignore"),
    directories: [resolve(opts.projectDir)],
    refusal: () => new HackDirGitignoreRefusalError(),
  };
}

export function mergeHackDirGitignore(opts: {
  readonly existing: string | null;
}): string {
  return mergeManagedGitignoreBlock({
    existing: opts.existing,
    beginMarker: HACK_DIR_GITIGNORE_BEGIN_MARKER,
    endMarker: HACK_DIR_GITIGNORE_END_MARKER,
    entries: HACK_DIR_GITIGNORE_ENTRIES,
  });
}

/**
 * State of the committed `.hack/.gitignore`, for `hack doctor`:
 * - `current`: it carries the canonical managed block
 * - `missing`: the file does not exist (for example, a project initialized by
 *   an earlier Hack version)
 * - `outdated`: it exists without the canonical managed block
 * - `unsafe`: the file is a symlink or not a regular file, or the project dir
 *   is a symlink; `--fix` never writes through it
 * - `read-only`: it exists without the canonical managed block and the user
 *   cannot write it (for example mode 0444); `--fix` leaves it alone
 * - `unreadable`: it exists but cannot be read; `--fix` leaves it alone
 *
 * Read-only and no-follow: never writes, never reads through a symlink.
 * `ensureHackDirGitignore` applies the repair.
 */
export type HackDirGitignoreState =
  | "current"
  | "missing"
  | "outdated"
  | "read-only"
  | "unsafe"
  | "unreadable";

export async function inspectHackDirGitignore(opts: {
  readonly projectDir: string;
  /** Test seam; see {@link HackDirGitignoreWriteAccess}. */
  readonly checkWriteAccess?: HackDirGitignoreWriteAccess;
}): Promise<HackDirGitignoreState> {
  const options = hackDirGitignoreFileOptions({ projectDir: opts.projectDir });
  let current: Awaited<ReturnType<typeof readReplaceablePrivateFile>>;
  try {
    current = await readReplaceablePrivateFile(options);
  } catch (error: unknown) {
    return error instanceof HackDirGitignoreRefusalError
      ? "unsafe"
      : "unreadable";
  }
  if (current === null) {
    return "missing";
  }
  if (mergeHackDirGitignore({ existing: current.text }) === current.text) {
    return "current";
  }
  try {
    return (await isHackDirGitignoreWritable({
      path: options.path,
      mode: current.mode,
      checkWriteAccess: opts.checkWriteAccess,
    }))
      ? "outdated"
      : "read-only";
  } catch {
    return "unreadable";
  }
}

function toGitRelativePath(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): string {
  const rel = relative(opts.projectRoot, opts.path);
  // Only the platform separator is one: on POSIX a backslash is part of the
  // name, and rewriting it would ask git about a different file (HACK-2165).
  return sep === "\\" ? rel.split(sep).join("/") : rel;
}

/**
 * The path as git must read it in a probe: `./`-prefixed, so a configured
 * name that starts with `:` (`:(literal)x`, say) is never pathspec magic
 * (HACK-2165). `ls-files` also gets `--literal-pathspecs` for glob characters.
 */
function toGitProbePath(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): string {
  const relativePath = toGitRelativePath(opts);
  return relativePath.startsWith("../") ? relativePath : `./${relativePath}`;
}

/** Bound on a git ignore/tracking probe; a slower git reads as unknown. */
const GIT_PROBE_TIMEOUT_MS = 10_000;

/** The probe's timeout within any process deadline; at least 1 ms (Bun's 0 means none). */
function gitProbeTimeoutMs(): number {
  return Math.max(
    1,
    boundedTimeoutMs(GIT_PROBE_TIMEOUT_MS) ?? GIT_PROBE_TIMEOUT_MS
  );
}

async function isGitTrackedProjectEnvPath(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<boolean | null> {
  const relativePath = toGitProbePath(opts);
  let proc: Bun.Subprocess<"ignore", "ignore", "ignore">;
  try {
    proc = Bun.spawn({
      env: childEnvironment(),
      cmd: [
        "git",
        "--literal-pathspecs",
        "-C",
        opts.projectRoot,
        "ls-files",
        "--error-unmatch",
        "--",
        relativePath,
      ],
      stderr: "ignore",
      stdin: "ignore",
      stdout: "ignore",
      // A hung git is unknown (null), never a wait without end.
      timeout: gitProbeTimeoutMs(),
      killSignal: "SIGKILL",
    });
  } catch {
    return null;
  }

  const exitCode = await proc.exited;
  if (exitCode === 0) {
    return true;
  }
  if (exitCode === 1) {
    return false;
  }
  return null;
}

/**
 * Whether git's ignore rules (`.gitignore` files, `.git/info/exclude`,
 * `core.excludesFile`) match `path`, whether or not it is tracked
 * (`check-ignore --no-index`). Null when git is unavailable or `projectRoot`
 * is not inside a work tree, where nothing can be committed.
 */
export async function isGitIgnoredProjectEnvPath(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<boolean | null> {
  let proc: Bun.Subprocess<"ignore", "ignore", "ignore">;
  try {
    proc = Bun.spawn({
      env: childEnvironment(),
      cmd: [
        "git",
        "-C",
        opts.projectRoot,
        "check-ignore",
        "-q",
        "--no-index",
        "--",
        toGitProbePath(opts),
      ],
      stderr: "ignore",
      stdin: "ignore",
      stdout: "ignore",
      // A hung git is unknown (null), never a wait without end.
      timeout: gitProbeTimeoutMs(),
      killSignal: "SIGKILL",
    });
  } catch {
    return null;
  }

  const exitCode = await proc.exited;
  if (exitCode === 0) {
    return true;
  }
  if (exitCode === 1) {
    return false;
  }
  return null;
}

/**
 * Whether `startDir` or an ancestor holds a `.git` entry (directory, linked
 * worktree file or symlink), or `GIT_DIR` points git elsewhere. It does not ask
 * git, so it still answers when git itself refuses to run in the checkout.
 *
 * Fails closed (HACK-2165): the ancestors of both the given spelling and its
 * resolved path are walked, so an alias outside a repository that names a
 * project inside one is still inside; a start directory that can't be
 * resolved, or an ancestor whose `.git` entry can't be inspected (anything
 * but "absent"), counts as inside, since only confirmed absence may exempt a
 * write from git's privacy checks.
 */
export async function isInsideGitCheckoutMarker(opts: {
  readonly startDir: string;
}): Promise<boolean> {
  if ((process.env.GIT_DIR ?? "").trim().length > 0) {
    return true;
  }
  const resolvedStart = await realpath(opts.startDir).catch(() => null);
  if (resolvedStart === null) {
    return true;
  }
  for (const start of new Set([resolve(opts.startDir), resolvedStart])) {
    if (await hasGitMarkerAncestor(start)) {
      return true;
    }
  }
  return false;
}

async function hasGitMarkerAncestor(start: string): Promise<boolean> {
  let current = start;
  while (true) {
    const marker = await lstat(resolve(current, ".git")).then(
      () => true,
      (error: unknown) =>
        !(
          isRecord(error) &&
          (error.code === "ENOENT" || error.code === "ENOTDIR")
        )
    );
    if (marker) {
      return true;
    }
    const parent = dirname(current);
    if (parent === current) {
      return false;
    }
    current = parent;
  }
}

async function hasLegacyLocalEnvironment(opts: {
  readonly path: string;
}): Promise<boolean> {
  await assertProjectEnvLayerPath({
    projectRoot: dirname(dirname(opts.path)),
    path: opts.path,
  });
  const text = await readTextFile(opts.path);
  if (text === null) {
    return false;
  }
  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return false;
  }
  if (!isRecord(parsed)) {
    return false;
  }
  return getString(parsed, "environment") === "local";
}

async function isLegacyTrackedLocalOverlay(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<boolean> {
  const localDefaultPath = resolveProjectEnvLocalConfigPath({
    projectDir: opts.projectDir,
    envName: null,
  });
  await assertProjectEnvLayerPath({
    projectRoot: opts.projectRoot,
    path: localDefaultPath,
  });
  if (!(await pathExists(localDefaultPath))) {
    return false;
  }
  const tracked = await isGitTrackedProjectEnvPath({
    projectRoot: opts.projectRoot,
    path: localDefaultPath,
  });
  if (tracked !== null) {
    return tracked;
  }
  return await hasLegacyLocalEnvironment({
    path: localDefaultPath,
  });
}

export async function resolveProjectEnvEffectiveLocalConfigPath(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName: string | null;
}): Promise<string> {
  if (opts.envName !== null) {
    return resolveProjectEnvLocalConfigPath({
      projectDir: opts.projectDir,
      envName: opts.envName,
    });
  }

  const legacyTrackedLocalOverlay = await isLegacyTrackedLocalOverlay({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
  });
  if (legacyTrackedLocalOverlay) {
    return resolveProjectEnvLegacyCompatibleLocalDefaultConfigPath({
      projectDir: opts.projectDir,
    });
  }

  return resolveProjectEnvLocalConfigPath({
    projectDir: opts.projectDir,
    envName: null,
  });
}

function resolveProjectEnvStatePath(opts: {
  readonly projectDir: string;
}): string {
  return resolve(opts.projectDir, PROJECT_ENV_STATE_FILENAME);
}

/** Preflight all named layers before stdin, migration or mutation discovery. */
export async function assertProjectEnvLayerPaths(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<void> {
  await assertProjectEnvLayerPath({
    projectRoot: opts.projectRoot,
    path: opts.projectDir,
  });
  const entries = await readdir(opts.projectDir);
  for (const name of entries) {
    const canonicalName = name.toLowerCase();
    if (
      canonicalName.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
      canonicalName.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
    ) {
      await assertProjectEnvLayerPath({
        projectRoot: opts.projectRoot,
        path: resolve(opts.projectDir, name),
      });
    }
  }
}

export async function projectEnvConfigExists(opts: {
  readonly projectDir: string;
  readonly inheritLocal?: boolean;
}): Promise<boolean> {
  await assertProjectEnvLayerPaths({
    projectRoot: dirname(opts.projectDir),
    projectDir: opts.projectDir,
  });
  const defaultPath = resolveProjectEnvConfigPath({
    projectDir: opts.projectDir,
    envName: null,
  });
  if (await pathExists(defaultPath)) {
    return true;
  }

  const entries = await readdir(opts.projectDir, { withFileTypes: true });
  const hasLocalConfig = entries.some((entry) => {
    if (!entry.isFile()) {
      return false;
    }
    if (!entry.name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX)) {
      return false;
    }
    if (!entry.name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)) {
      return false;
    }
    return entry.name !== PROJECT_ENV_CONFIG_DEFAULT_FILENAME;
  });
  if (hasLocalConfig) {
    return true;
  }

  // Inherited-only linked worktrees still route to the modern YAML commands.
  return await hasPrimaryLocalInputs({
    projectRoot: dirname(opts.projectDir),
    projectDir: opts.projectDir,
    inheritLocal: opts.inheritLocal,
  });
}

/**
 * Closed refusal for a `.hack/hack.env.*.yaml` entry that is neither a regular
 * file nor a symlink to one: a dangling symlink, a link to a directory, a
 * directory or another special file. The message names the path and a fixed
 * remedy only; the CLI prints it as one `E_PATH_CONFLICT: message` line.
 */
export class ProjectEnvLayerPathConflictError extends HackCliError {
  readonly path: string;

  constructor(opts: { readonly path: string }) {
    super({
      code: "E_PATH_CONFLICT",
      message: `Refusing to choose the env format: ${opts.path} is not a regular file (for example a dangling symlink or a directory). Replace it with a regular env layer file or remove it, then retry.`,
    });
    this.name = "ProjectEnvLayerPathConflictError";
    this.path = opts.path;
  }
}

/**
 * The env-format decision of a command that writes either the env layers or
 * the legacy `.hack/.env` (`hack env set`, `hack env unset`).
 *
 * {@link projectEnvConfigExists} reads a dangling default layer, and any
 * symlinked overlay, as absent, so such a project would silently fall back to
 * the legacy file. Here every entry named like an env layer must be a regular
 * file or a symlink inside the project that resolves to one, and either counts
 * as an env layer; any other entry is refused before anything is read from stdin
 * or written.
 */
export async function projectEnvConfigExistsForMutation(opts: {
  readonly projectDir: string;
  readonly inheritLocal?: boolean;
}): Promise<boolean> {
  const entries = await readdir(opts.projectDir, { withFileTypes: true });
  let linkedLayer = false;
  for (const entry of entries) {
    if (
      entry.isFile() ||
      !entry.name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) ||
      !entry.name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
    ) {
      continue;
    }
    const path = resolve(opts.projectDir, entry.name);
    const target = await stat(path).catch(() => null);
    if (!target?.isFile()) {
      throw new ProjectEnvLayerPathConflictError({ path });
    }
    linkedLayer = true;
  }
  // Always, not only without a linked layer: this is what checks that `.hack` and
  // every layer stay inside the project (HACK-1685).
  const regularLayerExists = await projectEnvConfigExists(opts);
  return linkedLayer || regularLayerExists;
}

export async function listProjectEnvOverlayNames(opts: {
  readonly projectDir: string;
}): Promise<readonly string[]> {
  const legacyTrackedLocalOverlay = await isLegacyTrackedLocalOverlay({
    projectRoot: dirname(opts.projectDir),
    projectDir: opts.projectDir,
  });
  const entries = await readdir(opts.projectDir, { withFileTypes: true });
  return entries
    .filter((entry) => entry.isFile())
    .map((entry) => entry.name)
    .filter((name) => {
      if (name === PROJECT_ENV_CONFIG_DEFAULT_FILENAME) {
        return false;
      }
      return (
        name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
      );
    })
    .map((name) =>
      name
        .slice(PROJECT_ENV_CONFIG_FILENAME_PREFIX.length)
        .slice(0, -PROJECT_ENV_CONFIG_FILENAME_SUFFIX.length)
    )
    .filter(
      (name) => name !== PROJECT_ENV_LOCAL_SEGMENT || legacyTrackedLocalOverlay
    )
    .filter((name) => !name.endsWith(`.${PROJECT_ENV_LOCAL_SEGMENT}`))
    .filter((name) => name.length > 0)
    .sort((left, right) => left.localeCompare(right));
}

/** Strict planning reads distinguish missing paths from failed/non-file layers. */
/**
 * Read a selected layer for the CLI and runtime paths. Only an absent entry
 * (ENOENT on lstat) is an absent layer. An entry that exists but is not a
 * readable regular file (a dangling symlink, a link to a directory, a
 * directory, an unreadable file) refuses closed, so a broken layer never
 * makes a read silently fall back to the legacy `.hack/.env` format.
 */
async function readLenientProjectEnvLayerText(opts: {
  readonly path: string;
}): Promise<string | null> {
  const text = await readTextFile(opts.path);
  if (text !== null) {
    return text;
  }
  try {
    await lstat(opts.path);
  } catch (error: unknown) {
    if (isRecord(error) && error.code === "ENOENT") {
      return null;
    }
    throw new ClosedCliError(`Cannot read the env layer ${opts.path}.`);
  }
  const target = await stat(opts.path).catch(() => null);
  if (!target?.isFile()) {
    throw new ProjectEnvLayerPathConflictError({ path: opts.path });
  }
  throw new ClosedCliError(
    `Cannot read the env layer ${opts.path}. Check its permissions, then retry.`
  );
}

async function readProjectEnvLayerText(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly strictRead?: boolean;
}): Promise<string | null> {
  await assertProjectEnvLayerPath(opts);
  if (!opts.strictRead) {
    return await readLenientProjectEnvLayerText({ path: opts.path });
  }
  try {
    const selected = await stat(opts.path);
    if (!selected.isFile()) {
      throw new Error("Selected env layer is not a regular file");
    }
  } catch (error: unknown) {
    if (isRecord(error) && error.code === "ENOENT") {
      try {
        await lstat(opts.path);
      } catch (entryError: unknown) {
        if (isRecord(entryError) && entryError.code === "ENOENT") {
          return null;
        }
        throw entryError;
      }
    }
    // A dangling link is an existing invalid layer, not an absent one.
    throw error;
  }
  // Preflight is not an atomic input fence; a failed read after it still refuses.
  return await Bun.file(opts.path).text();
}

async function readProjectEnvConfigFile(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly environment: string;
  /** The placement this layer is selected with. */
  readonly local: boolean;
  readonly strictRead?: boolean;
  /** Inherited layers replace the normal read with their fail-closed one. */
  readonly readText?: (path: string) => Promise<string | null>;
}): Promise<ProjectEnvConfigReadResult> {
  const text = opts.readText
    ? await opts.readText(opts.path)
    : await readProjectEnvLayerText(opts);
  return parseProjectEnvConfigText({
    path: opts.path,
    environment: opts.environment,
    text,
    local: opts.local,
  });
}

export function parseProjectEnvConfigText(opts: {
  readonly path: string;
  readonly environment: string;
  readonly text: string | null;
  /**
   * The placement this layer was selected with: true for machine-local,
   * false for shared. Readers that open or write v2 secrets pass it; it
   * decides the role of `hack.env.local.yaml`.
   */
  readonly local?: boolean;
}): ProjectEnvConfigReadResult {
  const text = opts.text;
  if (text === null) {
    return {
      path: opts.path,
      exists: false,
      config: labelProjectEnvLayer(
        defaultProjectEnvConfig({ environment: opts.environment }),
        opts.path,
        opts.local
      ),
    };
  }

  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return {
      path: opts.path,
      exists: true,
      config: defaultProjectEnvConfig({ environment: opts.environment }),
      parseError: envParseDiagnostic({ format: "YAML", text }),
    };
  }

  const parsedConfig = parseProjectEnvConfig({
    parsed,
    environment: opts.environment,
  });
  if (!parsedConfig.ok) {
    return {
      path: opts.path,
      exists: true,
      config: defaultProjectEnvConfig({ environment: opts.environment }),
      parseError: parsedConfig.error,
    };
  }

  return {
    path: opts.path,
    exists: true,
    config: labelProjectEnvLayer(parsedConfig.config, opts.path, opts.local),
  };
}

function parseProjectEnvConfig(opts: {
  readonly parsed: unknown;
  readonly environment: string;
}):
  | { readonly ok: true; readonly config: ProjectEnvConfig }
  | { readonly ok: false; readonly error: string } {
  if (!isRecord(opts.parsed)) {
    return { ok: false, error: "Env config root must be an object." };
  }

  const version = opts.parsed.version;
  if (
    version !== PROJECT_ENV_CONFIG_VERSION &&
    version !== PROJECT_ENV_CONFIG_VERSION_2
  ) {
    return {
      ok: false,
      error: `Env config version must be ${PROJECT_ENV_CONFIG_VERSION} or ${PROJECT_ENV_CONFIG_VERSION_2}.`,
    };
  }
  // The id is file content and is not echoed.
  const id = opts.parsed.id;
  if (version === PROJECT_ENV_CONFIG_VERSION_2 && !isProjectEnvLayerId(id)) {
    return {
      ok: false,
      error:
        'Env config version 2 needs a valid "id" (22 base64url characters).',
    };
  }

  const environment = getString(opts.parsed, "environment") ?? opts.environment;
  const secretsprovider = getString(opts.parsed, "secretsprovider");
  if (secretsprovider !== PROJECT_ENV_SECRETS_PROVIDER) {
    return {
      ok: false,
      error: `Env config secretsprovider must be "${PROJECT_ENV_SECRETS_PROVIDER}".`,
    };
  }

  const valuesRaw = getRecord(opts.parsed, "values");
  if (!valuesRaw) {
    return { ok: false, error: 'Env config "values" must be an object.' };
  }

  const values: ProjectEnvValuesByScope = {};
  for (const [scope, scopeRaw] of Object.entries(valuesRaw)) {
    if (!isValidProjectEnvScopeName({ scopeName: scope })) {
      return {
        ok: false,
        // The name is not echoed: it is file content and may hold a pasted
        // value or a line break, and this error is printed as one line.
        error:
          'Invalid env scope name; scopes must be "global" or match ^[a-z0-9][a-z0-9._-]*$.',
      };
    }
    if (!isRecord(scopeRaw)) {
      return {
        ok: false,
        error: `Env scope "${scope}" must be an object.`,
      };
    }

    const scopeValues: Record<string, ProjectEnvStoredValue> = {};
    for (const [key, valueRaw] of Object.entries(scopeRaw)) {
      if (!PROJECT_ENV_KEY_PATTERN.test(key)) {
        return {
          ok: false,
          // The scope is validated above; the key is not echoed because a
          // malformed entry may hold a pasted value.
          error: `Invalid env key in scope "${scope}"; keys must match ^[A-Z_][A-Z0-9_]*$.`,
        };
      }
      const normalizedValue = parseProjectEnvStoredValue({ valueRaw });
      if (!normalizedValue.ok) {
        return {
          ok: false,
          error: `Invalid value for "${scope}.${key}": ${normalizedValue.error}`,
        };
      }
      scopeValues[key] = normalizedValue.value;
    }
    values[scope] = scopeValues;
  }

  if (!("global" in values)) {
    values.global = {};
  }

  return {
    ok: true,
    config:
      version === PROJECT_ENV_CONFIG_VERSION_2 && isProjectEnvLayerId(id)
        ? {
            version,
            environment,
            secretsprovider: PROJECT_ENV_SECRETS_PROVIDER,
            id,
            values,
          }
        : {
            version: PROJECT_ENV_CONFIG_VERSION,
            environment,
            secretsprovider: PROJECT_ENV_SECRETS_PROVIDER,
            values,
          },
  };
}

function parseProjectEnvStoredValue(opts: {
  readonly valueRaw: unknown;
}):
  | { readonly ok: true; readonly value: ProjectEnvStoredValue }
  | { readonly ok: false; readonly error: string } {
  if (
    opts.valueRaw === null ||
    typeof opts.valueRaw === "string" ||
    typeof opts.valueRaw === "number" ||
    typeof opts.valueRaw === "boolean"
  ) {
    return { ok: true, value: opts.valueRaw };
  }

  if (isRecord(opts.valueRaw)) {
    // The two object shapes are exclusive. A reference object holds `ref`
    // and nothing else, so an entry can never be read as either.
    if (Object.hasOwn(opts.valueRaw, "ref")) {
      const ref = opts.valueRaw.ref;
      if (
        Object.keys(opts.valueRaw).length === 1 &&
        typeof ref === "string" &&
        isProjectEnvReferenceText(ref)
      ) {
        return { ok: true, value: { ref } };
      }
      return {
        ok: false,
        error:
          "an external reference must be { ref: <provider>:<reference> } with no other field",
      };
    }
    const secure = getString(opts.valueRaw, "secure");
    if (typeof secure === "string" && secure.length > 0) {
      return { ok: true, value: { secure } };
    }
  }

  return {
    ok: false,
    error:
      "expected null, a scalar, { secure: <ciphertext> } or { ref: <reference> }",
  };
}

/** Longest reference Hack stores, in UTF-8 bytes. */
const PROJECT_ENV_REFERENCE_MAX_BYTES = 1024;
const PROJECT_ENV_REFERENCE_PATTERN = /^([a-z][a-z0-9]*):\S/;
// Any C0 control character or DEL; a reference is one printable line.
const PROJECT_ENV_REFERENCE_CONTROL = /[\u0000-\u001f\u007f]/;

/**
 * Shape of a stored reference: `<provider>:<rest>`, one printable line, at
 * most 1,024 bytes. Each provider checks its own syntax before it runs.
 */
function isProjectEnvReferenceText(ref: string): boolean {
  return (
    PROJECT_ENV_REFERENCE_PATTERN.test(ref) &&
    !PROJECT_ENV_REFERENCE_CONTROL.test(ref) &&
    ref.isWellFormed() &&
    Buffer.byteLength(ref, "utf8") <= PROJECT_ENV_REFERENCE_MAX_BYTES
  );
}

/** The provider a reference names: the text before its first `:`. */
function projectEnvReferenceProvider(value: ProjectEnvReferenceValue): string {
  return value.ref.slice(0, value.ref.indexOf(":"));
}

export async function resolveProjectEnvSelection(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName?: string | null;
  readonly defaultEnv?: string | null;
}): Promise<ProjectEnvSelection> {
  const requestedEnv = opts.envName === undefined ? undefined : opts.envName;
  const defaultEnv =
    opts.defaultEnv === undefined
      ? await readProjectDefaultEnvConfig(opts)
      : opts.defaultEnv;
  const effectiveEnv = requestedEnv === undefined ? defaultEnv : requestedEnv;
  const defaultPath = resolveProjectEnvConfigPath({
    projectDir: opts.projectDir,
    envName: null,
  });
  const localDefaultPath = await resolveProjectEnvEffectiveLocalConfigPath({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: null,
  });
  const overlayPath =
    effectiveEnv === null
      ? null
      : resolveProjectEnvConfigPath({
          projectDir: opts.projectDir,
          envName: effectiveEnv,
        });
  const localOverlayPath =
    effectiveEnv === null
      ? null
      : resolveProjectEnvLocalConfigPath({
          projectDir: opts.projectDir,
          envName: effectiveEnv,
        });

  return {
    requestedEnv: requestedEnv ?? null,
    defaultEnv,
    effectiveEnv,
    defaultPath,
    overlayPath,
    overlayExists: overlayPath === null ? false : await pathExists(overlayPath),
    localDefaultPath,
    localDefaultExists: await pathExists(localDefaultPath),
    localOverlayPath,
    localOverlayExists:
      localOverlayPath === null ? false : await pathExists(localOverlayPath),
  };
}

/** Read the same ordered layers for injection and requested-key disclosure. */
/**
 * No layer exists and the caller may fall back to the legacy format. A
 * native-format project has no legacy env: with no layer yet its env is
 * empty, as its start resolves it (HACK-2904).
 */
async function noProjectEnvLayers(
  reads: readonly ({ readonly exists?: boolean } | null)[],
  projectRoot: string
): Promise<boolean> {
  return (
    !reads.some((read) => read?.exists) &&
    (await inspectProjectInputsAtRoot({ projectRoot })).kind !== "native"
  );
}

async function readProjectEnvLayers(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName?: string | null;
  readonly strictRead?: boolean;
}) {
  await assertEnvMigrationReadable(opts);
  const selection = await resolveProjectEnvSelection({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
  });

  const defaultRead = await readProjectEnvConfigFile({
    projectRoot: opts.projectRoot,
    strictRead: opts.strictRead,
    path: selection.defaultPath,
    environment: "default",
    local: false,
  });
  const overlayRead =
    selection.overlayPath === null
      ? null
      : await readProjectEnvConfigFile({
          projectRoot: opts.projectRoot,
          strictRead: opts.strictRead,
          path: selection.overlayPath,
          environment: selection.effectiveEnv ?? "default",
          local: false,
        });
  const localDefaultRead = await readProjectEnvConfigFile({
    projectRoot: opts.projectRoot,
    strictRead: opts.strictRead,
    path: selection.localDefaultPath,
    environment: "default",
    local: true,
  });
  const localOverlayRead =
    selection.localOverlayPath === null
      ? null
      : await readProjectEnvConfigFile({
          projectRoot: opts.projectRoot,
          strictRead: opts.strictRead,
          path: selection.localOverlayPath,
          environment: selection.effectiveEnv ?? "default",
          local: true,
        });

  const primaryDir = await resolvePrimaryLocalProjectDir(opts);
  const inheritedReads: ProjectEnvConfigReadResult[] = [];
  if (primaryDir !== null) {
    await assertEnvMigrationReadable({ projectRoot: dirname(primaryDir) });
    const primaryDefaultPath = await resolveProjectEnvEffectiveLocalConfigPath({
      projectRoot: dirname(primaryDir),
      projectDir: primaryDir,
      envName: null,
    });
    await assertProjectEnvLayerPath({
      projectRoot: dirname(primaryDir),
      path: primaryDefaultPath,
    });
    await validatePrimaryLocalFile(primaryDefaultPath);
    inheritedReads.push(
      await readProjectEnvConfigFile({
        projectRoot: dirname(primaryDir),
        readText: readPrimaryLocalFile,
        path: primaryDefaultPath,
        environment: "default",
        local: true,
      })
    );
    if (selection.effectiveEnv !== null) {
      const primaryOverlayPath = resolveProjectEnvLocalConfigPath({
        projectDir: primaryDir,
        envName: selection.effectiveEnv,
      });
      await assertProjectEnvLayerPath({
        projectRoot: dirname(primaryDir),
        path: primaryOverlayPath,
      });
      await validatePrimaryLocalFile(primaryOverlayPath);
      inheritedReads.push(
        await readProjectEnvConfigFile({
          projectRoot: dirname(primaryDir),
          readText: readPrimaryLocalFile,
          path: primaryOverlayPath,
          environment: selection.effectiveEnv,
          local: true,
        })
      );
    }
    for (const read of inheritedReads) {
      if (read.parseError) {
        throw new Error(`Failed to parse primary local env file: ${read.path}`);
      }
    }
  }
  // Primary local settings are live inputs, subordinate to checkout-local choices.
  const reads = [
    defaultRead,
    overlayRead,
    ...inheritedReads,
    localDefaultRead,
    localOverlayRead,
  ];
  if (await noProjectEnvLayers(reads, opts.projectRoot)) {
    return null;
  }
  for (const read of reads) {
    if (read?.parseError) {
      // The same closed, value-free line as the write path's refusal.
      throw new ClosedCliError(
        `Failed to parse ${read.path}: ${read.parseError}`
      );
    }
  }
  const envLayers = reads.map((read) => (read?.exists ? read.config : null));
  const merged = mergeProjectEnvConfigLayers({
    layers: envLayers,
    environment: selection.effectiveEnv ?? "default",
  });
  const files = [selection.defaultPath];
  if (selection.overlayPath && overlayRead?.exists) {
    files.push(selection.overlayPath);
  }
  for (const read of inheritedReads) {
    if (read.exists) {
      files.push(read.path);
    }
  }
  if (localDefaultRead.exists) {
    files.push(selection.localDefaultPath);
  }
  if (selection.localOverlayPath && localOverlayRead?.exists) {
    files.push(selection.localOverlayPath);
  }

  return { selection, envLayers, merged, files };
}

/**
 * Resolve only the requested winning entry, without decrypting unrelated values.
 * null means no modern config; { value: null } means a missing/deleted key.
 * Empty strings remain present. Reading never creates or materializes a key file.
 */
export async function resolveProjectEnvValue(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName?: string | null;
  readonly serviceNames: readonly string[];
  readonly scope?: string;
  readonly key: string;
  /**
   * Called when the winning entry is an external reference, to get its
   * value. Only this one key's reference is ever passed, so another
   * variable's unavailable reference cannot block this read. Without it, a
   * reference is refused by name.
   */
  readonly resolveReference?: (entry: {
    readonly key: string;
    readonly provider: string;
    readonly reference: string;
  }) => Promise<string>;
}): Promise<{ readonly value: string | null } | null> {
  const layers = await readProjectEnvLayers(opts);
  if (!layers) {
    return null;
  }
  const scope = normalizeProjectEnvScopeName({ scopeName: opts.scope });
  if (
    scope !== "global" &&
    !opts.serviceNames.includes(scope) &&
    !Object.hasOwn(layers.merged.values, scope)
  ) {
    throw new ClosedCliError(
      unknownProjectEnvScopeMessage({
        configuredScopes: [
          ...opts.serviceNames,
          ...Object.keys(layers.merged.values),
        ],
      })
    );
  }
  const entries = resolveEffectiveStoredEntries({
    layers: layers.envLayers,
    scopeNames: scope === "global" ? ["global"] : ["global", scope],
  });
  const entry = Object.hasOwn(entries, opts.key)
    ? entries[opts.key]
    : undefined;
  if (!entry) {
    return { value: null };
  }
  if (isProjectEnvReferenceValue(entry.value)) {
    const provider = projectEnvReferenceProvider(entry.value);
    if (!opts.resolveReference) {
      throw new ProjectEnvSourceUnavailableError([{ key: opts.key, provider }]);
    }
    return {
      value: await opts.resolveReference({
        key: opts.key,
        provider,
        reference: entry.value.ref,
      }),
    };
  }
  const keyText = isProjectEnvSecretValue(entry.value)
    ? await resolveProjectEnvKey({
        projectRoot: opts.projectRoot,
        required: true,
      })
    : null;
  return {
    value: decryptProjectEnvStoredValue({
      storedValue: entry.value,
      keyText,
      context: projectEnvValueContext(entry.layer, entry.scope, opts.key),
    }),
  };
}

type ProjectEnvResolveOptions = {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName?: string | null;
  readonly serviceNames: readonly string[];
  /**
   * `"decrypt"` (default) opens every encrypted entry and needs the project
   * env key when any exists. `"omit-without-key"` (HACK-2939) behaves the
   * same when a key is found; when none is, encrypted entries are not
   * decrypted, resolve to {@link OMITTED_ENCRYPTED_PLACEHOLDER}, and the names
   * omitted from the global and host-global env come back in
   * `omittedEncrypted`. For commands that pass no value to a new process.
   */
  readonly encrypted?: "decrypt" | "omit-without-key";
};

type ProjectEnvLayers = NonNullable<
  Awaited<ReturnType<typeof readProjectEnvLayers>>
>;

/**
 * Plan modern env bindings without acquiring a key or decrypting any value.
 * Uses the same layers and target scopes as runtime injection. Omitted envName
 * selects the configured default; null bypasses it. null output means no modern
 * config, so callers can preserve their own legacy fallback. Errors intentionally
 * omit parser diagnostics because YAML errors may include stored value excerpts.
 * Selected env layer read failures refuse; only ENOENT means an absent layer.
 * Project selection retains legacy behavior. Paths and names are private metadata,
 * not a portable public plan or an atomic snapshot of configuration inputs.
 */
export async function resolveProjectEnvMetadata(
  opts: ProjectEnvResolveOptions & { readonly fileDiagnostics?: boolean }
): Promise<ProjectEnvResolvedMetadata | null> {
  return (await readProjectEnvMetadataLayers(opts))?.metadata ?? null;
}

async function readProjectEnvMetadataLayers(
  opts: ProjectEnvResolveOptions & { readonly fileDiagnostics?: boolean }
): Promise<{
  readonly layers: ProjectEnvLayers;
  readonly metadata: ProjectEnvResolvedMetadata;
} | null> {
  try {
    const layers = await readProjectEnvLayers({
      ...opts,
      strictRead: !opts.fileDiagnostics,
    });
    return layers
      ? {
          layers,
          metadata: projectEnvProjection({
            layers,
            serviceNames: opts.serviceNames,
          }).metadata,
        }
      : null;
  } catch (error) {
    if (error instanceof EnvMigrationPendingError) {
      throw error;
    }
    if (
      opts.fileDiagnostics &&
      (error instanceof ClosedCliError || error instanceof HackCliError)
    ) {
      throw error;
    }
    throw new Error(
      "Cannot resolve project env metadata: selected configuration is invalid or unreadable."
    );
  }
}

/**
 * Metadata plus plaintext values for one scope from one read of the selected
 * layers (HACK-2287, R25). `plaintextValues` holds only winning entries
 * stored as plaintext: a secret entry is never decrypted, never returned,
 * and no key is acquired, so the result is safe to print to a pipe.
 * The scope follows `selectProjectEnvMetadata` (global, or global plus one
 * service scope). Null means no modern config.
 */
export async function resolveProjectEnvMetadataWithPlaintext(
  opts: ProjectEnvResolveOptions & {
    readonly fileDiagnostics?: boolean;
    readonly scope: string;
  }
): Promise<{
  readonly metadata: ProjectEnvResolvedMetadata;
  readonly plaintextValues: Readonly<Record<string, string>>;
} | null> {
  const read = await readProjectEnvMetadataLayers(opts);
  if (read === null) {
    return null;
  }
  const scope = normalizeProjectEnvScopeName({ scopeName: opts.scope });
  const entries = resolveEffectiveStoredEntries({
    layers: read.layers.envLayers,
    scopeNames: scope === "global" ? ["global"] : ["global", scope],
  });
  const plaintextValues: Record<string, string> = {};
  for (const [key, entry] of Object.entries(entries)) {
    // A reference is not plain text: neither it nor its value is listed.
    if (!isProjectEnvSensitiveValue(entry.value)) {
      plaintextValues[key] = String(entry.value);
    }
  }
  return { metadata: read.metadata, plaintextValues };
}

/** One overlay of a project's env config (HACK-2287, R24). Paths are absolute. */
export type ProjectEnvOverlayEntry = {
  readonly name: string;
  /** Committed layer, `.hack/hack.env.<name>.yaml`. */
  readonly path: string;
  readonly exists: boolean;
  /** Machine-local layer, `.hack/hack.env.<name>.local.yaml` (never committed). */
  readonly localPath: string;
  readonly localExists: boolean;
  /**
   * In a linked worktree that inherits local inputs, the primary checkout's
   * machine-local layer for this overlay, which `--env <name>` also reads.
   * Null when nothing is inherited.
   */
  readonly inheritedLocalPath: string | null;
  readonly inheritedLocalExists: boolean;
  /** The overlay `hack` selects when `--env` is omitted. */
  readonly isDefault: boolean;
};

async function listOverlayLayerEntryNames(
  projectDir: string
): Promise<string[]> {
  try {
    return (
      (await readdir(projectDir, { withFileTypes: true }))
        // Regular files and in-project symlinks, which layer reads support
        // (and refuse when they lead elsewhere); never directories.
        .filter((entry) => entry.isFile() || entry.isSymbolicLink())
        .map((entry) => entry.name)
    );
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return [];
    }
    throw error;
  }
}

/** Overlay names with a machine-local layer among `entries`. */
function localOverlayLayerNames(entries: readonly string[]): string[] {
  const localSuffix = `.${PROJECT_ENV_LOCAL_SEGMENT}${PROJECT_ENV_CONFIG_FILENAME_SUFFIX}`;
  return entries
    .filter(
      (name) =>
        name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        name.endsWith(localSuffix)
    )
    .map((name) =>
      name.slice(PROJECT_ENV_CONFIG_FILENAME_PREFIX.length, -localSuffix.length)
    )
    .filter(
      (name) =>
        name.length > 0 &&
        name !== "default" &&
        name !== PROJECT_ENV_LOCAL_SEGMENT
    );
}

/**
 * Every overlay a project has: each committed `hack.env.<name>.yaml`, each
 * overlay that exists only as its machine-local layer, and the configured
 * default overlay even when it has no file yet. In a linked worktree that
 * inherits local inputs, overlays that exist only as the primary checkout's
 * machine-local layer are included too, by the same inheritance rule runtime
 * reads use. Layers may be regular files
 * or in-project symlinks (`exists` reports the entry; a read checks where it
 * leads). Base layers (`default`, the bare local file) are not overlays.
 * Names that the `--env` grammar cannot select are left out. Sorted by name;
 * names only, never values.
 */
export async function listProjectEnvOverlays(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly primaryDir?: string | null;
  readonly defaultEnv?: string | null;
}): Promise<readonly ProjectEnvOverlayEntry[]> {
  const localSuffix = `.${PROJECT_ENV_LOCAL_SEGMENT}`;
  const entries = await listOverlayLayerEntryNames(opts.projectDir);
  // Best effort, like the rest of this listing: an inheritance that cannot
  // be resolved adds no names (runtime reads report it).
  const primaryDir =
    opts.primaryDir === undefined
      ? await resolvePrimaryLocalProjectDir(opts).catch(() => null)
      : opts.primaryDir;
  const inheritedNames =
    primaryDir === null
      ? []
      : localOverlayLayerNames(
          await listOverlayLayerEntryNames(primaryDir).catch(() => [])
        );
  const committed = await listProjectEnvOverlayNames({
    projectDir: opts.projectDir,
  }).catch(() => [] as readonly string[]);
  const layerNames = entries
    .filter(
      (name) =>
        name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
    )
    .map((name) =>
      name.slice(
        PROJECT_ENV_CONFIG_FILENAME_PREFIX.length,
        -PROJECT_ENV_CONFIG_FILENAME_SUFFIX.length
      )
    );
  // `<name>.local` is a machine-local layer; bare `local` is the local base.
  const discovered = layerNames
    .map((name) =>
      name.endsWith(localSuffix) ? name.slice(0, -localSuffix.length) : name
    )
    .filter(
      (name) =>
        name.length > 0 &&
        name !== "default" &&
        name !== PROJECT_ENV_LOCAL_SEGMENT
    );
  const defaultEnv =
    opts.defaultEnv === undefined
      ? await readProjectDefaultEnvConfig(opts)
      : opts.defaultEnv;
  const names = new Set<string>([
    ...committed,
    ...discovered,
    ...inheritedNames,
    ...(defaultEnv === null ? [] : [defaultEnv]),
  ]);
  const overlays: ProjectEnvOverlayEntry[] = [];
  for (const name of [...names].sort((left, right) =>
    left.localeCompare(right)
  )) {
    if (parseEnvConfigSelection(name) !== name) {
      continue;
    }
    const path = resolveProjectEnvConfigPath({
      projectDir: opts.projectDir,
      envName: name,
    });
    const localPath = resolveProjectEnvLocalConfigPath({
      projectDir: opts.projectDir,
      envName: name,
    });
    const inheritedLocalPath =
      primaryDir === null
        ? null
        : resolveProjectEnvLocalConfigPath({
            projectDir: primaryDir,
            envName: name,
          });
    overlays.push({
      name,
      path,
      exists: (await lstat(path).catch(() => null)) !== null,
      localPath,
      localExists: (await lstat(localPath).catch(() => null)) !== null,
      inheritedLocalPath,
      inheritedLocalExists:
        inheritedLocalPath !== null &&
        (await lstat(inheritedLocalPath).catch(() => null)) !== null,
      isDefault: name === defaultEnv,
    });
  }
  return overlays;
}

/** Fixed refusal for `hack env overlay add`; names the grammar, not the argument. */
export const PROJECT_ENV_OVERLAY_NAME_INVALID_MESSAGE = `Invalid overlay name. Overlay names must match ^[a-z0-9]+(-[a-z0-9]+)*$; base, default, none and ${PROJECT_ENV_LOCAL_SEGMENT} are reserved.`;

export class ProjectEnvOverlayExistsError extends HackCliError {
  readonly path: string;

  /** `afterMigration`: a legacy env migration in the same command wrote files. */
  constructor(path: string, opts: { readonly afterMigration?: boolean } = {}) {
    super({
      code: "E_PATH_CONFLICT",
      message: opts.afterMigration
        ? `Overlay already exists: ${path}. The legacy env migration ran first; no overlay was created.`
        : `Overlay already exists: ${path}. Nothing was changed.`,
    });
    this.name = "ProjectEnvOverlayExistsError";
    this.path = path;
  }
}

/**
 * Create an empty committed overlay layer, `.hack/hack.env.<name>.yaml`
 * (HACK-2287, R27), the way `hack env set --env <name>` would first write it:
 * the same layer path checks, layer lock, YAML header and default file mode.
 * Refuses an existing layer of any type and never overwrites. Makes sure
 * `.hack/.gitignore` ignores the overlay's machine-local layer, and reports
 * whether git ignores each path (null when git cannot say).
 */
export async function createProjectEnvOverlay(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly name: string;
}): Promise<{
  readonly overlay: ProjectEnvOverlayEntry;
  readonly committedIgnored: boolean | null;
  readonly localIgnored: boolean | null;
}> {
  if (
    parseEnvConfigSelection(opts.name) !== opts.name ||
    opts.name === PROJECT_ENV_LOCAL_SEGMENT
  ) {
    throw new ClosedCliError(PROJECT_ENV_OVERLAY_NAME_INVALID_MESSAGE);
  }
  await assertEnvLayerProjectDirectory({ projectDir: opts.projectDir });
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  const path = resolveProjectEnvConfigPath({
    projectDir: opts.projectDir,
    envName: opts.name,
  });
  await assertProjectEnvLayerPath({ projectRoot: opts.projectRoot, path });
  await withEnvLayerLock({
    layerPath: path,
    run: async () => {
      if (await lstat(path).catch(() => null)) {
        throw new ProjectEnvOverlayExistsError(path);
      }
      await ensureHackDirGitignoreForLocalEnvWrite({
        projectDir: opts.projectDir,
      });
      try {
        await writeProjectEnvConfigFile({
          projectRoot: opts.projectRoot,
          path,
          config: defaultProjectEnvConfig({ environment: opts.name }),
          expectedExisting: null,
        });
      } catch (error) {
        if (error instanceof AtomicWriteConflictError) {
          throw new ProjectEnvOverlayExistsError(path);
        }
        throw error;
      }
    },
  });
  const overlay = (await listProjectEnvOverlays(opts)).find(
    (entry) => entry.name === opts.name
  );
  if (!overlay) {
    throw new ClosedCliError(
      `Created ${path}, but it is not listed as an overlay. Run hack env overlay list to inspect.`
    );
  }
  const localPath = overlay.localPath;
  const [committedIgnored, localIgnored] = await Promise.all([
    isGitIgnoredProjectEnvPath({ projectRoot: opts.projectRoot, path }),
    isGitIgnoredProjectEnvPath({
      projectRoot: opts.projectRoot,
      path: localPath,
    }),
  ]);
  return { overlay, committedIgnored, localIgnored };
}

export type NativeProjectEnvHostTargets = {
  readonly includeDefault: boolean;
  readonly workloadNames: readonly string[];
};

type EnvTargetMetadata = Readonly<
  Record<string, { readonly scope: string; readonly secret: boolean }>
>;

export type NativeProjectEnvHostMetadata = {
  readonly default?: EnvTargetMetadata;
  readonly workloads: Readonly<Record<string, EnvTargetMetadata>>;
};

/** Native planning carries names and winning scope/secret flags, never stored values. */
export type NativeProjectEnvMetadata = {
  readonly overlay: string | null;
  readonly overlayExists: boolean;
  readonly effectiveMetadata: EffectiveEnvMetadata;
  readonly unknownScopes: readonly string[];
  readonly hostMetadata?: NativeProjectEnvHostMetadata;
};

export type NativeProjectEnvSelectionOptions = {
  readonly projectRoot: string;
  readonly overlay: string | null;
  readonly inheritLocal: boolean;
  readonly declaredWorkloadNames: readonly string[];
  readonly hostTargets?: NativeProjectEnvHostTargets;
  readonly signal?: AbortSignal;
};

type NativeEnvTargetValues = Readonly<Record<string, string>>;

/** Values are private execution inputs; callers must never serialize them into plans or diagnostics. */
export type NativeProjectEnvResolvedConfig = NativeProjectEnvMetadata & {
  readonly globalEnv: NativeEnvTargetValues;
  readonly workloadEnv: Readonly<Record<string, NativeEnvTargetValues>>;
  readonly hostValues?: {
    readonly default?: NativeEnvTargetValues;
    readonly workloads: Readonly<Record<string, NativeEnvTargetValues>>;
  };
};

/** Private in-process execution capability; only its names-only metadata is serializable. */
export type NativeProjectEnvExecutionAcquisition = {
  readonly metadata: NativeProjectEnvMetadata;
  readonly resolveValues: (opts?: {
    readonly signal?: AbortSignal;
  }) => Promise<NativeProjectEnvResolvedConfig>;
  readonly assertFresh: (
    selection: NativeProjectEnvSelectionOptions
  ) => Promise<void>;
};

const legacyAdoptionEnvRevisions = new WeakMap<
  NativeProjectEnvExecutionAcquisition,
  string
>();
const PRIVATE_ENV_REVISION = /^[a-f0-9]{64}$/;

/** Private durable owner only. This is the revision of the initial metadata/value acquisition, never a report field. */
export function privateLegacyAdoptionEnvRevision(
  acquisition: NativeProjectEnvExecutionAcquisition
): string {
  const revision = legacyAdoptionEnvRevisions.get(acquisition);
  if (!revision) {
    throw redactLegacyAdoptionEnvError(undefined);
  }
  return revision;
}

/**
 * Raw-only saved-generation check through the identical bounded layer selector.
 * The durable owner must first verify its original source/checkout proof and
 * supply the root checker. This returns names-only metadata, never bytes, digest or values, and
 * never resolves a key or grants value-delivery/execution authority.
 */
export async function assertSavedLegacyAdoptionEnvRevision(opts: {
  readonly selection: NativeProjectEnvSelectionOptions;
  readonly revision: string;
  readonly inputOwner: ExplicitManagedEnvInputOwner;
}): Promise<NativeProjectEnvMetadata> {
  try {
    const { revision, selection: suppliedSelection, inputOwner } = opts;
    if (typeof revision !== "string" || !PRIVATE_ENV_REVISION.test(revision)) {
      throw nativeEnvRevisionError();
    }
    const selection = snapshotNativeEnvSelection(suppliedSelection);
    const recorded = nativeEnvRevisionRecorder();
    const selected = await readNativeProjectEnvSelection(
      selection,
      recorded.onAcquired,
      inputOwner
    );
    if (recorded.finish(selection, selected) !== revision) {
      throw nativeEnvRevisionError();
    }
    return readonlyNativeEnvMetadata(selected.metadata);
  } catch (error: unknown) {
    throw redactLegacyAdoptionEnvError(error);
  }
}

function nativeEnvRevisionError(): Error {
  return new Error(
    "Cannot use native managed env values: selected inputs changed or could not be rechecked; values omitted."
  );
}

function nativeEnvValuesError(): Error {
  return new Error(
    "Cannot resolve native managed env values: selected inputs or decryption key are missing, invalid, unreadable, unstable or oversized; values omitted."
  );
}

const NATIVE_ENV_DIAGNOSTIC_PROPERTY = "diagnosticCause";
const NATIVE_ENV_DIAGNOSTIC_NAME = /^[A-Za-z][A-Za-z0-9]{0,63}$/;
const NATIVE_ENV_DIAGNOSTIC_CODE = /^[A-Z][A-Z0-9_]{0,63}$/;
const NATIVE_ENV_DIAGNOSTIC =
  /^[A-Za-z][A-Za-z0-9]{0,63}(?::[A-Z][A-Z0-9_]{0,63})?$/;

/**
 * Closed metadata refusal. It keeps only a value-free diagnostic of what failed:
 * the underlying error's class name and identifier-shaped code (for example
 * `HackCliError:E_CONFIG_INVALID` or `Error:ENOENT`), never its message, paths,
 * bytes or values. The diagnostic is a non-enumerable own property rather than
 * `cause`, so serializers, reports and the public message stay unchanged.
 */
function nativeEnvMetadataError(diagnostic = "NativeEnvMetadataError"): Error {
  const refusal = new Error(
    "Cannot resolve native managed env metadata: selected inputs are invalid, unreadable, unstable or oversized; values omitted."
  );
  Object.defineProperty(refusal, NATIVE_ENV_DIAGNOSTIC_PROPERTY, {
    value: diagnostic,
    enumerable: false,
  });
  return refusal;
}

/** Refuse with the cause's value-free diagnostic; a nested refusal keeps its own. */
function nativeEnvMetadataRefusal(cause: unknown): Error {
  return nativeEnvMetadataError(
    nativeEnvMetadataDiagnostic(cause) ?? valueFreeErrorDiagnostic(cause)
  );
}

function valueFreeErrorDiagnostic(error: unknown): string {
  if (!(error instanceof Error)) {
    return error === null ? "null" : typeof error;
  }
  const name = NATIVE_ENV_DIAGNOSTIC_NAME.test(error.name)
    ? error.name
    : "Error";
  const code: unknown = Reflect.get(error, "code");
  return typeof code === "string" && NATIVE_ENV_DIAGNOSTIC_CODE.test(code)
    ? `${name}:${code}`
    : name;
}

/**
 * Read the value-free diagnostic of a native metadata refusal, for tests and
 * debugging. Returns undefined for any other error or a malformed diagnostic.
 */
export function nativeEnvMetadataDiagnostic(
  error: unknown
): string | undefined {
  if (!(error instanceof Error)) {
    return undefined;
  }
  const diagnostic: unknown = Reflect.get(
    error,
    NATIVE_ENV_DIAGNOSTIC_PROPERTY
  );
  return typeof diagnostic === "string" &&
    NATIVE_ENV_DIAGNOSTIC.test(diagnostic)
    ? diagnostic
    : undefined;
}

function validateNativeHostTargets(
  value: unknown,
  declaredWorkloadNames: readonly string[]
): NativeProjectEnvHostTargets | undefined {
  if (value === undefined) {
    return undefined;
  }
  if (
    !isRecord(value) ||
    typeof value.includeDefault !== "boolean" ||
    !Array.isArray(value.workloadNames)
  ) {
    throw nativeEnvMetadataError();
  }
  const declared = new Set(declaredWorkloadNames);
  const names: string[] = [];
  const seen = new Set<string>();
  for (const name of value.workloadNames) {
    if (
      typeof name !== "string" ||
      !NATIVE_ENV_WORKLOAD_PATTERN.test(name) ||
      !declared.has(name) ||
      seen.has(name)
    ) {
      throw nativeEnvMetadataError();
    }
    names.push(name);
    seen.add(name);
  }
  return { includeDefault: value.includeDefault, workloadNames: names };
}

/** Resolve only selected host baselines; scope precedence remains owned by the shared projection. */
function projectNativeHostMetadata(opts: {
  readonly targets: NativeProjectEnvHostTargets;
  readonly envLayers: readonly (ProjectEnvConfig | null)[];
  readonly projection: ReturnType<typeof projectEnvScopeProjection>;
  readonly guestResult: NativeProjectEnvMetadata;
  readonly signal?: AbortSignal;
}): NativeProjectEnvHostMetadata {
  const workloads: Record<string, EnvTargetMetadata> = {};
  let defaultMetadata: EnvTargetMetadata | undefined;
  // Charge the envelope and each returned map, including duplicate default/workload
  // baselines. Never build all host maps and then discover that expansion is too large.
  let bytes = Buffer.byteLength(
    JSON.stringify({ ...opts.guestResult, hostMetadata: { workloads: {} } })
  );
  const acquire = (name: string, scopeNames: readonly string[]) => {
    checkNativeEnvCancellation(opts.signal);
    const metadata = resolveMetadata({ layers: opts.envLayers, scopeNames });
    bytes += Buffer.byteLength(JSON.stringify({ [name]: metadata }));
    if (bytes > NATIVE_CONFIG_INPUT_LIMIT) {
      throw nativeEnvMetadataError();
    }
    return metadata;
  };
  if (opts.targets.includeDefault) {
    defaultMetadata = acquire("default", opts.projection.globalHostScopeNames);
  }
  const scopeNamesByWorkload = new Map(
    opts.projection.serviceTargets.map((target) => [
      target.serviceName,
      target.hostScopeNames,
    ])
  );
  for (const name of opts.targets.workloadNames) {
    const scopeNames = scopeNamesByWorkload.get(name);
    if (!scopeNames) {
      throw nativeEnvMetadataError();
    }
    workloads[name] = acquire(name, scopeNames);
  }
  return {
    ...(defaultMetadata === undefined ? {} : { default: defaultMetadata }),
    workloads,
  };
}

function checkNativeEnvCancellation(signal?: AbortSignal): void {
  if (signal?.aborted) {
    throw new NativeConfigCompilerError(
      "E_COMPILER_CANCELLED",
      "Native managed env acquisition was cancelled."
    );
  }
}

/** Only the managed-env owner may observe these private acquired bytes. */
type NativeEnvAcquisitionObserver = (input: {
  readonly projectRoot: string;
  readonly filename: string;
  readonly bytes: Uint8Array | undefined;
}) => void;

type ExplicitManagedEnvInputOwner = {
  readonly assertRoot: (opts: {
    readonly projectRoot: string;
    readonly signal?: AbortSignal;
  }) => Promise<void>;
  readonly acquireFile: (opts: {
    readonly projectRoot: string;
    readonly filename: string;
    readonly signal?: AbortSignal;
  }) => Promise<Uint8Array | undefined>;
};
const nativeManagedEnvInputOwner: ExplicitManagedEnvInputOwner = {
  assertRoot: assertNativeProjectInputRoot,
  acquireFile: acquireNativeManagedEnvFile,
};

async function readNativeEnvLayer(opts: {
  readonly projectRoot: string;
  readonly filename: string;
  readonly environment: string;
  /** The placement this layer is selected with. */
  readonly local: boolean;
  readonly signal?: AbortSignal;
  readonly onAcquired?: NativeEnvAcquisitionObserver;
  readonly inputOwner?: ExplicitManagedEnvInputOwner;
}): Promise<ProjectEnvConfig | null> {
  const bytes = await (
    opts.inputOwner ?? nativeManagedEnvInputOwner
  ).acquireFile(opts);
  checkNativeEnvCancellation(opts.signal);
  opts.onAcquired?.({
    projectRoot: opts.projectRoot,
    filename: opts.filename,
    bytes,
  });
  if (bytes === undefined) {
    return null;
  }
  // v2 values are bound to the layer's label: its file name and placement.
  return labelProjectEnvLayer(
    parseNativeEnvLayer({ bytes, environment: opts.environment }),
    opts.filename,
    opts.local
  );
}

function parseNativeEnvLayer(opts: {
  readonly bytes: Uint8Array;
  readonly environment: string;
}): ProjectEnvConfig {
  const text = new TextDecoder("utf-8", { fatal: true }).decode(opts.bytes);
  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    throw new SyntaxError(envParseDiagnostic({ format: "YAML", text }));
  }
  const result = parseProjectEnvConfig({
    parsed,
    environment: opts.environment,
  });
  if (!result.ok) {
    throw nativeEnvMetadataError();
  }
  return result.config;
}

/** Preserve tracked local-overlay compatibility without reading legacy policy. */
async function readNativeLocalBase(opts: {
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
  readonly onAcquired?: NativeEnvAcquisitionObserver;
  readonly inputOwner?: ExplicitManagedEnvInputOwner;
}): Promise<ProjectEnvConfig | null> {
  const bytes = await (
    opts.inputOwner ?? nativeManagedEnvInputOwner
  ).acquireFile({
    ...opts,
    filename: "hack.env.local.yaml",
  });
  opts.onAcquired?.({
    projectRoot: opts.projectRoot,
    filename: "hack.env.local.yaml",
    bytes,
  });
  if (bytes === undefined) {
    return null;
  }
  const tracked = await isNativeManagedLocalTracked(opts);
  const local =
    tracked === true
      ? null
      : labelProjectEnvLayer(
          parseNativeEnvLayer({ bytes, environment: "default" }),
          "hack.env.local.yaml",
          // Returned only as the machine-local base layer.
          true
        );
  if (tracked ?? local?.environment === "local") {
    return await readNativeEnvLayer({
      ...opts,
      filename: "hack.env.default.local.yaml",
      environment: "default",
      local: true,
    });
  }
  return local;
}

/**
 * Resolve an explicit native selection through the existing managed-env owner.
 * Does not read legacy policy/defaults, dotenv, keys, or decrypt stored entries.
 * Only missing files are optional; selected files are bounded stable regular
 * files in unredirected native roots. This is not an atomic multi-file snapshot.
 * Unknown scopes remain names for diagnostics, not authorized workload targets.
 * Optional host targets select declared workloads, never host-process names.
 * Only requested host baselines are allocated, under a combined output budget.
 */
async function readNativeProjectEnvSelection(
  opts: NativeProjectEnvSelectionOptions,
  onAcquired?: NativeEnvAcquisitionObserver,
  inputOwner: ExplicitManagedEnvInputOwner = nativeManagedEnvInputOwner
) {
  await assertEnvMigrationReadable(opts);
  checkNativeEnvCancellation(opts.signal);
  const overlayName = opts.overlay;
  const inheritLocal = opts.inheritLocal;
  const declaredWorkloadNames = [...opts.declaredWorkloadNames];
  if (
    overlayName !== null &&
    (typeof overlayName !== "string" ||
      !NATIVE_ENV_OVERLAY_PATTERN.test(overlayName))
  ) {
    throw nativeEnvMetadataError();
  }
  const hostTargets = validateNativeHostTargets(
    opts.hostTargets,
    declaredWorkloadNames
  );
  const projectRoot = resolve(opts.projectRoot);
  await inputOwner.assertRoot({ projectRoot, signal: opts.signal });
  let primaryRoot: string | null = null;
  if (shouldInheritPrimaryLocalInputs({ inheritLocal })) {
    primaryRoot = await resolveVerifiedPrimaryWorktreeRoot({
      projectRoot,
      signal: opts.signal,
    });
    if (primaryRoot) {
      await assertEnvMigrationReadable({ projectRoot: primaryRoot });
      await inputOwner.assertRoot({
        projectRoot: primaryRoot,
        signal: opts.signal,
      });
    }
  }
  const read = (root: string, envName: string | null, local: boolean) => {
    const projectDir = resolve(root, HACK_PROJECT_DIR_PRIMARY);
    return readNativeEnvLayer({
      projectRoot: root,
      filename: basename(
        local
          ? resolveProjectEnvLocalConfigPath({ projectDir, envName })
          : resolveProjectEnvConfigPath({ projectDir, envName })
      ),
      environment: envName ?? "default",
      local,
      signal: opts.signal,
      onAcquired,
      inputOwner,
    });
  };
  const base = await read(projectRoot, null, false);
  const overlay =
    overlayName === null ? null : await read(projectRoot, overlayName, false);
  const envLayers = [
    base,
    overlay,
    primaryRoot
      ? await readNativeLocalBase({
          projectRoot: primaryRoot,
          signal: opts.signal,
          onAcquired,
          inputOwner,
        })
      : null,
    primaryRoot && overlayName !== null
      ? await read(primaryRoot, overlayName, true)
      : null,
    await readNativeLocalBase({
      projectRoot,
      signal: opts.signal,
      onAcquired,
      inputOwner,
    }),
    overlayName === null ? null : await read(projectRoot, overlayName, true),
  ];
  const merged = mergeProjectEnvConfigLayers({
    layers: envLayers,
    environment: overlayName ?? "default",
  });
  const projection = projectEnvScopeProjection({
    layers: { envLayers, merged },
    serviceNames: declaredWorkloadNames,
    metadataByteLimit: NATIVE_CONFIG_INPUT_LIMIT,
    includeHostMetadata: false,
  });
  const guestResult: NativeProjectEnvMetadata = {
    overlay: overlayName,
    overlayExists: overlay !== null,
    effectiveMetadata: envLayers.some((layer) => layer !== null)
      ? projection.metadata.effectiveMetadata
      : {},
    unknownScopes: projection.metadata.unknownScopes,
  };
  const result: NativeProjectEnvMetadata =
    hostTargets === undefined
      ? guestResult
      : {
          ...guestResult,
          hostMetadata: projectNativeHostMetadata({
            targets: hostTargets,
            envLayers,
            projection,
            guestResult,
            signal: opts.signal,
          }),
        };
  if (Buffer.byteLength(JSON.stringify(result)) > NATIVE_CONFIG_INPUT_LIMIT) {
    throw nativeEnvMetadataError();
  }
  await inputOwner.assertRoot({ projectRoot, signal: opts.signal });
  if (primaryRoot) {
    await inputOwner.assertRoot({
      projectRoot: primaryRoot,
      signal: opts.signal,
    });
  }
  checkNativeEnvCancellation(opts.signal);
  return {
    projectRoot,
    primaryRoot,
    envLayers,
    projection,
    metadata: result,
    declaredWorkloadNames,
    hostTargets,
    inputOwner,
  };
}

/** Resolve native names and winning scope/secret flags without acquiring any key or decrypting values. */
export async function resolveProjectEnvMetadataForNativeSelection(
  opts: NativeProjectEnvSelectionOptions
): Promise<NativeProjectEnvMetadata> {
  try {
    return (await readNativeProjectEnvSelection(opts)).metadata;
  } catch (error: unknown) {
    if (error instanceof EnvMigrationPendingError) {
      throw error;
    }
    if (
      error instanceof NativeConfigCompilerError &&
      error.code === "E_COMPILER_CANCELLED"
    ) {
      throw error;
    }
    throw nativeEnvMetadataRefusal(error);
  }
}

/**
 * Deliver values for an explicit native selection through the managed-env owner.
 * Shares bounded layer acquisition and scope precedence with metadata planning;
 * does not read legacy config/defaults, dotenv or materialized state. Only declared
 * workloads and requested host baselines receive values. Reads never create keys.
 * Acquisition is not an atomic execution-admission fence: callers own that fence
 * and the lifetime and disclosure protection of these private execution inputs.
 */
export async function resolveProjectEnvConfigForNativeSelection(
  opts: NativeProjectEnvSelectionOptions
): Promise<NativeProjectEnvResolvedConfig> {
  try {
    return await resolveNativeProjectEnvValues({
      selected: await readNativeProjectEnvSelection(opts),
      signal: opts.signal,
    });
  } catch (error: unknown) {
    if (
      error instanceof EnvMigrationPendingError ||
      // Names and providers only; the caller needs it to say what to fix.
      error instanceof ProjectEnvSourceUnavailableError
    ) {
      throw error;
    }
    if (
      error instanceof NativeConfigCompilerError &&
      error.code === "E_COMPILER_CANCELLED"
    ) {
      throw error;
    }
    throw nativeEnvValuesError();
  }
}

async function resolveNativeProjectEnvValues(opts: {
  readonly selected: Awaited<ReturnType<typeof readNativeProjectEnvSelection>>;
  readonly signal?: AbortSignal;
}): Promise<NativeProjectEnvResolvedConfig> {
  try {
    const { selected } = opts;
    const scopes = new Map(
      selected.projection.serviceTargets.map((target) => [
        target.serviceName,
        target,
      ])
    );
    const guestTargets = selected.declaredWorkloadNames.map((name) => {
      if (!NATIVE_ENV_WORKLOAD_PATTERN.test(name)) {
        throw nativeEnvValuesError();
      }
      const target = scopes.get(name);
      if (!target) {
        throw nativeEnvValuesError();
      }
      return target;
    });
    const requestedScopes = [
      ["global"],
      ...guestTargets.map((target) => target.composeScopeNames),
      ...(selected.hostTargets?.includeDefault
        ? [selected.projection.globalHostScopeNames]
        : []),
      ...(selected.hostTargets?.workloadNames ?? []).map((name) => {
        const target = scopes.get(name);
        if (!target) {
          throw nativeEnvValuesError();
        }
        return target.hostScopeNames;
      }),
    ];
    // Before the key is read or any value is opened, and across every
    // requested map, so the refusal names them all.
    assertNoWinningExternalEntries({
      layers: selected.envLayers,
      scopeSets: requestedScopes,
    });
    const required = requestedScopes.some((scopeNames) =>
      Object.values(
        resolveEffectiveStoredEntries({
          layers: selected.envLayers,
          scopeNames,
        })
      ).some((entry) => isProjectEnvSecretValue(entry.value))
    );
    const keyText = required
      ? await resolveProjectEnvKey({
          projectRoot: selected.projectRoot,
          required: true,
          nativeSelection: { signal: opts.signal },
        })
      : null;
    const workloadEnv: Record<string, NativeEnvTargetValues> = {};
    let bytes = Buffer.byteLength(
      JSON.stringify({
        ...selected.metadata,
        globalEnv: {},
        workloadEnv: {},
        ...(selected.hostTargets ? { hostValues: { workloads: {} } } : {}),
      })
    );
    const values = (name: string, scopeNames: readonly string[]) => {
      checkNativeEnvCancellation(opts.signal);
      const result: Record<string, string> = {};
      bytes += Buffer.byteLength(JSON.stringify({ [name]: {} }));
      const entries = resolveEffectiveStoredEntries({
        layers: selected.envLayers,
        scopeNames,
      });
      const external = externalEntryNames(entries);
      if (external.length > 0) {
        throw new ProjectEnvSourceUnavailableError(external);
      }
      for (const [key, entry] of Object.entries(entries)) {
        checkNativeEnvCancellation(opts.signal);
        const value = decryptProjectEnvStoredValue({
          storedValue: entry.value,
          keyText,
          context: projectEnvValueContext(entry.layer, entry.scope, key),
        });
        bytes += Buffer.byteLength(JSON.stringify({ [key]: value }));
        if (bytes > NATIVE_CONFIG_INPUT_LIMIT) {
          throw nativeEnvValuesError();
        }
        result[key] = value;
      }
      if (bytes > NATIVE_CONFIG_INPUT_LIMIT) {
        throw nativeEnvValuesError();
      }
      return result;
    };
    const globalEnv = values("globalEnv", ["global"]);
    for (const target of guestTargets) {
      workloadEnv[target.serviceName] = values(
        target.serviceName,
        target.composeScopeNames
      );
    }
    const hostValues = resolveNativeHostValues({
      targets: selected.hostTargets,
      projection: selected.projection,
      values,
    });
    await selected.inputOwner.assertRoot({
      projectRoot: selected.projectRoot,
      signal: opts.signal,
    });
    if (selected.primaryRoot) {
      await selected.inputOwner.assertRoot({
        projectRoot: selected.primaryRoot,
        signal: opts.signal,
      });
    }
    checkNativeEnvCancellation(opts.signal);
    return {
      ...selected.metadata,
      globalEnv,
      workloadEnv,
      ...(hostValues === undefined ? {} : { hostValues }),
    };
  } catch (error: unknown) {
    if (
      error instanceof NativeConfigCompilerError &&
      error.code === "E_COMPILER_CANCELLED"
    ) {
      throw error;
    }
    // Names and providers only, so it passes through as it is.
    if (error instanceof ProjectEnvSourceUnavailableError) {
      throw error;
    }
    throw nativeEnvValuesError();
  }
}

function snapshotNativeEnvSelection(
  opts: NativeProjectEnvSelectionOptions
): NativeProjectEnvSelectionOptions {
  const declaredWorkloadNames = Object.freeze([...opts.declaredWorkloadNames]);
  const targets = validateNativeHostTargets(
    opts.hostTargets,
    declaredWorkloadNames
  );
  return Object.freeze({
    projectRoot: resolve(opts.projectRoot),
    overlay: opts.overlay,
    inheritLocal: opts.inheritLocal,
    declaredWorkloadNames,
    signal: opts.signal,
    ...(targets === undefined
      ? {}
      : {
          hostTargets: Object.freeze({
            includeDefault: targets.includeDefault,
            workloadNames: Object.freeze([...targets.workloadNames]),
          }),
        }),
  });
}

/** Fingerprints remain inside this owner; no digest is placed on a public object. */
function nativeEnvRevisionRecorder() {
  const revision = createHash("sha256");
  const onAcquired: NativeEnvAcquisitionObserver = ({
    projectRoot,
    filename,
    bytes,
  }) => {
    revision
      .update(JSON.stringify([projectRoot, filename, bytes?.length ?? null]))
      .update("\0");
    if (bytes !== undefined) {
      revision.update(bytes);
    }
    revision.update("\0");
  };
  const finish = (
    selection: NativeProjectEnvSelectionOptions,
    selected: Awaited<ReturnType<typeof readNativeProjectEnvSelection>>
  ) => {
    revision.update(
      JSON.stringify({
        projectRoot: selected.projectRoot,
        primaryRoot: selected.primaryRoot,
        overlay: selection.overlay,
        inheritLocal: selection.inheritLocal,
        declaredWorkloadNames: selection.declaredWorkloadNames,
        hostTargets: selection.hostTargets ?? null,
      })
    );
    return revision.digest("hex");
  };
  return { onAcquired, finish };
}

/** Freeze only owner-created acyclic metadata/value objects, never caller inputs. */
function freezeNativeEnvOwnedValue(value: unknown): void {
  if (!(isRecord(value) || Array.isArray(value))) {
    return;
  }
  for (const entry of Object.values(value)) {
    freezeNativeEnvOwnedValue(entry);
  }
  Object.freeze(value);
}

function readonlyNativeEnvMetadata(
  metadata: NativeProjectEnvMetadata
): NativeProjectEnvMetadata {
  const result = structuredClone(metadata);
  freezeNativeEnvOwnedValue(result);
  return result;
}

function redactNativeEnvRevisionError(error: unknown): Error {
  if (error instanceof ProjectEnvSourceUnavailableError) {
    return error;
  }
  return error instanceof NativeConfigCompilerError &&
    error.code === "E_COMPILER_CANCELLED"
    ? error
    : nativeEnvRevisionError();
}

/**
 * Acquire one private env generation for metadata planning and later value delivery.
 * Raw bytes, missing-file presence and selected roots/targets are bound privately;
 * metadata and values come from the same bounded acquisition. Methods are omitted
 * from enumeration and JSON. Call assertFresh with the current validated selection
 * immediately before each effect. Rechecks do not freeze concurrent external editors.
 */
export async function acquireProjectEnvForNativeExecution(
  opts: NativeProjectEnvSelectionOptions
): Promise<NativeProjectEnvExecutionAcquisition> {
  return await acquireExplicitProjectEnvExecution({
    selection: opts,
    inputOwner: nativeManagedEnvInputOwner,
  });
}

/** A replacement invocation signal cannot revive a cancelled legacy acquisition. */
function retainedEnvSignal(
  captured: AbortSignal | undefined,
  supplied: AbortSignal | undefined
): AbortSignal | undefined {
  return captured && supplied
    ? AbortSignal.any([captured, supplied])
    : (supplied ?? captured);
}

/** Metadata, revision and delivery share one raw-layer acquisition under the admitted input owner. */
async function acquireExplicitProjectEnvExecution(opts: {
  readonly selection: NativeProjectEnvSelectionOptions;
  readonly inputOwner: ExplicitManagedEnvInputOwner;
  readonly redactError?: (error: unknown) => Error;
  readonly retainCapturedSignal?: boolean;
}): Promise<NativeProjectEnvExecutionAcquisition> {
  const redactError = opts.redactError ?? redactNativeEnvRevisionError;
  try {
    const selection = snapshotNativeEnvSelection(opts.selection);
    const inputOwner = opts.inputOwner;
    const recorded = nativeEnvRevisionRecorder();
    const selected = await readNativeProjectEnvSelection(
      selection,
      recorded.onAcquired,
      inputOwner
    );
    const revision = recorded.finish(selection, selected);
    const assertFresh = async (current: NativeProjectEnvSelectionOptions) => {
      try {
        const currentSelection = snapshotNativeEnvSelection({
          ...current,
          signal: opts.retainCapturedSignal
            ? retainedEnvSignal(selection.signal, current.signal)
            : current.signal,
        });
        const rechecked = nativeEnvRevisionRecorder();
        const currentInputs = await readNativeProjectEnvSelection(
          currentSelection,
          rechecked.onAcquired,
          inputOwner
        );
        if (rechecked.finish(currentSelection, currentInputs) !== revision) {
          throw nativeEnvRevisionError();
        }
      } catch (error: unknown) {
        throw redactError(error);
      }
    };
    const resolveValues = async (valueOpts?: {
      readonly signal?: AbortSignal;
    }) => {
      try {
        if (
          opts.retainCapturedSignal &&
          valueOpts !== undefined &&
          !isRecord(valueOpts)
        ) {
          throw nativeEnvRevisionError();
        }
        const signal = opts.retainCapturedSignal
          ? retainedEnvSignal(selection.signal, valueOpts?.signal)
          : (valueOpts?.signal ?? selection.signal);
        await assertFresh({ ...selection, signal });
        const resolved = await resolveNativeProjectEnvValues({
          selected,
          signal,
        });
        await assertFresh({ ...selection, signal });
        const result = {
          ...resolved,
          ...readonlyNativeEnvMetadata(selected.metadata),
        };
        freezeNativeEnvOwnedValue(result);
        return result;
      } catch (error: unknown) {
        throw redactError(error);
      }
    };
    const acquisition = {
      metadata: readonlyNativeEnvMetadata(selected.metadata),
      resolveValues,
      assertFresh,
    };
    Object.defineProperty(acquisition, "resolveValues", { enumerable: false });
    Object.defineProperty(acquisition, "assertFresh", { enumerable: false });
    if (opts.retainCapturedSignal) {
      legacyAdoptionEnvRevisions.set(acquisition, revision);
    }
    return Object.freeze(acquisition);
  } catch (error: unknown) {
    throw redactError(error);
  }
}

function redactLegacyAdoptionEnvError(error: unknown): Error {
  if (error instanceof ProjectEnvSourceUnavailableError) {
    return error;
  }
  return error instanceof NativeConfigCompilerError &&
    error.code === "E_COMPILER_CANCELLED"
    ? new NativeConfigCompilerError(
        "E_COMPILER_CANCELLED",
        "Legacy adoption managed acquisition was cancelled; values omitted."
      )
    : new Error(
        "Legacy adoption managed acquisition refused: selected inputs or key are invalid, unsafe or changed; values omitted."
      );
}

/** Private legacy-adoption delivery; native metadata and selection APIs keep their native family fence. */
export async function acquireProjectEnvForLegacyAdoption(opts: {
  readonly admission: LegacyAdoptionManagedEnvAdmission;
}): Promise<NativeProjectEnvExecutionAcquisition> {
  try {
    if (
      !(
        isRecord(opts) &&
        isOwnedLegacyAdoptionManagedEnvAdmission(opts.admission)
      )
    ) {
      throw nativeEnvRevisionError();
    }
    return await acquireExplicitProjectEnvExecution({
      selection: opts.admission.selection,
      inputOwner: opts.admission,
      redactError: redactLegacyAdoptionEnvError,
      retainCapturedSignal: true,
    });
  } catch (error: unknown) {
    throw redactLegacyAdoptionEnvError(error);
  }
}

function resolveNativeHostValues(opts: {
  readonly targets: NativeProjectEnvHostTargets | undefined;
  readonly projection: ReturnType<typeof projectEnvScopeProjection>;
  readonly values: (
    name: string,
    scopeNames: readonly string[]
  ) => NativeEnvTargetValues;
}): NativeProjectEnvResolvedConfig["hostValues"] {
  if (!opts.targets) {
    return undefined;
  }
  const workloads: Record<string, NativeEnvTargetValues> = {};
  const defaultValues = opts.targets.includeDefault
    ? opts.values("default", opts.projection.globalHostScopeNames)
    : undefined;
  const scopes = new Map(
    opts.projection.serviceTargets.map((target) => [
      target.serviceName,
      target.hostScopeNames,
    ])
  );
  for (const name of opts.targets.workloadNames) {
    const scopeNames = scopes.get(name);
    if (!scopeNames) {
      throw nativeEnvValuesError();
    }
    workloads[name] = opts.values(name, scopeNames);
  }
  return {
    ...(defaultValues === undefined ? {} : { default: defaultValues }),
    workloads,
  };
}

/** Select only a declared guest workload or an explicitly requested host baseline. */
export function selectProjectEnvValuesForNativeExecutionTarget(opts: {
  readonly resolved: NativeProjectEnvResolvedConfig;
  readonly target: "guest" | "host";
  readonly workloadName?: string | null;
}): Record<string, string> {
  const workloadName = opts.workloadName ?? null;
  const targets =
    opts.target === "host"
      ? (opts.resolved.hostValues?.workloads ?? {})
      : opts.resolved.workloadEnv;
  let selected: NativeEnvTargetValues | undefined;
  if (workloadName === null) {
    selected =
      opts.target === "host"
        ? opts.resolved.hostValues?.default
        : opts.resolved.globalEnv;
  } else if (Object.hasOwn(targets, workloadName)) {
    selected = targets[workloadName];
  }
  if (!selected) {
    throw nativeEnvValuesError();
  }
  return { ...selected };
}

/** Keep legacy selection provenance outside the shared scope projection. */
function projectEnvProjection(opts: {
  readonly layers: ProjectEnvLayers;
  readonly serviceNames: readonly string[];
}) {
  const projection = projectEnvScopeProjection(opts);
  return {
    ...projection,
    metadata: {
      ...projection.metadata,
      selection: opts.layers.selection,
      files: opts.layers.files,
    },
  };
}

/** One scope projection owns metadata planning and runtime injection. */
function projectEnvScopeProjection(opts: {
  readonly layers: {
    readonly envLayers: readonly (ProjectEnvConfig | null)[];
    readonly merged: ProjectEnvConfig;
  };
  readonly serviceNames: readonly string[];
  readonly metadataByteLimit?: number;
  readonly includeHostMetadata?: boolean;
}) {
  const { envLayers, merged } = opts.layers;
  const declaredScopes = Object.keys(merged.values).sort((left, right) =>
    left.localeCompare(right)
  );
  const knownServiceSet = new Set(opts.serviceNames);
  const hostScopeConflictsWithService = knownServiceSet.has(
    PROJECT_ENV_HOST_SCOPE
  );
  const unknownScopes = declaredScopes
    .filter((scope) => scope !== "global")
    .filter((scope) => scope !== PROJECT_ENV_HOST_SCOPE)
    .filter((scope) => !knownServiceSet.has(scope));
  const serviceSet = new Set<string>([
    ...opts.serviceNames,
    ...declaredScopes.filter((scope) => scope !== "global"),
  ]);
  const serviceTargets = [...serviceSet].map((serviceName) => {
    const composeScopeNames =
      serviceName === "global" ? ["global"] : ["global", serviceName];
    return {
      serviceName,
      composeScopeNames,
      hostScopeNames: hostScopeConflictsWithService
        ? composeScopeNames
        : [...composeScopeNames, PROJECT_ENV_HOST_SCOPE],
    };
  });
  const effectiveMetadata: EffectiveEnvMetadata = {
    global: resolveMetadata({ layers: envLayers, scopeNames: ["global"] }),
  };
  let metadataBytes =
    opts.metadataByteLimit === undefined
      ? 0
      : Buffer.byteLength(JSON.stringify(effectiveMetadata));
  const checkMetadataSize = () => {
    if (
      opts.metadataByteLimit !== undefined &&
      metadataBytes > opts.metadataByteLimit
    ) {
      throw nativeEnvMetadataError();
    }
  };
  checkMetadataSize();
  const hostEffectiveMetadata: EffectiveEnvMetadata = {};
  for (const {
    serviceName,
    composeScopeNames,
    hostScopeNames,
  } of serviceTargets) {
    effectiveMetadata[serviceName] = resolveMetadata({
      layers: envLayers,
      scopeNames: composeScopeNames,
    });
    if (opts.metadataByteLimit !== undefined) {
      metadataBytes += Buffer.byteLength(
        JSON.stringify({ [serviceName]: effectiveMetadata[serviceName] })
      );
      checkMetadataSize();
    }
    if (opts.includeHostMetadata !== false) {
      hostEffectiveMetadata[serviceName] = resolveMetadata({
        layers: envLayers,
        scopeNames: hostScopeNames,
      });
    }
  }
  const globalHostScopeNames = hostScopeConflictsWithService
    ? ["global"]
    : ["global", PROJECT_ENV_HOST_SCOPE];
  if (opts.includeHostMetadata !== false) {
    hostEffectiveMetadata.global = resolveMetadata({
      layers: envLayers,
      scopeNames: globalHostScopeNames,
    });
  }
  const metadata = {
    effectiveMetadata,
    hostEffectiveMetadata,
    declaredScopes,
    unknownScopes,
  };
  return {
    metadata,
    serviceTargets,
    globalHostScopeNames,
    hostScopeNames: hostScopeConflictsWithService
      ? []
      : [PROJECT_ENV_HOST_SCOPE],
  };
}

/**
 * Variable names Hack and its engines read as settings. A reference may not
 * supply one: the value would steer Docker, Compose or Hack itself instead
 * of being handed to the user's process, and would enter engine identity.
 */
const PROJECT_ENV_CONTROL_NAME = /^(?:DOCKER|COMPOSE|BUILDKIT|BUILDX|HACK)_/;

/** One variable whose winning entry is an external reference. */
export type ProjectEnvExternalEntry = {
  readonly key: string;
  readonly provider: string;
  readonly reference: string;
};

/**
 * The environment of one delivery target (`global` or one service, for the
 * host or for Compose), with its external references resolved.
 *
 * Only that target's winning entries count: a reference that another service
 * holds, or that a later layer replaced or removed for this target, is not
 * resolved and does not refuse. Everything comes from one read of the
 * layers, so the values belong to exactly the entries that were selected.
 *
 * Order, which callers rely on: the references are found and checked first,
 * with no key read; then `resolveReferences` is called once with all of
 * them, and only if there are any; then the key is read, and only if this
 * target has an encrypted entry. Nothing is returned unless every entry has
 * its value, so a caller that starts a process after this has started
 * nothing when it fails.
 *
 * `resolveReferences` returns values by variable name and throws to refuse.
 */
export async function resolveProjectEnvForTarget(
  opts: ProjectEnvResolveOptions & {
    readonly scopeName?: string | null;
    readonly target: "host" | "compose";
    readonly resolveReferences: (
      entries: readonly ProjectEnvExternalEntry[]
    ) => Promise<ReadonlyMap<string, string>>;
  }
): Promise<{
  readonly env: Record<string, string>;
  readonly effectiveEnvName: string | null;
} | null> {
  const layers = await readProjectEnvLayers(opts);
  if (!layers) {
    return null;
  }
  const projection = projectEnvProjection({
    layers,
    serviceNames: opts.serviceNames,
  });
  const scope = normalizeProjectEnvScopeName({ scopeName: opts.scopeName });
  const service = projection.serviceTargets.find(
    (candidate) => candidate.serviceName === scope
  );
  if (scope !== "global" && !service) {
    throw new ClosedCliError(
      unknownProjectEnvScopeMessage({
        configuredScopes: projection.serviceTargets.map(
          (candidate) => candidate.serviceName
        ),
      })
    );
  }
  const composeScopeNames = service?.composeScopeNames ?? ["global"];
  const hostScopeNames =
    service?.hostScopeNames ?? projection.globalHostScopeNames;
  const entries = resolveEffectiveStoredEntries({
    layers: layers.envLayers,
    scopeNames: opts.target === "host" ? hostScopeNames : composeScopeNames,
  });

  const external: ProjectEnvExternalEntry[] = [];
  for (const [key, entry] of Object.entries(entries)) {
    if (isProjectEnvReferenceValue(entry.value)) {
      external.push({
        key,
        provider: projectEnvReferenceProvider(entry.value),
        reference: entry.value.ref,
      });
    }
  }
  const control = external
    .map((entry) => entry.key)
    .filter((key) => PROJECT_ENV_CONTROL_NAME.test(key))
    .sort((left, right) => left.localeCompare(right));
  if (control.length > 0) {
    throw new ClosedCliError(
      `Refusing to resolve ${control.join(", ")}: a variable whose name starts with DOCKER_, COMPOSE_, BUILDKIT_, BUILDX_ or HACK_ is a setting for those tools, and an external secret reference may not supply one. Store it as an ordinary value, or give the secret another name. No provider was contacted and nothing was started.`
    );
  }
  const resolved =
    external.length === 0
      ? new Map<string, string>()
      : await opts.resolveReferences(external);

  const needsKey = Object.values(entries).some((entry) =>
    isProjectEnvSecretValue(entry.value)
  );
  const keyText = needsKey
    ? await resolveProjectEnvKey({
        projectRoot: opts.projectRoot,
        required: true,
      })
    : null;
  const env: Record<string, string> = {};
  for (const [key, entry] of Object.entries(entries)) {
    if (isProjectEnvReferenceValue(entry.value)) {
      const value = resolved.get(key);
      if (value === undefined) {
        // The resolver answered without this variable: never start without it.
        throw new ProjectEnvSourceUnavailableError([
          { key, provider: projectEnvReferenceProvider(entry.value) },
        ]);
      }
      env[key] = value;
    } else {
      env[key] = decryptProjectEnvStoredValue({
        storedValue: entry.value,
        keyText,
        context: projectEnvValueContext(entry.layer, entry.scope, key),
      });
    }
  }
  return { env, effectiveEnvName: layers.selection.effectiveEnv };
}

export async function resolveProjectEnvConfig(
  opts: ProjectEnvResolveOptions & {
    /**
     * What to do with a winning entry that is an external reference.
     * Defaults to `refuse`; only a command that looks and never hands values
     * to a process passes `omit`.
     */
    readonly external?: ProjectEnvExternalMode;
    /**
     * Values a command has already resolved, by reference text. A winning
     * reference found here is delivered with that value in every map; one
     * that is not found is handled by `external` as before. The caller
     * resolved them first, for exactly the maps it delivers, and checks
     * `externalEntries` of the result against what it resolved.
     */
    readonly externalValues?: ReadonlyMap<string, string>;
  }
): Promise<ProjectEnvResolvedConfig | null> {
  const layers = await readProjectEnvLayers(opts);
  if (!layers) {
    return null;
  }
  const { envLayers, merged } = layers;
  const projection = projectEnvProjection({
    layers,
    serviceNames: opts.serviceNames,
  });
  const external = opts.external ?? "refuse";
  const externalValues = opts.externalValues;
  if (external === "refuse") {
    // Refuse once, naming every winning reference that has no value, before
    // any key is read.
    assertNoWinningExternalEntries({
      layers: envLayers,
      scopeSets: deliveredProjectEnvScopeSets(projection),
      resolved: externalValues,
    });
  }
  // The key is touched only when a winning entry is encrypted. Every winning
  // entry is also the merged value of its own scope, so a merged view with no
  // encrypted value means nothing here needs the key: plain values and
  // external references are readable whatever state the key is in.
  const needsKey = hasSecretEntries({ config: merged });
  const keyText = needsKey
    ? await resolveProjectEnvKey({
        projectRoot: opts.projectRoot,
        // "omit-without-key" (HACK-2939) reads a key when there is one and
        // otherwise leaves encrypted entries undecrypted.
        required: opts.encrypted !== "omit-without-key",
      })
    : null;
  const omit = needsKey && keyText === null;
  const omitted = new Set<string>();
  const resolveScopes = (
    scopeNames: readonly string[],
    selectsTarget = false
  ) =>
    resolveLayeredProjectEnvValuesForScopes({
      layers: envLayers,
      scopeNames,
      keyText,
      external,
      externalValues,
      omit,
      omitted: selectsTarget ? omitted : undefined,
    });
  const globalEnv = resolveScopes(["global"], true);
  // The bare `host` scope on its own is a description of the overrides, not a
  // delivered map, so a reference in it is left out rather than refused.
  const hostEnv = resolveLayeredProjectEnvValuesForScopes({
    layers: envLayers,
    scopeNames: projection.hostScopeNames,
    keyText,
    external: "omit",
    omit,
  });
  const serviceEnv: Record<string, Record<string, string>> = {};
  const hostTargetEnv: Record<string, Record<string, string>> = {};
  for (const {
    serviceName,
    composeScopeNames,
    hostScopeNames,
  } of projection.serviceTargets) {
    serviceEnv[serviceName] = resolveScopes(composeScopeNames);
    hostTargetEnv[serviceName] = resolveScopes(hostScopeNames);
  }
  hostTargetEnv.global = resolveScopes(projection.globalHostScopeNames, true);
  return {
    ...projection.metadata,
    merged,
    globalEnv,
    hostEnv,
    hostTargetEnv,
    serviceEnv,
    omittedEncrypted: [...omitted].sort(),
    externalEntries: projectEnvExternalEntries({
      layers: envLayers,
      projection,
    }),
  };
}

/** The winning references of every delivered map; reads no key and no value. */
function projectEnvExternalEntries(opts: {
  readonly layers: readonly (ProjectEnvConfig | null)[];
  readonly projection: {
    readonly globalHostScopeNames: readonly string[];
    readonly serviceTargets: readonly {
      readonly serviceName: string;
      readonly composeScopeNames: readonly string[];
      readonly hostScopeNames: readonly string[];
    }[];
  };
}): ProjectEnvExternalEntries {
  const references = (
    scopeNames: readonly string[]
  ): Record<string, string> | null => {
    const found: Record<string, string> = {};
    for (const [key, entry] of Object.entries(
      resolveEffectiveStoredEntries({ layers: opts.layers, scopeNames })
    )) {
      if (isProjectEnvReferenceValue(entry.value)) {
        found[key] = entry.value.ref;
      }
    }
    return Object.keys(found).length > 0 ? found : null;
  };
  const compose: Record<string, Record<string, string>> = {};
  const host: Record<string, Record<string, string>> = {};
  const add = (
    into: Record<string, Record<string, string>>,
    name: string,
    scopeNames: readonly string[]
  ): void => {
    const found = references(scopeNames);
    if (found !== null) {
      into[name] = found;
    }
  };
  add(compose, "global", ["global"]);
  add(host, "global", opts.projection.globalHostScopeNames);
  for (const target of opts.projection.serviceTargets) {
    add(compose, target.serviceName, target.composeScopeNames);
    add(host, target.serviceName, target.hostScopeNames);
  }
  return { compose, host };
}

/**
 * Which variables are external references in each delivered map, without
 * reading a key or opening a value. A command that delivers values calls
 * this first to learn what it has to resolve. `null` when the project has no
 * env layers.
 */
export async function resolveProjectEnvExternalEntries(
  opts: ProjectEnvResolveOptions
): Promise<ProjectEnvExternalEntries | null> {
  const layers = await readProjectEnvLayers(opts);
  if (!layers) {
    return null;
  }
  return projectEnvExternalEntries({
    layers: layers.envLayers,
    projection: projectEnvProjection({
      layers,
      serviceNames: opts.serviceNames,
    }),
  });
}

/**
 * The maps a command can deliver. The bare `host` scope is not one of them: a
 * host target is `global` and the service with `host` on top, and a later
 * layer can replace or remove a `host` entry there.
 */
function deliveredProjectEnvScopeSets(projection: {
  readonly globalHostScopeNames: readonly string[];
  readonly serviceTargets: readonly {
    readonly composeScopeNames: readonly string[];
    readonly hostScopeNames: readonly string[];
  }[];
}): readonly (readonly string[])[] {
  return [
    ["global"],
    projection.globalHostScopeNames,
    ...projection.serviceTargets.flatMap((target) => [
      target.composeScopeNames,
      target.hostScopeNames,
    ]),
  ];
}

/**
 * Early check for a command that delivers env values: refuse an external
 * reference before the command prepares anything, so a refusal leaves the
 * project as it was. It reads the env layers only: no key, no value, no
 * Compose file. The resolver makes the same check again when it runs.
 *
 * Every scope the layers declare is checked, without the Compose service
 * list: a service with no scope of its own receives the `global` map, which
 * is checked, so this refuses whenever the resolver would. Any other problem
 * with the layers is left for the resolver to report in its usual place.
 */
export async function assertProjectEnvDeliverable(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName?: string | null;
}): Promise<void> {
  try {
    const layers = await readProjectEnvLayers(opts);
    if (!layers) {
      return;
    }
    assertNoWinningExternalEntries({
      layers: layers.envLayers,
      scopeSets: deliveredProjectEnvScopeSets(
        projectEnvProjection({ layers, serviceNames: [] })
      ),
    });
  } catch (error: unknown) {
    if (error instanceof ProjectEnvSourceUnavailableError) {
      throw error;
    }
  }
}

/**
 * Refuse once when any of these delivered maps has an external reference as
 * a winning entry, naming every variable and provider pair. It reads no key
 * and opens no value, so callers run it before both.
 */
function assertNoWinningExternalEntries(opts: {
  readonly layers: readonly (ProjectEnvConfig | null)[];
  readonly scopeSets: readonly (readonly string[])[];
  /** References the caller already holds a value for; these do not refuse. */
  readonly resolved?: ReadonlyMap<string, string>;
}): void {
  // Two scopes can give one name to different providers; keep both pairs.
  const found = new Map<string, { key: string; provider: string }>();
  for (const scopeNames of opts.scopeSets) {
    for (const entry of externalEntryNames(
      resolveEffectiveStoredEntries({ layers: opts.layers, scopeNames }),
      opts.resolved
    )) {
      found.set(`${entry.key}\u0000${entry.provider}`, entry);
    }
  }
  if (found.size > 0) {
    throw new ProjectEnvSourceUnavailableError([...found.values()]);
  }
}

function mergeProjectEnvConfigLayers(opts: {
  readonly layers: readonly (ProjectEnvConfig | null)[];
  readonly environment: string;
}): ProjectEnvConfig {
  const values: ProjectEnvValuesByScope = {};
  const scopes = new Set<string>(["global"]);
  for (const layer of opts.layers) {
    for (const scope of Object.keys(layer?.values ?? {})) {
      scopes.add(scope);
    }
  }
  for (const scope of scopes) {
    const scopeValues: Record<string, ProjectEnvStoredValue> = {};
    for (const layer of opts.layers) {
      for (const [key, value] of Object.entries(layer?.values[scope] ?? {})) {
        if (value === null) {
          delete scopeValues[key];
        } else {
          scopeValues[key] = value;
        }
      }
    }
    values[scope] = scopeValues;
  }
  return {
    version: PROJECT_ENV_CONFIG_VERSION,
    environment: opts.environment,
    secretsprovider: PROJECT_ENV_SECRETS_PROVIDER,
    values,
  };
}

/**
 * Resolve env precedence by source layer first, then target specificity within
 * each layer. A named overlay's global value therefore overrides a base-file
 * host/service value, while an overlay host/service value still overrides the
 * overlay global value. Each winning entry is opened with the context of the
 * layer and scope it came from.
 */
/**
 * What an encrypted value resolves to when it is left undecrypted. Not empty,
 * so a Compose file's `${NAME:?}` still parses while `down` or `logs` work
 * without the key; it is never a value any container receives.
 */
export const OMITTED_ENCRYPTED_PLACEHOLDER =
  "hack-encrypted-value-not-decrypted";

function resolveLayeredProjectEnvValuesForScopes(opts: {
  readonly layers: readonly (ProjectEnvConfig | null)[];
  readonly scopeNames: readonly string[];
  readonly keyText: string | null;
  readonly external: ProjectEnvExternalMode;
  /** Values the caller already resolved, by reference text. */
  readonly externalValues?: ReadonlyMap<string, string>;
  /** Leave encrypted entries undecrypted, as the placeholder. */
  readonly omit?: boolean;
  /** Where to record the names left undecrypted, if anywhere. */
  readonly omitted?: Set<string>;
}): Record<string, string> {
  const entries = resolveEffectiveStoredEntries(opts);
  const external = externalEntryNames(entries, opts.externalValues);
  if (external.length > 0 && opts.external === "refuse") {
    throw new ProjectEnvSourceUnavailableError(external);
  }
  const out: Record<string, string> = {};
  for (const [key, entry] of Object.entries(entries)) {
    if (isProjectEnvReferenceValue(entry.value)) {
      // Delivered only with a value the caller resolved; otherwise left out.
      const value = opts.externalValues?.get(entry.value.ref);
      if (value !== undefined) {
        out[key] = value;
      }
      continue;
    }
    if (opts.omit && isProjectEnvSecretValue(entry.value)) {
      opts.omitted?.add(key);
      out[key] = OMITTED_ENCRYPTED_PLACEHOLDER;
      continue;
    }
    out[key] = decryptProjectEnvStoredValue({
      storedValue: entry.value,
      keyText: opts.keyText,
      context: projectEnvValueContext(entry.layer, entry.scope, key),
    });
  }
  return out;
}

/** Shared traversal keeps runtime values and disclosure metadata in lockstep. */
function resolveEffectiveStoredEntries(opts: {
  readonly layers: readonly (ProjectEnvConfig | null)[];
  readonly scopeNames: readonly string[];
}) {
  const entries: Record<
    string,
    {
      scope: string;
      value: Exclude<ProjectEnvStoredValue, null>;
      /** The source layer; with `scope` and the key it is the v2 context. */
      layer: ProjectEnvConfig;
    }
  > = {};
  for (const layer of opts.layers) {
    if (!layer) {
      continue;
    }
    for (const scope of opts.scopeNames) {
      for (const [key, value] of Object.entries(layer.values[scope] ?? {})) {
        if (value === null) {
          delete entries[key];
        } else {
          entries[key] = { scope, value, layer };
        }
      }
    }
  }
  return entries;
}

function resolveMetadata(
  opts: Parameters<typeof resolveEffectiveStoredEntries>[0]
) {
  return Object.fromEntries(
    Object.entries(resolveEffectiveStoredEntries(opts)).map(([key, entry]) => [
      key,
      {
        scope: entry.scope,
        secret: isProjectEnvSensitiveValue(entry.value),
        ...(isProjectEnvReferenceValue(entry.value)
          ? {
              external: {
                provider: projectEnvReferenceProvider(entry.value),
              },
            }
          : {}),
      },
    ])
  );
}

function hasSecretEntries(opts: {
  readonly config: ProjectEnvConfig;
}): boolean {
  for (const scopeValues of Object.values(opts.config.values)) {
    for (const value of Object.values(scopeValues)) {
      if (isProjectEnvSecretValue(value)) {
        return true;
      }
    }
  }
  return false;
}

/** An encrypted value: the only kind that needs the project key. */
function isProjectEnvSecretValue(
  value: ProjectEnvStoredValue
): value is ProjectEnvSecretValue {
  return isRecord(value) && "secure" in value;
}

/** A reference to a value in an outside secret store. */
function isProjectEnvReferenceValue(
  value: ProjectEnvStoredValue
): value is ProjectEnvReferenceValue {
  return isRecord(value) && "ref" in value;
}

/** A value that is never shown or handled as plain text. */
function isProjectEnvSensitiveValue(
  value: ProjectEnvStoredValue
): value is ProjectEnvSecretValue | ProjectEnvReferenceValue {
  return isProjectEnvSecretValue(value) || isProjectEnvReferenceValue(value);
}

/**
 * How a reader treats a winning entry that is an external reference.
 * - `refuse` (the default): stop with `E_ENV_SOURCE_UNAVAILABLE`. A command
 *   that would hand values to a process must never run without one silently.
 * - `omit`: leave the entry out of the values. For commands that only look
 *   (list, explain, Doctor, project metadata) and start no provider.
 */
export type ProjectEnvExternalMode = "refuse" | "omit";

/**
 * A winning env entry is a reference to an outside secret store and this
 * command cannot supply its value. Names only: the reference text can name
 * vaults and items, so it is not shown here.
 */
export class ProjectEnvSourceUnavailableError extends HackCliError {
  constructor(entries: readonly { key: string; provider: string }[]) {
    const names = [...entries]
      .sort((left, right) => left.key.localeCompare(right.key))
      .map((entry) => `${entry.key} (${entry.provider})`);
    super({
      code: "E_ENV_SOURCE_UNAVAILABLE",
      message: `Cannot supply ${names.length === 1 ? "this env value" : "these env values"}: ${names.join(", ")}. ${names.length === 1 ? "It is an external secret reference" : "They are external secret references"}, and this command does not resolve them yet. In this version \`hack env get <KEY>\`, \`hack env exec\`, \`hack env shell\`, \`hack host exec\` and \`hack host shell\` do. To run now, override each with a local value: hack env set --local <KEY> <value>. Hack read no key and handed no value to any process.`,
    });
    this.name = "ProjectEnvSourceUnavailableError";
  }
}

/**
 * The external references among winning entries, as names and providers,
 * leaving out those the caller already holds a value for.
 */
function externalEntryNames(
  entries: Readonly<
    Record<string, { value: Exclude<ProjectEnvStoredValue, null> }>
  >,
  resolved?: ReadonlyMap<string, string>
): { key: string; provider: string }[] {
  return Object.entries(entries).flatMap(([key, entry]) =>
    isProjectEnvReferenceValue(entry.value) && !resolved?.has(entry.value.ref)
      ? [{ key, provider: projectEnvReferenceProvider(entry.value) }]
      : []
  );
}

function decryptProjectEnvStoredValue(opts: {
  readonly storedValue: Exclude<ProjectEnvStoredValue, null>;
  readonly keyText: string | null;
  readonly context: ProjectEnvValueContext | null;
}): string {
  if (isProjectEnvReferenceValue(opts.storedValue)) {
    // Every caller filters or refuses references first; this is the backstop
    // that keeps a reference from ever being delivered as a value.
    throw new ProjectEnvSourceUnavailableError([
      {
        key: opts.context?.name ?? "(unnamed)",
        provider: projectEnvReferenceProvider(opts.storedValue),
      },
    ]);
  }
  if (!isProjectEnvSecretValue(opts.storedValue)) {
    return String(opts.storedValue);
  }
  if (!opts.keyText) {
    throw new Error(
      `Missing ${PROJECT_ENV_KEY_FILENAME}. ${missingProjectEnvKeyHint()}`
    );
  }
  return decryptProjectEnvValue({
    ciphertext: opts.storedValue.secure,
    keyText: opts.keyText,
    context: opts.context,
  });
}

/**
 * Secret value to store for `plaintext`, keeping the entry's current ciphertext
 * when it already opens to exactly `plaintext` under `keyText`.
 *
 * Fresh-IV encryption makes every write differ, so re-encrypting an unchanged
 * value would churn a tracked file on each repeat. Reuse is semantic, not
 * textual: an absent, plain, removed, malformed, wrong-key or different entry
 * gets a new ciphertext with a fresh IV. Decryption failures are not reported;
 * they only select rotation.
 *
 * A v2 value is reused only when it opens under this key and this exact
 * context; otherwise a fresh salt is drawn, so a one-use v2 key and nonce
 * never encrypt two different messages.
 */
function stableProjectEnvSecretValue(opts: {
  readonly previous: ProjectEnvStoredValue | undefined;
  readonly plaintext: string;
  readonly keyText: string;
  /** Null under a legacy key; required under a v2 key. */
  readonly context: ProjectEnvValueContext | null;
}): ProjectEnvSecretValue {
  const previous = opts.previous;
  if (
    previous !== undefined &&
    previous !== null &&
    isProjectEnvSecretValue(previous) &&
    opensToPlaintext({
      ciphertext: previous.secure,
      plaintext: opts.plaintext,
      keyText: opts.keyText,
      context: opts.context,
    })
  ) {
    return { secure: previous.secure };
  }
  return {
    secure: encryptProjectEnvValue({
      plaintext: opts.plaintext,
      keyText: opts.keyText,
      context: opts.context,
    }),
  };
}

function opensToPlaintext(opts: {
  readonly ciphertext: string;
  readonly plaintext: string;
  readonly keyText: string;
  readonly context: ProjectEnvValueContext | null;
}): boolean {
  try {
    return (
      decryptProjectEnvValue({
        ciphertext: opts.ciphertext,
        keyText: opts.keyText,
        context: opts.context,
      }) === opts.plaintext
    );
  } catch {
    return false;
  }
}

/**
 * Reads the env layer a set or unset rewrites. An existing layer that cannot
 * be read, or is not a regular file, is refused with the same closed
 * `AtomicWriteRefusedError` the write itself raises, never treated as empty:
 * an unset would otherwise report nothing to remove, and a set would build its
 * result from an empty layer. An invalid layer is refused with a closed,
 * value-free message. Both refusals happen before anything is written.
 */
async function readProjectEnvLayerForMutation(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly environment: string;
  /** The placement the layer is being written with. */
  readonly local?: boolean;
  readonly noFollow?: boolean;
  readonly maxBytes?: number;
}): Promise<{
  readonly read: ProjectEnvConfigReadResult;
  /** The exact bytes read (null when absent), for the compare-and-swap. */
  readonly text: string | null;
}> {
  await assertProjectEnvLayerPath(opts);
  const text = opts.noFollow
    ? ((
        await readReplaceablePrivateFile({
          path: opts.path,
          directories: [dirname(opts.path)],
          maxBytes: opts.maxBytes,
          refusal: () => new AtomicWriteConflictError(),
        })
      )?.text ?? null)
    : await readAtomicWriteTargetText(opts.path);
  const read = parseProjectEnvConfigText({
    path: opts.path,
    environment: opts.environment,
    text,
    local: opts.local,
  });
  if (read.parseError) {
    throw new ClosedCliError(
      `Failed to parse ${opts.path}: ${read.parseError}`
    );
  }
  return { read, text };
}

/** Names-only inventory of a plaintext entry; never contains its value. */
export type ProjectEnvPlaintextEntry = {
  readonly key: string;
  readonly scope: string;
  readonly filePath: string;
  readonly environment: string | null;
  readonly local: boolean;
};

type ProtectionOptions = {
  readonly projectRoot: string;
  readonly projectDir: string;
  /** Undefined selects every overlay in this checkout; null selects base layers. */
  readonly envName?: string | null;
};

/** Inspect this checkout's layers only; inherited primary layers are not mutation targets. */
async function protectionLayers(opts: ProtectionOptions) {
  await assertEnvLayerProjectDirectory({ projectDir: opts.projectDir });
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  const legacyLocal = await isLegacyTrackedLocalOverlay(opts);
  const layers: {
    filePath: string;
    environment: string | null;
    local: boolean;
  }[] = [];
  for (const entry of await readdir(opts.projectDir, { withFileTypes: true })) {
    if (
      !(
        entry.name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        entry.name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
      )
    ) {
      continue;
    }
    const stem = entry.name.slice(
      PROJECT_ENV_CONFIG_FILENAME_PREFIX.length,
      -PROJECT_ENV_CONFIG_FILENAME_SUFFIX.length
    );
    const baseLocal = stem === "local" && !legacyLocal;
    const local = stem.endsWith(".local") || baseLocal;
    const overlay = stem.endsWith(".local") ? stem.slice(0, -6) : stem;
    const environment = overlay === "default" || baseLocal ? null : overlay;
    if (opts.envName !== undefined && opts.envName !== environment) {
      continue;
    }
    layers.push({
      filePath: resolve(opts.projectDir, entry.name),
      environment,
      local,
    });
  }
  return layers.sort((left, right) =>
    left.filePath.localeCompare(right.filePath)
  );
}

function plaintextEntries(opts: {
  readonly config: ProjectEnvConfig;
  readonly layer: {
    readonly filePath: string;
    readonly environment: string | null;
    readonly local: boolean;
  };
}): ProjectEnvPlaintextEntry[] {
  const entries: ProjectEnvPlaintextEntry[] = [];
  for (const [scope, values] of Object.entries(opts.config.values)) {
    for (const [key, value] of Object.entries(values)) {
      // A reference is not plain text to protect: it holds no value.
      if (value !== null && !isProjectEnvSensitiveValue(value)) {
        entries.push({ key, scope, ...opts.layer });
      }
    }
  }
  return entries.sort(
    (left, right) =>
      left.scope.localeCompare(right.scope) || left.key.localeCompare(right.key)
  );
}

/** List plaintext keys, scopes and layers without acquiring a key or returning values. */
export async function listProjectEnvPlaintextEntries(
  opts: ProtectionOptions
): Promise<ProjectEnvPlaintextEntry[]> {
  const entries: ProjectEnvPlaintextEntry[] = [];
  for (const layer of await protectionLayers(opts)) {
    const { read } = await readProjectEnvLayerForMutation({
      projectRoot: opts.projectRoot,
      path: layer.filePath,
      environment: layer.environment ?? "default",
    });
    entries.push(...plaintextEntries({ config: read.config, layer }));
  }
  return entries;
}

/** Validate the project's existing ciphertext before any conversion can split its key. */
async function protectionKey(
  opts: ProtectionOptions & {
    readonly targets: readonly {
      readonly key: string;
      readonly scope?: string;
    }[];
  }
): Promise<string | null> {
  const matched = new Set<number>();
  const ciphertexts: ReturnType<typeof projectEnvLayerSecrets> = [];
  let hasPlaintext = false;
  for (const layer of await protectionLayers({ ...opts, envName: undefined })) {
    const { read } = await readProjectEnvLayerForMutation({
      projectRoot: opts.projectRoot,
      path: layer.filePath,
      environment: layer.environment ?? "default",
      local: layer.local,
    });
    ciphertexts.push(...projectEnvLayerSecrets(read.config));
    for (const [scope, entries] of Object.entries(read.config.values)) {
      for (const [key, value] of Object.entries(entries)) {
        if (opts.envName !== undefined && opts.envName !== layer.environment) {
          continue;
        }
        for (const [index, target] of opts.targets.entries()) {
          if (
            target.key === key &&
            (target.scope === undefined || target.scope === scope)
          ) {
            matched.add(index);
            hasPlaintext ||=
              value !== null && !isProjectEnvSensitiveValue(value);
          }
        }
      }
    }
  }
  if (matched.size !== opts.targets.length) {
    throw new ClosedCliError(
      "One or more requested env keys do not exist in the selected layers. Run hack env protect to inspect plaintext names, then retry (values omitted)."
    );
  }
  if (!hasPlaintext) {
    return null;
  }
  const existing = await resolveProjectEnvKey({
    projectRoot: opts.projectRoot,
    required: false,
    forEncryption: true,
  });
  if (!existing && ciphertexts.length > 0) {
    throw new ProjectEnvKeyMissingError(missingProjectEnvKeyHint());
  }
  const keyText = existing ?? (await ensureProjectEnvSecretKey(opts)).keyText;
  for (const { secure, context } of ciphertexts) {
    decryptProjectEnvValue({ ciphertext: secure, keyText, context });
  }
  return keyText;
}

/**
 * Encrypt chosen plaintext entries in place, preserving every scope and overlay.
 * Each file is re-read under its writer lock and published with a content CAS.
 * Already encrypted entries and null removals are unchanged. Files commit
 * independently; a retry safely finishes a partially completed multi-file run.
 */
export async function protectProjectEnvEntries(
  opts: ProtectionOptions & {
    readonly targets: readonly {
      readonly key: string;
      readonly scope?: string;
    }[];
  }
): Promise<ProjectEnvPlaintextEntry[]> {
  for (const target of opts.targets) {
    if (!PROJECT_ENV_KEY_PATTERN.test(target.key)) {
      throw new ClosedCliError(ENV_KEY_INVALID_MESSAGE);
    }
    if (target.scope !== undefined) {
      assertValidProjectEnvScopeName({ scopeName: target.scope });
    }
  }
  // Refuse malformed layers before changing any file or acquiring key material.
  const keyText = await protectionKey(opts);
  if (keyText === null) {
    return [];
  }
  const protectedEntries: ProjectEnvPlaintextEntry[] = [];
  for (const layer of await protectionLayers(opts)) {
    const changed = await withEnvLayerLock({
      layerPath: layer.filePath,
      run: async () => {
        const { read, text } = await readProjectEnvLayerForMutation({
          projectRoot: opts.projectRoot,
          path: layer.filePath,
          environment: layer.environment ?? "default",
          local: layer.local,
        });
        const selected = plaintextEntries({
          config: read.config,
          layer,
        }).filter((entry) =>
          opts.targets.some(
            (target) =>
              target.key === entry.key &&
              (target.scope === undefined || target.scope === entry.scope)
          )
        );
        if (selected.length === 0) {
          return [];
        }
        for (const { secure, context } of projectEnvLayerSecrets(read.config)) {
          decryptProjectEnvValue({ ciphertext: secure, keyText, context });
        }
        const target = projectEnvLayerForSecretWrite(read.config, keyText);
        const values: ProjectEnvValuesByScope = Object.fromEntries(
          Object.entries(read.config.values).map(([scope, entries]) => [
            scope,
            { ...entries },
          ])
        );
        for (const entry of selected) {
          const scope = values[entry.scope];
          const value = scope?.[entry.key];
          if (
            !scope ||
            value === undefined ||
            value === null ||
            // Protect never encrypts a reference; the string stays as it is.
            isProjectEnvSensitiveValue(value)
          ) {
            continue;
          }
          scope[entry.key] = stableProjectEnvSecretValue({
            previous: value,
            plaintext: String(value),
            keyText,
            context: projectEnvValueContext(target, entry.scope, entry.key),
          });
        }
        await writeProjectEnvConfigFile({
          projectRoot: opts.projectRoot,
          path: layer.filePath,
          config: copyProjectEnvLayer(target, { values }),
          expectedExisting: text,
          machineLocal: layer.local,
        });
        return selected;
      },
    });
    protectedEntries.push(...changed);
  }
  return protectedEntries;
}

type ProjectEnvLayerTarget = {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName: string | null;
  readonly local?: boolean;
  /** Bounded wait for the layer lock; tests only. */
  readonly layerLockTimeoutMs?: number;
};

export type ProjectEnvLayerChange = {
  readonly scope: string;
  readonly key: string;
} & (
  | {
      readonly op: "set";
      readonly value: string;
      readonly secret: boolean;
      /**
       * `value` is an external reference to store as `{ ref }`, not a value.
       * Never together with `secret`: a reference is not encrypted and needs
       * no key.
       */
      readonly reference?: boolean;
    }
  | { readonly op: "unset" }
);

/** Measure the env writer's prospective document without accessing a project key. */
export function projectEnvLayerFits(opts: {
  readonly path: string;
  readonly text: string | null;
  readonly envName: string | null;
  readonly changes: readonly ProjectEnvLayerChange[];
  readonly inheritsLocal: boolean;
  readonly maxBytes: number;
}): boolean {
  const { config, parseError } = parseProjectEnvConfigText({
    path: opts.path,
    environment: opts.envName ?? "default",
    text: opts.text,
  });
  // The caller reports parse errors from the original layer.
  if (parseError) {
    return true;
  }
  // The label is not written to the file, so any label gives the same size.
  if (!projectEnvLayerLabels.has(config)) {
    projectEnvLayerLabels.set(config, PROJECT_ENV_LOCAL_BASE_LABEL);
  }
  // AES-GCM ciphertext and its YAML representation depend on length, not
  // the project key. The temporary key only exists in memory for this check.
  // It is a v2 key: the v2 envelope and layer `id` are the larger form, so
  // the estimate holds for either key format.
  const keyText = opts.changes.some(
    (change) => change.op === "set" && change.secret
  )
    ? generateProjectEnvV2KeyText()
    : null;
  const next = nextProjectEnvLayer({ ...opts, config, keyText });
  return (
    !next.changed ||
    Buffer.byteLength(serializeProjectEnvConfig(next.config)) <= opts.maxBytes
  );
}

export async function setProjectEnvValue(
  opts: ProjectEnvLayerTarget & {
    readonly scope: string;
    readonly key: string;
    readonly value: string;
    readonly secret: boolean;
  }
): Promise<ProjectEnvMutationResult> {
  const scope = assertValidProjectEnvScopeName({ scopeName: opts.scope });
  const result = await mutateProjectEnvLayer({
    ...opts,
    changes: [
      {
        op: "set",
        scope,
        key: opts.key,
        value: opts.value,
        secret: opts.secret,
      },
    ],
  });
  return { ...result, scope, local: opts.local === true };
}

/** Whether `reference` has the stored shape `<provider>:<rest>`. Syntax only. */
export function isProjectEnvReference(reference: string): boolean {
  return isProjectEnvReferenceText(reference);
}

/**
 * Store an external reference for a variable, replacing whatever the layer
 * held for it. It checks the stored shape only: no provider is contacted, no
 * project key is read or created, and the reference is written as given.
 */
export async function setProjectEnvReference(
  opts: ProjectEnvLayerTarget & {
    readonly scope: string;
    readonly key: string;
    readonly reference: string;
  }
): Promise<ProjectEnvMutationResult> {
  if (!isProjectEnvReferenceText(opts.reference)) {
    throw new ClosedCliError(
      "Refusing to store this external reference: it must be <provider>:<reference> on one printable line of at most 1,024 bytes. Nothing was written."
    );
  }
  const scope = assertValidProjectEnvScopeName({ scopeName: opts.scope });
  const result = await mutateProjectEnvLayer({
    ...opts,
    changes: [
      {
        op: "set",
        scope,
        key: opts.key,
        value: opts.reference,
        secret: false,
        reference: true,
      },
    ],
  });
  return { ...result, scope, local: opts.local === true };
}

export async function unsetProjectEnvValue(
  opts: ProjectEnvLayerTarget & { readonly scope: string; readonly key: string }
): Promise<{ readonly changed: boolean; readonly filePath: string }> {
  const { changed, filePath } = await mutateProjectEnvLayer({
    ...opts,
    changes: [{ op: "unset", scope: opts.scope, key: opts.key }],
  });
  return { changed, filePath };
}

/** Publish all changes to one layer with the same lock and writer as env add/unset. */
export async function mutateProjectEnvLayer(
  opts: ProjectEnvLayerTarget & {
    readonly changes: readonly ProjectEnvLayerChange[];
    readonly expected?: {
      readonly file: string;
      readonly text: string | null;
      readonly validate?: () => Promise<void>;
    };
    readonly beforePublish?: (text: string, mode: number) => Promise<void>;
    /** A migration transaction publishes any needed ignore repair itself. */
    readonly repairGitignore?: boolean;
    readonly maxBytes?: number;
  }
): Promise<{
  readonly changed: boolean;
  readonly filePath: string;
  readonly createdKey: boolean;
}> {
  await assertEnvLayerProjectDirectory({ projectDir: opts.projectDir });
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  for (const change of opts.changes) {
    if (!PROJECT_ENV_KEY_PATTERN.test(change.key)) {
      throw new ClosedCliError(ENV_KEY_INVALID_MESSAGE);
    }
    assertValidProjectEnvScopeName({ scopeName: change.scope });
  }
  const filePath =
    opts.local === true
      ? await resolveProjectEnvEffectiveLocalConfigPath(opts)
      : resolveProjectEnvConfigPath(opts);
  if (opts.expected && opts.expected.file !== filePath) {
    throw new AtomicWriteConflictError();
  }
  await assertProjectEnvLayerPath({
    projectRoot: opts.projectRoot,
    path: filePath,
  });
  return await withEnvLayerLock({
    layerPath: filePath,
    timeoutMs: opts.layerLockTimeoutMs,
    run: async () => await mutateLockedProjectEnvLayer({ ...opts, filePath }),
  });
}

async function mutateLockedProjectEnvLayer(
  opts: Parameters<typeof mutateProjectEnvLayer>[0] & {
    readonly filePath: string;
  }
) {
  const { filePath } = opts;
  await opts.expected?.validate?.();
  // The index can change after Config classified the legacy overlay. Do
  // not write a checkout-local destination as a shared layer.
  if (
    opts.expected &&
    opts.local !== true &&
    opts.envName === "local" &&
    filePath ===
      (await resolveProjectEnvEffectiveLocalConfigPath({
        ...opts,
        envName: null,
      }))
  ) {
    throw new AtomicWriteConflictError();
  }
  // The label is the role readers select this file with once it is written.
  // `--env local` names `hack.env.local.yaml`. In git that file is the shared
  // overlay only when it is tracked; untracked, it stays the machine-local
  // base layer whatever its text says. Outside git this write stamps
  // `environment: local`, which makes it the overlay.
  const namesSharedLocalOverlay =
    opts.local !== true &&
    opts.envName === PROJECT_ENV_LOCAL_SEGMENT &&
    filePath ===
      resolveProjectEnvLocalConfigPath({
        projectDir: opts.projectDir,
        envName: null,
      });
  const selectedAsLocal =
    opts.local === true ||
    (namesSharedLocalOverlay &&
      (await isGitTrackedProjectEnvPath({
        projectRoot: opts.projectRoot,
        path: filePath,
      })) === false);
  const { read, text } = await readProjectEnvLayerForMutation({
    projectRoot: opts.projectRoot,
    path: filePath,
    environment: opts.envName ?? "default",
    local: selectedAsLocal,
    noFollow: opts.expected !== undefined,
    maxBytes: opts.maxBytes,
  });
  if (opts.expected && opts.expected.text !== text) {
    throw new AtomicWriteConflictError();
  }
  // Any rewrite that names the file as the overlay can change its role
  // (outside git it stamps `environment: local`). v2 secrets already in the
  // file are bound to the role they were written for, so a rewrite that
  // would keep them under another role is refused, plain changes included.
  if (
    namesSharedLocalOverlay &&
    read.config.version === PROJECT_ENV_CONFIG_VERSION_2 &&
    hasSecretEntries({ config: read.config }) &&
    selectedAsLocal ===
      (await isLegacyTrackedLocalOverlay({
        projectRoot: opts.projectRoot,
        projectDir: opts.projectDir,
      }))
  ) {
    throw new ClosedCliError(
      `Refusing to change ${filePath} through --env ${PROJECT_ENV_LOCAL_SEGMENT}: the write would change whether this file is the machine-local base layer or the shared overlay named "${PROJECT_ENV_LOCAL_SEGMENT}", and the secrets in it are bound to the layer they were written for. Use --local for the machine-local layer; nothing was written.`
    );
  }
  const secrets = await projectEnvMutationKey(opts, read.config);
  const hasSet = opts.changes.some((change) => change.op === "set");
  if (hasSet && selectedAsLocal && opts.repairGitignore !== false) {
    await ensureHackDirGitignoreForLocalEnvWrite({
      projectDir: opts.projectDir,
    });
  }
  const inheritsLocal =
    opts.local === true &&
    opts.changes.some((change) => change.op === "unset") &&
    (await resolvePrimaryLocalProjectDir(opts)) !== null;
  const next = nextProjectEnvLayer({
    ...opts,
    config: read.config,
    inheritsLocal,
    keyText: secrets.keyText,
  });
  let changed = next.changed;
  if (changed || hasSet) {
    changed = await writeProjectEnvConfigFile({
      projectRoot: opts.projectRoot,
      path: filePath,
      config: next.config,
      maxBytes: opts.maxBytes,
      validate: opts.expected?.validate,
      beforePublish: opts.beforePublish,
      noFollow: opts.expected !== undefined,
      expectedExisting: text,
      // The placement readers select, so a local base layer reached through
      // `--env local` is still created private and ignored.
      machineLocal: selectedAsLocal,
      repairGitignore: opts.repairGitignore,
    });
  }
  return { changed, filePath, createdKey: secrets.createdKey };
}

function nextProjectEnvLayer(opts: {
  readonly config: ProjectEnvConfig;
  readonly envName: string | null;
  readonly changes: readonly ProjectEnvLayerChange[];
  readonly inheritsLocal: boolean;
  readonly keyText: string | null;
}) {
  const values: ProjectEnvValuesByScope = structuredClone(opts.config.values);
  const layer =
    opts.keyText !== null &&
    opts.changes.some((change) => change.op === "set" && change.secret)
      ? projectEnvLayerForSecretWrite(opts.config, opts.keyText)
      : opts.config;
  let changed = false;
  for (const change of opts.changes) {
    changed =
      applyProjectEnvLayerChange({ ...opts, layer, values, change }) || changed;
  }
  return {
    changed,
    config: copyProjectEnvLayer(layer, {
      environment: opts.envName ?? "default",
      values,
    }),
  };
}

async function projectEnvMutationKey(
  opts: Parameters<typeof mutateProjectEnvLayer>[0],
  config: ProjectEnvConfig
) {
  if (!opts.changes.some((change) => change.op === "set" && change.secret)) {
    return { keyText: null, createdKey: false };
  }
  // Entries being replaced do not need to open with the current reader key.
  // All untouched ciphertext must still open with it.
  const values = structuredClone(config.values);
  for (const change of opts.changes) {
    if (Object.hasOwn(values, change.scope)) {
      delete values[change.scope]?.[change.key];
    }
  }
  const result = await resolveProjectEnvHydrationKey({
    projectRoot: opts.projectRoot,
    config: copyProjectEnvLayer(config, { values }),
    secret: true,
    refuse: projectEnvSetKeyRefusal,
  });
  if (result.keyText === null) {
    throw projectEnvSetKeyRefusal("wrong_key");
  }
  return result;
}

function applyProjectEnvLayerChange(opts: {
  /** The layer being written, already in the format its key needs. */
  readonly layer: ProjectEnvConfig;
  readonly values: ProjectEnvValuesByScope;
  readonly change: ProjectEnvLayerChange;
  readonly inheritsLocal: boolean;
  readonly keyText: string | null;
}): boolean {
  const { values, change } = opts;
  const entries = { ...values[change.scope] };
  if (change.op === "set" && change.reference === true) {
    const previous = entries[change.key] ?? null;
    if (isProjectEnvReferenceValue(previous) && previous.ref === change.value) {
      return false;
    }
    entries[change.key] = { ref: change.value };
  } else if (change.op === "set") {
    entries[change.key] =
      change.secret && opts.keyText !== null
        ? stableProjectEnvSecretValue({
            previous: entries[change.key],
            plaintext: change.value,
            keyText: opts.keyText,
            context: projectEnvValueContext(
              opts.layer,
              change.scope,
              change.key
            ),
          })
        : change.value;
  } else if (opts.inheritsLocal) {
    if (entries[change.key] === null) {
      return false;
    }
    entries[change.key] = null;
  } else {
    if (!Object.hasOwn(entries, change.key)) {
      return false;
    }
    delete entries[change.key];
  }

  if (change.scope !== "global" && Object.keys(entries).length === 0) {
    delete values[change.scope];
  } else {
    values[change.scope] = entries;
  }
  return true;
}

/** Closed reasons `hydrateProjectEnvLocalLayer` refuses with; none writes a layer. */
export const PROJECT_ENV_HYDRATION_REFUSAL_REASONS = [
  "tracked_layer",
  "tracking_unknown",
  "locked",
  "stale_lock",
  "unreadable_layer",
  "wrong_key",
  "key_env_only",
  "secret_downgrade",
  "concurrent_write",
] as const;

export type ProjectEnvHydrationRefusalReason =
  (typeof PROJECT_ENV_HYDRATION_REFUSAL_REASONS)[number];

const PROJECT_ENV_HYDRATION_LOCK_FILENAME = "env-hydrate.lock";
const PROJECT_ENV_HYDRATION_NOTHING_WRITTEN = "No env layer was changed.";

function projectEnvHydrationRefusalMessage(opts: {
  readonly reason: ProjectEnvHydrationRefusalReason;
  readonly lockPath: string;
}): string {
  switch (opts.reason) {
    case "tracked_layer":
      return "Refusing to hydrate: git tracks the machine-local env layer, so hydrated values would be committed. Untrack it with `git rm --cached` and retry.";
    case "tracking_unknown":
      return "Refusing to hydrate: this checkout is a git repository, but git could not report whether it tracks the machine-local env layer (for example after a safe.directory refusal, with a damaged index, or without git installed), so hydrated values could be committed. Make `git status` work in this checkout and retry.";
    case "locked":
      return "Refusing to hydrate: another `hack env hydrate` is writing this project's machine-local env layer. Retry when it finishes.";
    case "stale_lock":
      return `Refusing to hydrate: an interrupted \`hack env hydrate\` left its lock at ${opts.lockPath}, and the process that held it has exited. Remove that file and retry.`;
    case "unreadable_layer":
      return "Refusing to hydrate: the machine-local env layer is not a readable, valid env file. Fix or remove it and retry.";
    case "wrong_key":
      return `Refusing to hydrate: a secret already in the machine-local env layer does not decrypt under the project env key, or no key is available. Restore the matching ${PROJECT_ENV_KEY_FILENAME} and retry.`;
    case "key_env_only":
      return `Refusing to hydrate secrets: ${PROJECT_ENV_SECRET_KEY_ENV} is set but no ${PROJECT_ENV_KEY_FILENAME} exists, and creating one would replace that key for every layer. Store the same key in ${PROJECT_ENV_KEY_FILENAME} and retry.`;
    case "secret_downgrade":
      return "Refusing to hydrate without --secret: an imported key is stored as a secret in the machine-local env layer, and a plain import would replace its ciphertext with plaintext. Re-run with --secret, or first remove that key with `hack env unset <key> --local` if it should be stored as plain text.";
    case "concurrent_write":
      return "Refusing to hydrate: the machine-local env layer changed while hydration was preparing it. Re-run hydration.";
    default:
      return "Refusing to hydrate.";
  }
}

/**
 * Closed, value-free refusal from `hydrateProjectEnvLocalLayer`. The message
 * names no key, value or input line; it may name Hack's own lock path.
 */
export class ProjectEnvHydrationRefusalError extends ClosedCliError {
  readonly reason: ProjectEnvHydrationRefusalReason;

  constructor(opts: {
    readonly reason: ProjectEnvHydrationRefusalReason;
    readonly lockPath: string;
  }) {
    super(
      `${projectEnvHydrationRefusalMessage(opts)} ${PROJECT_ENV_HYDRATION_NOTHING_WRITTEN}`
    );
    this.name = "ProjectEnvHydrationRefusalError";
    this.reason = opts.reason;
  }
}

export type ProjectEnvHydrationResult = {
  readonly filePath: string;
  readonly scope: string;
  readonly changed: boolean;
  readonly createdKey: boolean;
  /** Imported keys that the layer's scope did not hold. Sorted. */
  readonly added: readonly string[];
  /** Imported keys whose stored entry was replaced. Sorted. */
  readonly updated: readonly string[];
  /** Imported keys whose stored entry already held the value. Sorted. */
  readonly unchanged: readonly string[];
};

/**
 * Writes several values into the machine-local env layer in one commit.
 *
 * Contract:
 * - Only the effective machine-local layer for `envName` is written
 *   (`hack.env.local.yaml` or `hack.env.<overlay>.local.yaml`); a layer that
 *   git tracks is refused, and so is any layer inside a git checkout where
 *   git cannot answer (fail closed). Tracked defaults are never read for
 *   writing.
 * - A layer that exists but is not a valid env file is refused, never
 *   replaced, so hand-written content is not lost.
 * - Without `secret`, an imported key that the target scope stores as a
 *   secret is refused rather than downgraded to plaintext.
 * - Keys outside `entries`, other scopes and removal markers for other keys
 *   are kept as they are. An imported key replaces that key's local entry.
 * - Idempotent: an entry that already holds its value is kept unchanged (a
 *   secret keeps its ciphertext, a scalar keeps its YAML type). When no entry
 *   changes, the file is not rewritten at all. A changed or newly secret value
 *   gets new ciphertext with a fresh IV.
 * - All-or-nothing: the whole new layer is published by one rename. Every
 *   refusal ({@link ProjectEnvHydrationRefusalError}) happens before that
 *   rename, so the previous layer stays in place.
 * - Concurrency: hydrations of one project are serialized by an exclusive
 *   lock file under `.internal/`; a second hydration refuses instead of
 *   waiting. A lock left by a killed process is reported, not removed. Inside
 *   it, hydration takes the layer's write lock (`withEnvLayerLock`), the same
 *   one `hack env set`/`unset` hold, waiting a bounded time for them. The
 *   write is also a compare-and-swap against the bytes read, so a writer that
 *   takes no lock and changed the layer meanwhile makes hydration refuse
 *   rather than overwrite it.
 * - Wrong key: every secret already in the layer must decrypt under the key
 *   readers would use, or hydration refuses. Secret mode encrypts with the key
 *   file `hack env add --secret` uses and refuses to create one while only
 *   `HACK_ENV_SECRET_KEY` provides a key.
 *
 * Values never appear in errors or results; results name only keys.
 */
export async function hydrateProjectEnvLocalLayer(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName: string | null;
  readonly scope: string;
  /** Validated keys to plaintext values. */
  readonly entries: ReadonlyMap<string, string>;
  readonly secret: boolean;
}): Promise<ProjectEnvHydrationResult> {
  await assertEnvLayerProjectDirectory({ projectDir: opts.projectDir });
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  for (const key of opts.entries.keys()) {
    if (!PROJECT_ENV_KEY_PATTERN.test(key)) {
      throw new ClosedCliError(ENV_KEY_INVALID_MESSAGE);
    }
  }
  const scope = assertValidProjectEnvScopeName({ scopeName: opts.scope });
  const filePath = await resolveProjectEnvEffectiveLocalConfigPath({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
  });
  await assertProjectEnvLayerPath({
    projectRoot: opts.projectRoot,
    path: filePath,
  });
  const lockPath = resolve(
    opts.projectDir,
    ".internal",
    PROJECT_ENV_HYDRATION_LOCK_FILENAME
  );
  const refuse = (reason: ProjectEnvHydrationRefusalReason) =>
    new ProjectEnvHydrationRefusalError({ reason, lockPath });

  const tracked = await isGitTrackedProjectEnvPath({
    projectRoot: opts.projectRoot,
    path: filePath,
  });
  if (tracked === true) {
    throw refuse("tracked_layer");
  }
  // `null` covers both "not a repository" and "git failed" (a safe.directory
  // refusal, a damaged index, git missing). Only the first is safe to write.
  if (
    tracked === null &&
    (await isInsideGitCheckoutMarker({ startDir: opts.projectRoot }))
  ) {
    throw refuse("tracking_unknown");
  }

  const release = await acquireProjectEnvHydrationLock({
    projectDir: opts.projectDir,
    lockPath,
    refuse,
  });
  try {
    // Also take the per-layer lock that `hack env set`/`unset` hold, so a
    // concurrent set of another key waits instead of making hydration refuse
    // as `concurrent_write` (or being overwritten).
    return await withEnvLayerLock({
      layerPath: filePath,
      run: async () =>
        await hydrateLockedProjectEnvLayer({
          ...opts,
          scope,
          filePath,
          refuse,
        }),
    });
  } finally {
    await release();
  }
}

type ProjectEnvHydrationRefuse = (
  reason: ProjectEnvHydrationRefusalReason
) => Error;

async function hydrateLockedProjectEnvLayer(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName: string | null;
  readonly scope: string;
  readonly entries: ReadonlyMap<string, string>;
  readonly secret: boolean;
  readonly filePath: string;
  readonly refuse: ProjectEnvHydrationRefuse;
}): Promise<ProjectEnvHydrationResult> {
  const environment = opts.envName ?? "default";
  const layer = await readProjectEnvHydrationLayer({
    projectRoot: opts.projectRoot,
    filePath: opts.filePath,
    environment,
    refuse: opts.refuse,
  });
  const key = await resolveProjectEnvHydrationKey({
    projectRoot: opts.projectRoot,
    config: layer.config,
    secret: opts.secret,
    refuse: opts.refuse,
  });
  const previousScope = layer.config.values[opts.scope] ?? {};
  if (
    !opts.secret &&
    [...opts.entries.keys()].some((entryKey) => {
      const previous = Object.hasOwn(previousScope, entryKey)
        ? previousScope[entryKey]
        : undefined;
      return (
        previous !== undefined &&
        previous !== null &&
        isProjectEnvSecretValue(previous)
      );
    })
  ) {
    // A plain import would silently drop at-rest encryption for that key.
    throw opts.refuse("secret_downgrade");
  }
  const target =
    key.keyText === null
      ? layer.config
      : projectEnvLayerForSecretWrite(layer.config, key.keyText);
  const plan = planProjectEnvHydration({
    previousScope,
    entries: opts.entries,
    keyText: key.keyText,
    context: (name) => projectEnvValueContext(target, opts.scope, name),
  });
  const result = {
    filePath: opts.filePath,
    scope: opts.scope,
    createdKey: key.createdKey,
    added: plan.added,
    updated: plan.updated,
    unchanged: plan.unchanged,
  };
  if (plan.added.length === 0 && plan.updated.length === 0) {
    // Nothing to change: leave the layer's bytes, including hand edits, alone.
    return { ...result, changed: false };
  }

  const nextValues: ProjectEnvValuesByScope = {
    ...layer.config.values,
    [opts.scope]: plan.nextScope,
  };
  if (!("global" in nextValues)) {
    nextValues.global = {};
  }
  await ensureHackDirGitignoreForLocalEnvWrite({ projectDir: opts.projectDir });
  try {
    await writeProjectEnvConfigFile({
      projectRoot: opts.projectRoot,
      path: opts.filePath,
      config: copyProjectEnvLayer(target, { environment, values: nextValues }),
      expectedExisting: layer.text,
      machineLocal: true,
    });
  } catch (error: unknown) {
    if (error instanceof AtomicWriteConflictError) {
      throw opts.refuse("concurrent_write");
    }
    throw error;
  }
  return { ...result, changed: true };
}

/** The layer's exact bytes (null when absent) and its parsed config. */
async function readProjectEnvHydrationLayer(opts: {
  readonly projectRoot: string;
  readonly filePath: string;
  readonly environment: string;
  readonly refuse: ProjectEnvHydrationRefuse;
}): Promise<{
  readonly text: string | null;
  readonly config: ProjectEnvConfig;
}> {
  await assertProjectEnvLayerPath({
    projectRoot: opts.projectRoot,
    path: opts.filePath,
  });
  let text: string | null;
  try {
    text = await readProjectEnvLayerText({
      projectRoot: opts.projectRoot,
      path: opts.filePath,
      strictRead: true,
    });
  } catch {
    throw opts.refuse("unreadable_layer");
  }
  const read = parseProjectEnvConfigText({
    path: opts.filePath,
    environment: opts.environment,
    text,
    // Hydration only writes machine-local layers.
    local: true,
  });
  if (read.parseError !== undefined) {
    throw opts.refuse("unreadable_layer");
  }
  return { text, config: read.config };
}

/**
 * Checks every secret already in the layer against the key readers use and,
 * in secret mode, selects (or first creates) the encryption key.
 */
async function resolveProjectEnvHydrationKey(opts: {
  readonly projectRoot: string;
  readonly config: ProjectEnvConfig;
  readonly secret: boolean;
  readonly refuse: ProjectEnvHydrationRefuse;
}): Promise<{ readonly keyText: string | null; readonly createdKey: boolean }> {
  const existingSecrets = projectEnvLayerSecrets(opts.config);
  if (!opts.secret && existingSecrets.length === 0) {
    // Plain values into a layer with no ciphertext: no key takes part, so
    // none is looked for, whatever state a leftover key is in.
    return { keyText: null, createdKey: false };
  }
  const override = currentProjectEnvKeyOverride();
  const fileKey = override
    ? null
    : await readExistingProjectEnvKeyFileText({
        projectRoot: opts.projectRoot,
      });
  const environmentKey = override
    ? await readProjectEnvKeyOverride({ override })
    : process.env[PROJECT_ENV_SECRET_KEY_ENV]?.trim() || null;
  // The same priority `resolveProjectEnvKey` gives readers of this layer.
  const readerKey = fileKey ?? environmentKey;
  const opensAll =
    readerKey !== null &&
    existingSecrets.every((secret) =>
      canDecryptProjectEnvValue({
        ciphertext: secret.secure,
        keyText: readerKey,
        context: secret.context,
      })
    );
  if (existingSecrets.length > 0 && !opensAll) {
    throw opts.refuse("wrong_key");
  }
  if (!opts.secret) {
    return { keyText: null, createdKey: false };
  }
  if (override) {
    // One-run override (R26): encrypt with that key; never create a file.
    if (readerKey === null) {
      throw new ProjectEnvKeyMissingError(
        projectEnvKeyOverrideMissingMessage()
      );
    }
    await assertProjectEnvKeyOverrideEncryptable({
      projectRoot: opts.projectRoot,
      override,
      keyText: readerKey,
      refuse: () => opts.refuse("wrong_key"),
    });
    return { keyText: readerKey, createdKey: false };
  }
  if (fileKey === null && readerKey !== null) {
    throw opts.refuse("key_env_only");
  }
  const ensured = await ensureProjectEnvSecretKey({
    projectRoot: opts.projectRoot,
  });
  if (readerKey !== null && ensured.keyText !== readerKey) {
    throw opts.refuse("wrong_key");
  }
  return { keyText: ensured.keyText, createdKey: ensured.created };
}

/**
 * HACK-2169 (F8): legacy migration of keychain secrets never creates a key
 * file while only `HACK_ENV_SECRET_KEY` holds the key, since the new file
 * would shadow it and committed secrets encrypted under it would stop
 * decrypting. Refused before any migration file is written.
 */
async function refuseMigrationKeyShadowingEnvironmentKey(opts: {
  readonly projectRoot: string;
}): Promise<void> {
  if (!process.env[PROJECT_ENV_SECRET_KEY_ENV]?.trim()) {
    return;
  }
  const fileKey = await readExistingProjectEnvKeyFileText({
    projectRoot: opts.projectRoot,
  });
  if (fileKey === null) {
    throw new ClosedCliError(
      `Refusing legacy env migration: ${PROJECT_ENV_SECRET_KEY_ENV} is set but no ${PROJECT_ENV_KEY_FILENAME} exists, and creating one would replace that key for every layer. Store the same key in ${PROJECT_ENV_KEY_FILENAME} (owner-only, untracked) and retry. No env migration files were written.`
    );
  }
}

/**
 * Closed, value-free refusals for writing a secret with `hack env add
 * --secret` or `hack env set` (HACK-2169); the key rules are hydration's.
 */
function projectEnvSetKeyRefusal(
  reason: ProjectEnvHydrationRefusalReason
): ProjectEnvKeyRefusalError {
  if (reason === "key_env_only") {
    return new ProjectEnvKeyRefusalError(
      `Refusing to store a secret: ${PROJECT_ENV_SECRET_KEY_ENV} is set but no ${PROJECT_ENV_KEY_FILENAME} exists. A new key file would be used instead of that key, so existing secrets would stop decrypting. To use that key for this run, retry with --key-env ${PROJECT_ENV_SECRET_KEY_ENV}; to keep it, store the same key in ${PROJECT_ENV_KEY_FILENAME} (owner-only, untracked) and retry. Nothing was written.`
    );
  }
  return new ProjectEnvKeyRefusalError(
    `Refusing to store a secret: a secret already in this env layer does not decrypt under the project env key, or no key is available, and a value encrypted under another key would leave the layer with mixed keys. Restore the matching ${PROJECT_ENV_KEY_FILENAME} (or set ${PROJECT_ENV_SECRET_KEY_ENV} to it) and retry; nothing was written. \`hack doctor\` reports the layer.`
  );
}

/** Pure merge of imported entries into one scope; keys are reported sorted. */
function planProjectEnvHydration(opts: {
  readonly previousScope: Readonly<Record<string, ProjectEnvStoredValue>>;
  readonly entries: ReadonlyMap<string, string>;
  /** Encrypts every imported value when set; stores plain values when null. */
  readonly keyText: string | null;
  /** The v2 context of a key in the target layer and scope. */
  readonly context: (name: string) => ProjectEnvValueContext | null;
}) {
  const nextScope: Record<string, ProjectEnvStoredValue> = {
    ...opts.previousScope,
  };
  const added: string[] = [];
  const updated: string[] = [];
  const unchanged: string[] = [];
  const keys = [...opts.entries.keys()].sort((left, right) =>
    left.localeCompare(right)
  );
  for (const key of keys) {
    const plaintext = opts.entries.get(key) ?? "";
    const previous = Object.hasOwn(opts.previousScope, key)
      ? opts.previousScope[key]
      : undefined;
    const stored: ProjectEnvStoredValue =
      opts.keyText === null
        ? stableProjectEnvPlainValue({ previous, plaintext })
        : stableProjectEnvSecretValue({
            previous,
            plaintext,
            keyText: opts.keyText,
            context: opts.context(key),
          });
    if (sameProjectEnvStoredValue(previous, stored)) {
      unchanged.push(key);
      continue;
    }
    (previous === undefined ? added : updated).push(key);
    nextScope[key] = stored;
  }
  return { nextScope, added, updated, unchanged };
}

/** A plain scalar that already prints as `plaintext` keeps its YAML type. */
function stableProjectEnvPlainValue(opts: {
  readonly previous: ProjectEnvStoredValue | undefined;
  readonly plaintext: string;
}): ProjectEnvStoredValue {
  const previous = opts.previous;
  if (
    (typeof previous === "string" ||
      typeof previous === "number" ||
      typeof previous === "boolean") &&
    String(previous) === opts.plaintext
  ) {
    return previous;
  }
  return opts.plaintext;
}

function sameProjectEnvStoredValue(
  previous: ProjectEnvStoredValue | undefined,
  next: ProjectEnvStoredValue
): boolean {
  if (previous === undefined || previous === null || next === null) {
    return previous === next;
  }
  if (isProjectEnvSecretValue(previous) || isProjectEnvSecretValue(next)) {
    return (
      isProjectEnvSecretValue(previous) &&
      isProjectEnvSecretValue(next) &&
      previous.secure === next.secure
    );
  }
  if (
    isProjectEnvReferenceValue(previous) ||
    isProjectEnvReferenceValue(next)
  ) {
    return (
      isProjectEnvReferenceValue(previous) &&
      isProjectEnvReferenceValue(next) &&
      previous.ref === next.ref
    );
  }
  return previous === next;
}

function canDecryptProjectEnvValue(opts: {
  readonly ciphertext: string;
  readonly keyText: string;
  readonly context: ProjectEnvValueContext | null;
}): boolean {
  try {
    decryptProjectEnvValue(opts);
    return true;
  } catch {
    return false;
  }
}

/** One env layer's secrets, counted against the key readers use. */
export type ProjectEnvLayerKeyReport = {
  readonly path: string;
  readonly secretCount: number;
  /** Secrets that open under the readers' key; null when no key is available. */
  readonly openCount: number | null;
  /** The layer, as `hack env` options select it. */
  readonly envName: string | null;
  readonly local: boolean;
  /**
   * True for a primary checkout's local layer that this linked worktree
   * inherits: `hack env` must be run in the primary checkout to change it.
   */
  readonly inherited: boolean;
  /**
   * Names (never values) of the secrets the readers' key does not open,
   * by scope ("global" or a service), so they can be re-entered; empty
   * when no key is available.
   */
  readonly unopened: readonly {
    readonly scope: string;
    readonly name: string;
  }[];
};

/**
 * Every overlay name an env layer file in the project dir implies, for the
 * integrity inspection: `hack.env.<name>.yaml` and
 * `hack.env.<name>.local.yaml`, of any entry type (in-project links are
 * supported layers; the read checks where they lead and reports anything
 * runtime refuses, such as a directory). This adds
 * what {@link listProjectEnvOverlayNames} leaves out: overlays that exist
 * only as their machine-local layer, and symlinked layers. `default` and
 * the bare local file are default layers, not overlays. Unlistable
 * directories yield none.
 */
async function listProjectEnvInspectedOverlayNames(opts: {
  readonly projectDir: string;
}): Promise<readonly string[]> {
  const localSuffix = `.${PROJECT_ENV_LOCAL_SEGMENT}`;
  // Only a missing directory has no layers; any other listing failure
  // throws, so the caller reports it instead of finding nothing.
  const entries = await readdir(opts.projectDir, { withFileTypes: true }).catch(
    (error: unknown) => {
      if (isRecord(error) && error.code === "ENOENT") {
        return [];
      }
      throw error;
    }
  );
  return (
    entries
      // Any entry type: a directory or other non-regular entry named like a
      // layer is an existing layer runtime refuses, so its read reports it.
      .map((entry) => entry.name)
      .filter(
        (name) =>
          name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
          name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
      )
      .map((name) =>
        name.slice(
          PROJECT_ENV_CONFIG_FILENAME_PREFIX.length,
          -PROJECT_ENV_CONFIG_FILENAME_SUFFIX.length
        )
      )
      .map((name) =>
        name.endsWith(localSuffix) ? name.slice(0, -localSuffix.length) : name
      )
      .filter(
        (name) =>
          name.length > 0 &&
          name !== "default" &&
          name !== PROJECT_ENV_LOCAL_SEGMENT
      )
  );
}

/**
 * Read-only (HACK-2169): for every committed and machine-local env layer of
 * this project, how many secrets it holds and how many open under the key
 * readers would use (key file, else `HACK_ENV_SECRET_KEY`). Nothing is
 * created, copied or decrypted into the result: it carries counts and the
 * names of secrets that do not open, never a value. Absent layers and
 * layers without secrets are left out. A layer that exists but cannot be
 * read or parsed, a directory that cannot be listed, and inheritance that
 * cannot be resolved are returned as `failures`, never as "no secrets",
 * so a caller cannot report success for what it did not inspect.
 */
export async function inspectProjectEnvLayerKeys(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<{
  readonly reports: readonly ProjectEnvLayerKeyReport[];
  readonly failures: readonly ProjectEnvLayerInspectionFailure[];
}> {
  let fileKey: string | null = null;
  try {
    fileKey = await readExistingProjectEnvKeyFileText({
      projectRoot: opts.projectRoot,
    });
  } catch {
    // A refused key file is reported by the env key check; no key here.
    fileKey = null;
  }
  const readerKey =
    fileKey ?? (process.env[PROJECT_ENV_SECRET_KEY_ENV]?.trim() || null);
  const reports: ProjectEnvLayerKeyReport[] = [];
  const listed = await listInspectedProjectEnvLayers(opts);
  const failures: ProjectEnvLayerInspectionFailure[] = [...listed.failures];
  for (const layer of listed.layers) {
    // Each layer is read the way runtime reads it. Absent is nothing to
    // check; one that exists but runtime refuses or cannot read is a
    // failure, as is one that does not parse.
    let text: string | null;
    try {
      text = await layer.read();
    } catch {
      failures.push({
        path: layer.path,
        inherited: layer.inherited,
        what: "layer",
      });
      continue;
    }
    if (text === null) {
      continue;
    }
    const report = projectEnvLayerKeyReport({ ...layer, text, readerKey });
    if (report === "unparsed") {
      failures.push({
        path: layer.path,
        inherited: layer.inherited,
        what: "layer",
      });
    } else if (report !== null) {
      reports.push(report);
    }
  }
  return { reports, failures };
}

/**
 * What the layer inspection could not check (HACK-2169), value-free: a
 * layer that exists but cannot be read or parsed, a directory whose layers
 * cannot be listed, or a linked worktree whose inherited layers cannot be
 * resolved.
 */
export type ProjectEnvLayerInspectionFailure = {
  readonly path: string;
  readonly inherited: boolean;
  readonly what: "layer" | "directory" | "inheritance";
};

type InspectedProjectEnvLayer = {
  readonly path: string;
  readonly envName: string | null;
  readonly local: boolean;
  readonly inherited: boolean;
  readonly read: () => Promise<string | null>;
};

/**
 * The layers runtime may read for this checkout, each with runtime's read:
 * the committed and machine-local layers of every overlay found here, and,
 * in a linked worktree that inherits local inputs, the primary checkout's
 * local default and overlay layers (read with the same inheritance guards).
 */
async function listInspectedProjectEnvLayers(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<{
  readonly layers: readonly InspectedProjectEnvLayer[];
  readonly failures: readonly ProjectEnvLayerInspectionFailure[];
}> {
  const failures: ProjectEnvLayerInspectionFailure[] = [];
  const listingFailed = () => {
    if (!failures.some((failure) => failure.path === opts.projectDir)) {
      failures.push({
        path: opts.projectDir,
        inherited: false,
        what: "directory",
      });
    }
    return [] as readonly string[];
  };
  const committedOverlays = await listProjectEnvOverlayNames({
    projectDir: opts.projectDir,
  }).catch(listingFailed);
  // An overlay may exist only as its machine-local layer (`env set --env
  // <name> --local` writes no committed file), or as a symlinked layer;
  // inspect those too.
  const overlays = [
    ...new Set([
      ...committedOverlays,
      ...(await listProjectEnvInspectedOverlayNames(opts).catch(listingFailed)),
    ]),
  ];
  const layers = new Map<string, InspectedProjectEnvLayer>();
  // The first label for a path wins, and the default layers come first.
  // Defensive: overlay discovery already leaves out `local` in a non-legacy
  // project, so no overlay path can collide with a default layer today;
  // this keeps a default layer's `--local` advice correct if that changes.
  const addLayer = (layer: Omit<InspectedProjectEnvLayer, "read">) => {
    if (!layers.has(layer.path)) {
      layers.set(layer.path, {
        ...layer,
        read: () =>
          readProjectEnvLayerText({
            projectRoot: opts.projectRoot,
            path: layer.path,
            strictRead: true,
          }),
      });
    }
  };
  for (const envName of [null, ...overlays]) {
    addLayer({
      path: resolveProjectEnvConfigPath({
        projectDir: opts.projectDir,
        envName,
      }),
      envName,
      local: false,
      inherited: false,
    });
    // The file `hack env set/unset --local` acts on, including a
    // legacy-compatible local default layer.
    addLayer({
      path: await resolveProjectEnvEffectiveLocalConfigPath({
        ...opts,
        envName,
      }).catch(() =>
        resolveProjectEnvLocalConfigPath({
          projectDir: opts.projectDir,
          envName,
        })
      ),
      envName,
      local: true,
      inherited: false,
    });
  }
  const inherited = await listInheritedProjectEnvLayers({ ...opts, overlays });
  return {
    layers: [...layers.values(), ...inherited.layers],
    failures: [...failures, ...inherited.failures],
  };
}

/**
 * The primary checkout's local layers a linked worktree inherits, as
 * `readProjectEnvLayers` selects them: its effective local default layer
 * and the local layer of each overlay name (this checkout's and the
 * primary's own). None outside a linked worktree that inherits.
 */
async function listInheritedProjectEnvLayers(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly overlays: readonly string[];
}): Promise<{
  readonly layers: readonly InspectedProjectEnvLayer[];
  readonly failures: readonly ProjectEnvLayerInspectionFailure[];
}> {
  let primaryDir: string | null;
  try {
    primaryDir = await resolvePrimaryLocalProjectDir(opts);
  } catch {
    // Runtime refuses the same way; what it would inherit is unknown.
    return {
      layers: [],
      failures: [
        { path: opts.projectDir, inherited: true, what: "inheritance" },
      ],
    };
  }
  if (primaryDir === null) {
    return { layers: [], failures: [] };
  }
  const primaryRoot = dirname(primaryDir);
  const failures: ProjectEnvLayerInspectionFailure[] = [];
  const primaryOverlays = await listProjectEnvInspectedOverlayNames({
    projectDir: primaryDir,
  }).catch(() => {
    failures.push({ path: primaryDir, inherited: true, what: "directory" });
    return [] as readonly string[];
  });
  const read = (path: string) => async () => {
    await assertProjectEnvLayerPath({ projectRoot: primaryRoot, path });
    await validatePrimaryLocalFile(path);
    return await readPrimaryLocalFile(path);
  };
  // Resolving the primary's local default checks its path (runtime does
  // the same and refuses); a failure is reported, never taken as absent.
  const defaultPath = await resolveProjectEnvEffectiveLocalConfigPath({
    projectRoot: primaryRoot,
    projectDir: primaryDir,
    envName: null,
  }).catch(() => {
    failures.push({
      path: resolveProjectEnvLocalConfigPath({
        projectDir: primaryDir,
        envName: null,
      }),
      inherited: true,
      what: "layer",
    });
    return null;
  });
  const layers: InspectedProjectEnvLayer[] =
    defaultPath === null
      ? []
      : [
          {
            path: defaultPath,
            envName: null,
            local: true,
            inherited: true,
            read: read(defaultPath),
          },
        ];
  for (const envName of new Set([...opts.overlays, ...primaryOverlays])) {
    const path = resolveProjectEnvLocalConfigPath({
      projectDir: primaryDir,
      envName,
    });
    layers.push({
      path,
      envName,
      local: true,
      inherited: true,
      read: read(path),
    });
  }
  return { layers, failures };
}

/**
 * One layer's secret counts against the readers' key; null without
 * secrets, `unparsed` when the text is not a valid env layer.
 */
function projectEnvLayerKeyReport(opts: {
  readonly path: string;
  readonly envName: string | null;
  readonly local: boolean;
  readonly inherited: boolean;
  readonly text: string;
  readonly readerKey: string | null;
}): ProjectEnvLayerKeyReport | "unparsed" | null {
  const read = parseProjectEnvConfigText({
    path: opts.path,
    environment: "default",
    text: opts.text,
    local: opts.local,
  });
  if (read.parseError !== undefined) {
    return "unparsed";
  }
  const secrets = projectEnvLayerSecrets(read.config);
  if (secrets.length === 0) {
    return null;
  }
  const readerKey = opts.readerKey;
  const unopened =
    readerKey === null
      ? []
      : secrets
          .filter(
            (secret) =>
              !canDecryptProjectEnvValue({
                ciphertext: secret.secure,
                keyText: readerKey,
                context: secret.context,
              })
          )
          .map(({ scope, name }) => ({ scope, name }));
  return {
    path: opts.path,
    envName: opts.envName,
    local: opts.local,
    inherited: opts.inherited,
    secretCount: secrets.length,
    openCount: readerKey === null ? null : secrets.length - unopened.length,
    unopened,
  };
}

/**
 * The key file `ensureProjectEnvSecretKey` would select (checkout-local,
 * existing shared, then the primary checkout's), read without creating,
 * copying or adopting anything.
 */
async function readExistingProjectEnvKeyFileText(opts: {
  readonly projectRoot: string;
}): Promise<string | null> {
  const localKey = await readLegacyProjectEnvKeyFile({
    path: resolveProjectEnvKeyPath({ projectRoot: opts.projectRoot }),
  });
  if (localKey !== null) {
    return localKey;
  }
  const sharedKeyPath = await resolveProjectEnvSharedKeyPath({
    projectRoot: opts.projectRoot,
  });
  const sharedKey =
    sharedKeyPath === null
      ? null
      : await readLegacyProjectEnvKeyFile({ path: sharedKeyPath });
  if (sharedKey !== null) {
    return sharedKey;
  }
  const inherited = await resolveInheritedProjectEnvKey({
    projectRoot: opts.projectRoot,
  });
  return inherited?.keyText ?? null;
}

/**
 * Takes the project's hydration lock: `.internal/env-hydrate.lock`, created
 * exclusively (no symlink follow, mode 0600) and holding the owner's PID.
 * `.internal` itself must be a real directory (or absent, then created).
 *
 * An existing lock is never removed or taken over, because a second process
 * cannot prove the first one is gone without racing a third. It refuses as
 * `locked` while the recorded PID is alive (or unreadable, which includes a
 * lock still being written) and as `stale_lock` once that process has exited.
 * The returned release removes the lock only while the path still names the
 * file this call created.
 */
async function acquireProjectEnvHydrationLock(opts: {
  readonly projectDir: string;
  readonly lockPath: string;
  readonly refuse: ProjectEnvHydrationRefuse;
}): Promise<() => Promise<void>> {
  // A symlinked or non-directory `.internal` (including a dangling link) is
  // refused as E_PATH_CONFLICT; the lock is never created through it.
  await ensureRealDirectoryForWrite(dirname(opts.lockPath), 0o700);
  await assertEnvLayerProjectDirectory({ projectDir: opts.projectDir });
  try {
    await createPrivateFileExclusive({
      path: opts.lockPath,
      text: `${process.pid}\n`,
    });
  } catch (error: unknown) {
    if (!(isRecord(error) && error.code === "EEXIST")) {
      throw error;
    }
    const holder = await readTextFile(opts.lockPath);
    const pid = Number.parseInt(holder?.trim() ?? "", 10);
    throw opts.refuse(
      Number.isSafeInteger(pid) && pid > 0 && !isProcessAlive(pid)
        ? "stale_lock"
        : "locked"
    );
  }
  const created = await lstat(opts.lockPath);
  return async () => {
    const current = await lstat(opts.lockPath).catch(() => null);
    if (
      current?.isFile() &&
      current.dev === created.dev &&
      current.ino === created.ino
    ) {
      await unlink(opts.lockPath).catch(() => undefined);
    }
  };
}

/** Signal 0 probes existence only; EPERM means a live process of another user. */
function isProcessAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error: unknown) {
    return isRecord(error) && error.code === "EPERM";
  }
}

function serializeProjectEnvConfig(config: ProjectEnvConfig): string {
  // Written field by field so a format-1 layer never gains an `id` and a
  // format-2 layer never loses one.
  const document =
    config.version === PROJECT_ENV_CONFIG_VERSION_2 && config.id !== undefined
      ? {
          version: config.version,
          environment: config.environment,
          secretsprovider: config.secretsprovider,
          id: config.id,
          values: config.values,
        }
      : {
          version: PROJECT_ENV_CONFIG_VERSION,
          environment: config.environment,
          secretsprovider: config.secretsprovider,
          values: config.values,
        };
  const yaml = YAML.stringify(document, null, 2);
  return yaml.endsWith("\n") ? yaml : `${yaml}\n`;
}

/**
 * Creates a machine-local layer of the `.env`-only migration as a private
 * (0600) file, published only where no entry exists. An existing entry,
 * including a symlink, refuses; nothing is replaced or followed.
 */
async function publishMigrationLocalLayer(opts: {
  readonly projectDir: string;
  readonly write: PlannedEnvLayerWrite;
}): Promise<void> {
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  const refusal = () =>
    new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `${opts.write.path} already exists or is not a regular file path.`,
    });
  const published = await publishPrivateFileExclusive({
    path: opts.write.path,
    text: serializeProjectEnvConfig(opts.write.config),
    directories: [opts.projectDir],
    refusal,
  });
  if (!published) {
    throw refusal();
  }
}

async function writeProjectEnvConfigFile(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly config: ProjectEnvConfig;
  /** Compare-and-swap guard; see `writeTextFileAtomicIfChanged`. */
  readonly expectedExisting?: string | null;
  readonly maxBytes?: number;
  readonly validate?: () => Promise<void>;
  readonly noFollow?: boolean;
  readonly beforePublish?: (text: string, mode: number) => Promise<void>;
  readonly repairGitignore?: boolean;
  /**
   * A machine-local layer, which may hold plaintext values: when this write
   * creates it, it is private (0600) from creation, and an existing layer
   * that predates that rule (or was made by hand) loses its group and other
   * permission bits when this write changes it (HACK-2165). The write is
   * refused unless {@link assertMachineLocalLayerWriteDestination} admits the
   * path.
   */
  readonly machineLocal?: boolean;
}): Promise<boolean> {
  const text = serializeProjectEnvConfig(opts.config);
  const beforePublish = opts.beforePublish;
  if (opts.maxBytes !== undefined && Buffer.byteLength(text) > opts.maxBytes) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: "The updated env layer exceeds the config file size limit.",
    });
  }
  await assertEnvLayerProjectDirectory({ projectDir: dirname(opts.path) });
  if (opts.machineLocal === true) {
    await assertMachineLocalLayerWriteDestination({
      projectRoot: opts.projectRoot,
      path: opts.path,
      repairGitignore: opts.repairGitignore,
    });
  }
  // Rename-committed: an interrupted mutation leaves the previous layer intact.
  return (
    await writeTextFileAtomicIfChanged(opts.path, text, {
      ...(opts.expectedExisting === undefined
        ? {}
        : { expectedExisting: opts.expectedExisting }),
      ...(opts.machineLocal === true
        ? { createMode: 0o600, tightenExisting: true }
        : {}),
      noFollowTarget: opts.machineLocal === true || opts.noFollow === true,
      beforePublish: beforePublish
        ? (mode) => beforePublish(text, mode)
        : undefined,
      validatePath: async (path) => {
        await opts.validate?.();
        if (
          opts.noFollow &&
          (await lstat(path).catch(() => null))?.isSymbolicLink()
        ) {
          throw new AtomicWriteConflictError();
        }
        await assertProjectEnvLayerPath({
          projectRoot: opts.projectRoot,
          path,
        });
        if (opts.machineLocal === true) {
          // Again immediately before the commit rename.
          await assertMachineLocalLayerNotLinked({ path: opts.path });
        }
      },
    })
  ).changed;
}

/** Fixed, value-free refusals of a machine-local layer write. */
export const MACHINE_LOCAL_LAYER_REFUSALS = {
  linked: (path: string) =>
    `Refused machine-local env write: ${path} is a symbolic link. A machine-local layer must be a regular file, so a value can never reach the file the link names (which may be tracked). Replace the link with a regular file and retry; values omitted.`,
  tracked: (path: string) =>
    `Refused machine-local env write: git tracks ${path}, so the value would be committed. Untrack it with \`git rm --cached -- ${path}\` and retry; values omitted.`,
  trackingUnknown: (path: string) =>
    `Refused machine-local env write: this checkout is a git repository, but git could not report whether it tracks ${path}, so the value could be committed. Make \`git status\` work in this checkout and retry; values omitted.`,
  notIgnored: (path: string) =>
    `Refused machine-local env write: git does not ignore ${path}, so the value could be committed. Make .hack/.gitignore writable (or ignore that path, and remove any rule that re-includes it) and retry; values omitted.`,
} as const;

async function assertMachineLocalLayerNotLinked(opts: {
  readonly path: string;
}): Promise<void> {
  const entry = await lstat(opts.path).catch(() => null);
  if (entry?.isSymbolicLink()) {
    throw new ClosedCliError(MACHINE_LOCAL_LAYER_REFUSALS.linked(opts.path));
  }
}

/**
 * Whether git tracks a file whose path matches `path` ignoring case: on a
 * case-insensitive filesystem a write to `hack.env.qa.local.yaml` replaces a
 * tracked `Hack.env.qa.local.yaml`, which the exact `ls-files` check misses.
 * Null when git can't say.
 */
async function isGitTrackedProjectEnvPathAnyCase(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<boolean | null> {
  try {
    const proc = Bun.spawn({
      // Hack key material never reaches a tool (HACK-2163).
      env: childEnvironment(),
      cmd: [
        "git",
        "-C",
        opts.projectRoot,
        "ls-files",
        "-z",
        "--",
        `:(icase,literal)${toGitRelativePath(opts)}`,
      ],
      stderr: "ignore",
      stdin: "ignore",
      stdout: "pipe",
      timeout: gitProbeTimeoutMs(),
      killSignal: "SIGKILL",
    });
    const [listed, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      proc.exited,
    ]);
    return exitCode === 0 ? listed.length > 0 : null;
  } catch {
    return null;
  }
}

/**
 * Whether git may collect a machine-local layer at `path`, failing closed
 * inside a checkout: `tracked` when git tracks it, `tracking_unknown` when
 * git can't say, `not_ignored` when no effective rule ignores it. Outside
 * every checkout nothing can collect it, so the answer is `null`.
 */
async function machineLocalLayerGitProblem(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<"tracked" | "tracking_unknown" | "not_ignored" | null> {
  const tracked = await isGitTrackedProjectEnvPath(opts);
  const inCheckout = () =>
    isInsideGitCheckoutMarker({ startDir: opts.projectRoot });
  if (tracked === true) {
    return "tracked";
  }
  const trackedAnyCase = await isGitTrackedProjectEnvPathAnyCase(opts);
  if (trackedAnyCase === true) {
    return "tracked";
  }
  if (trackedAnyCase === null && (await inCheckout())) {
    return "tracking_unknown";
  }
  if (tracked === null && (await inCheckout())) {
    return "tracking_unknown";
  }
  const ignored = await isGitIgnoredProjectEnvPath(opts);
  if (ignored === true || (ignored === null && !(await inCheckout()))) {
    return null;
  }
  return "not_ignored";
}

/**
 * Refuses, without any repair, a machine-local file (for example a legacy
 * `.hack/.env`) that git tracks, whose tracking git can't report inside a
 * checkout, or that no effective rule ignores (HACK-2165). Callers repair
 * ignore rules first, the way their write path does.
 */
export async function assertMachineLocalFileGitPrivate(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<void> {
  const problem = await machineLocalLayerGitProblem(opts);
  if (problem === "tracked") {
    throw new ClosedCliError(MACHINE_LOCAL_LAYER_REFUSALS.tracked(opts.path));
  }
  if (problem === "tracking_unknown") {
    throw new ClosedCliError(
      MACHINE_LOCAL_LAYER_REFUSALS.trackingUnknown(opts.path)
    );
  }
  if (problem === "not_ignored") {
    throw new ClosedCliError(
      MACHINE_LOCAL_LAYER_REFUSALS.notIgnored(opts.path)
    );
  }
}

/**
 * Admits a machine-local layer write only to a regular file (or a new one)
 * that git neither tracks nor could collect (HACK-2165): a symlink is refused
 * outright, since the tracking and ignore checks test the link's name while
 * the writer would replace the file it resolves to. When the layer is not
 * ignored, the managed `.hack/.gitignore` block is repaired once and the
 * outcome checked again; a warning is not enough for a private value.
 */
async function assertMachineLocalLayerWriteDestination(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly repairGitignore?: boolean;
}): Promise<void> {
  await assertMachineLocalLayerNotLinked(opts);
  let problem = await machineLocalLayerGitProblem(opts);
  if (problem === "not_ignored") {
    if (opts.repairGitignore === false) {
      throw new AtomicWriteConflictError();
    }
    // Silent: a caller has already warned about a read-only file.
    await ensureHackDirGitignore({ projectDir: dirname(opts.path) });
    problem = await machineLocalLayerGitProblem(opts);
  }
  if (problem === "tracked") {
    throw new ClosedCliError(MACHINE_LOCAL_LAYER_REFUSALS.tracked(opts.path));
  }
  if (problem === "tracking_unknown") {
    throw new ClosedCliError(
      MACHINE_LOCAL_LAYER_REFUSALS.trackingUnknown(opts.path)
    );
  }
  if (problem === "not_ignored") {
    throw new ClosedCliError(
      MACHINE_LOCAL_LAYER_REFUSALS.notIgnored(opts.path)
    );
  }
}

export async function materializeProjectEnv(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName?: string | null;
  readonly serviceName?: string | null;
  readonly serviceNames: readonly string[];
}): Promise<{
  readonly envPath: string;
  readonly changed: boolean;
  readonly effectiveEnvName: string | null;
}> {
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  await assertLegacyProjectInputFamily({ projectRoot: opts.projectRoot });
  const resolved = await resolveProjectEnvConfig({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
    serviceNames: opts.serviceNames,
  });
  if (!resolved) {
    throw new Error("No project env config files found.");
  }

  const selectedEnv = selectProjectEnvValues({
    resolved,
    scopeName: opts.serviceName,
  });
  const envPath = resolve(opts.projectDir, PROJECT_ENV_FILENAME);
  const text = serializeDotEnv(selectedEnv);
  await ensureHackGitInfoExclude({ projectDir: opts.projectDir });
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  // Mode 0600, atomic replace; a symlinked .env or .hack is refused.
  const changed = (
    await writePrivateEnvFileIfChanged({ envFile: envPath, text })
  ).changed;
  await ensureDir(
    dirname(resolveProjectEnvStatePath({ projectDir: opts.projectDir }))
  );
  const stateText = `${JSON.stringify(
    {
      version: 1,
      selectedOverlay: resolved.selection.effectiveEnv,
      selectedService: opts.serviceName ?? null,
      generatedAt: new Date().toISOString(),
      inputs: await buildProjectEnvStateDigests({ files: resolved.files }),
    },
    null,
    2
  )}\n`;
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  await writeTextFile(
    resolveProjectEnvStatePath({ projectDir: opts.projectDir }),
    stateText,
    0o600
  );
  return {
    envPath,
    changed,
    effectiveEnvName: resolved.selection.effectiveEnv,
  };
}

async function buildProjectEnvStateDigests(opts: {
  readonly files: readonly string[];
}): Promise<Record<string, string>> {
  const out: Record<string, string> = {};
  for (const filePath of opts.files) {
    await assertProjectEnvLayerPath({
      projectRoot: dirname(dirname(filePath)),
      path: filePath,
    });
    const contents = (await readTextFile(filePath)) ?? "";
    out[filePath] = createHash("sha256").update(contents, "utf8").digest("hex");
  }
  return out;
}

export async function inspectProjectEnvMaterialization(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName?: string | null;
  readonly serviceName?: string | null;
  readonly serviceNames: readonly string[];
}): Promise<ProjectEnvMaterializationInspection> {
  const envPath = resolve(opts.projectDir, PROJECT_ENV_FILENAME);
  const statePath = resolveProjectEnvStatePath({ projectDir: opts.projectDir });
  const [envExists, stateExists] = await Promise.all([
    pathExists(envPath),
    pathExists(statePath),
  ]);

  const unmigrated = await findUnmigratedLegacyDotenv(opts);
  if (hasUnmigratedLegacyDotenv(unmigrated)) {
    return {
      envPath,
      statePath,
      status: "warn",
      message: `The legacy .hack/.env files hold values the env layers don't deliver: this checkout ${describeUnmigratedLegacyDotenv(unmigrated)} (run: hack doctor --migrate-env-config)`,
      issues: ["unmigrated legacy env values"],
    };
  }

  if (!(envExists || stateExists)) {
    return {
      envPath,
      statePath,
      status: "ok",
      message: "No materialized .hack/.env compatibility output present",
      issues: [],
    };
  }

  if (envExists && !stateExists) {
    return {
      envPath,
      statePath,
      status: "warn",
      message: `Materialized ${envPath} is missing ${statePath} (run: hack env materialize)`,
      issues: [`missing ${statePath}`],
    };
  }

  if (!envExists && stateExists) {
    return {
      envPath,
      statePath,
      status: "warn",
      message: `Materialized env state exists but ${envPath} is missing (run: hack env materialize)`,
      issues: [`missing ${envPath}`],
    };
  }

  const stateRead = await readProjectEnvStateFile({ statePath });
  if (!stateRead.ok) {
    return {
      envPath,
      statePath,
      status: "warn",
      message: `Invalid ${statePath}: ${stateRead.error} (run: hack env materialize)`,
      issues: [`invalid ${statePath}`],
    };
  }

  const resolved = await resolveProjectEnvConfig({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
    serviceNames: opts.serviceNames,
    // An inspection compares files and selection; it resolves no reference.
    external: "omit",
  });
  if (!resolved) {
    // Every recorded input is gone (e.g. inheritance disabled or removed).
    if (Object.keys(stateRead.state.inputs).length === 0) {
      return {
        envPath,
        statePath,
        status: "ok",
        message: "No modern env config files found",
        issues: [],
      };
    }
    const issue = `no env inputs remain; materialized ${envPath} is obsolete`;
    return {
      envPath,
      statePath,
      status: "warn",
      message: `${issue} (remove ${envPath} and ${statePath}, or restore inputs and run: hack env materialize)`,
      issues: [issue],
    };
  }

  const issues = await collectProjectEnvMaterializationIssues({
    state: stateRead.state,
    resolved,
    serviceName: opts.serviceName,
    serviceNames: opts.serviceNames,
  });
  if (issues.length === 0) {
    return {
      envPath,
      statePath,
      status: "ok",
      message:
        "Materialized .hack/.env matches current env selection and inputs",
      issues,
    };
  }

  return {
    envPath,
    statePath,
    status: "warn",
    message: `${issues.join("; ")} (run: hack env materialize)`,
    issues,
  };
}

/**
 * Whether `.hack/.env` is `hack env materialize` output rather than a legacy
 * input: the same rule {@link findUnmigratedLegacyDotenv} uses to skip the
 * base file (env layers exist, no legacy contract, a valid state file).
 */
export async function isMaterializedBaseDotenv(opts: {
  readonly projectDir: string;
}): Promise<boolean> {
  const entries = await readdir(opts.projectDir);
  if (
    !entries.some(
      (name) =>
        name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
    ) ||
    entries.includes(PROJECT_ENV_CONTRACT_FILENAME)
  ) {
    return false;
  }
  const state = await readProjectEnvStateFile({
    statePath: resolveProjectEnvStatePath({ projectDir: opts.projectDir }),
  });
  return state.ok;
}

async function readProjectEnvStateFile(opts: {
  readonly statePath: string;
}): Promise<
  | { readonly ok: true; readonly state: ProjectEnvStateFile }
  | { readonly ok: false; readonly error: string }
> {
  const text = await readTextFile(opts.statePath);
  if (text === null) {
    return { ok: false, error: "file missing" };
  }
  return parseProjectEnvStateText(text);
}

/** Parse state file text read by the caller. */
function parseProjectEnvStateText(
  text: string
):
  | { readonly ok: true; readonly state: ProjectEnvStateFile }
  | { readonly ok: false; readonly error: string } {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text) as unknown;
  } catch {
    return {
      ok: false,
      error: envParseDiagnostic({ format: "JSON", text }),
    };
  }

  return parseProjectEnvStateFile({ parsed });
}

function parseProjectEnvStateFile(opts: {
  readonly parsed: unknown;
}):
  | { readonly ok: true; readonly state: ProjectEnvStateFile }
  | { readonly ok: false; readonly error: string } {
  if (!isRecord(opts.parsed)) {
    return { ok: false, error: "state root must be an object" };
  }

  const version = opts.parsed.version;
  if (typeof version !== "number") {
    return { ok: false, error: "version must be a number" };
  }

  const generatedAt = getString(opts.parsed, "generatedAt");
  if (!generatedAt) {
    return { ok: false, error: "generatedAt must be a string" };
  }

  const selectedOverlayRaw = opts.parsed.selectedOverlay;
  if (
    !(selectedOverlayRaw === null || typeof selectedOverlayRaw === "string")
  ) {
    return { ok: false, error: "selectedOverlay must be a string or null" };
  }

  const selectedServiceRaw = opts.parsed.selectedService;
  if (
    !(selectedServiceRaw === null || typeof selectedServiceRaw === "string")
  ) {
    return { ok: false, error: "selectedService must be a string or null" };
  }

  const inputsRaw = getRecord(opts.parsed, "inputs");
  if (!inputsRaw) {
    return { ok: false, error: "inputs must be an object" };
  }

  const inputs: Record<string, string> = {};
  for (const [path, digest] of Object.entries(inputsRaw)) {
    if (typeof digest !== "string") {
      return {
        ok: false,
        error: `input digest for ${path} must be a string`,
      };
    }
    inputs[path] = digest;
  }

  return {
    ok: true,
    state: {
      version,
      selectedOverlay: selectedOverlayRaw,
      selectedService: selectedServiceRaw,
      generatedAt,
      inputs,
    },
  };
}

async function collectProjectEnvMaterializationIssues(opts: {
  readonly state: ProjectEnvStateFile;
  readonly resolved: ProjectEnvResolvedConfig;
  readonly serviceName?: string | null;
  readonly serviceNames: readonly string[];
}): Promise<readonly string[]> {
  const issues: string[] = [];
  const effectiveOverlay = opts.resolved.selection.effectiveEnv;
  if (opts.state.selectedOverlay !== effectiveOverlay) {
    issues.push(
      `materialized overlay ${formatProjectEnvStateValue({
        value: opts.state.selectedOverlay,
      })} does not match effective overlay ${formatProjectEnvStateValue({
        value: effectiveOverlay,
      })}`
    );
  }

  const expectedService = opts.serviceName ?? null;
  if (opts.state.selectedService !== expectedService) {
    if (
      opts.state.selectedService !== null &&
      !opts.serviceNames.includes(opts.state.selectedService)
    ) {
      issues.push(
        `materialized service scope ${opts.state.selectedService} no longer exists`
      );
    } else {
      issues.push(
        `materialized service scope ${formatProjectEnvStateValue({
          value: opts.state.selectedService,
        })} does not match effective service scope ${formatProjectEnvStateValue(
          {
            value: expectedService,
          }
        )}`
      );
    }
  }

  const currentInputs = await buildProjectEnvStateDigests({
    files: opts.resolved.files,
  });
  const staleInputs = new Set<string>();
  for (const [path, digest] of Object.entries(currentInputs)) {
    if (opts.state.inputs[path] !== digest) {
      staleInputs.add(path);
    }
  }
  for (const path of Object.keys(opts.state.inputs)) {
    if (!(path in currentInputs)) {
      staleInputs.add(path);
    }
  }
  if (staleInputs.size > 0) {
    issues.push(
      `${staleInputs.size} env input file${staleInputs.size === 1 ? "" : "s"} changed since materialization`
    );
  }

  return issues;
}

function formatProjectEnvStateValue(opts: {
  readonly value: string | null;
}): string {
  return opts.value === null ? "none" : opts.value;
}

async function resolveProjectEnvKey(opts: {
  readonly projectRoot: string;
  readonly required: boolean;
  /** Existing files use the encryption owner's tracked-key/ignore/adoption checks. */
  readonly forEncryption?: boolean;
  readonly nativeSelection?: { readonly signal?: AbortSignal };
}): Promise<string | null> {
  const override = currentProjectEnvKeyOverride();
  if (override) {
    // One-run override (R26): no discovery fallback, no key file creation.
    const keyText = await readProjectEnvKeyOverride({ override });
    if (keyText === null && opts.required) {
      throw new ProjectEnvKeyMissingError(
        projectEnvKeyOverrideMissingMessage()
      );
    }
    if (keyText !== null && opts.forEncryption) {
      await assertProjectEnvKeyOverrideEncryptable({
        projectRoot: opts.projectRoot,
        override,
        keyText,
        refuse: () =>
          new ProjectEnvKeyRefusalError(PROJECT_ENV_KEY_OVERRIDE_SPLIT_MESSAGE),
      });
    }
    return keyText;
  }
  if (opts.nativeSelection) {
    return await resolveNativeProjectEnvKey({
      ...opts,
      signal: opts.nativeSelection.signal,
    });
  }
  const discovered = await discoverProjectEnvKey({
    projectRoot: opts.projectRoot,
  });
  if (discovered.keyText !== null) {
    if (opts.forEncryption && discovered.source.kind === "file") {
      return (await ensureProjectEnvSecretKey(opts)).keyText;
    }
    return discovered.keyText;
  }
  if (opts.required) {
    const searchedPaths = discovered.searchedPaths.join(" or ");
    // `required` is set only when encrypted values exist (see callers).
    throw new ProjectEnvKeyMissingError(
      `Missing project env key at ${searchedPaths}. ${missingProjectEnvKeyHint()}`
    );
  }
  return null;
}

/**
 * Where the project env key comes from (R26). Never carries key material.
 *
 * - `file`: a key file. `origin` is `override` (`--key-file`), `checkout`
 *   (`.hack.secret.key` in this checkout), `shared` (the git common dir,
 *   shared by linked worktrees) or `primary_checkout` (inherited from the
 *   primary worktree).
 * - `env`: an environment variable, by NAME. `origin` is `override`
 *   (`--key-env`) or `default` (`HACK_ENV_SECRET_KEY`).
 * - `none`: no source was found.
 */
export type ProjectEnvKeySource =
  | {
      readonly kind: "file";
      readonly origin: "override" | "checkout" | "shared" | "primary_checkout";
      /** Null only for an override path that names no entry (never echoed). */
      readonly path: string | null;
    }
  | {
      readonly kind: "env";
      readonly origin: "override" | "default";
      readonly name: string;
    }
  | { readonly kind: "none" };

/** The source a failed key read belongs to, so a refusal can still name it. */
const projectEnvKeyErrorSources = new WeakMap<object, ProjectEnvKeySource>();

async function readProjectEnvKeyCandidate(opts: {
  readonly source: ProjectEnvKeySource;
  readonly read: () => Promise<string | null>;
}): Promise<string | null> {
  try {
    return await opts.read();
  } catch (error) {
    if (typeof error === "object" && error !== null) {
      projectEnvKeyErrorSources.set(error, opts.source);
    }
    throw error;
  }
}

function projectEnvKeyOverrideSource(
  override: ProjectEnvKeyOverride
): ProjectEnvKeySource {
  return override.kind === "file"
    ? { kind: "file", origin: "override", path: override.path }
    : { kind: "env", origin: "override", name: override.name };
}

/**
 * The override source as reported to callers. A `--key-file` argument that
 * names no entry at all is not echoed (`path: null`): it may be a key pasted
 * where a path belongs.
 */
async function reportedProjectEnvKeyOverrideSource(
  override: ProjectEnvKeyOverride
): Promise<ProjectEnvKeySource> {
  if (
    override.kind === "file" &&
    (await lstat(override.path).catch(() => null)) === null
  ) {
    return { kind: "file", origin: "override", path: null };
  }
  return projectEnvKeyOverrideSource(override);
}

export const PROJECT_ENV_KEY_OVERRIDE_SPLIT_MESSAGE =
  "Refusing to encrypt with the key given by --key-file or --key-env: this checkout already finds a different project env key, so the value would not decrypt without the override and the project would hold secrets under two keys. Use the discovered key, or replace it first; key contents are never included in this message.";

/**
 * Encryption with a one-run override follows the same rules as discovered
 * keys: a git-tracked key file is refused, and so is a key that differs from
 * the one discovery would find (the HACK-2169 mixed-key rule). Discovery is
 * only compared here, never used, created or adopted; a discovered key that
 * cannot be read is not a conflict.
 */
async function assertProjectEnvKeyOverrideEncryptable(opts: {
  readonly projectRoot: string;
  readonly override: ProjectEnvKeyOverride;
  readonly keyText: string;
  readonly refuse: () => Error;
}): Promise<void> {
  if (opts.override.kind === "file") {
    await assertProjectEnvKeyUntracked({ keyPath: opts.override.path });
    await assertProjectEnvKeyOverrideIgnored({ keyPath: opts.override.path });
  }
  const discovered = await discoverProjectEnvKey({
    projectRoot: opts.projectRoot,
  }).catch(() => null);
  if (
    discovered !== null &&
    discovered.keyText !== null &&
    discovered.keyText !== opts.keyText
  ) {
    throw opts.refuse();
  }
}

/**
 * Whether `path` lies inside its repository's git directory or common dir,
 * which git never adds to a commit. Unknown (git unavailable) is false, so
 * the caller's ignore check decides.
 */
async function isInsideGitAdministrativeDir(opts: {
  readonly path: string;
}): Promise<boolean> {
  const target = await realpath(opts.path).catch(() => null);
  if (target === null) {
    return false;
  }
  const directory = dirname(target);
  const [gitDir, commonDir] = await Promise.all([
    resolveGitWorktreeDir({ repoRoot: directory }),
    resolveGitRepositoryIdentity({ repoRoot: directory }),
  ]);
  for (const candidate of [gitDir, commonDir]) {
    if (candidate === null) {
      continue;
    }
    const root = await realpath(candidate).catch(() => null);
    if (root !== null && (target === root || target.startsWith(`${root}/`))) {
      return true;
    }
  }
  return false;
}

export const PROJECT_ENV_KEY_OVERRIDE_UNIGNORED_MESSAGE =
  "Refusing to encrypt with the key file given by --key-file: it is inside a git checkout that does not ignore it (or git cannot say), so a later commit could publish the key. Move it outside the checkout or add it to .gitignore; key contents are never included in this message.";

/**
 * A key file chosen with `--key-file` inside a git checkout must be ignored
 * by git before anything is encrypted with it, the same custody rule the
 * discovered key follows. Unlike discovery, an override never edits ignore
 * rules: it refuses instead, and refuses when git cannot report the status.
 * A key file outside every git checkout is accepted.
 */
async function assertProjectEnvKeyOverrideIgnored(opts: {
  readonly keyPath: string;
}): Promise<void> {
  const directory = dirname(opts.keyPath);
  if (!(await isInsideGitCheckoutMarker({ startDir: directory }))) {
    return;
  }
  // A file inside the git directory (for example the shared key in the
  // common dir that linked worktrees use) is never part of a commit.
  if (await isInsideGitAdministrativeDir({ path: opts.keyPath })) {
    return;
  }
  const ignored = await isGitIgnoredProjectEnvPath({
    projectRoot: directory,
    path: opts.keyPath,
  });
  if (ignored !== true) {
    throw new ProjectEnvKeyRefusalError(
      PROJECT_ENV_KEY_OVERRIDE_UNIGNORED_MESSAGE
    );
  }
}

function projectEnvKeyOverrideMissingMessage(): string {
  return "No project env key at the location given by --key-file or --key-env: the file is missing or empty, or the variable is unset or empty. Key discovery is skipped while an override is given; key contents are never included in this message.";
}

/**
 * Read the key from a one-run override. Null when the file is absent or the
 * variable is unset or empty; a file the legacy key rules refuse throws.
 */
async function readProjectEnvKeyOverride(opts: {
  readonly override: ProjectEnvKeyOverride;
}): Promise<string | null> {
  const source = projectEnvKeyOverrideSource(opts.override);
  if (opts.override.kind === "env") {
    const name = opts.override.name;
    return await readProjectEnvKeyCandidate({
      source,
      read: () => {
        const value = process.env[name]?.trim() ?? "";
        if (Buffer.byteLength(value) > NATIVE_CONFIG_INPUT_LIMIT) {
          throw new ProjectEnvKeyRefusalError(
            "Refusing project env key: the variable named by --key-env holds more than 1 MiB. Key contents are never included in this message."
          );
        }
        return Promise.resolve(value.length > 0 ? value : null);
      },
    });
  }
  const path = opts.override.path;
  return await readProjectEnvKeyCandidate({
    source,
    read: async () => await readLegacyProjectEnvKeyFile({ path }),
  });
}

/**
 * Find the project env key by the runtime priority: checkout-local, shared
 * common-dir, primary checkout, then `HACK_ENV_SECRET_KEY`. Read-only; a
 * refused file throws (see {@link projectEnvKeySourceOfError}).
 */
async function discoverProjectEnvKey(opts: {
  readonly projectRoot: string;
}): Promise<
  | { readonly keyText: string; readonly source: ProjectEnvKeySource }
  | { readonly keyText: null; readonly searchedPaths: readonly string[] }
> {
  const keyPath = resolveProjectEnvKeyPath({ projectRoot: opts.projectRoot });
  const localKey = await readProjectEnvKeyCandidate({
    source: { kind: "file", origin: "checkout", path: keyPath },
    read: async () => await readLegacyProjectEnvKeyFile({ path: keyPath }),
  });
  if (localKey) {
    return {
      keyText: localKey,
      source: { kind: "file", origin: "checkout", path: keyPath },
    };
  }
  const sharedKeyPath = await resolveProjectEnvSharedKeyPath({
    projectRoot: opts.projectRoot,
  });
  if (sharedKeyPath !== null) {
    const source = {
      kind: "file",
      origin: "shared",
      path: sharedKeyPath,
    } as const;
    const sharedKey = await readProjectEnvKeyCandidate({
      source,
      read: async () =>
        await readLegacyProjectEnvKeyFile({ path: sharedKeyPath }),
    });
    if (sharedKey) {
      return { keyText: sharedKey, source };
    }
  }
  const inheritedKey = await resolveInheritedProjectEnvKey({
    projectRoot: opts.projectRoot,
  });
  if (inheritedKey) {
    return {
      keyText: inheritedKey.keyText,
      source: {
        kind: "file",
        origin: "primary_checkout",
        path: inheritedKey.keyPath,
      },
    };
  }
  const envFallback = process.env[PROJECT_ENV_SECRET_KEY_ENV]?.trim() ?? "";
  if (envFallback.length > 0) {
    return {
      keyText: envFallback,
      source: {
        kind: "env",
        origin: "default",
        name: PROJECT_ENV_SECRET_KEY_ENV,
      },
    };
  }
  return {
    keyText: null,
    searchedPaths: [keyPath, sharedKeyPath].filter(
      (value): value is string => typeof value === "string"
    ),
  };
}

/**
 * Whether the project env key can be read, by the same priority the runtime
 * uses (checkout-local, shared common-dir, primary checkout, then
 * `HACK_ENV_SECRET_KEY`), or only from a one-run override when one is active.
 *
 * - `ok`: a key is present and readable.
 * - `missing`: no key file and no `HACK_ENV_SECRET_KEY`. An empty or
 *   whitespace-only file counts as absent, as it does for the runtime.
 * - `unreadable`: a key file exists but is refused (symlink, not a regular
 *   file, unreadable or oversized), so the runtime cannot use it.
 *
 * Read-only: never creates, repairs or rotates a key. The key text stays in
 * this function; callers receive only the state. It does not check that the
 * key decrypts existing values; `hack doctor` reports undecryptable layers.
 */
export type ProjectEnvKeyState = "ok" | "missing" | "unreadable";

export async function probeProjectEnvKeyState(opts: {
  readonly projectRoot: string;
}): Promise<ProjectEnvKeyState> {
  return (await probeProjectEnvKey(opts)).state;
}

/**
 * {@link probeProjectEnvKeyState} plus the source that answered (R26). For
 * `unreadable`, the source is the location that was refused (null if it
 * cannot be told); for `missing` it is `none`, or the override's location.
 */
export async function probeProjectEnvKey(opts: {
  readonly projectRoot: string;
}): Promise<{
  readonly state: ProjectEnvKeyState;
  readonly source: ProjectEnvKeySource | null;
}> {
  try {
    const override = currentProjectEnvKeyOverride();
    if (override) {
      const keyText = await readProjectEnvKeyOverride({ override });
      return {
        state: keyText === null ? "missing" : "ok",
        source: await reportedProjectEnvKeyOverrideSource(override),
      };
    }
    const discovered = await discoverProjectEnvKey(opts);
    return discovered.keyText === null
      ? { state: "missing", source: { kind: "none" } }
      : { state: "ok", source: discovered.source };
  } catch (error) {
    // Every refusal and read failure means the runtime cannot use the key.
    // Listing names must still succeed, so this never throws.
    return {
      state: "unreadable",
      source:
        typeof error === "object" && error !== null
          ? (projectEnvKeyErrorSources.get(error) ?? null)
          : null,
    };
  }
}

/**
 * Next action when a project env key is needed but not found. A key is only
 * needed to decrypt values that are already encrypted, so this never
 * suggests creating one: on a second machine or a fresh checkout a new key
 * cannot decrypt them, and secrets added under it would split the project
 * across two keys. (`hack env add --secret` creates a key by itself when the
 * project has none and nothing is encrypted yet.) Value-free.
 */
export function missingProjectEnvKeyHint(): string {
  return `This project already has encrypted env values, and only the key that encrypted them can decrypt them. Copy ${PROJECT_ENV_KEY_FILENAME} from a machine or checkout that has it into this checkout, or set ${PROJECT_ENV_SECRET_KEY_ENV} to that same key. Do not create a new key with "hack env add --secret": it cannot decrypt the existing values.`;
}

/**
 * Secret env entries exist but no project env key was found. The message names
 * the searched key paths and the next action; it never carries key or env values.
 */
/**
 * Encrypted values exist and no key was found. A closed `E_ENV_KEY_MISSING`
 * error, so text and `--json` callers both get the code and the message that
 * says where the key goes, not an unexpected-error stack (HACK-2356).
 */
export class ProjectEnvKeyMissingError extends HackCliError {
  constructor(message: string) {
    super({ code: "E_ENV_KEY_MISSING", message });
    this.name = "ProjectEnvKeyMissingError";
  }
}

/** Native reads preserve this owner's local/shared/primary/environment key priority without mutation. */
async function resolveNativeProjectEnvKey(opts: {
  readonly projectRoot: string;
  readonly required: boolean;
  readonly signal?: AbortSignal;
}): Promise<string | null> {
  checkNativeEnvCancellation(opts.signal);
  const localKey = await readNativeProjectEnvKeyFile({
    path: resolveProjectEnvKeyPath(opts),
    directories: [opts.projectRoot],
    signal: opts.signal,
  });
  if (localKey) {
    return localKey;
  }
  // Key sharing is independent of local env inheritance opt-outs and runner modes.
  const gitLocation = await resolveVerifiedProjectEnvKeyGitLocation(opts);
  if (gitLocation) {
    const sharedKey = await readNativeProjectEnvKeyFile({
      path: resolve(gitLocation.commonDir, PROJECT_ENV_KEY_FILENAME),
      directories: [gitLocation.checkoutRoot, gitLocation.commonDir],
      signal: opts.signal,
    });
    if (sharedKey) {
      return sharedKey;
    }
  }
  const primaryRoot = gitLocation?.primaryRoot;
  if (primaryRoot) {
    const inheritedKey = await readNativeProjectEnvKeyFile({
      path: resolveProjectEnvKeyPath({ projectRoot: primaryRoot }),
      directories: [primaryRoot],
      signal: opts.signal,
    });
    if (inheritedKey) {
      return inheritedKey;
    }
  }
  checkNativeEnvCancellation(opts.signal);
  const envFallback = process.env[PROJECT_ENV_SECRET_KEY_ENV]?.trim() ?? "";
  if (Buffer.byteLength(envFallback) > NATIVE_CONFIG_INPUT_LIMIT) {
    throw nativeEnvValuesError();
  }
  if (envFallback) {
    return envFallback;
  }
  if (opts.required) {
    throw nativeEnvValuesError();
  }
  return null;
}

/** Keys stay inside their existing owner; reject redirected, oversized or changing descriptor reads. */
async function readNativeProjectEnvKeyFile(opts: {
  readonly path: string;
  readonly directories: readonly string[];
  readonly signal?: AbortSignal;
}): Promise<string | null> {
  return await readBoundedPrivateFile({
    path: opts.path,
    directories: opts.directories,
    canonical: true,
    maxBytes: NATIVE_CONFIG_INPUT_LIMIT,
    refusal: nativeEnvValuesError,
    checkpoint: () => checkNativeEnvCancellation(opts.signal),
  });
}

const PROJECT_ENV_KEY_READ_ATTEMPTS = 10;
const PROJECT_ENV_KEY_READ_RETRY_DELAY_MS = 25;

/**
 * Legacy key files are refused unless they are regular, non-symlink, bounded
 * UTF-8 files, so a committed `.hack.secret.key` symlink never selects another
 * file as the key. Directory components keep their legacy spelling (temporary
 * and home directories are often reached through symlinks); only the final
 * component is pinned. Absent and whitespace-only files return null.
 *
 * A read that overlaps a concurrent creator's publication can observe the
 * file's metadata change (the publisher drops its staging link) and refuse.
 * While the entry is still a regular file the read is retried for a bounded
 * period (about a quarter second); a persistent refusal still throws.
 */
async function readLegacyProjectEnvKeyFile(opts: {
  readonly path: string;
}): Promise<string | null> {
  for (let attempt = 1; ; attempt += 1) {
    try {
      return await readBoundedPrivateFile({
        path: opts.path,
        directories: [],
        canonical: false,
        maxBytes: NATIVE_CONFIG_INPUT_LIMIT,
        refusal: projectEnvKeyFileError,
      });
    } catch {
      const entry = await lstat(opts.path).catch(() => null);
      if (attempt >= PROJECT_ENV_KEY_READ_ATTEMPTS || !entry?.isFile()) {
        throw projectEnvKeyFileError();
      }
      await Bun.sleep(PROJECT_ENV_KEY_READ_RETRY_DELAY_MS);
    }
  }
}

/**
 * Fixed, value-free refusal for legacy key selection, creation and encryption.
 * Closed: the CLI prints its message as one line, never with a stack.
 */
export class ProjectEnvKeyRefusalError extends ClosedCliError {
  constructor(message: string) {
    super(message);
    this.name = "ProjectEnvKeyRefusalError";
  }
}

function projectEnvKeyFileError(): ProjectEnvKeyRefusalError {
  return new ProjectEnvKeyRefusalError(
    `Refusing project env key: ${PROJECT_ENV_KEY_FILENAME} must be a regular, readable, non-symlink, non-empty UTF-8 file of at most 1 MiB. Remove or replace it; key contents are never included in this message.`
  );
}

function projectEnvTrackedKeyError(): ProjectEnvKeyRefusalError {
  return new ProjectEnvKeyRefusalError(
    `Refusing to encrypt with a git-tracked ${PROJECT_ENV_KEY_FILENAME}: a committed key is not secret. Run 'hack doctor --fix' to untrack it, rotate the key, and re-encrypt existing secrets.`
  );
}

/**
 * Encryption refuses a key file that git tracks. Decryption with such a key
 * stays allowed for v4 compatibility; `hack doctor` reports the tracked key.
 * An undeterminable status (git unavailable, path outside a work tree) is not
 * treated as tracked.
 * The index is checked ignoring filename case even if the path is absent,
 * protecting portable checkouts whose filesystem folds case. Key publishers
 * must call this again under the key owner lock before publication.
 */
export async function assertProjectEnvKeyUntracked(opts: {
  readonly keyPath: string;
}): Promise<void> {
  const tracked = await isGitTrackedProjectEnvPathAnyCase({
    projectRoot: dirname(opts.keyPath),
    path: opts.keyPath,
  });
  if (tracked === true) {
    throw projectEnvTrackedKeyError();
  }
}

/** Migration key publishers recheck effective Git protection under their key owner lock. */
export async function assertMigrationProjectEnvKeyPrivate(opts: {
  readonly projectRoot: string;
  readonly keyPath: string;
}): Promise<void> {
  await assertProjectEnvKeyUntracked(opts);
  const shared = await resolveProjectEnvSharedKeyLocation(opts);
  // Only the verified Git common-directory key is outside worktree ignore rules.
  if (opts.keyPath === shared?.path) {
    return;
  }
  const projectRoot = dirname(opts.keyPath);
  // Git ignores symlinked .gitignore files, even if their target lists the key.
  await readMigrationFile(resolve(projectRoot, ".gitignore"));
  if (
    (await machineLocalLayerGitProblem({
      projectRoot,
      path: opts.keyPath,
    })) !== null
  ) {
    throw new ClosedCliError(
      "Refusing env migration: the project key is not verifiably untracked and ignored by Git. Repair the root .gitignore and make git status work before retrying; no key was published (values omitted)."
    );
  }
}

export type EnsureProjectEnvSecretKeyResult = {
  readonly keyPath: string;
  readonly keyText: string;
  readonly created: boolean;
  /** Non-empty when the key had to be written somewhere that risks divergence across checkouts. */
  readonly warnings: readonly string[];
};

/**
 * Ensures a decryption key exists for the project, preferring locations that
 * keep linked worktrees converged on one key:
 * 1. existing checkout-local `.hack.secret.key` (always wins for that checkout)
 * 2. existing shared key under the git common dir
 * 3. adopt the primary checkout's key (written to the shared location in a
 *    linked worktree so sibling checkouts converge)
 * 4. generate a new key, written to the shared location in a linked worktree
 *    (checkout-local only in a primary/non-git checkout)
 *
 * A checkout-local key is never silently created in a linked worktree: if the
 * shared location cannot be resolved (degraded git) or written, the fallback
 * local write carries a loud divergence warning (also returned in `warnings`).
 *
 * This is the encryption-side key owner. Key files are read without following
 * symlinks, a git-tracked selected or adopted key is refused before any write,
 * and new key files are created exclusively with mode 0600 (an existing entry,
 * including a dangling symlink, is never replaced or followed).
 *
 * Ignore invariant: a checkout-local key is returned only once git ignores it.
 * The root `.gitignore` entry is written before a new local key, so a failed
 * write leaves no key behind, and an existing local key that git does not
 * ignore is repaired or refused (see `ensureProjectEnvKeyIgnored`).
 *
 * Concurrency: when no key exists, creation in a git checkout runs under a
 * cooperative lock at `<git common dir>/.hack.secret.key.lock`, so concurrent
 * first users across primary and linked checkouts converge on one key. Legacy
 * v4 writers do not take this lock.
 */
export async function ensureProjectEnvSecretKey(opts: {
  readonly projectRoot: string;
  /**
   * Format of a key this call has to create. The first key of a project is a
   * v2 key. The v4 migration keeps the legacy format, so the project it
   * converts stays readable by the v4 CLIs of the people who share it.
   */
  readonly newKeyFormat?: "v2" | "legacy";
}): Promise<EnsureProjectEnvSecretKeyResult> {
  if (currentProjectEnvKeyOverride()) {
    // A one-run override never creates, copies or adopts a key file.
    throw new ProjectEnvKeyRefusalError(
      "Refusing to create or adopt a project env key file while --key-file or --key-env is given. Run without the override to create one."
    );
  }
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  const sharedLocation = await resolveProjectEnvSharedKeyLocation({
    projectRoot: opts.projectRoot,
  });
  if (
    sharedLocation === null ||
    (await pathExists(resolveProjectEnvKeyPath(opts))) ||
    (await pathExists(sharedLocation.path))
  ) {
    return await ensureProjectEnvSecretKeyUnlocked(opts);
  }
  // No key yet. The primary checkout mints a checkout-local key and a linked
  // worktree mints a shared one, so concurrent first users in different
  // checkouts would each select a different key. One cooperative lock in the
  // git common dir serializes creation; under it the full lookup runs again
  // and adopts a key another checkout created meanwhile.
  let started = false;
  const lockPath = `${sharedLocation.path}.lock`;
  try {
    return await withProjectsRegistryLock({
      lockPath,
      label: "project env key",
      run: async () => {
        started = true;
        return await ensureProjectEnvSecretKeyUnlocked(opts);
      },
    });
  } catch (error: unknown) {
    if (started) {
      throw error;
    }
    if (error instanceof ProjectsRegistryLockTimeoutError) {
      throw new ProjectEnvKeyLockTimeoutError({
        lockPath,
        recoveryBusy: error.recoveryBusy,
      });
    }
    if (!isProjectEnvKeyLockUnavailable(error)) {
      // Any other filesystem failure the user must fix (a full disk or quota,
      // a non-directory on the way) is refused as the key it blocked, never
      // as the lock's random `.owner` staging path or the raw errno.
      throw closedFileWriteError({
        error,
        path: sharedLocation.linkedWorktree
          ? sharedLocation.path
          : resolveProjectEnvKeyPath(opts),
        operation: "write",
      });
    }
    // The git dir cannot hold a lock (for example it is read-only): create
    // the key unserialized, as before; the writer's own fallbacks apply.
    return await ensureProjectEnvSecretKeyUnlocked(opts);
  }
}

/**
 * The project env key lock stayed held for the whole bounded wait: another
 * hack command is creating the key, or a lock was left behind by a process
 * whose PID is now reused (which is never reclaimed automatically), or an
 * interrupted recovery left its guard. Closed (`E_LOCKED`) and value-free: it
 * names the lock path and the remedy only. Nothing was written.
 */
export class ProjectEnvKeyLockTimeoutError extends HackCliError {
  constructor(opts: {
    readonly lockPath: string;
    readonly recoveryBusy: boolean;
  }) {
    const stale = opts.recoveryBusy
      ? `${opts.lockPath} and the directory ${opts.lockPath}.recovery`
      : opts.lockPath;
    super({
      code: "E_LOCKED",
      message: `Timed out waiting for the project env key lock ${opts.lockPath}; nothing was written. Another hack command may be creating the key: retry when it finishes. If no other hack command is running, the lock is stale: remove ${stale}, then retry.`,
    });
    this.name = "ProjectEnvKeyLockTimeoutError";
  }
}

function isProjectEnvKeyLockUnavailable(error: unknown): boolean {
  return (
    isRecord(error) &&
    typeof error.code === "string" &&
    ["EACCES", "ENOENT", "EPERM", "EROFS"].includes(error.code)
  );
}

async function ensureProjectEnvSecretKeyUnlocked(opts: {
  readonly projectRoot: string;
  readonly newKeyFormat?: "v2" | "legacy";
}): Promise<EnsureProjectEnvSecretKeyResult> {
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  const keyPath = resolveProjectEnvKeyPath({ projectRoot: opts.projectRoot });
  const sharedLocation = await resolveProjectEnvSharedKeyLocation({
    projectRoot: opts.projectRoot,
  });
  const sharedKeyPath = await resolveSharedKeyPathFromLocation(sharedLocation);
  const existing = await readLegacyProjectEnvKeyFile({ path: keyPath });
  if (existing !== null) {
    await assertProjectEnvKeyUntracked({ keyPath });
    // A key left un-ignored (an older Hack, a failed ignore write, a hand-
    // copied key) is repaired before it is used, or refused.
    await ensureProjectEnvKeyIgnored({
      projectRoot: opts.projectRoot,
      keyPath,
      creating: false,
    });
    return {
      keyPath,
      keyText: existing,
      created: false,
      warnings: [],
    };
  }
  const sharedExisting =
    sharedKeyPath === null
      ? null
      : await readLegacyProjectEnvKeyFile({ path: sharedKeyPath });
  if (sharedKeyPath !== null && sharedExisting !== null) {
    await assertProjectEnvKeyUntracked({ keyPath: sharedKeyPath });
    return {
      keyPath: sharedKeyPath,
      keyText: sharedExisting,
      created: false,
      warnings: [],
    };
  }

  const inheritedKey = await resolveInheritedProjectEnvKey({
    projectRoot: opts.projectRoot,
  });
  if (inheritedKey) {
    // Refuse before copying a committed key into the shared location.
    await assertProjectEnvKeyUntracked({ keyPath: inheritedKey.keyPath });
    const written = await writeProjectEnvKeyWithFallback({
      projectRoot: opts.projectRoot,
      preferredKeyPath: sharedKeyPath,
      localKeyPath: keyPath,
      keyText: inheritedKey.keyText,
      sharedLocation,
    });
    return {
      keyPath: written.keyPath,
      keyText: written.keyText,
      created: false,
      warnings: written.warnings,
    };
  }

  // A new key cannot open what another key encrypted. With ciphertext already
  // in a layer, the project has a key somewhere; creating a second one would
  // leave its secrets under two keys.
  if (await projectHoldsEnvCiphertext({ projectRoot: opts.projectRoot })) {
    throw new ProjectEnvKeyMissingError(missingProjectEnvKeyHint());
  }
  // The first key of a project is a v2 key. Its layers become format 2 as
  // they receive secrets, and v4 CLIs refuse those layers.
  const keyText =
    opts.newKeyFormat === "legacy"
      ? randomBytes(32).toString("base64url")
      : generateProjectEnvV2KeyText();
  const written = await writeProjectEnvKeyWithFallback({
    projectRoot: opts.projectRoot,
    preferredKeyPath: sharedKeyPath,
    localKeyPath: keyPath,
    keyText,
    sharedLocation,
  });
  return {
    keyPath: written.keyPath,
    keyText: written.keyText,
    // A concurrent writer's key is adopted rather than replaced.
    created: written.keyText === keyText,
    warnings: written.warnings,
  };
}

async function resolveSharedKeyPathFromLocation(
  location: ProjectEnvSharedKeyLocation | null
): Promise<string | null> {
  if (!location) {
    return null;
  }
  if (location.linkedWorktree) {
    return location.path;
  }
  return (await pathExists(location.path)) ? location.path : null;
}

/**
 * Writes the key to the preferred (shared) path when available, falling back
 * to the checkout-local path with a divergence warning when the shared write
 * fails or the shared location could not be resolved for a git checkout.
 */
async function writeProjectEnvKeyWithFallback(opts: {
  readonly projectRoot: string;
  readonly preferredKeyPath: string | null;
  readonly localKeyPath: string;
  readonly keyText: string;
  readonly sharedLocation: ProjectEnvSharedKeyLocation | null;
}): Promise<{
  readonly keyPath: string;
  readonly keyText: string;
  readonly warnings: string[];
}> {
  const warnings: string[] = [];

  if (opts.preferredKeyPath !== null) {
    try {
      const keyText = await writeProjectEnvKeyFile({
        projectRoot: opts.projectRoot,
        path: opts.preferredKeyPath,
        keyText: opts.keyText,
      });
      return { keyPath: opts.preferredKeyPath, keyText, warnings };
    } catch (error: unknown) {
      if (
        error instanceof ProjectInputSelectionError ||
        error instanceof ProjectEnvKeyRefusalError
      ) {
        throw error;
      }
      const message = error instanceof Error ? error.message : String(error);
      warnings.push(
        `Failed to write shared env key at ${opts.preferredKeyPath} (${message}); falling back to a checkout-local key at ${opts.localKeyPath}. Sibling git worktrees will NOT share this key and secrets encrypted here may not decrypt elsewhere.`
      );
    }
  } else if (
    opts.sharedLocation === null &&
    (await pathExists(resolve(opts.projectRoot, ".git")))
  ) {
    warnings.push(
      `git could not resolve the shared env key location for ${opts.projectRoot}; creating a checkout-local key at ${opts.localKeyPath}. If this repo uses linked worktrees, sibling checkouts may mint divergent keys. Restore git availability and re-run, or copy ${PROJECT_ENV_KEY_FILENAME} between checkouts.`
    );
  }

  // The ignore entry comes first: if it cannot be written, no key file exists
  // for a retry to pick up unignored.
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  await ensureProjectEnvKeyIgnored({
    projectRoot: opts.projectRoot,
    keyPath: opts.localKeyPath,
    creating: true,
  });
  const keyText = await writeProjectEnvKeyFile({
    projectRoot: opts.projectRoot,
    path: opts.localKeyPath,
    keyText: opts.keyText,
  });
  emitProjectEnvKeyWarnings({ warnings });
  return { keyPath: opts.localKeyPath, keyText, warnings };
}

/**
 * Fixed, value-free refusal for a checkout-local key git would commit.
 * `unwritable`: Hack could not add the entry to the root `.gitignore`.
 * `reincluded`: the entry is there, but a later rule in that file (such as
 * `!.hack.secret.key`) re-includes the key, so adding it again cannot help.
 */
function projectEnvKeyUnignoredError(opts: {
  readonly rootGitignore: string;
  readonly cause: "unwritable" | "reincluded";
}): ProjectEnvKeyRefusalError {
  return new ProjectEnvKeyRefusalError(
    opts.cause === "reincluded"
      ? `Refusing to use ${PROJECT_ENV_KEY_FILENAME}: git does not ignore it, so it could be committed. ${opts.rootGitignore} lists '${PROJECT_ENV_KEY_FILENAME}', but a later rule in that file re-includes the key (for example '!${PROJECT_ENV_KEY_FILENAME}'). Remove that rule, then retry; key contents are never included in this message.`
      : `Refusing to use ${PROJECT_ENV_KEY_FILENAME}: git does not ignore it, so it could be committed, and Hack could not add it to ${opts.rootGitignore}. Add a '${PROJECT_ENV_KEY_FILENAME}' line to that file (making it writable if needed) and remove any rule that re-includes the key, then retry; key contents are never included in this message.`
  );
}

/**
 * Keeps the checkout-local key file out of commits: makes sure the root
 * `.gitignore` lists it and that git then ignores it.
 *
 * - `creating`: runs before a new key file is written. The entry is always
 *   ensured (also outside git, so a later `git init` ignores the key); a
 *   failed write is refused as that `.gitignore` write, and the caller writes
 *   no key.
 * - otherwise (an existing key): only a key git positively does not ignore is
 *   repaired, so an ignored key or a checkout outside git causes no write. A
 *   failed repair is refused with {@link projectEnvKeyUnignoredError}, and the
 *   key is not used.
 *
 * Either way, a key git still does not ignore after the entry (for example a
 * later `!.hack.secret.key` rule) is refused, naming that cause.
 *
 * A checkout outside git that later becomes one (`git init`) is not watched:
 * Hack runs no code at that point. If the entry went missing meanwhile, the
 * first `--secret` set or hydrate in the new checkout repairs it or refuses
 * here, and `hack doctor`'s env key check reports `env-key-unignored`.
 */
async function ensureProjectEnvKeyIgnored(opts: {
  readonly projectRoot: string;
  readonly keyPath: string;
  readonly creating: boolean;
}): Promise<void> {
  const probe = { projectRoot: opts.projectRoot, path: opts.keyPath };
  if (!opts.creating && (await isGitIgnoredProjectEnvPath(probe)) !== false) {
    return;
  }
  const rootGitignore = resolve(opts.projectRoot, ".gitignore");
  try {
    await ensureGitignoreEntry({
      gitignorePath: rootGitignore,
      entry: PROJECT_ENV_KEY_FILENAME,
      comment: "# project env key",
    });
  } catch (error: unknown) {
    throw opts.creating
      ? closedFileWriteError({ error, path: rootGitignore, operation: "write" })
      : projectEnvKeyUnignoredError({ rootGitignore, cause: "unwritable" });
  }
  // The entry is in the root `.gitignore` now (written or already there), and
  // no deeper ignore file applies to a key at the project root, so only a
  // later rule in that same file can re-include it.
  if ((await isGitIgnoredProjectEnvPath(probe)) === false) {
    throw projectEnvKeyUnignoredError({ rootGitignore, cause: "reincluded" });
  }
}

/**
 * Publishes the key file only when the path is free (a fsynced mode-0600
 * sibling linked into place, so no reader ever sees an empty or partial key)
 * and returns the key text now stored at `path`. When the path is already
 * occupied, a valid untracked regular key file (e.g. a concurrent writer's)
 * is adopted; anything else, including a symlink, is refused.
 */
async function writeProjectEnvKeyFile(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly keyText: string;
}): Promise<string> {
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  await ensureDirForWrite(dirname(opts.path), 0o755);
  await assertEnvLayerProjectInputFamily({ projectRoot: opts.projectRoot });
  const published = await publishPrivateFileExclusive({
    path: opts.path,
    text: `${opts.keyText}\n`,
    // Like an O_EXCL|O_NOFOLLOW create, only the final component is checked,
    // so a checkout reached through a symlinked root stays usable.
    directories: [],
    refusal: projectEnvKeyFileError,
  });
  if (published) {
    return opts.keyText;
  }
  return await adoptExistingProjectEnvKeyFile({ path: opts.path });
}

const PROJECT_ENV_KEY_ADOPTION_ATTEMPTS = 20;
const PROJECT_ENV_KEY_ADOPTION_DELAY_MS = 25;

/**
 * A concurrent creator may expose its key file before writing the key, so a
 * regular file is re-read for a bounded period (about half a second). A
 * symlink or other entry, or a file still empty or invalid afterwards, is
 * refused; it is never replaced.
 */
async function adoptExistingProjectEnvKeyFile(opts: {
  readonly path: string;
}): Promise<string> {
  for (
    let attempt = 0;
    attempt < PROJECT_ENV_KEY_ADOPTION_ATTEMPTS;
    attempt += 1
  ) {
    const entry = await lstat(opts.path).catch(() => null);
    if (!entry?.isFile()) {
      break;
    }
    const existing = await readLegacyProjectEnvKeyFile({
      path: opts.path,
    }).catch(() => null);
    if (existing !== null) {
      await assertProjectEnvKeyUntracked({ keyPath: opts.path });
      return existing;
    }
    await Bun.sleep(PROJECT_ENV_KEY_ADOPTION_DELAY_MS);
  }
  throw projectEnvKeyFileError();
}

function emitProjectEnvKeyWarnings(opts: {
  readonly warnings: readonly string[];
}): void {
  for (const warning of opts.warnings) {
    process.stderr.write(`WARN: ${warning}\n`);
  }
}

async function resolveInheritedProjectEnvKey(opts: {
  readonly projectRoot: string;
}): Promise<{ readonly keyPath: string; readonly keyText: string } | null> {
  const primaryRoot = await resolveGitPrimaryWorktreeRoot({
    repoRoot: opts.projectRoot,
  });
  if (!primaryRoot || primaryRoot === opts.projectRoot) {
    return null;
  }

  const keyPath = resolveProjectEnvKeyPath({ projectRoot: primaryRoot });
  const keyText = await readProjectEnvKeyCandidate({
    source: { kind: "file", origin: "primary_checkout", path: keyPath },
    read: async () => await readLegacyProjectEnvKeyFile({ path: keyPath }),
  });
  if (keyText === null) {
    return null;
  }

  return {
    keyPath,
    keyText,
  };
}

/**
 * Encrypt with the construction the key format selects. A v2 key needs the
 * value's context; a legacy key keeps the v1 envelope and ignores it.
 */
function encryptProjectEnvValue(opts: {
  readonly plaintext: string;
  readonly keyText: string;
  readonly context: ProjectEnvValueContext | null;
}): string {
  if (projectEnvKeyFormat(opts.keyText) === "v2") {
    if (opts.context === null) {
      // A v2 secret can only live in a format-2 layer file with a known name.
      throw new Error(
        "Cannot encrypt this value: its env layer has no v2 layer id or is not an env layer file."
      );
    }
    return encryptProjectEnvValueV2({
      plaintext: opts.plaintext,
      keyText: opts.keyText,
      context: opts.context,
    });
  }
  if (opts.context !== null) {
    // A context exists only for a format-2 layer, which holds v2 values only.
    throw new ClosedCliError(
      `Refusing to store a secret: this env layer is format 2 (it has an "id"), which needs a v2 project env key, and the key in use is a legacy key. Restore the project's v2 ${PROJECT_ENV_KEY_FILENAME} and retry; nothing was written.`
    );
  }
  const iv = randomBytes(PROJECT_ENV_IV_BYTES);
  const key = deriveProjectEnvKey({ keyText: opts.keyText });
  const cipher = createCipheriv(PROJECT_ENV_ALGORITHM, key, iv, {
    authTagLength: PROJECT_ENV_TAG_BYTES,
  });
  const ciphertext = Buffer.concat([
    cipher.update(opts.plaintext, "utf8"),
    cipher.final(),
  ]);
  const tag = cipher.getAuthTag();
  return [
    PROJECT_ENV_SECRET_PREFIX,
    iv.toString("base64"),
    tag.toString("base64"),
    ciphertext.toString("base64"),
  ].join(":");
}

function invalidSecureEnvValueError(): Error {
  return new ProjectEnvValueDecryptError();
}

/**
 * Opens a value with the construction the key format selects. A v2 key opens
 * only `v2:` values in their own context; a legacy key opens only `v1:`
 * values. A value of the other generation is the same error as a wrong key.
 *
 * v1 is `v1:<iv>:<tag>:<ciphertext>`. Each segment must be canonical padded
 * base64; the IV must be 12 bytes, the tag 16 bytes and the ciphertext at most
 * the env input bound. An empty ciphertext segment is the authenticated empty
 * plaintext. Malformed, oversized, truncated, tampered and wrong-key inputs
 * all throw the same fixed, value-free error.
 */
function decryptProjectEnvValue(opts: {
  readonly ciphertext: string;
  readonly keyText: string;
  readonly context: ProjectEnvValueContext | null;
}): string {
  if (projectEnvKeyFormat(opts.keyText) === "v2") {
    if (opts.context === null) {
      throw invalidSecureEnvValueError();
    }
    return decryptProjectEnvValueV2({
      ciphertext: opts.ciphertext,
      keyText: opts.keyText,
      context: opts.context,
      maxCiphertextBytes: PROJECT_ENV_CIPHERTEXT_LIMIT,
    });
  }
  if (opts.context !== null) {
    // A format-2 layer never holds v1 values, whatever their ciphertext says.
    throw invalidSecureEnvValueError();
  }
  const parts = opts.ciphertext.split(":");
  const [prefix, ivText, tagText, ciphertextText] = parts;
  if (
    parts.length !== 4 ||
    prefix !== PROJECT_ENV_SECRET_PREFIX ||
    ivText === undefined ||
    tagText === undefined ||
    ciphertextText === undefined
  ) {
    throw invalidSecureEnvValueError();
  }
  const iv = decodeCanonicalBase64({
    text: ivText,
    maxBytes: PROJECT_ENV_IV_BYTES,
  });
  const tag = decodeCanonicalBase64({
    text: tagText,
    maxBytes: PROJECT_ENV_TAG_BYTES,
  });
  const ciphertext = decodeCanonicalBase64({
    text: ciphertextText,
    maxBytes: PROJECT_ENV_CIPHERTEXT_LIMIT,
  });
  if (
    iv?.length !== PROJECT_ENV_IV_BYTES ||
    tag?.length !== PROJECT_ENV_TAG_BYTES ||
    ciphertext === null
  ) {
    throw invalidSecureEnvValueError();
  }
  try {
    const key = deriveProjectEnvKey({ keyText: opts.keyText });
    const decipher = createDecipheriv(PROJECT_ENV_ALGORITHM, key, iv, {
      authTagLength: PROJECT_ENV_TAG_BYTES,
    });
    decipher.setAuthTag(tag);
    const plaintext = Buffer.concat([
      decipher.update(ciphertext),
      decipher.final(),
    ]);
    return plaintext.toString("utf8");
  } catch {
    throw invalidSecureEnvValueError();
  }
}

function deriveProjectEnvKey(opts: { readonly keyText: string }): Buffer {
  return createHash("sha256").update(opts.keyText, "utf8").digest();
}

export async function discoverComposeServiceNames(opts: {
  readonly composeFile: string;
}): Promise<readonly string[]> {
  const parsed = await readComposeFile({ composeFile: opts.composeFile });
  if (!parsed) {
    return [];
  }
  const services = getRecord(parsed, "services");
  if (!services) {
    return [];
  }
  return Object.keys(services).sort((left, right) => left.localeCompare(right));
}

export async function inspectLegacyComposeEnvFileReferences(opts: {
  readonly composeFile: string;
  readonly projectDir: string;
  readonly strict?: boolean;
}): Promise<readonly LegacyComposeEnvFileReference[]> {
  const parsed = await readComposeFile({ composeFile: opts.composeFile });
  if (!parsed) {
    if (opts.strict) {
      throw new ClosedCliError(
        "Cannot inspect Compose repair: the configuration is unavailable or malformed; values omitted."
      );
    }
    return [];
  }

  const services = getRecord(parsed, "services");
  if (!services) {
    return [];
  }

  const composeDir = dirname(opts.composeFile);
  const references: LegacyComposeEnvFileReference[] = [];
  for (const [service, rawService] of Object.entries(services)) {
    if (!isRecord(rawService)) {
      continue;
    }
    for (const configuredPath of readComposeEnvFilePaths({
      rawService,
    })) {
      const resolvedPath = resolve(composeDir, configuredPath);
      if (
        isLegacyProjectEnvFilePath({
          projectDir: opts.projectDir,
          candidatePath: resolvedPath,
        })
      ) {
        references.push({
          service,
          configuredPath,
          resolvedPath,
        });
      }
    }
  }

  return references.sort((left, right) => {
    const byService = left.service.localeCompare(right.service);
    if (byService !== 0) {
      return byService;
    }
    return left.configuredPath.localeCompare(right.configuredPath);
  });
}

export async function repairLegacyComposeEnvFileReferences(opts: {
  readonly composeFile: string;
  readonly projectDir: string;
}): Promise<{
  readonly changed: boolean;
  readonly removed: readonly LegacyComposeEnvFileReference[];
}> {
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  const text = await readTextFile(opts.composeFile);
  if (!text) {
    return { changed: false, removed: [] };
  }

  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return { changed: false, removed: [] };
  }
  if (!isRecord(parsed)) {
    return { changed: false, removed: [] };
  }

  const services = getRecord(parsed, "services");
  if (!services) {
    return { changed: false, removed: [] };
  }

  const composeDir = dirname(opts.composeFile);
  const removed: LegacyComposeEnvFileReference[] = [];
  for (const [service, rawService] of Object.entries(services)) {
    if (!(isRecord(rawService) && "env_file" in rawService)) {
      continue;
    }

    const nextEnvFile = removeLegacyComposeEnvFileEntries({
      service,
      rawEnvFile: rawService.env_file,
      composeDir,
      projectDir: opts.projectDir,
      removed,
    });
    if (nextEnvFile === undefined) {
      rawService.env_file = undefined;
      continue;
    }
    rawService.env_file = nextEnvFile;
  }

  if (removed.length === 0) {
    return { changed: false, removed: [] };
  }

  const nextYaml = YAML.stringify(parsed, null, 2);
  const nextText = nextYaml.endsWith("\n") ? nextYaml : `${nextYaml}\n`;
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  const result = await writeTextFileIfChanged(opts.composeFile, nextText);
  return {
    changed: result.changed,
    removed: removed.sort((left, right) => {
      const byService = left.service.localeCompare(right.service);
      if (byService !== 0) {
        return byService;
      }
      return left.configuredPath.localeCompare(right.configuredPath);
    }),
  };
}

async function readComposeFile(opts: {
  readonly composeFile: string;
}): Promise<Record<string, unknown> | null> {
  const text = await readTextFile(opts.composeFile);
  if (!text) {
    return null;
  }

  let parsed: unknown;
  try {
    parsed = YAML.parse(text);
  } catch {
    return null;
  }

  return isRecord(parsed) ? parsed : null;
}

function readComposeEnvFilePaths(opts: {
  readonly rawService: Record<string, unknown>;
}): string[] {
  const rawEnvFile = opts.rawService.env_file;
  if (typeof rawEnvFile === "string") {
    return [rawEnvFile];
  }
  if (!Array.isArray(rawEnvFile)) {
    return [];
  }

  const paths: string[] = [];
  for (const entry of rawEnvFile) {
    if (typeof entry === "string") {
      paths.push(entry);
      continue;
    }
    if (isRecord(entry)) {
      const pathValue = getString(entry, "path");
      if (pathValue) {
        paths.push(pathValue);
      }
    }
  }
  return paths;
}

function isLegacyProjectEnvFilePath(opts: {
  readonly projectDir: string;
  readonly candidatePath: string;
}): boolean {
  const normalizedProjectDir = resolve(opts.projectDir);
  const normalizedCandidatePath = resolve(opts.candidatePath);
  if (dirname(normalizedCandidatePath) !== normalizedProjectDir) {
    return false;
  }

  const name = basename(normalizedCandidatePath);
  return (
    name === PROJECT_ENV_FILENAME || name.startsWith(`${PROJECT_ENV_FILENAME}.`)
  );
}

function removeLegacyComposeEnvFileEntries(opts: {
  readonly service: string;
  readonly rawEnvFile: unknown;
  readonly composeDir: string;
  readonly projectDir: string;
  readonly removed: LegacyComposeEnvFileReference[];
}): unknown {
  if (typeof opts.rawEnvFile === "string") {
    const resolvedPath = resolve(opts.composeDir, opts.rawEnvFile);
    if (
      isLegacyProjectEnvFilePath({
        projectDir: opts.projectDir,
        candidatePath: resolvedPath,
      })
    ) {
      opts.removed.push({
        service: opts.service,
        configuredPath: opts.rawEnvFile,
        resolvedPath,
      });
      return undefined;
    }
    return opts.rawEnvFile;
  }

  if (!Array.isArray(opts.rawEnvFile)) {
    return opts.rawEnvFile;
  }

  const kept: unknown[] = [];
  for (const entry of opts.rawEnvFile) {
    if (typeof entry === "string") {
      const resolvedPath = resolve(opts.composeDir, entry);
      if (
        isLegacyProjectEnvFilePath({
          projectDir: opts.projectDir,
          candidatePath: resolvedPath,
        })
      ) {
        opts.removed.push({
          service: opts.service,
          configuredPath: entry,
          resolvedPath,
        });
        continue;
      }
      kept.push(entry);
      continue;
    }
    if (isRecord(entry)) {
      const pathValue = getString(entry, "path");
      if (pathValue) {
        const resolvedPath = resolve(opts.composeDir, pathValue);
        if (
          isLegacyProjectEnvFilePath({
            projectDir: opts.projectDir,
            candidatePath: resolvedPath,
          })
        ) {
          opts.removed.push({
            service: opts.service,
            configuredPath: pathValue,
            resolvedPath,
          });
          continue;
        }
      }
    }
    kept.push(entry);
  }

  return kept.length > 0 ? kept : undefined;
}

function assertLegacyEnvMigrationOverlayNames(
  overlayNames: readonly string[]
): void {
  if (overlayNames.includes("default")) {
    throw new ClosedCliError(
      "Refusing legacy env migration: .env.default would overwrite the base hack.env.default.yaml layer. Rename the legacy default overlay and update its project references before retrying. No env migration files were written."
    );
  }
  if (overlayNames.includes("local")) {
    throw new ClosedCliError(
      "Refusing legacy env migration: .env.local would collide with the machine-local hack.env.local.yaml layer. Rename the legacy local overlay and update its project references before retrying. No env migration files were written."
    );
  }
}

/** Reject aliases between tracked and effective local destinations before any writes. */
async function preflightLegacyEnvMigrationPaths(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
}): Promise<readonly string[]> {
  assertLegacyEnvMigrationOverlayNames(opts.overlayNames);
  const destinations = new Set<string>();
  const localPaths: string[] = [];
  for (const envName of [null, ...opts.overlayNames]) {
    const trackedPath = resolveProjectEnvConfigPath({
      projectDir: opts.projectDir,
      envName,
    });
    const localPath = await resolveProjectEnvEffectiveLocalConfigPath({
      projectRoot: opts.projectRoot,
      projectDir: opts.projectDir,
      envName,
    });
    for (const path of [trackedPath, localPath]) {
      await assertProjectEnvLayerPath({ projectRoot: opts.projectRoot, path });
      // Refuse portable aliases too: macOS checkouts may fold filename case.
      const identity = path.toLowerCase();
      if (destinations.has(identity)) {
        throw new ClosedCliError(
          "Refusing legacy env migration: env layer destination paths collide. Rename conflicting legacy overlays and update their project references before retrying. No env migration files were written (values omitted)."
        );
      }
      destinations.add(identity);
    }
    localPaths.push(localPath);
  }
  return localPaths;
}

/** Migration must establish effective ignore protection before publishing any plaintext. */
async function ensureLegacyMigrationLocalLayersIgnored(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly localPaths: readonly string[];
}): Promise<void> {
  const ignored = await ensureHackDirGitignore({ projectDir: opts.projectDir });
  if (ignored.readOnly) {
    throw new ClosedCliError(
      "Refusing legacy env migration: .hack/.gitignore is read-only and cannot protect machine-local values. Make it writable and retry. No env migration values were written (values omitted)."
    );
  }
  if (!(await isInsideGitCheckoutMarker({ startDir: opts.projectRoot }))) {
    return;
  }
  for (const path of opts.localPaths) {
    if (
      (await isGitIgnoredProjectEnvPath({
        projectRoot: opts.projectRoot,
        path,
      })) !== true
    ) {
      throw new ClosedCliError(
        "Refusing legacy env migration: a machine-local destination is not ignored by Git or its ignore status cannot be checked. Repair ignore rules and retry. No env migration values were written (values omitted)."
      );
    }
  }
}

/** Outcome of {@link migrateLegacyProjectEnv}. */
export type LegacyProjectEnvMigration = {
  /** Ephemeral authority from the source inventory, carried across confirmation prompts. */
  readonly cleanupContext?: LegacyEnvCleanupContext;
  readonly cleanupStore?: { readonly path: string; readonly keyPath: string };
  readonly wroteFiles: readonly string[];
  readonly migratedOverlays: readonly string[];
  readonly movedPlainValues: readonly {
    readonly key: string;
    readonly path: string;
  }[];
  readonly legacyDetected: boolean;
  readonly updatedProjectConfig: boolean;
  readonly cleanupCandidates: readonly string[];
  readonly blockedCleanupCandidates: readonly string[];
  readonly composeEnvFileReferences: readonly LegacyComposeEnvFileReference[];
  readonly retainedEnvFiles: readonly RetainedLegacyEnvFile[];
  /**
   * The project config still points at an encrypted secret store the
   * migration keeps (not offered for cleanup), so its entries stay readable.
   * Absent or null when no pointer was kept for that reason.
   */
  readonly keptSecretStorePointer?: KeptSecretStorePointer | null;
};

export type LegacyEnvCleanupContext = {
  readonly projectDir: string;
  readonly projectName: string;
  readonly serviceNames: readonly string[];
  readonly overlayNames: readonly string[];
  readonly contract: HackEnvContract;
  readonly receipts: readonly LegacyEnvCleanupReceipt[];
  readonly store?: { readonly path: string; readonly keyPath: string };
};

/**
 * An encrypted secret store pointer (`controlPlane.secrets.encryptedFile` and
 * `backend: encrypted_file`) the migration left in `configPath` because it
 * keeps `storePath`. `keys` names this project's entries still in the store,
 * as stored (`TOKEN`, `env.staging.TOKEN`); empty when it couldn't be listed.
 */
export type KeptSecretStorePointer = {
  readonly configPath: string;
  readonly storePath: string;
  readonly listed: boolean;
  readonly keys: readonly string[];
};

/** Value-free line saying the store pointer was kept, naming keys only. */
export function describeKeptSecretStorePointer(opts: {
  readonly shownConfigPath: string;
  readonly shownStorePath: string;
  readonly pointer: KeptSecretStorePointer;
}): string {
  let holds: string;
  if (!opts.pointer.listed) {
    holds = "its entries couldn't be listed";
  } else if (opts.pointer.keys.length > 0) {
    holds = `it still holds ${opts.pointer.keys.join(", ")}`;
  } else {
    holds = "it holds no entries for this project";
  }
  return `Kept the encrypted secret store pointer (controlPlane.secrets) in ${opts.shownConfigPath} for ${opts.shownStorePath}, which stays: ${holds} (values omitted).`;
}

/**
 * A legacy dotenv file the migration keeps, and why:
 * - `undelivered`: env layers don't hold these keys with the file's values.
 * - `compose_interpolation`: Compose interpolates these keys, which the env
 *   layers now set only for a service. Compose reads `.hack/.env` on its own,
 *   and Hack passes it only global values, so removing the file would drop them.
 * - `secret_store_unlisted`: an encrypted secret store the migration couldn't
 *   list (its key isn't available, it can't be read, or the keychain backend is
 *   selected), so it may hold entries no env layer delivers. `keys` is empty.
 * - `secret_store_shared`: an encrypted secret store that also holds entries for
 *   another project or scope, which this migration doesn't carry over.
 * - `secret_store_key`: the key file of an encrypted secret store that is kept
 *   (`storePath`), because removing it would leave that store unreadable.
 *
 * An encrypted store whose own entries the layers don't all deliver is kept with
 * `undelivered`, its keys named as stored (`TOKEN`, `env.staging.TOKEN`).
 */
export type RetainedLegacyEnvFile = {
  readonly path: string;
  readonly keys: readonly string[];
  readonly reason:
    | "undelivered"
    | "compose_interpolation"
    | "secret_store_unlisted"
    | "secret_store_shared"
    | "secret_store_key";
  readonly storePath?: string;
};

/** Value-free line saying why a legacy env file was kept. */
export function describeRetainedLegacyEnvFile(opts: {
  readonly shownPath: string;
  readonly retained: RetainedLegacyEnvFile;
}): string {
  const keys = opts.retained.keys.join(", ");
  if (opts.retained.reason === "secret_store_unlisted") {
    return `Kept ${opts.shownPath}: the migration couldn't list this encrypted secret store's entries, so it may hold values no env layer delivers (values omitted). Check its entries, with its key, before removing it.`;
  }
  if (opts.retained.reason === "secret_store_shared") {
    return `Kept ${opts.shownPath}: this encrypted secret store also holds entries for another project, which this migration doesn't carry over (values omitted).`;
  }
  if (opts.retained.reason === "secret_store_key") {
    return `Kept ${opts.shownPath}: the kept encrypted secret store ${opts.retained.storePath ?? ""} can't be read without this key (values omitted).`;
  }
  if (opts.retained.reason === "compose_interpolation") {
    return `Kept ${opts.shownPath}: Compose interpolates ${keys}, which the env layers now set only for a service, and service values don't reach interpolation (values omitted). To remove the file, set ${opts.retained.keys.length === 1 ? "that key" : "those keys"} without --service or export ${opts.retained.keys.length === 1 ? "it" : "them"} in your shell.`;
  }
  return `Kept ${opts.shownPath}: keys not preserved in env layers: ${keys} (values omitted).`;
}

/** Public migration metadata never owns file contents; payload access is non-enumerable. */
export type PreparedLegacyEnvMigration = {
  readonly files: readonly {
    readonly path: string;
    readonly kind:
      | "staging_guard"
      | "ignore"
      | "key"
      | "local_layer"
      | "layer"
      | "config"
      | "compose";
    readonly keys: readonly string[];
    readonly mode: number;
  }[];
  readonly sourcePaths: readonly string[];
  readonly removable: readonly string[];
  readonly overlayNames: readonly string[];
  readonly hasContract: boolean;
  readonly composeRepairDeferred: boolean;
  readonly retainedEnvFiles: readonly RetainedLegacyEnvFile[];
  readonly blockedCleanupCandidates: readonly string[];
  readonly store?: { readonly path: string; readonly keyPath: string };
  /** Private in-memory payload: never serialize this return value. */
  readonly payload: (path: string) => string;
};

/** Check declared dotenv inputs without reading a legacy secret-store key or value. */
export async function preflightLegacyEnvContract(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly contract: HackEnvContract;
  readonly projectText: string | null;
  readonly writesLocalEnv: boolean;
  readonly maxLayerBytes: number;
}): Promise<ReadonlyMap<string, string>> {
  const overlayNames = await discoverLegacyOverlayNames({
    ...opts,
    includeSymlinks: false,
  });
  await assertNoLegacyDotenvLinks({ ...opts, overlayNames });
  await preflightLegacyEnvMigrationPaths({ ...opts, overlayNames });
  await assertContractComposeOverlaysKeepValues({
    projectDir: opts.projectDir,
    overlayNames,
    contractKeys: new Set(opts.contract.vars.map(({ key }) => key)),
    composeRepairFollows: false,
  });
  const outputs = new Map<string, string>();
  const project = migratedProjectConfigText(opts.projectText, opts.projectRoot);
  if (project !== null) {
    outputs.set(resolve(opts.projectDir, PROJECT_CONFIG_FILENAME), project);
  }
  const resolved = await resolvePlaintextMigrationLayers({
    ...opts,
    overlayNames,
  });
  assertContractMigrationLayersAreWritable({
    baseValues: resolved[0]?.values ?? [],
    overlays: resolved
      .slice(1)
      .map(({ name, values }) => ({ name: name ?? "", values })),
  });
  let writesLocalEnv = opts.writesLocalEnv;
  await prepareContractMigrationLayers(
    opts,
    resolved,
    null,
    ({ path, config }, local) => {
      outputs.set(path, serializeProjectEnvConfig(config));
      writesLocalEnv ||= local;
    }
  );
  for (const text of outputs.values()) {
    if (Buffer.byteLength(text) > opts.maxLayerBytes) {
      throw new ClosedCliError(
        `A migrated config file exceeds the ${opts.maxLayerBytes / 1024} KiB limit.`
      );
    }
  }
  if (writesLocalEnv) {
    const ignore = await planLocalEnvMigrationIgnore(opts);
    if (ignore) {
      outputs.set(ignore.path, ignore.text);
    }
  }
  return outputs;
}

async function resolvePlaintextMigrationLayers(opts: {
  readonly projectDir: string;
  readonly contract: HackEnvContract;
  readonly overlayNames: readonly string[];
}): Promise<ResolvedMigrationLayers> {
  if ((await readHackEnvRuntimeConfig(opts)).storePlaintextInBackend) {
    // The secret store can override either dotenv input. Check sizes on Apply.
    return [{ name: null, values: [] }];
  }
  const read = async (envName: string | null) =>
    parseDotEnv(
      (await readLegacyDotenvText({
        path: resolveEnvFilePath({ ...opts, envName }),
      })) ?? ""
    );
  const base = await read(null);
  const plain = opts.contract.vars.filter(
    ({ source }) => source === "plain_env"
  );
  return await Promise.all(
    [null, ...opts.overlayNames].map(async (name) => {
      const overlay = name === null ? base : await read(name);
      return {
        name,
        values: plain.map((entry) => ({
          ...entry,
          source: "plain_env",
          // Legacy injection skips empty values before falling back to base.
          value: overlay[entry.key] || base[entry.key] || null,
        })),
      };
    })
  );
}

async function planLocalEnvMigrationIgnore(opts: {
  readonly projectDir: string;
}) {
  const options = hackDirGitignoreFileOptions(opts);
  const previous = await readReplaceablePrivateFile(options);
  const text = mergeHackDirGitignore({ existing: previous?.text ?? null });
  return text === previous?.text
    ? null
    : { path: options.path, mode: previous?.mode ?? 0o644, text };
}

function migratedProjectConfigText(
  text: string | null,
  projectRoot: string
): string | null {
  const parsed: unknown = text === null ? null : JSON.parse(text);
  if (!isRecord(parsed)) {
    return null;
  }
  const normalized = normalizeLegacyProjectTopLevelConfig({
    parsed,
    projectRoot,
    keepStorePointer: true,
  });
  return normalized.changed
    ? `${JSON.stringify(normalized.config, null, 2)}\n`
    : null;
}

/**
 * Prepares the explicit, journalled migration without any filesystem mutation.
 * Legacy sources stay in place throughout publication. The journal owner stages
 * payloads privately, records only their checksums, and publishes under locks.
 */
export async function prepareLegacyProjectEnvMigration(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly projectName: string;
  readonly serviceNames: readonly string[];
  readonly repairCompose?: boolean;
  readonly writesLocalEnv?: boolean;
  readonly inheritLocal?: boolean;
}): Promise<PreparedLegacyEnvMigration> {
  try {
    return await prepareLegacyProjectEnvMigrationInternal(opts);
  } catch (error) {
    if (error instanceof ClosedCliError || error instanceof HackCliError) {
      throw error;
    }
    throw new ClosedCliError(
      "Cannot prepare env migration: an input is unreadable, malformed or unsafe; values omitted."
    );
  }
}

type PreparedMigrationProject = Parameters<
  typeof prepareLegacyProjectEnvMigration
>[0];
type AddPreparedMigrationFile = (
  file: PreparedLegacyEnvMigration["files"][number],
  text: string
) => Promise<void>;
type AddPreparedMigrationLayer = (
  write: PlannedEnvLayerWrite,
  local: boolean
) => Promise<void> | void;
type ResolvedMigrationLayers = readonly {
  readonly name: string | null;
  readonly values: readonly (ResolvedContractMigrationValue & {
    readonly source: "plain_env" | "keychain";
  })[];
}[];
type ResolvedMigrationValues = readonly (Awaited<
  ReturnType<typeof resolveHackEnv>
> & { readonly name: string | null })[];

function mergePreparedLocalValues(
  previous: ProjectEnvConfig,
  incoming: ProjectEnvConfig
): ProjectEnvConfig {
  const values = structuredClone(previous.values);
  for (const [scope, entries] of Object.entries(incoming.values)) {
    for (const [key, value] of Object.entries(entries)) {
      const existing = values[scope]?.[key];
      if (
        existing !== undefined &&
        JSON.stringify(existing) !== JSON.stringify(value)
      ) {
        throw new ClosedCliError(
          `Migration conflicts with an existing local value for ${key}; values omitted.`
        );
      }
    }
    values[scope] = { ...values[scope], ...entries };
  }
  return { ...previous, values };
}

async function prepareContractMigrationKey(
  opts: PreparedMigrationProject,
  resolved: ResolvedMigrationValues,
  extraSources: Set<string>,
  add: AddPreparedMigrationFile
): Promise<string | null> {
  if (
    resolved.some((entry) =>
      entry.values.some(
        (value) => value.source === "keychain" && value.value !== null
      )
    )
  ) {
    await refuseMigrationKeyShadowingEnvironmentKey(opts);
    const localPath = resolveProjectEnvKeyPath(opts);
    const shared = await resolveProjectEnvSharedKeyPath(opts);
    const inherited = await resolveInheritedProjectEnvKey(opts);
    let existingPath = inherited?.keyPath;
    if (shared && (await pathExists(shared))) {
      existingPath = shared;
    }
    if (await pathExists(localPath)) {
      existingPath = localPath;
    }
    const keyPath = existingPath ?? shared ?? localPath;
    extraSources.add(keyPath);
    await assertProjectEnvKeyUntracked({ keyPath });
    const keyText = existingPath
      ? await readLegacyProjectEnvKeyFile({ path: keyPath })
      : randomBytes(32).toString("base64url");
    if (!keyText) {
      throw projectEnvKeyFileError();
    }
    await add(
      { path: keyPath, kind: "key", keys: [], mode: 0o600 },
      `${keyText}\n`
    );
    if (keyPath === localPath) {
      await prepareMigrationKeyIgnore(opts, add);
    }
    return keyText;
  }
  return null;
}

async function prepareMigrationKeyIgnore(
  opts: PreparedMigrationProject,
  add: AddPreparedMigrationFile
): Promise<void> {
  const path = resolve(opts.projectRoot, ".gitignore");
  const existing = (await readMigrationFile(path)).text;
  // Appending after possible negations ensures a freshly written private key
  // is ignored. Existing effective final entries require no change.
  if (existing?.split("\n").at(-2) === PROJECT_ENV_KEY_FILENAME) {
    return;
  }
  const separator = !existing || existing.endsWith("\n") ? "" : "\n";
  await add(
    { path, kind: "ignore", keys: [], mode: 0o644 },
    `${existing ?? ""}${separator}# project env key\n${PROJECT_ENV_KEY_FILENAME}\n`
  );
}

async function prepareContractMigrationLayers(
  opts: Pick<PreparedMigrationProject, "projectRoot" | "projectDir">,
  resolved: ResolvedMigrationLayers,
  keyText: string | null,
  addLayer: AddPreparedMigrationLayer
): Promise<void> {
  const baseValues = new Map(
    resolved[0]?.values.map((entry) => [entry.key, entry.value])
  );
  for (const entry of resolved) {
    const values = buildMigratedValues({
      resolvedValues: entry.values.filter(
        (value) => value.source === "plain_env"
      ),
      baseValues: entry.name === null ? null : baseValues,
      keyText: null,
    });
    if (Object.values(values).some((scope) => Object.keys(scope).length > 0)) {
      await addLayer(
        {
          path: await resolveProjectEnvEffectiveLocalConfigPath({
            ...opts,
            envName: entry.name,
          }),
          config: buildMigratedProjectEnvConfig({
            environment: entry.name ?? "default",
            values,
          }),
        },
        true
      );
    }
    const secretsPath = resolveProjectEnvConfigPath({
      ...opts,
      envName: entry.name,
    });
    const secretsLayer = migratedSecretLayer({
      path: secretsPath,
      environment: entry.name ?? "default",
      keyText,
    });
    const secrets = buildMigratedValues({
      resolvedValues: entry.values.filter(
        (value) => value.source === "keychain"
      ),
      baseValues: entry.name === null ? null : baseValues,
      keyText,
      layer: secretsLayer,
    });
    if (
      entry.name === null ||
      Object.values(secrets).some((scope) => Object.keys(scope).length > 0) ||
      Object.values(values).some((scope) => Object.keys(scope).length > 0)
    ) {
      await addLayer(
        {
          path: secretsPath,
          config: buildMigratedProjectEnvConfig({
            environment: entry.name ?? "default",
            values: secrets,
            layer: hasSecretEntries({
              config: copyProjectEnvLayer(secretsLayer, { values: secrets }),
            })
              ? secretsLayer
              : null,
          }),
        },
        false
      );
    }
  }
}

async function prepareContractMigration(
  opts: PreparedMigrationProject,
  contract: Awaited<ReturnType<typeof readHackEnvContract>>["contract"],
  layersExist: boolean,
  extraSources: Set<string>,
  add: AddPreparedMigrationFile,
  addLayer: AddPreparedMigrationLayer
) {
  const selected = await selectContractMigrationOverlays({
    ...opts,
    contract,
    composeRepairFollows: opts.repairCompose !== false,
  });
  const overlayNames = selected.overlayNames;
  const store = {
    path: selected.secretStoreListing.storePath,
    keyPath: selected.secretStoreListing.keyPath,
  };
  await assertNoShellValuesInContractMigration({
    values: await findProcessOnlyContractValues({ ...opts, overlayNames }),
  });
  const resolved = await Promise.all(
    [null, ...overlayNames].map(async (envName) => ({
      name: envName,
      ...(await resolveHackEnv({
        ...opts,
        envName,
        allowKeyProvisioning: false,
      })),
    }))
  );
  const base = resolved[0];
  if (!base) {
    throw new ClosedCliError("Migration base is unavailable; values omitted.");
  }
  assertContractMigrationLayersAreWritable({
    baseValues: base.values,
    overlays: resolved
      .slice(1)
      .map((entry) => ({ name: entry.name ?? "", values: entry.values })),
  });
  await preflightLegacyEnvMigrationPaths({ ...opts, overlayNames });
  if (overlayNames.includes("default") || overlayNames.includes("local")) {
    throw new ClosedCliError(
      "Reserved legacy overlay name; rename it before migration; values omitted."
    );
  }
  const keyText = layersExist
    ? null
    : await prepareContractMigrationKey(opts, resolved, extraSources, add);
  if (!layersExist) {
    await prepareContractMigrationLayers(opts, resolved, keyText, addLayer);
  }
  const deliveredValues = new Map(
    resolved.map((entry) => [
      resolveEnvFilePath({ ...opts, envName: entry.name }),
      new Map(entry.values.map((value) => [value.key, value.value])),
    ])
  );
  const planned = await planLegacyProjectConfigChanges(opts);
  const retained = await retainLegacySecretStoreFiles({
    candidates: planned.cleanupCandidates,
    listing: selected.secretStoreListing,
    deliveredByEnv: new Map(
      resolved.map((entry) => [
        entry.name,
        new Map(entry.values.map((value) => [value.key, value.value])),
      ])
    ),
  });
  const configCandidates = retained.candidates;
  const configText = migratedProjectConfigText(
    await readTextFile(planned.path),
    opts.projectRoot
  );
  if (configText !== null) {
    await add(
      { path: planned.path, kind: "config", keys: [], mode: 0o644 },
      configText
    );
  }
  return { overlayNames, store, deliveredValues, configCandidates };
}

async function prepareUndeclaredMigration(
  opts: PreparedMigrationProject,
  addLayer: AddPreparedMigrationLayer
) {
  const prepared = await prepareUndeclaredLegacyDotenv({
    ...opts,
    materialize: false,
  });
  const overlayNames = prepared.overlayNames;
  for (const write of prepared.localWrites) {
    await addLayer(write, true);
  }
  for (const write of prepared.trackedWrites) {
    await addLayer(write, false);
  }
  const legacyValues = await readValidatedLegacyDotenvFiles({
    ...opts,
    overlayNames,
    skipBase: prepared.generatedBase,
  });
  const base = legacyValues.get(null) ?? {};
  const deliveredValues = new Map(
    [null, ...overlayNames].map((envName) => [
      resolveEnvFilePath({ ...opts, envName }),
      new Map(Object.entries({ ...base, ...legacyValues.get(envName) })),
    ])
  );
  return {
    overlayNames,
    deliveredValues,
    configCandidates: [] as readonly string[],
    store: undefined,
  };
}

async function prepareMigrationCompose(
  opts: PreparedMigrationProject & {
    readonly hasContract: boolean;
    readonly layersExist: boolean;
    readonly overlayNames: readonly string[];
  },
  add: AddPreparedMigrationFile
): Promise<void> {
  const composeFile = resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME);
  const references = await inspectLegacyComposeEnvFileReferences({
    ...opts,
    composeFile,
  });
  if (references.length > 0) {
    // Existing layers are kept, so they must already deliver every contract
    // value before the first journal can remove its legacy Compose inputs.
    if (opts.hasContract && opts.layersExist) {
      await assertLegacyEnvMigrationDelivery({
        ...opts,
      });
    }
    const parsed = await readComposeFile({ composeFile });
    if (!parsed) {
      throw new ClosedCliError(
        "Cannot prepare Compose repair; values omitted."
      );
    }
    for (const [service, raw] of Object.entries(
      getRecord(parsed, "services") ?? {}
    )) {
      if (isRecord(raw) && "env_file" in raw) {
        raw.env_file = removeLegacyComposeEnvFileEntries({
          service,
          rawEnvFile: raw.env_file,
          composeDir: opts.projectDir,
          projectDir: opts.projectDir,
          removed: [],
        });
      }
    }
    await add(
      { path: composeFile, kind: "compose", keys: [], mode: 0o644 },
      YAML.stringify(parsed, null, 2)
    );
  }
}

async function prepareMigrationStagingGuards(
  files: readonly PreparedLegacyEnvMigration["files"][number][],
  extraSources: Set<string>,
  add: AddPreparedMigrationFile
): Promise<void> {
  const parents = [...new Set(files.map((file) => dirname(file.path)))];
  for (const parent of parents) {
    const path = join(parent, PRIVATE_STAGING_DIRNAME, ".gitignore");
    extraSources.add(path);
    const info = await lstat(dirname(path)).catch((error: unknown) => {
      if (isRecord(error) && error.code === "ENOENT") {
        return null;
      }
      throw error;
    });
    if (
      info &&
      (!info.isDirectory() ||
        info.isSymbolicLink() ||
        info.uid !== process.getuid?.() ||
        (info.mode & 0o077) !== 0)
    ) {
      throw new ClosedCliError(
        "Cannot prepare env migration: staging directory is unsafe or not private; values omitted."
      );
    }
    const previous = await readReplaceablePrivateFile({
      path,
      directories: [],
      refusal: () =>
        new ClosedCliError(
          "Cannot prepare env migration staging guard; values omitted."
        ),
    });
    if (previous && previous.text !== "*\n") {
      throw new ClosedCliError(
        "Cannot prepare env migration: staging ignore file differs from the required guard; values omitted."
      );
    }
    if (!previous) {
      await add({ path, kind: "staging_guard", keys: [], mode: 0o600 }, "*\n");
    }
  }
}

async function prepareMigrationInputs(
  opts: PreparedMigrationProject,
  input: {
    readonly contract: Awaited<ReturnType<typeof readHackEnvContract>>;
    readonly layersExist: boolean;
    readonly extraSources: Set<string>;
    readonly add: AddPreparedMigrationFile;
    readonly addLayer: AddPreparedMigrationLayer;
  }
) {
  const { contract, layersExist, extraSources, add, addLayer } = input;
  if (
    !contract.exists &&
    layersExist &&
    !(await canMigrateCheckoutLegacyDotenv(opts))
  ) {
    return {
      overlayNames: [],
      store: undefined,
      deliveredValues: new Map<string, ReadonlyMap<string, string | null>>(),
      configCandidates: [],
    };
  }
  if (contract.exists) {
    return await prepareContractMigration(
      opts,
      contract.contract,
      layersExist,
      extraSources,
      add,
      addLayer
    );
  }
  return await prepareUndeclaredMigration(opts, addLayer);
}

async function prepareLegacyProjectEnvMigrationInternal(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly projectName: string;
  readonly serviceNames: readonly string[];
  readonly repairCompose?: boolean;
  readonly writesLocalEnv?: boolean;
  readonly inheritLocal?: boolean;
}): Promise<PreparedLegacyEnvMigration> {
  await assertLegacyProjectDirectory(opts);
  await assertLegacyProjectInputFamily(opts);
  const contract = await readHackEnvContract(opts);
  if (contract.parseError !== undefined) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason:
        "hack.env.json can't be read or parsed as an env contract, so the migration can't tell which values to keep. Correct it, or remove it if this project doesn't use a contract, then retry.",
      closing: "No migration files were changed; values omitted.",
    });
  }
  const texts = new Map<string, string>();
  const extraSources = new Set<string>([
    resolveGlobalConfigPath(),
    resolve(opts.projectDir, ".gitignore"),
  ]);
  const files: PreparedLegacyEnvMigration["files"][number][] = [];
  const add = async (
    file: PreparedLegacyEnvMigration["files"][number],
    text: string
  ) => {
    const previous = await readReplaceablePrivateFile({
      path: file.path,
      directories: [],
      refusal: () =>
        new ClosedCliError(
          "Migration input is unsafe or changed; values omitted."
        ),
    });
    const mode =
      previous && file.kind !== "key" && file.kind !== "local_layer"
        ? previous.mode & 0o777
        : file.mode;
    if (previous?.text === text && (previous.mode & 0o777) === mode) {
      return;
    }
    if (previous && (previous.mode & 0o222) === 0) {
      throw new ClosedCliError(
        `Migration target is read-only: ${file.path}; values omitted.`
      );
    }
    texts.set(file.path, text);
    files.push({ ...file, mode });
  };
  const keysOf = (config: ProjectEnvConfig) =>
    [...new Set(Object.values(config.values).flatMap(Object.keys))].sort();
  const addLayer = async (write: PlannedEnvLayerWrite, local: boolean) => {
    await assertProjectEnvLayerPath({ ...opts, path: write.path });
    if (local) {
      await assertUntrackedMigrationLocalLayer({ ...opts, path: write.path });
    }
    const previous = await readExistingLocalLayer({
      path: write.path,
      environment: write.config.environment,
    });
    if (previous && !local) {
      return;
    }
    const config = previous
      ? mergePreparedLocalValues(previous.config, write.config)
      : write.config;
    await add(
      {
        path: write.path,
        kind: local ? "local_layer" : "layer",
        keys: keysOf(config),
        mode: local ? 0o600 : 0o644,
      },
      serializeProjectEnvConfig(config)
    );
  };
  const layersExist = await projectEnvConfigExistsForMutation(opts);
  const { overlayNames, store, deliveredValues, configCandidates } =
    await prepareMigrationInputs(opts, {
      contract,
      layersExist,
      extraSources,
      add,
      addLayer,
    });
  if (
    opts.writesLocalEnv ||
    files.some((file) => file.kind === "local_layer")
  ) {
    const ignore = await planLocalEnvMigrationIgnore(opts);
    if (ignore) {
      await add(
        { path: ignore.path, kind: "ignore", keys: [], mode: ignore.mode },
        ignore.text
      );
    }
  }
  const composeFile = resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME);
  if (opts.repairCompose !== false) {
    await prepareMigrationCompose(
      {
        ...opts,
        hasContract: contract.exists,
        layersExist,
        overlayNames,
      },
      add
    );
  }
  const composeEnvFileReferences =
    opts.repairCompose === false
      ? await inspectLegacyComposeEnvFileReferences({ ...opts, composeFile })
      : [];
  const candidates = await collectLegacyProjectEnvCleanupCandidates({
    ...opts,
    overlayNames,
    materialize: false,
    deliveredValues,
    configCleanupCandidates: configCandidates,
    composeEnvFileReferences,
    composeInterpolatedKeys: new Map([
      [
        resolve(opts.projectDir, PROJECT_ENV_FILENAME),
        await composeInterpolatedServiceOnlyKeys({
          projectDir: opts.projectDir,
          resolvedValues: contract.exists
            ? (
                await resolveHackEnv({
                  ...opts,
                  envName: null,
                  allowKeyProvisioning: false,
                })
              ).values
            : [],
        }),
      ],
    ]),
  });
  const removable = contract.exists
    ? candidates.allowed
    : await filterUntrackedLegacyCleanupCandidates({
        ...opts,
        paths: candidates.allowed,
      });
  for (const envName of [null, ...overlayNames]) {
    const metadata = await resolveProjectEnvMetadata({ ...opts, envName });
    for (const path of Object.values(metadata?.files ?? {})) {
      if (typeof path === "string") {
        extraSources.add(path);
      }
    }
  }
  const stagingTargets = [...files];
  if (store && removable.includes(store.path)) {
    stagingTargets.push({
      path: resolve(opts.projectDir, PROJECT_CONFIG_FILENAME),
      kind: "config",
      keys: [],
      mode: 0o644,
    });
  }
  await prepareMigrationStagingGuards(stagingTargets, extraSources, add);
  const sourcePaths = [
    ...new Set([
      contract.path,
      composeFile,
      resolve(opts.projectDir, PROJECT_CONFIG_FILENAME),
      ...[null, ...overlayNames].map((envName) =>
        resolveEnvFilePath({ ...opts, envName })
      ),
      ...(store ? [store.path, store.keyPath] : []),
      ...files.map((file) => file.path),
      ...extraSources,
    ]),
  ].sort();
  const prepared: PreparedLegacyEnvMigration = {
    files: files.sort((a, b) => {
      const order = {
        staging_guard: -1,
        ignore: 0,
        key: 1,
        local_layer: 2,
        layer: 3,
        config: 4,
        compose: 5,
      };
      return order[a.kind] - order[b.kind] || a.path.localeCompare(b.path);
    }),
    sourcePaths,
    removable,
    overlayNames,
    hasContract: contract.exists,
    composeRepairDeferred: composeEnvFileReferences.length > 0,
    retainedEnvFiles: candidates.retainedEnvFiles,
    blockedCleanupCandidates: candidates.blocked,
    ...(store ? { store } : {}),
    payload: (path) => {
      const text = texts.get(path);
      if (text === undefined) {
        throw new ClosedCliError("Unknown migration payload; values omitted.");
      }
      return text;
    },
  };
  Object.defineProperty(prepared, "payload", { enumerable: false });
  return prepared;
}

/** Rebuild ephemeral cleanup authority only after the journal owner verifies its source checksums. */
export async function acquireLegacyEnvCleanupContext(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly projectName: string;
  readonly serviceNames: readonly string[];
  readonly overlayNames: readonly string[];
  readonly paths: readonly string[];
  readonly store?: { readonly path: string; readonly keyPath: string };
}): Promise<LegacyEnvCleanupContext> {
  const contract = await readHackEnvContract(opts);
  if (contract.parseError !== undefined) {
    throw legacyCleanupChanged();
  }
  const receipts: LegacyEnvCleanupReceipt[] = [];
  for (const path of opts.paths) {
    const receipt = await legacyEnvCleanupReceipt(path);
    if (receipt) {
      receipts.push(receipt);
    }
  }
  return { ...opts, contract: contract.contract, receipts };
}

/** A later Compose repair must not rely on layers merely existing after implicit migration. */
export async function assertLegacyEnvMigrationDelivery(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly projectName: string;
  readonly serviceNames: readonly string[];
  readonly overlayNames: readonly string[];
}): Promise<void> {
  const context = await acquireLegacyEnvCleanupContext({ ...opts, paths: [] });
  await assertLegacyCleanupDelivery({
    projectRoot: opts.projectRoot,
    context,
    paths: [resolve(opts.projectDir, PROJECT_ENV_CONTRACT_FILENAME)],
  });
}

/**
 * Migrates a legacy v2 `.env`-based project env layout to the v3
 * `hack.env.*.yaml` config system.
 *
 * Without a `.hack/hack.env.json` contract nothing is migrated
 * (`legacyDetected: false`) unless `migrateUndeclaredDotenv` is set; see
 * {@link migrateUndeclaredLegacyDotenv} for that explicit-request path.
 *
 * @deprecated v2→v3 migration path. TODO(remove: v3.2) together with its
 * callers in commands/project.ts, commands/doctor.ts, commands/session.ts,
 * and commands/env.ts (`maybeMigrateLegacyProjectEnv`).
 */
export async function migrateLegacyProjectEnv(
  opts: Parameters<typeof migrateLegacyProjectEnvWithSources>[0]
): Promise<LegacyProjectEnvMigration> {
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  await assertLegacyProjectInputFamily({ projectRoot: opts.projectRoot });
  const planned = await planLegacyProjectConfigChanges(opts);
  const names = await discoverLegacyOverlayNames({
    projectDir: opts.projectDir,
    includeSymlinks: false,
  });
  const paths = new Set([
    resolve(opts.projectDir, PROJECT_ENV_CONTRACT_FILENAME),
    resolve(opts.projectDir, PROJECT_ENV_FILENAME),
    ...names.map((name) =>
      resolve(opts.projectDir, `${PROJECT_ENV_FILENAME}.${name}`)
    ),
    ...planned.cleanupCandidates,
  ]);
  const receipts: LegacyEnvCleanupReceipt[] = [];
  for (const path of paths) {
    const receipt = await legacyEnvCleanupReceipt(path);
    if (receipt) {
      receipts.push(receipt);
    }
  }
  const contract = await readHackEnvContract({ projectDir: opts.projectDir });
  const migrated = await migrateLegacyProjectEnvWithSources(opts);
  return {
    ...migrated,
    cleanupContext: {
      projectDir: opts.projectDir,
      projectName: opts.projectName,
      serviceNames: opts.serviceNames,
      overlayNames: migrated.migratedOverlays,
      contract: contract.contract,
      receipts,
      store: migrated.cleanupStore,
    },
  };
}

async function migrateLegacyProjectEnvWithSources(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly projectName: string;
  readonly serviceNames: readonly string[];
  readonly materialize: boolean;
  /**
   * Also migrate a project that has no contract: the legacy `.hack/.env`
   * and `.hack/.env.<overlay>` files become plaintext global values in the
   * gitignored machine-local layers, never in a tracked layer. Only an
   * explicit migration request (`hack doctor --migrate-env-config`) sets it;
   * the implicit migrations run by other commands keep requiring a contract.
   */
  readonly migrateUndeclaredDotenv?: boolean;
  /**
   * The caller may remove the `.hack/.env*` `env_file` entries from the Compose
   * file after migrating (`hack doctor --migrate-env-config`), so every value
   * such a file gives a service, not only the contract's, must survive in the
   * layers a launch without `--env` selects. Implicit migrations keep the
   * Compose file, so only contract keys are compared for them.
   */
  readonly composeRepairFollows?: boolean;
}): Promise<LegacyProjectEnvMigration> {
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  await assertLegacyProjectInputFamily({ projectRoot: opts.projectRoot });
  const contract = await readHackEnvContract({ projectDir: opts.projectDir });
  // Read as an empty contract, it would migrate nothing and offer .env and the contract
  // for cleanup. The parser's message isn't repeated, because it can quote the file.
  if (contract.exists && contract.parseError !== undefined) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason:
        "hack.env.json can't be read as an env contract, so the migration can't tell which values to keep. Correct it, or remove it if this project doesn't use a contract, then retry.",
    });
  }
  if (!contract.exists) {
    if (opts.migrateUndeclaredDotenv === true) {
      return await migrateUndeclaredLegacyDotenv(opts);
    }
    return {
      wroteFiles: [],
      migratedOverlays: [],
      movedPlainValues: [],
      legacyDetected: false,
      updatedProjectConfig: false,
      cleanupCandidates: [],
      blockedCleanupCandidates: [],
      composeEnvFileReferences: [],
      retainedEnvFiles: [],
    };
  }
  // Callers gate on projectEnvConfigExists, which reads a dangling default
  // layer or a symlinked overlay as absent. Decide the format here with the
  // mutation check: an unusable entry refuses (E_PATH_CONFLICT) instead of
  // being replaced, and a linked regular layer means env layers are in use.
  if (
    await projectEnvConfigExistsForMutation({ projectDir: opts.projectDir })
  ) {
    return {
      wroteFiles: [],
      migratedOverlays: [],
      movedPlainValues: [],
      legacyDetected: false,
      updatedProjectConfig: false,
      cleanupCandidates: [],
      blockedCleanupCandidates: [],
      composeEnvFileReferences: [],
      retainedEnvFiles: [],
    };
  }

  const { overlayNames, secretStoreListing } =
    await selectContractMigrationOverlays({
      projectDir: opts.projectDir,
      projectName: opts.projectName,
      contract: contract.contract,
      composeRepairFollows: opts.composeRepairFollows,
    });

  // Before resolveHackEnv, which can provision secret-store key material.
  assertNoShellValuesInContractMigration({
    values: await findProcessOnlyContractValues({
      projectDir: opts.projectDir,
      projectName: opts.projectName,
      overlayNames,
    }),
  });
  const baseResolved = await resolveHackEnv({
    projectDir: opts.projectDir,
    projectName: opts.projectName,
    envName: null,
  });
  const overlaysResolved: {
    readonly name: string;
    readonly values: Awaited<ReturnType<typeof resolveHackEnv>>["values"];
  }[] = [];
  for (const name of overlayNames) {
    const overlay = await resolveHackEnv({
      projectDir: opts.projectDir,
      projectName: opts.projectName,
      envName: name,
    });
    overlaysResolved.push({ name, values: overlay.values });
  }
  assertContractMigrationLayersAreWritable({
    baseValues: baseResolved.values,
    overlays: overlaysResolved,
  });

  assertLegacyEnvMigrationOverlayNames(overlayNames);
  const localPaths = await preflightLegacyEnvMigrationPaths({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    overlayNames,
  });
  const migratesSecrets = baseResolved.values.some(
    (value) => value.source === "keychain"
  );
  if (migratesSecrets) {
    await refuseMigrationKeyShadowingEnvironmentKey({
      projectRoot: opts.projectRoot,
    });
  }
  const keyInfo = migratesSecrets
    ? await ensureProjectEnvSecretKey({
        projectRoot: opts.projectRoot,
        newKeyFormat: "legacy",
      })
    : null;
  if (
    [baseResolved, ...overlaysResolved].some((resolved) =>
      resolved.values.some(
        (value) => value.source === "plain_env" && value.value !== null
      )
    )
  ) {
    await ensureLegacyMigrationLocalLayersIgnored({
      projectRoot: opts.projectRoot,
      projectDir: opts.projectDir,
      localPaths,
    });
  }

  // An overlay may inherit an equal base value without writing its own entry.
  // Keep the full resolved delivery per source file, including inherited values.
  const deliveredValues = new Map<string, ReadonlyMap<string, string | null>>();
  deliveredValues.set(
    resolve(opts.projectDir, PROJECT_ENV_FILENAME),
    new Map(baseResolved.values.map((entry) => [entry.key, entry.value]))
  );
  const wroteFiles: string[] = [];
  const movedPlainValues: { key: string; path: string }[] = [];
  /** Keep plaintext in ignored layers; hydration preserves other entries and refuses unsafe targets. */
  const migratePlainValues = async (migration: {
    readonly resolvedValues: typeof baseResolved.values;
    readonly envName: string | null;
    readonly baseValues: ReadonlyMap<string, string | null> | null;
  }) => {
    const values = buildMigratedValues({
      resolvedValues: migration.resolvedValues.filter(
        (entry) => entry.source === "plain_env"
      ),
      baseValues: migration.baseValues,
      keyText: null,
    });
    let hasEntries = false;
    for (const [scope, entries] of Object.entries(values)) {
      const plainEntries = new Map<string, string>();
      for (const [key, value] of Object.entries(entries)) {
        if (typeof value === "string") {
          plainEntries.set(key, value);
        }
      }
      if (plainEntries.size === 0) {
        continue;
      }
      hasEntries = true;
      const result = await hydrateProjectEnvLocalLayer({
        projectRoot: opts.projectRoot,
        projectDir: opts.projectDir,
        envName: migration.envName,
        scope,
        entries: plainEntries,
        secret: false,
      });
      if (result.changed && !wroteFiles.includes(result.filePath)) {
        wroteFiles.push(result.filePath);
      }
      for (const key of plainEntries.keys()) {
        movedPlainValues.push({ key, path: result.filePath });
      }
    }
    return hasEntries;
  };
  await migratePlainValues({
    resolvedValues: baseResolved.values,
    envName: null,
    baseValues: null,
  });
  const defaultPath = resolveProjectEnvConfigPath({
    projectDir: opts.projectDir,
    envName: null,
  });
  const defaultConfig = buildMigratedSecretConfig({
    path: defaultPath,
    environment: "default",
    resolvedValues: baseResolved.values.filter(
      (entry) => entry.source === "keychain"
    ),
    baseValues: null,
    keyText: keyInfo?.keyText ?? null,
  });
  if (
    await writeProjectEnvConfigFile({
      projectRoot: opts.projectRoot,
      path: defaultPath,
      config: defaultConfig,
      // Create only: no layer existed at the format check above.
      expectedExisting: null,
    })
  ) {
    wroteFiles.push(defaultPath);
  }

  for (const { name: overlayName, values: overlayValues } of overlaysResolved) {
    deliveredValues.set(
      resolve(opts.projectDir, `${PROJECT_ENV_FILENAME}.${overlayName}`),
      new Map(overlayValues.map((entry) => [entry.key, entry.value]))
    );
    const hasPlainOverlayEntries = await migratePlainValues({
      resolvedValues: overlayValues,
      envName: overlayName,
      baseValues: new Map(
        baseResolved.values.map((value) => [value.key, value.value])
      ),
    });
    const overlayConfig = buildMigratedSecretConfig({
      path: resolveProjectEnvConfigPath({
        projectDir: opts.projectDir,
        envName: overlayName,
      }),
      environment: overlayName,
      resolvedValues: overlayValues.filter(
        (entry) => entry.source === "keychain"
      ),
      baseValues: new Map(
        baseResolved.values.map((value) => [value.key, value.value])
      ),
      keyText: keyInfo?.keyText ?? null,
    });
    const hasOverlayEntries = Object.entries(overlayConfig.values).some(
      ([scope, values]) => scope !== "global" || Object.keys(values).length > 0
    );
    if (!(hasOverlayEntries || hasPlainOverlayEntries)) {
      continue;
    }

    const overlayPath = resolveProjectEnvConfigPath({
      projectDir: opts.projectDir,
      envName: overlayName,
    });
    if (
      await writeProjectEnvConfigFile({
        projectRoot: opts.projectRoot,
        path: overlayPath,
        config: overlayConfig,
        expectedExisting: null,
      })
    ) {
      wroteFiles.push(overlayPath);
    }
  }

  if (opts.materialize) {
    await materializeProjectEnv({
      projectRoot: opts.projectRoot,
      projectDir: opts.projectDir,
      envName: undefined,
      serviceNames: opts.serviceNames,
    });
  }

  const plannedConfig = await planLegacyProjectConfigChanges({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
  });
  const secretStoreRetention = await retainLegacySecretStoreFiles({
    candidates: plannedConfig.cleanupCandidates,
    listing: secretStoreListing,
    deliveredByEnv: new Map<string | null, ReadonlyMap<string, string | null>>(
      [{ name: null, values: baseResolved.values }, ...overlaysResolved].map(
        (resolved) => [
          resolved.name,
          new Map(resolved.values.map((entry) => [entry.key, entry.value])),
        ]
      )
    ),
  });
  // A store that still exists keeps its pointer on every route; doctor drops
  // the pointer only after its cleanup removed the store.
  const keepStorePointer = await pathExists(secretStoreListing.storePath);
  const configCleanup = await migrateLegacyProjectConfig({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    keepStorePointer,
  });
  const composeEnvFileReferences = await inspectLegacyComposeEnvFileReferences({
    composeFile: resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME),
    projectDir: opts.projectDir,
  });
  const cleanupCandidates = await collectLegacyProjectEnvCleanupCandidates({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    overlayNames,
    materialize: opts.materialize,
    configCleanupCandidates: secretStoreRetention.candidates,
    deliveredValues,
    composeEnvFileReferences,
    composeInterpolatedKeys: new Map([
      [
        resolve(opts.projectDir, PROJECT_ENV_FILENAME),
        await composeInterpolatedServiceOnlyKeys({
          projectDir: opts.projectDir,
          resolvedValues: baseResolved.values,
        }),
      ],
    ]),
  });

  return {
    wroteFiles,
    migratedOverlays: overlayNames,
    movedPlainValues,
    legacyDetected: true,
    updatedProjectConfig: configCleanup.changed,
    cleanupCandidates: cleanupCandidates.allowed,
    cleanupStore: {
      path: secretStoreListing.storePath,
      keyPath: secretStoreListing.keyPath,
    },
    blockedCleanupCandidates: cleanupCandidates.blocked,
    retainedEnvFiles: [
      ...cleanupCandidates.retainedEnvFiles,
      ...secretStoreRetention.retained,
    ],
    composeEnvFileReferences,
    keptSecretStorePointer:
      keepStorePointer &&
      plannedConfig.secretStorePointer &&
      !cleanupCandidates.allowed.includes(secretStoreListing.storePath) &&
      !cleanupCandidates.blocked.includes(secretStoreListing.storePath)
        ? {
            configPath: plannedConfig.path,
            storePath: secretStoreListing.storePath,
            listed: secretStoreListing.kind === "listed",
            keys:
              secretStoreListing.kind === "listed"
                ? [...secretStoreListing.ownEntries.keys()].sort(
                    (left, right) => left.localeCompare(right)
                  )
                : [],
          }
        : null,
  };
}

/**
 * Closed, value-free refusal of a legacy project env migration, including the
 * explicit path without a contract ({@link migrateUndeclaredLegacyDotenv}). It
 * may also be raised after ignore rules or earlier layers have been written.
 * The legacy `.hack/.env*` files are kept; a retry compares their values again.
 * The message names paths, valid keys and scopes, or counts of malformed entries,
 * never values.
 */
export class LegacyDotenvMigrationRefusalError extends HackCliError {
  constructor(opts: {
    readonly code: "E_CONFIG_INVALID" | "E_PATH_CONFLICT" | "E_PERMISSION";
    readonly reason: string;
    /** Replaces the closing sentence, for a refusal that can follow a key being created. */
    readonly closing?: string;
  }) {
    super({
      code: opts.code,
      message: `Refusing to migrate the legacy env config: ${opts.reason} ${opts.closing ?? "The legacy files are kept. Earlier migration writes may remain; check the layers and ignore rules before retrying."}`,
    });
    this.name = "LegacyDotenvMigrationRefusalError";
  }
}

/** `.hack/.env.state.json` is Hack's own state file, not a dotenv overlay. */
const LEGACY_DOTENV_STATE_OVERLAY = PROJECT_ENV_STATE_FILENAME.slice(
  `${PROJECT_ENV_FILENAME}.`.length
);

/** `.hack/.env.<name>` copies that are templates or backups, not overlays. */
const LEGACY_DOTENV_NON_OVERLAY_NAMES: ReadonlySet<string> = new Set([
  "example",
  "sample",
  "template",
  "dist",
  "bak",
  "backup",
  "old",
  "orig",
]);

/** Cleanup candidates git does not track; unknown status inside a checkout is kept out. */
async function filterUntrackedLegacyCleanupCandidates(opts: {
  readonly projectRoot: string;
  readonly paths: readonly string[];
}): Promise<string[]> {
  const kept: string[] = [];
  for (const path of opts.paths) {
    if (
      !(await isGitTrackedOrUnknownProjectPath({
        projectRoot: opts.projectRoot,
        path,
      }))
    ) {
      kept.push(path);
    }
  }
  return kept;
}

/**
 * Whether git tracks `path`, failing closed: a path whose status git cannot
 * report counts as tracked when the project or the path is inside a git
 * checkout, because it may be. A path outside every checkout, such as an
 * encrypted backend file in the user's home, is not tracked.
 */
export async function isGitTrackedOrUnknownProjectPath(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<boolean> {
  const tracked = await isGitTrackedProjectEnvPath(opts);
  if (tracked !== null) {
    return tracked;
  }
  const inside = relative(opts.projectRoot, opts.path);
  const withinProject = !(
    inside === ".." ||
    inside.startsWith(`..${sep}`) ||
    isAbsolute(inside)
  );
  return await isInsideGitCheckoutMarker({
    startDir: withinProject ? opts.projectRoot : dirname(opts.path),
  });
}

/** A git-tracked file the explicit env migration may change. */
export type TrackedEnvMigrationChange = {
  readonly path: string;
  readonly change: "delete" | "edit";
};

/**
 * The git-tracked files `hack doctor --migrate-env-config` may delete or edit,
 * found before it writes anything so a run that can't ask may refuse instead.
 *
 * With a contract and no env layers, the migration offers the contract and the
 * legacy dotenv files it delivered for deletion, rewrites legacy keys in
 * `hack.config.json`, and offers an encrypted backend file it no longer uses
 * for deletion. In every case it offers to drop legacy `.hack/.env*`
 * `env_file` entries from the Compose file. The list is conservative: a file
 * the migration would keep, for example a dotenv file with an undelivered
 * value, can still be listed. Without a contract, tracked legacy dotenv files
 * are never offered for deletion, so none are listed. A state the migration
 * itself refuses (an unusable layer entry or contract) lists nothing more;
 * the migration reports it.
 *
 * Teammates share these files, so a change to one reaches them on the next
 * commit. Paths are absolute and sorted; no file content is returned.
 */
export async function planTrackedEnvMigrationChanges(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile: string;
}): Promise<readonly TrackedEnvMigrationChange[]> {
  const candidates = new Map<string, TrackedEnvMigrationChange["change"]>();
  const references = await inspectLegacyComposeEnvFileReferences({
    composeFile: opts.composeFile,
    projectDir: opts.projectDir,
  }).catch(() => []);
  if (references.length > 0) {
    candidates.set(opts.composeFile, "edit");
  }
  const contract = await readHackEnvContract({ projectDir: opts.projectDir });
  const layersExist = await projectEnvConfigExistsForMutation({
    projectDir: opts.projectDir,
  }).catch(() => true);
  if (contract.exists && contract.parseError === undefined && !layersExist) {
    candidates.set(contract.path, "delete");
    const overlayNames = await discoverLegacyOverlayNames({
      projectDir: opts.projectDir,
      includeSymlinks: false,
    }).catch(() => []);
    for (const name of [
      PROJECT_ENV_FILENAME,
      ...overlayNames.map((overlay) => `${PROJECT_ENV_FILENAME}.${overlay}`),
    ]) {
      candidates.set(resolve(opts.projectDir, name), "delete");
    }
    const config = await planLegacyProjectConfigChanges({
      projectRoot: opts.projectRoot,
      projectDir: opts.projectDir,
    });
    if (config.changed) {
      candidates.set(config.path, "edit");
    }
    for (const path of config.cleanupCandidates) {
      candidates.set(path, "delete");
    }
  }
  const changes: TrackedEnvMigrationChange[] = [];
  for (const [path, change] of candidates) {
    if (
      (await pathExists(path)) &&
      (await isGitTrackedOrUnknownProjectPath({
        projectRoot: opts.projectRoot,
        path,
      }))
    ) {
      changes.push({ path, change });
    }
  }
  return changes.sort((left, right) => left.path.localeCompare(right.path));
}

/**
 * What {@link migrateLegacyProjectConfig} would change in `hack.config.json`,
 * without writing it.
 */
async function planLegacyProjectConfigChanges(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<{
  readonly path: string;
  readonly changed: boolean;
  readonly cleanupCandidates: readonly string[];
  /** The project config names an encrypted store a migration could drop. */
  readonly secretStorePointer: boolean;
}> {
  const path = resolve(opts.projectDir, PROJECT_CONFIG_FILENAME);
  const text = await readTextFile(path).catch(() => null);
  let parsed: unknown = null;
  try {
    parsed = text === null ? null : JSON.parse(text);
  } catch {
    parsed = null;
  }
  if (!isRecord(parsed)) {
    return {
      path,
      changed: false,
      cleanupCandidates: [],
      secretStorePointer: false,
    };
  }
  // The most the migration and doctor's cleanup can change: a kept store's
  // pointer is dropped once the cleanup removes the store, so consent for that
  // edit is asked up front.
  const planned = normalizeLegacyProjectTopLevelConfig({
    parsed,
    projectRoot: opts.projectRoot,
    keepStorePointer: false,
  });
  const secretsRaw = getRecord(
    getRecord(parsed, "controlPlane") ?? {},
    "secrets"
  );
  const backend = secretsRaw ? getString(secretsRaw, "backend") : undefined;
  return {
    path,
    changed: planned.changed,
    cleanupCandidates: planned.cleanupCandidates,
    secretStorePointer:
      secretsRaw !== undefined &&
      backend !== "cloud" &&
      (isRecord(secretsRaw.encryptedFile) || backend === "encrypted_file"),
  };
}

/** Outcome of {@link finishImplicitLegacyEnvMigration}. */
export type ImplicitLegacyEnvMigrationReport = {
  /** Legacy dotenv files removed because env layers now hold every entry. */
  readonly removed: readonly string[];
  /** Value-free report lines: written layers, moved keys, kept and removed files. */
  readonly lines: readonly string[];
};

/**
 * Reports an implicit migration without removing any legacy input. Cleanup
 * is a separate, snapshot-backed action after project validation, including
 * for files Git does not track. Retention reasons remain value-free.
 *
 * The report names written paths and moved keys, never values.
 */
export function finishImplicitLegacyEnvMigration(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly migrated: LegacyProjectEnvMigration;
}): ImplicitLegacyEnvMigrationReport {
  const { migrated } = opts;
  if (!migrated.legacyDetected || migrated.wroteFiles.length === 0) {
    return { removed: [], lines: [] };
  }
  const shown = (path: string) => relative(opts.projectRoot, path);
  const lines = [
    `Migrated legacy env config to ${migrated.wroteFiles.map(shown).join(", ")}`,
    ...migrated.movedPlainValues.map(
      (moved) => `Moved ${moved.key} to ${shown(moved.path)} (values omitted).`
    ),
  ];
  const dotenvFiles = new Set([
    resolve(opts.projectDir, PROJECT_ENV_FILENAME),
    ...migrated.migratedOverlays.map((overlay) =>
      resolve(opts.projectDir, `${PROJECT_ENV_FILENAME}.${overlay}`)
    ),
  ]);
  const removed: readonly string[] = [];
  lines.push(
    "Legacy env files were kept. After validating the project, preview the separate cleanup step with hack env migrate --cleanup."
  );
  if (migrated.keptSecretStorePointer) {
    lines.push(
      describeKeptSecretStorePointer({
        shownConfigPath: shown(migrated.keptSecretStorePointer.configPath),
        shownStorePath: shown(migrated.keptSecretStorePointer.storePath),
        pointer: migrated.keptSecretStorePointer,
      })
    );
  }
  for (const retained of migrated.retainedEnvFiles) {
    lines.push(
      describeRetainedLegacyEnvFile({
        shownPath: shown(retained.path),
        retained,
      })
    );
  }
  for (const path of migrated.blockedCleanupCandidates) {
    if (dotenvFiles.has(path)) {
      lines.push(
        `Kept ${shown(path)}: Compose still names it as env_file. Run \`hack doctor --migrate-env-config\` to remove that reference.`
      );
    }
  }
  return { removed, lines };
}

/**
 * Legacy overlay names whose env layers would be the default layer or a
 * machine-local layer instead of an overlay (`.env.default`, `.env.local`,
 * `.env.<name>.local`).
 */
function isReservedLegacyOverlayName(name: string): boolean {
  return (
    name === "default" ||
    name === PROJECT_ENV_LOCAL_SEGMENT ||
    name.endsWith(`.${PROJECT_ENV_LOCAL_SEGMENT}`)
  );
}

function countLabel(opts: {
  readonly count: number;
  readonly noun: string;
}): string {
  return `${opts.count} ${opts.noun}${opts.count === 1 ? "" : "s"}`;
}

type PlannedEnvLayerWrite = {
  readonly path: string;
  readonly config: ProjectEnvConfig;
};

/**
 * Refuses a machine-local migration target that git tracks, or that sits in a
 * git checkout where git cannot say (fail closed), since migrated values
 * written there could be committed. Mirrors `hack env hydrate`.
 */
async function assertUntrackedMigrationLocalLayer(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<void> {
  const tracked = await isGitTrackedProjectEnvPath(opts);
  if (tracked === true) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `git tracks the machine-local env layer ${opts.path}, so migrated values would be committed. Untrack it with \`git rm --cached\` and retry.`,
    });
  }
  if (
    tracked === null &&
    (await isInsideGitCheckoutMarker({ startDir: opts.projectRoot }))
  ) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `this checkout is a git repository, but git could not report whether it tracks ${opts.path}, so migrated values could be committed. Make \`git status\` work in this checkout and retry.`,
    });
  }
}

/**
 * Names legacy overlay files for a refusal. File names are not values, but
 * each is JSON-quoted so a control character cannot break the one-line message.
 */
function legacyOverlayFileList(names: readonly string[]): string {
  return names
    .map((name) => JSON.stringify(`${PROJECT_ENV_FILENAME}.${name}`))
    .join(", ");
}

export function isExcludedLegacyDotenvName(name: string): boolean {
  return (
    name === LEGACY_DOTENV_STATE_OVERLAY ||
    LEGACY_DOTENV_NON_OVERLAY_NAMES.has(name)
  );
}

/**
 * Refuses when Compose uses a `.hack/.env.<name>` file the migration leaves
 * out: its values reach no layer, and the Compose repair that follows removes
 * every `.hack/.env*` reference, so the next launch would lose them.
 */
async function assertComposeUsesNoExcludedLegacyDotenv(opts: {
  readonly projectDir: string;
}): Promise<void> {
  const references = await inspectLegacyComposeEnvFileReferences({
    composeFile: resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME),
    projectDir: opts.projectDir,
  });
  const excluded = [
    ...new Set(
      references
        .map((reference) =>
          basename(reference.resolvedPath).slice(
            `${PROJECT_ENV_FILENAME}.`.length
          )
        )
        .filter(isExcludedLegacyDotenvName)
    ),
  ].sort((left, right) => left.localeCompare(right));
  if (excluded.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `Compose env_file uses ${legacyOverlayFileList(excluded)}, which the migration does not carry over, so those values would be lost. Rename the file to an overlay name or move it out of .hack, update env_file to match, then retry.`,
    });
  }
}

/**
 * Refuses when Compose uses a migrated overlay that a launch without `--env`
 * would not select. Compose loads that file unconditionally, but the migration
 * puts its values only in the overlay's layers and the Compose repair removes
 * the reference, so the service would lose them. An overlay with no entries
 * beyond the base loses nothing, because the base layer already holds them.
 */
async function assertComposeOverlaysStaySelected(opts: {
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
}): Promise<void> {
  const references = await inspectLegacyComposeEnvFileReferences({
    composeFile: resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME),
    projectDir: opts.projectDir,
  });
  const referenced = new Set(
    references.map((reference) =>
      basename(reference.resolvedPath).slice(`${PROJECT_ENV_FILENAME}.`.length)
    )
  );
  const defaultOverlay = await readProjectDefaultEnvConfig({
    projectDir: opts.projectDir,
  });
  const baseValues = opts.legacyValues.get(null) ?? {};
  const unselected = opts.overlayNames.filter(
    (name) =>
      name !== defaultOverlay &&
      referenced.has(name) &&
      Object.keys(
        legacyOverlayChangedValues({
          overlayValues: opts.legacyValues.get(name) ?? {},
          baseValues,
        })
      ).length > 0
  );
  if (unselected.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `Compose env_file uses ${legacyOverlayFileList(unselected)}, but a launch without --env would not select ${unselected.length === 1 ? "that overlay" : "those overlays"}, so the service would lose its values. Set env.defaultOverlay to the overlay every launch should use, or move its values out of the file and set them with \`hack env set --env <name> --service\` after migrating, then retry.`,
    });
  }
}

/**
 * Keys a Compose service sets in its own `environment` (map keys, or the
 * names of `KEY=value` / `KEY` list entries). Null when the entry has a shape
 * this check cannot read.
 */
export function composeServiceEnvironmentKeys(
  environment: unknown
): ReadonlySet<string> | null {
  if (environment === undefined || environment === null) {
    return new Set();
  }
  if (Array.isArray(environment)) {
    const keys = new Set<string>();
    for (const entry of environment) {
      if (typeof entry !== "string") {
        return null;
      }
      const key = entry.split("=", 1)[0]?.trim() ?? "";
      if (key.length > 0) {
        keys.add(key);
      }
    }
    return keys;
  }
  return isRecord(environment) ? new Set(Object.keys(environment)) : null;
}

/** Compose's own settings: it reads these from `.hack/.env`, so only a changed value matters. */
const COMPOSE_OWN_KEY_PATTERN = /^COMPOSE_/;

/**
 * Settings the Docker client, build tools or the process itself read from their
 * environment. Migrated values enter Compose's process environment, where before
 * they only reached Compose's project environment, so even an unchanged value
 * could select another daemon or proxy.
 */
const COMPOSE_TOOL_KEY_PATTERN =
  /^(?:DOCKER_|BUILDKIT_|BUILDX_|HTTP_PROXY$|HTTPS_PROXY$|NO_PROXY$|ALL_PROXY$|SOURCE_DATE_EPOCH$|HOME$|PATH$)/;

function assertNoComposeToolKeys(opts: {
  readonly migratedKeys: ReadonlySet<string>;
}): void {
  const toolKeys = [...opts.migratedKeys]
    .filter((key) => COMPOSE_TOOL_KEY_PATTERN.test(key))
    .map((key) => JSON.stringify(key))
    .sort();
  if (toolKeys.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `the legacy .env files set ${toolKeys.join(", ")}, which Docker, its build tools or the process read from their environment. After the migration these would reach the Docker client as well as the services. Set them for one service with \`hack env set --service --local\` after migrating, or in your shell, and remove them from the legacy file, then retry.`,
    });
  }
}

/**
 * Text of each non-legacy `env_file`, because Compose expands variables inside
 * those files too. An absent file adds nothing. An unreadable one returns null,
 * so a caller can't mistake it for a file that names nothing; the refusal path
 * already refused it in {@link composeEnvFileKeyConflicts}.
 */
async function composeOtherEnvFileText(opts: {
  readonly projectDir: string;
  readonly services: Record<string, unknown>;
}): Promise<string | null> {
  const paths = new Set(
    composeServiceEntries(opts.services).flatMap(([, rawService]) =>
      readComposeEnvFilePaths({ rawService })
        .map((configured) => resolve(opts.projectDir, configured))
        .filter(
          (candidatePath) =>
            !isLegacyProjectEnvFilePath({
              projectDir: opts.projectDir,
              candidatePath,
            })
        )
    )
  );
  const texts: string[] = [];
  for (const path of paths) {
    const read = await readOptionalTextFile(path);
    if (read.kind === "unreadable") {
      return null;
    }
    if (read.kind === "text") {
      texts.push(read.text);
    }
  }
  return texts.join("\n");
}

/**
 * Keys the default overlay changes that Compose reads from its own environment:
 * any whose name appears in `searchText` (the Compose file and other `env_file`
 * text), however it is used (`${KEY}`, a bare `build.args` entry, a secret's
 * `environment:`), and Compose's own settings. Compose reads these from `.hack/.env` alone before the migration,
 * and from the selected layers after it. Matching the name anywhere can refuse
 * more than it must, which is the safe direction. Key names only, JSON-quoted.
 */
function composeReferencedOverlayKeys(opts: {
  readonly searchText: string;
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
  readonly defaultOverlay: string | null;
}): readonly string[] {
  if (opts.defaultOverlay === null) {
    return [];
  }
  const changed = legacyOverlayChangedValues({
    overlayValues: opts.legacyValues.get(opts.defaultOverlay) ?? {},
    baseValues: opts.legacyValues.get(null) ?? {},
  });
  return Object.keys(changed)
    .filter(
      // Keys match PROJECT_ENV_KEY_PATTERN, so they are safe in a pattern.
      (key) =>
        COMPOSE_OWN_KEY_PATTERN.test(key) ||
        new RegExp(`(?<![A-Za-z0-9_])${key}(?![A-Za-z0-9_])`).test(
          opts.searchText
        )
    )
    .map((key) => JSON.stringify(key))
    .sort();
}

const COMPOSE_MERGE_TAG_PATTERN = /!(?:reset|override)\b/;

/** Whether a map-form `env_file` entry sets a `format`, which changes how Compose reads the file. */
function composeEnvFileHasFormat(rawEnvFile: unknown): boolean {
  return (
    Array.isArray(rawEnvFile) &&
    rawEnvFile.some((entry) => isRecord(entry) && "format" in entry)
  );
}

/**
 * Compose inputs that can add, hide or reinterpret an `env_file` this check
 * cannot read: a top-level `include`, a service `extends`, an `env_file` path
 * with a variable or a `~`, a `!reset` or `!override` tag, a repeated entry (Compose versions may drop a repeat, which
 * changes the order), or a `format`. Returned as refusal labels naming the
 * service or field only.
 */
function uncheckableComposeEnvInputs(opts: {
  readonly projectDir: string;
  readonly composeText: string;
  readonly parsed: Record<string, unknown>;
  readonly services: Record<string, unknown>;
}): readonly string[] {
  const labels: string[] =
    "include" in opts.parsed ? ["top-level include"] : [];
  if (COMPOSE_MERGE_TAG_PATTERN.test(opts.composeText)) {
    labels.push("a !reset or !override tag");
  }
  for (const [service, rawService] of composeServiceEntries(opts.services)) {
    if ("extends" in rawService) {
      labels.push(`extends in ${JSON.stringify(service)}`);
    }
    const paths = readComposeEnvFilePaths({ rawService });
    if (paths.some((path) => path.includes("$"))) {
      labels.push(`a variable env_file path in ${JSON.stringify(service)}`);
    }
    if (paths.some((path) => path.startsWith("~"))) {
      labels.push(
        `a home-relative env_file path in ${JSON.stringify(service)}`
      );
    }
    const resolved = paths.map((path) => resolve(opts.projectDir, path));
    if (new Set(resolved).size < resolved.length) {
      labels.push(`a repeated env_file entry in ${JSON.stringify(service)}`);
    }
    if (composeEnvFileHasFormat(rawService.env_file)) {
      labels.push(`an env_file format in ${JSON.stringify(service)}`);
    }
  }
  return labels;
}

/**
 * Migrated keys a service's other `env_file` entries set, as refusal labels.
 * Those files stay in Compose, but Hack's generated override applies migrated
 * values after them. An absent file sets nothing; an unreadable one refuses.
 */
async function composeEnvFileKeyConflicts(opts: {
  readonly projectDir: string;
  readonly service: string;
  readonly rawService: Record<string, unknown>;
  readonly migratedKeys: ReadonlySet<string>;
}): Promise<readonly string[]> {
  const conflicts: string[] = [];
  for (const configuredPath of readComposeEnvFilePaths({
    rawService: opts.rawService,
  })) {
    const path = resolve(opts.projectDir, configuredPath);
    if (
      isLegacyProjectEnvFilePath({
        projectDir: opts.projectDir,
        candidatePath: path,
      })
    ) {
      continue;
    }
    const text = await readLegacyDotenvText({ path });
    for (const key of composeEnvFileEntryNames(text ?? "")) {
      if (opts.migratedKeys.has(key)) {
        conflicts.push(
          `${JSON.stringify(key)} (${JSON.stringify(configuredPath)} in ${JSON.stringify(opts.service)})`
        );
      }
    }
  }
  return conflicts;
}

// `\s` includes a BOM. The quotes are there for text after a closing quote, and the
// space is what finds the key in `export KEY=value`.
const COMPOSE_ENV_FILE_ENTRY_NAME =
  /(?:^|[\s'"])([^\s=:#'"]+)[ \t]*(?:[=:#]|$)/g;
const ENV_FILE_LINE_BREAK = /\r?\n/;
const ENV_FILE_QUOTE = /['"]/;
const ENV_FILE_TRAILING_COMMENT = /\s#.*$/;

/**
 * Key names a Compose `env_file` can set, read line by line instead of with
 * `parseDotEnv`, which doesn't see `export KEY=value`, `KEY: value`, a bare `KEY`, or
 * `A='x' KEY=value`, where Compose reads the text after the closing quote as another
 * entry. A value that holds such text, a comment after a quoted value, or a line inside
 * a multi-line value can match too, which refuses more than it must. A trailing comment
 * is dropped only from a line without quotes, because `A='x # y' KEY=value` sets KEY, so
 * an apostrophe in a comment keeps that comment.
 */
function composeEnvFileEntryNames(text: string): ReadonlySet<string> {
  const names = new Set(Object.keys(parseDotEnv(text)));
  for (const line of text.split(ENV_FILE_LINE_BREAK)) {
    if (line.trimStart().startsWith("#")) {
      continue;
    }
    const entries = ENV_FILE_QUOTE.test(line)
      ? line
      : line.replace(ENV_FILE_TRAILING_COMMENT, "");
    for (const match of entries.matchAll(COMPOSE_ENV_FILE_ENTRY_NAME)) {
      if (match[1] !== undefined) {
        names.add(match[1]);
      }
    }
  }
  return names;
}

/** Per-service `environment` and other `env_file` entries that set a migrated key. */
async function collectComposeServiceConflicts(opts: {
  readonly projectDir: string;
  readonly services: Record<string, unknown>;
  readonly migratedKeys: ReadonlySet<string>;
}): Promise<{
  readonly conflicts: string[];
  readonly unreadable: string[];
  readonly envFileConflicts: string[];
}> {
  const conflicts: string[] = [];
  const unreadable: string[] = [];
  const envFileConflicts: string[] = [];
  for (const [service, rawService] of Object.entries(opts.services)) {
    if (!isRecord(rawService)) {
      continue;
    }
    envFileConflicts.push(
      ...(await composeEnvFileKeyConflicts({
        projectDir: opts.projectDir,
        service,
        rawService,
        migratedKeys: opts.migratedKeys,
      }))
    );
    const keys = composeServiceEnvironmentKeys(rawService.environment);
    if (keys === null) {
      unreadable.push(JSON.stringify(service));
      continue;
    }
    for (const key of [...keys].filter((name) => opts.migratedKeys.has(name))) {
      conflicts.push(`${JSON.stringify(key)} in ${JSON.stringify(service)}`);
    }
  }
  return { conflicts, unreadable, envFileConflicts };
}

/**
 * Refuses when a migrated key is also set in a Compose service's own
 * `environment` or another of its `env_file` entries. Legacy `env_file` values rank below `environment`, but the
 * migrated values become global layer values, which Hack's generated Compose
 * override applies to every service after `environment`; the service would
 * silently switch to the dotenv value. The refusal names services and keys,
 * JSON-quoted, never values.
 */
async function assertComposeEnvironmentKeepsPrecedence(opts: {
  readonly projectDir: string;
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
}): Promise<void> {
  const migratedKeys = new Set<string>();
  for (const values of opts.legacyValues.values()) {
    for (const key of Object.keys(values)) {
      migratedKeys.add(key);
    }
  }
  const composeFile = resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME);
  const composeRead = await readOptionalTextFile(composeFile);
  if (composeRead.kind === "unreadable") {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PERMISSION",
      reason: `${PROJECT_COMPOSE_FILENAME} exists but cannot be read, so the migration cannot tell which values services receive. Make it a readable regular file, then retry.`,
    });
  }
  if (migratedKeys.size === 0) {
    return;
  }
  assertNoComposeToolKeys({ migratedKeys });
  const composeText = composeRead.kind === "text" ? composeRead.text : "";
  const parsed = await readComposeFile({ composeFile });
  if (parsed === null && composeText.trim().length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `${PROJECT_COMPOSE_FILENAME} is not a single YAML document this check can read, such as a file with several "---" documents, so the migration cannot tell which values services receive. Merge it into one document, then retry.`,
    });
  }
  if (!parsed) {
    return;
  }
  // No `services` still runs the checks: `include` can supply every service.
  const services = getRecord(parsed, "services") ?? {};
  const uncheckable = uncheckableComposeEnvInputs({
    projectDir: opts.projectDir,
    composeText,
    parsed,
    services,
  });
  if (uncheckable.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `Compose uses ${uncheckable.join(", ")}, so the migration cannot tell which values services receive from the legacy .env files. Write those services' env_file entries directly in ${PROJECT_COMPOSE_FILENAME}, each file once, with a plain path and no format, and remove any !reset or !override text (a comment or value containing it also matches), then retry.`,
    });
  }
  const { conflicts, unreadable, envFileConflicts } =
    await collectComposeServiceConflicts({
      projectDir: opts.projectDir,
      services,
      migratedKeys,
    });
  if (unreadable.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `the Compose environment of ${unreadable.sort().join(", ")} cannot be read, so the migration cannot check that it keeps precedence over the migrated values. Use a map or a list of KEY=value entries, then retry.`,
    });
  }
  if (conflicts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `Compose environment sets ${conflicts.sort().join(", ")}, which the legacy .env files also set; after the migration the .env value would override the Compose value. Remove the key from the legacy .env file or overlay that sets it, or from that service's environment, then retry.`,
    });
  }
  if (envFileConflicts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `Compose env_file sets ${envFileConflicts.sort().join(", ")}, which the legacy .env files also set; after the migration the .env value would override that file's value. Remove the key from the legacy .env file or overlay that sets it, or from that env_file, then retry.`,
    });
  }
  const defaultOverlay = await readProjectDefaultEnvConfig({
    projectDir: opts.projectDir,
  });
  const referenced = composeReferencedOverlayKeys({
    searchText: `${JSON.stringify(parsed)}\n${
      (await composeOtherEnvFileText({
        projectDir: opts.projectDir,
        services,
      })) ?? ""
    }`,
    legacyValues: opts.legacyValues,
    defaultOverlay,
  });
  if (referenced.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `Compose reads ${referenced.join(", ")}, which the default overlay sets differently from .hack/.env. Compose takes these from .hack/.env today, but after the migration the overlay value would apply. Make the two files agree or stop using the key in Compose, then retry.`,
    });
  }
  assertComposeServicesKeepLegacyValues({
    projectDir: opts.projectDir,
    services,
    legacyValues: opts.legacyValues,
    defaultOverlay,
  });
}

/** Compose services as records, skipping entries that are not service maps. */
function composeServiceEntries(
  services: Record<string, unknown>
): readonly (readonly [string, Record<string, unknown>])[] {
  return Object.entries(services).filter(
    (entry): entry is [string, Record<string, unknown>] => isRecord(entry[1])
  );
}

/** Legacy files a service lists in `env_file`, as `legacyValues` keys. */
function composeServiceLegacyEnvNames(opts: {
  readonly projectDir: string;
  readonly rawService: Record<string, unknown>;
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
}): readonly (string | null)[] {
  const listed = readComposeEnvFilePaths({ rawService: opts.rawService }).map(
    (configured) => resolve(opts.projectDir, configured)
  );
  return [...opts.legacyValues.keys()].filter((envName) =>
    listed.includes(
      resolveEnvFilePath({ projectDir: opts.projectDir, envName })
    )
  );
}

/**
 * Before the migration a legacy dotenv file listed in `env_file` reached only
 * the services that list it; after it, its values are global layer values that
 * Hack applies to every service, including third-party images. So each service
 * must list each file with values to migrate, which is also how a developer
 * consents to that exposure. Returns refusal labels (file, service and key names
 * only) for the services that don't.
 *
 * This includes a file no service lists, whose values today reach only Compose
 * interpolation: migrating it would put credentials in containers that never had
 * them, and a warning afterwards wouldn't prevent that.
 */
function composeServicesMissingLegacyDotenv(opts: {
  readonly projectDir: string;
  readonly services: Record<string, unknown>;
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
}): string[] {
  const baseValues = opts.legacyValues.get(null) ?? {};
  const services = composeServiceEntries(opts.services).map(
    ([service, rawService]) => ({
      label: JSON.stringify(service),
      listed: composeServiceLegacyEnvNames({
        projectDir: opts.projectDir,
        rawService,
        legacyValues: opts.legacyValues,
      }),
    })
  );
  const labels: string[] = [];
  for (const [envName, values] of opts.legacyValues) {
    const migrated =
      envName === null
        ? values
        : legacyOverlayChangedValues({ overlayValues: values, baseValues });
    if (Object.keys(migrated).length === 0) {
      continue;
    }
    const missing = services
      .filter((service) => !service.listed.includes(envName))
      .map((service) => service.label)
      .sort();
    if (missing.length > 0) {
      labels.push(
        `${missing.join(", ")} ${missing.length === 1 ? "does" : "do"} not list ${JSON.stringify(basename(resolveEnvFilePath({ projectDir: opts.projectDir, envName })))} in env_file`
      );
    }
  }
  for (const service of services) {
    const had = new Set(
      service.listed.flatMap((envName) =>
        Object.keys(opts.legacyValues.get(envName) ?? {})
      )
    );
    const gained = Object.keys(baseValues)
      .filter((key) => !had.has(key))
      .map((key) => JSON.stringify(key))
      .sort();
    if (gained.length > 0 && !service.listed.includes(null)) {
      labels.push(
        `${service.label} lists no legacy file that sets ${gained.join(", ")}`
      );
    }
  }
  return labels.sort();
}

/**
 * Refuses when a service would gain a value it never had, or a listed key
 * would change because the migration ignores `env_file` order.
 */
function assertComposeServicesKeepLegacyValues(opts: {
  readonly projectDir: string;
  readonly services: Record<string, unknown>;
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
  readonly defaultOverlay: string | null;
}): void {
  const unlisted = composeServicesMissingLegacyDotenv(opts);
  if (unlisted.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `${unlisted.join("; ")}. Migrated values are global and reach every service, so those services would receive values they never had, including a value that today only feeds Compose interpolation. List the file in env_file for each service that may have its values (an overlay must also be env.defaultOverlay), or move the values out of it and set them with \`hack env set --service\` after migrating, adding \`--env <name>\` for an overlay. A value Compose interpolates can't be set per service, because service values don't reach interpolation: keep it in your shell, or list the file. Then retry.`,
    });
  }
  const orderConflicts = composeLegacyEnvFileOrderConflicts(opts);
  if (orderConflicts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `the order of Compose env_file gives ${orderConflicts.join(", ")} a different value from the migrated layers, where the default overlay wins over .hack/.env. List .env before the overlay, or make the files agree, then retry.`,
    });
  }
}

/**
 * Keys whose value a service would change because the migration ignores
 * `env_file` order. Compose lets the last listed file win; the selected layers
 * always let the default overlay win over the base. Refusal labels naming keys
 * and services, never values.
 */
function composeLegacyEnvFileOrderConflicts(opts: {
  readonly projectDir: string;
  readonly services: Record<string, unknown>;
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
  readonly defaultOverlay: string | null;
}): readonly string[] {
  const selected = {
    ...(opts.legacyValues.get(null) ?? {}),
    ...(opts.defaultOverlay === null
      ? {}
      : (opts.legacyValues.get(opts.defaultOverlay) ?? {})),
  };
  const envNameByPath = new Map(
    [...opts.legacyValues.keys()].map((envName) => [
      resolveEnvFilePath({ projectDir: opts.projectDir, envName }),
      envName,
    ])
  );
  const conflicts: string[] = [];
  for (const [service, rawService] of composeServiceEntries(opts.services)) {
    const effective: Record<string, string> = {};
    for (const configured of readComposeEnvFilePaths({ rawService })) {
      const envName = envNameByPath.get(resolve(opts.projectDir, configured));
      if (envName !== undefined) {
        Object.assign(effective, opts.legacyValues.get(envName) ?? {});
      }
    }
    for (const [key, value] of Object.entries(effective)) {
      if (key in selected && selected[key] !== value) {
        conflicts.push(`${JSON.stringify(key)} in ${JSON.stringify(service)}`);
      }
    }
  }
  return conflicts.sort();
}

/**
 * Entries the current layers don't deliver with the same value. With no layers
 * that is all of them. Skipping the rest keeps a teammate from pinning a team
 * value in their local layer, where a later team change wouldn't reach them.
 */
function legacyValuesNotDelivered(opts: {
  readonly values: Record<string, string>;
  readonly delivered: Readonly<Record<string, string>>;
}): Record<string, string> {
  return Object.fromEntries(
    Object.entries(opts.values).filter(
      ([key, value]) => opts.delivered[key] !== value
    )
  );
}

/** Overlay entries a migrated overlay layer must hold: those that differ from the base. */
function legacyOverlayChangedValues(opts: {
  readonly overlayValues: Record<string, string>;
  readonly baseValues: Record<string, string>;
}): Record<string, string> {
  return Object.fromEntries(
    Object.entries(opts.overlayValues).filter(
      ([key, value]) => opts.baseValues[key] !== value
    )
  );
}

/**
 * Legacy `.hack/.env.<name>` overlays the `.env`-only migration converts.
 * Refuses names that are not overlay names or would land on a default or local layer.
 */
async function selectLegacyDotenvOverlays(opts: {
  readonly projectDir: string;
}): Promise<readonly string[]> {
  // Template and backup copies (`.env.example`, `.env.bak`, ...) are not
  // overlays: they are neither migrated nor offered for cleanup.
  const overlayNames =
    // A symlinked overlay is an overlay too: skipping it would switch formats
    // without its values. Its target is checked by the migration before reading.
    (
      await discoverLegacyOverlayNames({
        projectDir: opts.projectDir,
        includeSymlinks: true,
      })
    ).filter((name) => !isExcludedLegacyDotenvName(name));
  const invalidOverlays = overlayNames.filter(
    (name) =>
      !(
        isReservedLegacyOverlayName(name) ||
        NATIVE_ENV_OVERLAY_PATTERN.test(name)
      )
  );
  if (invalidOverlays.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `${legacyOverlayFileList(invalidOverlays)} in ${opts.projectDir} ${invalidOverlays.length === 1 ? "is not named" : "are not named"} like an overlay (lowercase letters, digits and single dashes). Rename ${invalidOverlays.length === 1 ? "it" : "them"} (and select the overlay by its new name with --env) or remove ${invalidOverlays.length === 1 ? "it" : "them"}, then retry.`,
    });
  }
  const reservedOverlays = overlayNames.filter(isReservedLegacyOverlayName);
  if (reservedOverlays.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `${legacyOverlayFileList(reservedOverlays)} would become the default or a machine-local env layer rather than an overlay. Rename it to another overlay name or remove it, then retry.`,
    });
  }
  return overlayNames;
}

export type UnmigratedLegacyDotenv = {
  /** Valid key names the layers don't deliver with the same value. */
  readonly keys: readonly string[];
  /** Entries whose name isn't a valid key; a name could hold a value, so never shown. */
  readonly malformedCount: number;
  /** Legacy file names that exist but can't be read. */
  readonly unreadableFiles: readonly string[];
};

/** The value each key has from the layers selected for `envName`. Empty when none can be read. */
async function deliveredLayerValues(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly envName: string | null;
}): Promise<Readonly<Record<string, string>>> {
  try {
    return (await resolveProjectEnvConfig(opts))?.globalEnv ?? {};
  } catch {
    // An unusable layer delivers nothing, and its own commands report it.
    return {};
  }
}

/**
 * How to see a layer's error. A file name comes from the repository and this text
 * gets pasted, so only a name `--env` accepts unchanged goes into a command; `base`,
 * `default` and `none` select no overlay, so they get the file name too.
 */
function unusableLayerRemedy(envName: string | null): string {
  if (envName === null) {
    return "Run `hack env list` to see the error, fix it, then retry.";
  }
  if (parseEnvConfigSelection(envName) === envName) {
    return `Run \`hack env list --env ${envName}\` to see the error, fix it, then retry.`;
  }
  return `Check ${JSON.stringify(`hack.env.${envName}.yaml`)} and its local layer, fix the problem, then retry.`;
}

/**
 * {@link deliveredLayerValues} for a caller that plans writes from the answer. A
 * layer it can't read might set any key, so it refuses instead of reporting nothing
 * delivered, which would pin legacy values over that layer once it's readable again.
 * The caught message isn't repeated, because a parser's message might quote the file.
 */
async function deliveredLayerValuesForMigration(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly envName: string | null;
}): Promise<Readonly<Record<string, string>>> {
  try {
    return (await resolveProjectEnvConfig(opts))?.globalEnv ?? {};
  } catch {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `an env layer can't be read or resolved, for example it doesn't parse, its project env key is missing or its path leaves the project, so the migration can't tell which values the layers already deliver. ${unusableLayerRemedy(opts.envName)}`,
    });
  }
}

/**
 * What this checkout's legacy `.hack/.env*` files hold that its env layers don't
 * deliver, in a project that already has layers, for example after a teammate's
 * migration was committed. The answer comes from comparing values, not from which
 * files exist: an unrelated local layer doesn't make a value safe to overwrite.
 *
 * A contract project is out of scope, because its own migration owns those files.
 * `.hack/.env` with a valid state file is treated as generated output, so it is
 * skipped. A migration that runs for another reason checks its text
 * ({@link legacyBaseDotenvIsGenerated}); with nothing else to migrate, nothing does.
 * Overlays are not generated by materialize. Only valid, non-reserved overlay
 * names are compared; state files, templates and backups are excluded too.
 */
export async function findUnmigratedLegacyDotenv(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  /** Only `.hack/.env`, for a caller that replaces that file and leaves overlays alone. */
  readonly baseOnly?: boolean;
}): Promise<UnmigratedLegacyDotenv> {
  const none = { keys: [], malformedCount: 0, unreadableFiles: [] };
  const entries = await readdir(opts.projectDir, { withFileTypes: true });
  const hasLayers = entries.some(
    (entry) =>
      entry.name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
      entry.name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
  );
  if (
    !hasLayers ||
    (await pathExists(resolve(opts.projectDir, PROJECT_ENV_CONTRACT_FILENAME)))
  ) {
    return none;
  }
  const state = await readProjectEnvStateFile({
    statePath: resolveProjectEnvStatePath({ projectDir: opts.projectDir }),
  });
  const overlayNames = opts.baseOnly
    ? []
    : (
        await discoverLegacyOverlayNames({
          projectDir: opts.projectDir,
          includeSymlinks: true,
        })
      ).filter(
        (name) =>
          !(
            isExcludedLegacyDotenvName(name) ||
            isReservedLegacyOverlayName(name)
          ) && NATIVE_ENV_OVERLAY_PATTERN.test(name)
      );
  const keys = new Set<string>();
  const unreadableFiles: string[] = [];
  let malformedCount = 0;
  for (const envName of [...(state.ok ? [] : [null]), ...overlayNames]) {
    const path = resolveEnvFilePath({ projectDir: opts.projectDir, envName });
    // No-follow (HACK-2165): a linked or non-regular file is reported as
    // unreadable and never read, so a link out of the project names no keys.
    let text: string | null;
    try {
      text = await readPrivateEnvFile({ envFile: path });
    } catch {
      unreadableFiles.push(basename(path));
      continue;
    }
    if (text === null) {
      continue;
    }
    const delivered = await deliveredLayerValues({ ...opts, envName });
    for (const [key, value] of Object.entries(parseDotEnv(text))) {
      if (!PROJECT_ENV_KEY_PATTERN.test(key)) {
        malformedCount += 1;
      } else if (delivered[key] !== value) {
        keys.add(key);
      }
    }
  }
  return {
    keys: [...keys].sort((left, right) => left.localeCompare(right)),
    malformedCount,
    unreadableFiles,
  };
}

export function hasUnmigratedLegacyDotenv(
  unmigrated: UnmigratedLegacyDotenv
): boolean {
  return (
    unmigrated.keys.length > 0 ||
    unmigrated.malformedCount > 0 ||
    unmigrated.unreadableFiles.length > 0
  );
}

/** Value-free description: valid key names, a count of malformed names, and file names. */
export function describeUnmigratedLegacyDotenv(
  unmigrated: UnmigratedLegacyDotenv
): string {
  const parts: string[] = [];
  if (unmigrated.keys.length > 0) {
    parts.push(`sets ${unmigrated.keys.join(", ")}`);
  }
  if (unmigrated.malformedCount > 0) {
    parts.push(
      `has ${countLabel({ count: unmigrated.malformedCount, noun: "malformed entry" })} (not shown, because a malformed line may contain a value)`
    );
  }
  if (unmigrated.unreadableFiles.length > 0) {
    parts.push(`can't read ${unmigrated.unreadableFiles.join(", ")}`);
  }
  return parts.join("; ");
}

/** Whether legacy values remain to migrate; refuses non-regular layers with a repair. */
export async function canMigrateCheckoutLegacyDotenv(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
}): Promise<boolean> {
  if (!hasUnmigratedLegacyDotenv(await findUnmigratedLegacyDotenv(opts))) {
    return false;
  }
  const entries = await readdir(opts.projectDir, { withFileTypes: true });
  const allRegular = entries
    .filter(
      (entry) =>
        entry.name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        entry.name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
    )
    .every((entry) => entry.isFile());
  if (!allRegular) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason:
        "env layers include a symlink or non-regular entry, and legacy values remain undelivered. Replace symlinked env layers with regular files containing the intended layer content, repair any other non-regular entries, then retry `hack doctor --migrate-env-config`.",
    });
  }
  return true;
}

/**
 * Refuses when a contract value comes only from this process's environment. A
 * repository's contract can name any variable, and this migration saves plain
 * values to disk, so a shell credential would land in a plaintext file nobody asked
 * for. Skipping it isn't enough: env layers don't read the contract, so a service that received it
 * would silently stop.
 *
 * Checking the base covers every overlay. An overlay falls back to the process only
 * when its own sources and the base's lack the key, and then the base does too.
 *
 * The recovery keeps each key's declared scope, because `--local` alone would
 * deliver it to every service. An overlay file's own value moves to that overlay's
 * machine-local layer, which outranks the local base, so the overlay command only
 * changes it later. Names from the repository are quoted, because these commands get
 * pasted. Only a name the CLI accepts unchanged gets a command: `--env base`, for
 * example, selects no overlay, so following it would replace the base value. Any other
 * name is reported.
 *
 * It also refuses when a mirrored backend's key isn't available, because the shell
 * value might be the only one.
 */
function assertNoShellValuesInContractMigration(opts: {
  readonly values: readonly ProcessOnlyContractValue[];
}): void {
  if (opts.values.length === 0) {
    return;
  }
  const named = opts.values.filter((value) =>
    PROJECT_ENV_KEY_PATTERN.test(value.key)
  );
  const malformed = opts.values.length - named.length;
  const parts = [
    ...named.map((value) => JSON.stringify(value.key)).sort(),
    ...(malformed > 0
      ? [countLabel({ count: malformed, noun: "malformed key" })]
      : []),
  ];
  const undetermined = opts.values.some((value) => value.undetermined);
  const sentences = [
    undetermined
      ? `the contract declares ${parts.join(", ")} as plain_env, your shell sets it, and the secret backend's key isn't available, so the value may come only from your shell, and migrating could save it to a plaintext file on this machine without you asking. No key was created. Make the backend's key available and retry. If the backend has nothing stored yet and HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK isn't set, the steps below also work, and the migration then creates its key.`
      : `the contract declares ${parts.join(", ")} as plain_env, and the value comes only from your shell, so migrating would save it to a plaintext file on this machine without you asking.`,
  ];
  if (malformed > 0) {
    sentences.push(
      "Correct or remove a malformed key in hack.env.json, and unset it in your shell."
    );
  }
  if (named.length > 0) {
    const unset = named
      .map((value) => `-u ${value.key}`)
      .sort()
      .join(" ");
    const setCommand = (input: {
      readonly key: string;
      readonly envName?: string;
      readonly service?: string;
    }) =>
      [
        `hack env set ${input.key}`,
        ...(input.envName ? [`--env ${quoteShellWord(input.envName)}`] : []),
        ...(input.service
          ? [`--service ${quoteShellWord(input.service)}`]
          : []),
        "--local --value-stdin",
      ].join(" ");
    const isUsableOverlay = (name: string) =>
      parseEnvConfigSelection(name) === name &&
      !isReservedLegacyOverlayName(name.toLowerCase());
    const isUsableService = (service: string) =>
      isValidProjectEnvScopeName({ scopeName: service });
    const scopesOf = (value: ProcessOnlyContractValue) =>
      value.services && value.services.length > 0
        ? value.services.filter(isUsableService).map((service) => ({ service }))
        : [{}];
    const baseCommands = named
      .flatMap((value) =>
        scopesOf(value).map((scope) => setCommand({ key: value.key, ...scope }))
      )
      .sort();
    const overlayCommands = named
      .flatMap((value) =>
        value.overlaysWithOwnValue
          .filter(isUsableOverlay)
          .flatMap((envName) =>
            scopesOf(value).map((scope) =>
              setCommand({ key: value.key, envName, ...scope })
            )
          )
      )
      .sort();
    const unusableOverlays = named
      .flatMap((value) => value.overlaysWithOwnValue)
      .filter((name) => !isUsableOverlay(name))
      .map((name) => JSON.stringify(`.env.${name}`));
    const unusableServices = named
      .flatMap((value) => value.services ?? [])
      .filter((service) => !isUsableService(service))
      .map((service) => JSON.stringify(service));
    // First, because the layers don't read the contract or these files once it migrates.
    if (unusableOverlays.length > 0) {
      sentences.push(
        `First, \`--env\` can't select the overlay file ${[...new Set(unusableOverlays)].sort().join(", ")}, so no command is given for it. Rename it to a lowercase name such as .env.staging and update any env_file or env.defaultOverlay that names it, or remove it.`
      );
    }
    if (unusableServices.length > 0) {
      sentences.push(
        `First, \`--service\` can't select the service ${[...new Set(unusableServices)].sort().join(", ")} in hack.env.json, so no command is given for it. Correct the name there, renaming the Compose service if it must match.`
      );
    }
    sentences.push(
      `Unset it for one command so the migration runs (\`env ${unset} hack env exec -- true\`). Services then stop receiving it from the shell${
        baseCommands.length > 0
          ? `, so set it again with the scope the contract declares${undetermined ? ", if the backend doesn't hold it" : ""}: ${baseCommands.join("; ")}`
          : ""
      }.`
    );
    if (overlayCommands.length > 0) {
      sentences.push(
        `The migration moves each overlay file's own value to that overlay's machine-local layer, so it keeps it. To change it later: ${overlayCommands.join("; ")}.`
      );
    }
    sentences.push(
      "A value set with --service doesn't reach Compose interpolation or a host command run without that service's scope, so keep it exported if they read it. A value set without --service reaches them and overrides your shell."
    );
  }
  throw new LegacyDotenvMigrationRefusalError({
    code: "E_CONFIG_INVALID",
    reason: sentences.join(" "),
  });
}

type ResolvedContractMigrationValue = {
  readonly key: string;
  readonly value: string | null;
  readonly services: readonly string[] | null;
};

/**
 * Resolving values can create a mirrored backend's key before these refusals, so they
 * don't claim nothing at all was written.
 */
const CONTRACT_LAYER_REFUSAL_CLOSING =
  "No env layer was written, and the legacy files are kept. A secret backend's key may have been created.";

/**
 * Refuses what this migration can't write as a working layer, before it writes
 * anything, because it has no rollback and a retry finds layers and does nothing.
 * An overlay named `default` would land on the base layer, and `local` on the
 * machine-local one. A scope a layer can't hold would leave a layer no read can parse.
 * Only an entry that would be written counts, so a `<name>.local` overlay that adds
 * nothing to the base, or a scope with no value, still migrates. `.env.default` and
 * `.env.local` are refused separately, whatever they hold, and a case variant of
 * either by the destination preflight. Names only, JSON-quoted.
 */
function assertContractMigrationLayersAreWritable(opts: {
  readonly baseValues: readonly ResolvedContractMigrationValue[];
  readonly overlays: readonly {
    readonly name: string;
    readonly values: readonly ResolvedContractMigrationValue[];
  }[];
}): void {
  const base = new Map(
    opts.baseValues.map((value) => [value.key, value.value])
  );
  const addedBy = (values: readonly ResolvedContractMigrationValue[]) =>
    values.filter(
      (value) => value.value !== null && base.get(value.key) !== value.value
    );
  const reserved = opts.overlays
    .filter(
      (overlay) =>
        // Lowercased: on a case-insensitive filesystem .env.Default lands on the same layer.
        isReservedLegacyOverlayName(overlay.name.toLowerCase()) &&
        addedBy(overlay.values).length > 0
    )
    .map((overlay) => JSON.stringify(`.env.${overlay.name}`))
    .sort();
  if (reserved.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `the overlay file ${reserved.join(", ")} uses a name reserved for Hack's own layers, so migrating it would replace the base layer or write a machine-local file. Rename it to a lowercase name such as .env.staging and update any env_file or env.defaultOverlay that names it, or remove it, then retry.`,
      closing: CONTRACT_LAYER_REFUSAL_CLOSING,
    });
  }
  const written = [
    ...opts.baseValues.filter((value) => value.value !== null),
    ...opts.overlays.flatMap((overlay) => addedBy(overlay.values)),
  ];
  const invalidScopes = [
    ...new Set(
      written
        .flatMap((value) => value.services ?? [])
        .filter(
          (service) =>
            service.trim().length > 0 &&
            !isValidProjectEnvScopeName({ scopeName: service })
        )
    ),
  ]
    .map((service) => JSON.stringify(service))
    .sort();
  if (invalidScopes.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `hack.env.json declares the service ${invalidScopes.join(", ")}, which isn't a valid env scope, so no read could parse the layer the migration would write. Use lowercase letters, numbers, dots, dashes or underscores, renaming the Compose service if it must match, then retry.`,
      closing: CONTRACT_LAYER_REFUSAL_CLOSING,
    });
  }
}

/**
 * Refuses a legacy `.hack/.env` or overlay that is a symlink at all, dangling or
 * not, for a migration that publishes values to tracked layers.
 */
async function assertNoLegacyDotenvLinks(opts: {
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
}): Promise<void> {
  const linked: string[] = [];
  for (const envName of [null, ...opts.overlayNames]) {
    const path = resolveEnvFilePath({ projectDir: opts.projectDir, envName });
    const entry = await lstat(path).catch(() => null);
    if (entry?.isSymbolicLink()) {
      linked.push(JSON.stringify(basename(path)));
    }
  }
  if (linked.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `${linked.join(", ")} ${linked.length === 1 ? "is a symlink" : "are symlinks"}, and this migration must not pull another file's values into this project's env layers. Replace the link with a regular file, or remove it, then retry.`,
    });
  }
}

/**
 * Refuses a legacy `.hack/.env` or overlay that is a symlink resolving outside
 * `.hack`, so a repository cannot pull an outside file, such as a root `.env`,
 * into its env layers. A dangling link stays for the read to refuse.
 */
async function assertLegacyDotenvLinksStayInProject(opts: {
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
}): Promise<void> {
  const projectDir = await realpath(opts.projectDir);
  const escaping: string[] = [];
  for (const envName of [null, ...opts.overlayNames]) {
    const path = resolveEnvFilePath({ projectDir: opts.projectDir, envName });
    const entry = await lstat(path).catch(() => null);
    if (!entry?.isSymbolicLink()) {
      continue;
    }
    const target = await realpath(path).catch(() => null);
    if (target === null) {
      continue;
    }
    const inside = relative(projectDir, target);
    if (inside.startsWith("..") || isAbsolute(inside)) {
      escaping.push(JSON.stringify(basename(path)));
    }
  }
  if (escaping.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `${escaping.join(", ")} ${escaping.length === 1 ? "is a symlink" : "are symlinks"} to a file outside .hack, so migrating would copy that file's values into this project's env layers. Replace the link with a regular file in .hack, or remove it, then retry.`,
    });
  }
}

/**
 * In a git checkout, a machine-local layer the migration writes must be
 * ignored by git, or its plaintext values could be committed. Unknown status
 * inside a checkout refuses too. Outside a checkout nothing can be committed.
 */
async function assertIgnoredMigrationLocalLayer(opts: {
  readonly projectRoot: string;
  readonly path: string;
}): Promise<void> {
  const ignored = await isGitIgnoredProjectEnvPath(opts);
  if (ignored === true) {
    return;
  }
  if (
    ignored === null &&
    !(await isInsideGitCheckoutMarker({ startDir: opts.projectRoot }))
  ) {
    return;
  }
  throw new LegacyDotenvMigrationRefusalError({
    code: "E_PATH_CONFLICT",
    reason: `git does not ignore the machine-local env layer ${opts.path}, so migrated values could be committed. Make .hack/.gitignore writable (or ignore that path), then retry.`,
  });
}

const COMPOSE_UNQUOTED_INLINE_COMMENT_PATTERN = /\s#/;

/** End of the quoted value in `text`, or -1 when it continues on the next line. */
function closingQuoteIndex(opts: {
  readonly text: string;
  readonly quote: string;
}): number {
  for (let index = 0; index < opts.text.length; index += 1) {
    if (opts.text[index] === "\\") {
      index += 1;
    } else if (opts.text[index] === opts.quote) {
      return index;
    }
  }
  return -1;
}

/**
 * Counts dotenv entries Compose reads differently from {@link parseDotEnv}.
 * Compose drops an unquoted inline comment, expands `$` outside single quotes,
 * reads backslashes in quoted values differently (across lines too), reads
 * text after a closing quote as another entry, and accepts `KEY: value` and a
 * bare `KEY`, while the parser keeps the text literally or skips it. A migrated value goes through Hack's generated override, so
 * the service would receive the parser's reading instead.
 */
function countComposeOnlyDotenvEntries(text: string): number {
  let count = 0;
  let open: { quote: string; flagged: boolean } | null = null;
  for (const rawLine of text.split("\n")) {
    let quoted = rawLine;
    if (open === null) {
      const entry = readComposeDotenvEntryStart(rawLine);
      count += entry.differs ? 1 : 0;
      if (entry.quote === null) {
        continue;
      }
      open = { quote: entry.quote, flagged: false };
      quoted = entry.text;
    }
    const end = closingQuoteIndex({ text: quoted, quote: open.quote });
    if (
      !open.flagged &&
      composeReadsQuotedTextDifferently({
        text: quoted,
        end,
        quote: open.quote,
      })
    ) {
      open.flagged = true;
      count += 1;
    }
    if (end !== -1) {
      open = null;
    }
  }
  return count;
}

/** Whether Compose reads this line of a quoted value differently from the parser. */
function composeReadsQuotedTextDifferently(opts: {
  readonly text: string;
  readonly end: number;
  readonly quote: string;
}): boolean {
  const content = opts.end === -1 ? opts.text : opts.text.slice(0, opts.end);
  const trailing = opts.end === -1 ? "" : opts.text.slice(opts.end + 1).trim();
  return (
    content.includes("\\") ||
    (opts.quote === '"' && content.includes("$")) ||
    !(trailing.length === 0 || trailing.startsWith("#"))
  );
}

/**
 * Reads a dotenv line that starts an entry. `quote` is set when the value is
 * quoted, with `text` as what follows the opening quote; otherwise `differs`
 * says whether Compose reads the whole line differently.
 */
function readComposeDotenvEntryStart(rawLine: string): {
  readonly differs: boolean;
  readonly quote: string | null;
  readonly text: string;
} {
  const line = rawLine.trim();
  if (line.length === 0 || line.startsWith("#")) {
    return { differs: false, quote: null, text: "" };
  }
  const separator = rawLine.indexOf("=");
  if (separator <= 0) {
    return { differs: true, quote: null, text: "" };
  }
  const value = rawLine.slice(separator + 1).trimStart();
  const first = value[0];
  if (first === '"' || first === "'") {
    return { differs: false, quote: first, text: value.slice(1) };
  }
  return {
    differs:
      value.includes("$") ||
      COMPOSE_UNQUOTED_INLINE_COMMENT_PATTERN.test(value),
    quote: null,
    text: "",
  };
}

/**
 * Entries of `.hack/.env` (key `null`) and each legacy overlay file. Refuses,
 * before anything is written, when a key cannot be an env layer key; the
 * refusal counts such keys per file and never shows them.
 */
async function readValidatedLegacyDotenvFiles(opts: {
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
  /** Leaves out `.hack/.env` when it is generated output, not a legacy source. */
  readonly skipBase: boolean;
}): Promise<ReadonlyMap<string | null, Record<string, string>>> {
  const legacyFiles = [
    ...(opts.skipBase ? [] : [{ envName: null, label: PROJECT_ENV_FILENAME }]),
    ...opts.overlayNames.map((name) => ({
      envName: name,
      label: `${PROJECT_ENV_FILENAME}.${name}`,
    })),
  ];
  const legacyValues = new Map<string | null, Record<string, string>>();
  const invalidKeyCounts: string[] = [];
  const composeSyntaxCounts: string[] = [];
  for (const file of legacyFiles) {
    const path = resolveEnvFilePath({
      projectDir: opts.projectDir,
      envName: file.envName,
    });
    const values = await readLegacyDotenvFile({ path });
    legacyValues.set(file.envName, values);
    const read = await readOptionalTextFile(path);
    const composeSyntax =
      read.kind === "absent" || read.kind === "unreadable"
        ? 0
        : countComposeOnlyDotenvEntries(read.text);
    if (composeSyntax > 0) {
      composeSyntaxCounts.push(
        `${countLabel({ count: composeSyntax, noun: "line" })} in ${file.label}`
      );
    }
    const invalid = Object.keys(values).filter(
      (key) => !PROJECT_ENV_KEY_PATTERN.test(key)
    ).length;
    if (invalid > 0) {
      invalidKeyCounts.push(
        `${countLabel({ count: invalid, noun: "key" })} in ${file.label}`
      );
    }
  }
  if (invalidKeyCounts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `env keys must match ^[A-Z_][A-Z0-9_]*$, but ${invalidKeyCounts.join(", ")} do not (for example a lowercase name or an "export " prefix). The keys are not shown because a malformed line may contain a value. Rename or remove them, then retry.`,
    });
  }
  if (composeSyntaxCounts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `Compose reads ${composeSyntaxCounts.join(", ")} differently from Hack, so the migrated value would change or be lost: an unquoted " #" starts a comment, "$" outside single quotes is expanded, "\\" in a quoted value is read differently, text after a closing quote is another entry, and a line without "=" still sets a key. Write each one on its own as KEY='the value Compose uses' with real line breaks and no backslashes, or remove it, then retry. The lines are not shown because they may contain values.`,
    });
  }
  return legacyValues;
}

/**
 * Overlays a migrated local value can affect: this checkout's, plus any with only a
 * primary checkout's local layer, which a linked worktree inherits below its own.
 */
async function overlaysAffectedByMigration(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<readonly string[]> {
  const names = new Set(
    await listProjectEnvOverlayNames({ projectDir: opts.projectDir })
  );
  const primaryDir = await resolvePrimaryLocalProjectDir(opts);
  if (primaryDir !== null) {
    const suffix = `.${PROJECT_ENV_LOCAL_SEGMENT}${PROJECT_ENV_CONFIG_FILENAME_SUFFIX}`;
    // macOS drops inheritance before this when the directory can't be listed; Linux gets here.
    let entries: readonly string[];
    try {
      entries = await readdir(primaryDir);
    } catch {
      throw new LegacyDotenvMigrationRefusalError({
        code: "E_CONFIG_INVALID",
        reason: `the primary checkout's env layers in ${primaryDir} can't be listed, so the migration can't tell which overlays it would change. Fix that directory's permissions, then retry.`,
      });
    }
    for (const entry of entries) {
      if (
        entry.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        entry.endsWith(suffix)
      ) {
        const name = entry.slice(
          PROJECT_ENV_CONFIG_FILENAME_PREFIX.length,
          -suffix.length
        );
        if (
          parseEnvConfigSelection(name) === name &&
          !isReservedLegacyOverlayName(name)
        ) {
          names.add(name);
        }
      }
    }
  }
  return [...names].sort((left, right) => left.localeCompare(right));
}

/**
 * Refuses when a migrated base value would replace what an overlay's layers
 * deliver for a key its legacy overlay file doesn't set. The local base outranks
 * tracked and inherited overlay layers, so that env would silently change value and stop receiving
 * later team changes to the key. Names keys and overlays, never values.
 */
async function assertBaseDoesNotOutrankTrackedOverlays(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly baseToMigrate: Record<string, string>;
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
}): Promise<void> {
  const conflicts: string[] = [];
  const deliveredBase = await deliveredLayerValuesForMigration({
    ...opts,
    envName: null,
  });
  for (const overlayName of await overlaysAffectedByMigration(opts)) {
    const delivered = await deliveredLayerValuesForMigration({
      ...opts,
      envName: overlayName,
    });
    const legacyOverlay = opts.legacyValues.get(overlayName) ?? {};
    for (const [key, value] of Object.entries(opts.baseToMigrate)) {
      // Equal to the base means the overlay's layers set nothing different.
      if (
        key in delivered &&
        delivered[key] !== value &&
        delivered[key] !== deliveredBase[key] &&
        !(key in legacyOverlay)
      ) {
        conflicts.push(
          `${JSON.stringify(key)} for ${JSON.stringify(overlayName)}`
        );
      }
    }
  }
  if (conflicts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `.hack/.env sets ${conflicts.sort().join(", ")}, and its migrated value would replace what that overlay's env layers deliver. Remove the key from .hack/.env, or set the value you want in that legacy overlay file, creating it if needed; the Compose env_file checks then apply to that file. Then retry.`,
    });
  }
}

/** `layer` with the migration's planned global values added, as the merge will write it. */
function layerWithPlannedGlobals(opts: {
  readonly layer: ProjectEnvConfig | null;
  readonly environment: string;
  readonly planned: Readonly<Record<string, ProjectEnvStoredValue>>;
}): ProjectEnvConfig | null {
  if (Object.keys(opts.planned).length === 0) {
    return opts.layer;
  }
  const layer =
    opts.layer ??
    buildMigratedProjectEnvConfig({
      environment: opts.environment,
      values: { global: {} },
    });
  return {
    ...layer,
    values: {
      ...layer.values,
      global: { ...layer.values.global, ...opts.planned },
    },
  };
}

/**
 * The scope whose deletion is the last word on `key`, in resolution order, whether
 * or not a global value exists for it to hide. Null when the last word isn't a
 * scoped deletion. Resolved entries can't show this: a deletion leaves no entry.
 */
function scopeDeletingKey(opts: {
  readonly layers: readonly (ProjectEnvConfig | null)[];
  readonly scopeNames: readonly string[];
  readonly key: string;
}): string | null {
  let deletedBy: string | null = null;
  for (const layer of opts.layers) {
    for (const scope of opts.scopeNames) {
      const value = layer?.values[scope]?.[opts.key];
      if (value !== undefined) {
        deletedBy = value === null && scope !== "global" ? scope : null;
      }
    }
  }
  return deletedBy;
}

/** `keys` whose scoped value or scoped deletion the planned layers replace for one target. */
function scopedValuesReplacedForTarget(opts: {
  readonly target: {
    readonly name: string;
    readonly scopeNames: readonly string[];
    readonly before: Readonly<Record<string, string>>;
  };
  readonly keys: readonly string[];
  readonly envLayers: readonly (ProjectEnvConfig | null)[];
  readonly plannedLayers: readonly (ProjectEnvConfig | null)[];
  readonly envName: string | null;
}): readonly string[] {
  const { target } = opts;
  const before = resolveEffectiveStoredEntries({
    layers: opts.envLayers,
    scopeNames: target.scopeNames,
  });
  const after = resolveEffectiveStoredEntries({
    layers: opts.plannedLayers,
    scopeNames: target.scopeNames,
  });
  return opts.keys.flatMap((key) => {
    const entry = before[key];
    // A scoped value, or a scoped deletion, with or without a global value to hide.
    const scope = entry
      ? entry.scope
      : scopeDeletingKey({
          layers: opts.envLayers,
          scopeNames: target.scopeNames,
          key,
        });
    const value = after[key]?.value;
    const replaced =
      scope !== null &&
      scope !== "global" &&
      value !== undefined &&
      !isProjectEnvSensitiveValue(value) &&
      String(value) !== target.before[key];
    return replaced
      ? [
          `${JSON.stringify(key)} for ${JSON.stringify(scope)} in ${JSON.stringify(opts.envName ?? "default")}`,
        ]
      : [];
  });
}

/**
 * Which service and host values a planned local write would replace in one env.
 * A later layer beats an earlier one whatever their scopes, so a local global
 * value outranks a service or host value in a tracked layer, while a scoped value
 * in the same local layer still wins. So this resolves the layers as they will be,
 * not by comparing scopes. Returns names only.
 */
async function scopedValuesReplacedInEnv(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly envName: string | null;
  readonly planned: ReadonlyMap<
    string,
    Readonly<Record<string, ProjectEnvStoredValue>>
  >;
}): Promise<readonly string[]> {
  const layers = await readProjectEnvLayers(opts);
  const resolved = await resolveProjectEnvConfig(opts);
  if (!(layers && resolved)) {
    return [];
  }
  const { selection, envLayers } = layers;
  const plannedBase = opts.planned.get(selection.localDefaultPath) ?? {};
  const plannedOverlay =
    (selection.localOverlayPath &&
      opts.planned.get(selection.localOverlayPath)) ||
    {};
  const keys = Object.keys({ ...plannedBase, ...plannedOverlay });
  if (keys.length === 0) {
    return [];
  }
  // The two machine-local layers always come last (readProjectEnvLayers).
  const plannedLayers = [
    ...envLayers.slice(0, -2),
    layerWithPlannedGlobals({
      layer: envLayers.at(-2) ?? null,
      environment: "default",
      planned: plannedBase,
    }),
    layerWithPlannedGlobals({
      layer: envLayers.at(-1) ?? null,
      environment: selection.effectiveEnv ?? "default",
      planned: plannedOverlay,
    }),
  ];
  const projection = projectEnvProjection({
    layers,
    serviceNames: opts.serviceNames,
  });
  const targets = [
    ...projection.serviceTargets.flatMap((target) => [
      {
        name: target.serviceName,
        scopeNames: target.composeScopeNames,
        before: resolved.serviceEnv[target.serviceName] ?? {},
      },
      {
        name: target.serviceName,
        scopeNames: target.hostScopeNames,
        before: resolved.hostTargetEnv[target.serviceName] ?? {},
      },
    ]),
    {
      name: PROJECT_ENV_HOST_SCOPE as string,
      scopeNames: projection.globalHostScopeNames,
      before: resolved.hostTargetEnv.global ?? {},
    },
  ];
  const replaced = targets.flatMap((target) =>
    scopedValuesReplacedForTarget({
      target,
      keys,
      envLayers,
      plannedLayers,
      envName: opts.envName,
    })
  );
  return [...new Set(replaced)];
}

/**
 * Refuses a planned local write that would replace a service or host value from
 * an env layer, in the base or in any overlay. That target would silently change
 * value and stop receiving later team changes to the key. Names only.
 */
async function assertMigrationKeepsScopedValues(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly overlayNames: readonly string[];
  readonly localWrites: readonly PlannedEnvLayerWrite[];
}): Promise<void> {
  if (opts.localWrites.length === 0) {
    return;
  }
  const planned = new Map(
    opts.localWrites.map((write) => [
      write.path,
      write.config.values.global ?? {},
    ])
  );
  const overlays = new Set([
    ...opts.overlayNames,
    ...(await overlaysAffectedByMigration(opts)),
  ]);
  const replaced: string[] = [];
  for (const envName of [null, ...overlays]) {
    replaced.push(
      ...(await scopedValuesReplacedInEnv({
        projectRoot: opts.projectRoot,
        projectDir: opts.projectDir,
        serviceNames: opts.serviceNames,
        envName,
        planned,
      }))
    );
  }
  if (replaced.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `a legacy env file sets ${replaced.sort().join(", ")}, and its migrated value would replace what that env layer gives that target, because a machine-local global value outranks a service or host value in an earlier layer. Remove the key from the legacy file, or change that value in its env layer, then retry.`,
    });
  }
}

/**
 * An existing machine-local layer the migration may add to, or null when absent.
 * Refuses one it can't read or parse, or that isn't a regular file: `.config`
 * would be an empty default, and treating it as absent or empty loses values.
 * The refusal names the file, never its content.
 */
async function readExistingLocalLayer(opts: {
  readonly path: string;
  readonly environment: string;
}): Promise<{
  readonly text: string;
  readonly config: ProjectEnvConfig;
} | null> {
  const read = await readOptionalTextFile(opts.path);
  if (read.kind === "absent") {
    return null;
  }
  const parsed =
    read.kind === "text"
      ? parseProjectEnvConfigText({ ...opts, text: read.text })
      : null;
  const entry = await lstat(opts.path).catch(() => null);
  if (
    read.kind !== "text" ||
    parsed?.parseError !== undefined ||
    !entry?.isFile() ||
    !parsed
  ) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `${basename(opts.path)} can't be read as an env layer, so migrated values can't be added to it safely. Fix or move that file, then retry.`,
    });
  }
  return { text: read.text, config: parsed.config };
}

/**
 * Refuses when an existing local overlay sets a key its legacy overlay file sets
 * differently. Planning drops an overlay entry equal to the base, and this layer
 * would keep winning over it, so the disagreement would pass unnoticed and leave
 * a key reported as undelivered that no further migration could clear.
 */
async function assertLocalOverlaysAgreeWithLegacy(opts: {
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
  readonly legacyValues: ReadonlyMap<string | null, Record<string, string>>;
}): Promise<void> {
  const conflicts: string[] = [];
  for (const overlayName of opts.overlayNames) {
    const path = resolveProjectEnvLocalConfigPath({
      projectDir: opts.projectDir,
      envName: overlayName,
    });
    const layer = await readExistingLocalLayer({
      path,
      environment: overlayName,
    });
    if (layer === null) {
      continue;
    }
    const global = layer.config.values.global ?? {};
    for (const [key, value] of Object.entries(
      opts.legacyValues.get(overlayName) ?? {}
    )) {
      if (key in global && global[key] !== value) {
        conflicts.push(`${JSON.stringify(key)} in ${basename(path)}`);
      }
    }
  }
  if (conflicts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `the legacy .env files and the local layer set ${conflicts.sort().join(", ")} to different values. Keep the one you want, by removing the key from the other, then retry.`,
    });
  }
}

/**
 * Replaces a local layer with mode 0600, because the values were in a private
 * `.env` and a layer from `hack env set --local` may be readable by others. It
 * doesn't follow a link at the path: the reader opens no-follow, staging is
 * private from creation, and rename replaces the path itself.
 *
 * The content is compared with `expectedExisting` before staging and again after
 * the staging file is fsynced, immediately before the rename. As with the shared
 * atomic writer, the second check narrows, but cannot close, the window in which
 * a writer that does not use this check can still be overwritten.
 */
export async function replaceLocalLayerPrivately(opts: {
  readonly projectDir: string;
  readonly path: string;
  readonly config: ProjectEnvConfig;
  readonly expectedExisting: string;
  /** Test seam: runs just before the last comparison. */
  readonly beforeFinalCheck?: () => Promise<void>;
}): Promise<void> {
  const options = {
    path: opts.path,
    directories: [opts.projectDir],
    refusal: () =>
      new LegacyDotenvMigrationRefusalError({
        code: "E_PATH_CONFLICT",
        reason: `${basename(opts.path)} changed during the migration or is not a regular file. Check it, then retry.`,
      }),
  };
  const assertUnchanged = async (): Promise<void> => {
    const current = await readReplaceablePrivateFile(options);
    if (current?.text !== opts.expectedExisting) {
      throw options.refusal();
    }
  };
  await assertUnchanged();
  await replacePrivateFileAtomic({
    ...options,
    text: serializeProjectEnvConfig(opts.config),
    beforeRename: async () => {
      await opts.beforeFinalCheck?.();
      await assertUnchanged();
    },
  });
}

/**
 * Plans adding migrated keys to machine-local layers that already exist. Refuses
 * a key the layer sets to something else, because either value could be the one
 * to keep. The refusal names keys and files, never values.
 */
async function planLocalLayerMerges(opts: {
  readonly localWrites: readonly PlannedEnvLayerWrite[];
}): Promise<
  readonly {
    readonly path: string;
    readonly config: ProjectEnvConfig;
    readonly expectedExisting: string;
  }[]
> {
  const merges: {
    path: string;
    config: ProjectEnvConfig;
    expectedExisting: string;
  }[] = [];
  const conflicts: string[] = [];
  for (const write of opts.localWrites) {
    const layer = await readExistingLocalLayer({
      path: write.path,
      environment: write.config.environment,
    });
    if (layer === null) {
      continue;
    }
    const existing = layer.config;
    const global = existing.values.global ?? {};
    const added = write.config.values.global ?? {};
    conflicts.push(
      ...Object.keys(added)
        .filter((key) => key in global && global[key] !== added[key])
        .map((key) => `${JSON.stringify(key)} in ${basename(write.path)}`)
    );
    merges.push({
      path: write.path,
      config: {
        ...existing,
        values: { ...existing.values, global: { ...global, ...added } },
      },
      expectedExisting: layer.text,
    });
  }
  if (conflicts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `the legacy .env files and the local layer set ${conflicts.sort().join(", ")} to different values. Keep the one you want, by removing the key from the other, then retry.`,
    });
  }
  return merges;
}

/**
 * Publishes machine-local layers, then tracked ones. If a write fails, attempts
 * to remove what this call created. A cleanup failure can leave a created layer.
 */
async function publishMigratedLegacyLayers(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly localWrites: readonly PlannedEnvLayerWrite[];
  readonly trackedWrites: readonly PlannedEnvLayerWrite[];
  /** Local layers that exist and receive these values by merging instead. */
  readonly mergedPaths: ReadonlySet<string>;
}): Promise<string[]> {
  // Machine-local layers first, so the tracked layers switch the format only
  // once the values have a home.
  const wroteFiles: string[] = [];
  try {
    for (const write of opts.localWrites) {
      if (opts.mergedPaths.has(write.path)) {
        continue;
      }
      // Created 0600 from the start: the values were in a private .env.
      await publishMigrationLocalLayer({
        projectDir: opts.projectDir,
        write,
      });
      wroteFiles.push(write.path);
    }
    for (const write of opts.trackedWrites) {
      // Another checkout's migration may already have committed this layer.
      if (await pathExists(write.path)) {
        continue;
      }
      if (
        await writeProjectEnvConfigFile({
          projectRoot: opts.projectRoot,
          path: write.path,
          config: write.config,
          expectedExisting: null,
        })
      ) {
        wroteFiles.push(write.path);
      }
    }
  } catch (error: unknown) {
    // Best-effort cleanup of targets this call created; the refusal must not
    // promise rollback, because an unlink can fail too.
    for (const path of [...wroteFiles].reverse()) {
      await unlink(path).catch(() => undefined);
    }
    throw error;
  }
  return wroteFiles;
}

/**
 * Refuses when `hack.env.local.yaml` serves as the `local` env overlay rather than the
 * machine-local base. Base values written there would reach `--env local` and not the
 * default env, past the scoped-value check, which models the machine-local base slot.
 */
async function assertLocalBaseIsTheDefaultEnvLayer(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly baseToMigrate: Readonly<Record<string, unknown>>;
}): Promise<void> {
  // Inside git, tracking decides what this file is, and the tracked-layer check
  // refuses with the remedy that works there.
  if (
    Object.keys(opts.baseToMigrate).length === 0 ||
    (await isInsideGitCheckoutMarker({ startDir: opts.projectRoot }))
  ) {
    return;
  }
  const localBasePath = resolveProjectEnvLocalConfigPath({
    projectDir: opts.projectDir,
    envName: null,
  });
  const effectivePath = await resolveProjectEnvEffectiveLocalConfigPath({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: null,
  });
  if (effectivePath !== localBasePath) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason:
        "hack.env.local.yaml is this project's `local` env overlay, so migrated values would reach `--env local` and not the default env. If it's meant to be your machine-local layer, set its `environment` to `default`, then retry.",
    });
  }
}

/** What each selected legacy file's env receives now, so cleanup can compare, not assume. */
async function deliveredValuesPerLegacyFile(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly overlayNames: readonly string[];
}): Promise<ReadonlyMap<string, ReadonlyMap<string, string | null>>> {
  const delivered = new Map<string, ReadonlyMap<string, string | null>>();
  for (const envName of [null, ...opts.overlayNames]) {
    const fileName =
      envName === null
        ? PROJECT_ENV_FILENAME
        : `${PROJECT_ENV_FILENAME}.${envName}`;
    delivered.set(
      resolve(opts.projectDir, fileName),
      new Map(Object.entries(await deliveredLayerValues({ ...opts, envName })))
    );
  }
  return delivered;
}

/**
 * Migrates a legacy project that has no `.hack/hack.env.json` contract, so
 * its values live only in `.hack/.env` and `.hack/.env.<overlay>`.
 *
 * Contract:
 * - Those files are gitignored, so their values stay out of tracked files:
 *   every base entry becomes a plaintext global value in the machine-local
 *   layer `hack.env.local.yaml`, and every overlay entry that differs from the
 *   base becomes a global value in `hack.env.<overlay>.local.yaml`. The tracked
 *   `hack.env.default.yaml` (and `hack.env.<overlay>.yaml` for each migrated
 *   overlay) is written with no values, so the project switches to env layers.
 *   With no legacy file at all only the empty default layer is written.
 * - Preflight refuses ({@link LegacyDotenvMigrationRefusalError},
 *   or {@link ProjectEnvLayerPathConflictError} for an unusable layer entry):
 *   an unusable env layer entry or conflicting local value, a legacy file that is a symlink out of
 *   `.hack`, a legacy overlay named like the default or a
 *   machine-local layer, a Compose `env_file` on a file the migration leaves
 *   out or on an overlay a launch without `--env` would not select, a Compose
 *   `environment` or `env_file` entry the migrated value would override, a
 *   service that would gain values a legacy file gave only to others, a
 *   service or host value in an env layer that a migrated value would replace, an
 *   `env_file` order that gives a key a different value from the layers, a Compose
 *   input that hides `env_file` from this check, a line Compose reads differently
 *   from Hack, a key that does not match `^[A-Z_][A-Z0-9_]*$`
 *   (counted per file, never shown), and a machine-local target that git
 *   tracks or, inside a git checkout, cannot report on.
 * - Missing layers are created with an absence check. Existing local layers
 *   receive missing keys after a content comparison. Publication failure attempts
 *   to remove newly created layers; earlier merges and ignore-rule updates are
 *   not rolled back, and cleanup can fail. Legacy sources are kept for retries.
 * - Without a contract nothing names secret-backend values, so none are read
 *   or migrated, and `hack.config.json` (including any secret backend it
 *   configures, and that backend's store) is left unchanged and never offered
 *   for cleanup. Values are written to the layer files only, never returned or
 *   printed.
 */
async function prepareUndeclaredLegacyDotenv(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly materialize: boolean;
}): Promise<{
  overlayNames: readonly string[];
  generatedBase: boolean;
  localWrites: PlannedEnvLayerWrite[];
  trackedWrites: PlannedEnvLayerWrite[];
  merges: Awaited<ReturnType<typeof planLocalLayerMerges>>;
}> {
  // Also refuses a dangling or non-file layer entry (E_PATH_CONFLICT), which
  // an atomic write would otherwise replace or write through.
  if (
    (await projectEnvConfigExistsForMutation({
      projectDir: opts.projectDir,
    })) &&
    !(await canMigrateCheckoutLegacyDotenv(opts))
  ) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `env layer files already exist in ${opts.projectDir}.`,
    });
  }
  const overlayNames = await selectLegacyDotenvOverlays({
    projectDir: opts.projectDir,
  });
  await assertComposeUsesNoExcludedLegacyDotenv({
    projectDir: opts.projectDir,
  });
  await assertLegacyDotenvLinksStayInProject({
    projectDir: opts.projectDir,
    overlayNames,
  });

  const generatedBase = await legacyBaseDotenvIsGenerated(opts);
  const legacyValues = await readValidatedLegacyDotenvFiles({
    projectDir: opts.projectDir,
    overlayNames,
    skipBase: generatedBase,
  });
  await assertComposeOverlaysStaySelected({
    projectDir: opts.projectDir,
    overlayNames,
    legacyValues,
  });
  await assertComposeEnvironmentKeepsPrecedence({
    projectDir: opts.projectDir,
    legacyValues,
  });

  // Before the delivered values, so a local layer's refusal can name that file.
  for (const envName of [null, ...overlayNames]) {
    await readExistingLocalLayer({
      path: resolveProjectEnvLocalConfigPath({
        projectDir: opts.projectDir,
        envName,
      }),
      environment: envName ?? "default",
    });
  }

  const baseValues = legacyValues.get(null) ?? {};
  const baseToMigrate = legacyValuesNotDelivered({
    values: baseValues,
    delivered: await deliveredLayerValuesForMigration({
      ...opts,
      envName: null,
    }),
  });
  await assertLocalBaseIsTheDefaultEnvLayer({ ...opts, baseToMigrate });
  const localWrites: PlannedEnvLayerWrite[] = [];
  const trackedWrites: PlannedEnvLayerWrite[] = [
    {
      path: resolveProjectEnvConfigPath({
        projectDir: opts.projectDir,
        envName: null,
      }),
      config: buildMigratedProjectEnvConfig({
        environment: "default",
        values: { global: {} },
      }),
    },
  ];
  if (Object.keys(baseToMigrate).length > 0) {
    localWrites.push({
      path: resolveProjectEnvLocalConfigPath({
        projectDir: opts.projectDir,
        envName: null,
      }),
      config: buildMigratedProjectEnvConfig({
        environment: "default",
        values: { global: { ...baseToMigrate } },
      }),
    });
  }
  for (const overlayName of overlayNames) {
    const changedValues = legacyValuesNotDelivered({
      values: legacyValues.get(overlayName) ?? {},
      // The local base about to be written outranks a tracked overlay, so compare
      // with the layers as they will be, not as they are.
      delivered: {
        ...(await deliveredLayerValuesForMigration({
          ...opts,
          envName: overlayName,
        })),
        ...baseToMigrate,
      },
    });
    if (Object.keys(changedValues).length === 0) {
      continue;
    }
    localWrites.push({
      path: resolveProjectEnvLocalConfigPath({
        projectDir: opts.projectDir,
        envName: overlayName,
      }),
      config: buildMigratedProjectEnvConfig({
        environment: overlayName,
        values: { global: changedValues },
      }),
    });
    trackedWrites.push({
      path: resolveProjectEnvConfigPath({
        projectDir: opts.projectDir,
        envName: overlayName,
      }),
      config: buildMigratedProjectEnvConfig({
        environment: overlayName,
        values: { global: {} },
      }),
    });
  }

  // Before anything is written, so these refusals leave the checkout unchanged.
  await assertBaseDoesNotOutrankTrackedOverlays({
    ...opts,
    baseToMigrate,
    legacyValues,
  });
  await assertLocalOverlaysAgreeWithLegacy({
    projectDir: opts.projectDir,
    overlayNames,
    legacyValues,
  });
  await assertMigrationKeepsScopedValues({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    serviceNames: opts.serviceNames,
    overlayNames,
    localWrites,
  });
  const merges = await planLocalLayerMerges({ localWrites });
  for (const write of localWrites) {
    await assertUntrackedMigrationLocalLayer({
      projectRoot: opts.projectRoot,
      path: write.path,
    });
  }
  return { overlayNames, generatedBase, localWrites, trackedWrites, merges };
}

async function migrateUndeclaredLegacyDotenv(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  readonly materialize: boolean;
}): Promise<LegacyProjectEnvMigration> {
  const { overlayNames, generatedBase, localWrites, trackedWrites, merges } =
    await prepareUndeclaredLegacyDotenv(opts);
  if (localWrites.length > 0) {
    await ensureHackDirGitignoreForLocalEnvWrite({
      projectDir: opts.projectDir,
    });
  }
  // The managed block may not have been written (a read-only .gitignore), so
  // check the outcome, not the attempt.
  for (const write of localWrites) {
    await assertIgnoredMigrationLocalLayer({
      projectRoot: opts.projectRoot,
      path: write.path,
    });
  }

  const wroteFiles = await publishMigratedLegacyLayers({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    localWrites,
    trackedWrites,
    mergedPaths: new Set(merges.map((merge) => merge.path)),
  });
  // Last, after everything that can roll back: each only adds keys, so a failure
  // here leaves the rest for the next run.
  for (const merge of merges) {
    await replaceLocalLayerPrivately({
      projectDir: opts.projectDir,
      path: merge.path,
      config: merge.config,
      expectedExisting: merge.expectedExisting,
    });
    wroteFiles.push(merge.path);
  }

  if (opts.materialize) {
    await materializeProjectEnv({
      projectRoot: opts.projectRoot,
      projectDir: opts.projectDir,
      envName: undefined,
      serviceNames: opts.serviceNames,
    });
  }

  const composeEnvFileReferences = await inspectLegacyComposeEnvFileReferences({
    composeFile: resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME),
    projectDir: opts.projectDir,
  });
  const cleanupCandidates = await collectLegacyProjectEnvCleanupCandidates({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    overlayNames,
    // Generated output wasn't read, so its values aren't in any layer this run wrote.
    materialize: opts.materialize || generatedBase,
    deliveredValues: await deliveredValuesPerLegacyFile({
      projectRoot: opts.projectRoot,
      projectDir: opts.projectDir,
      serviceNames: opts.serviceNames,
      overlayNames,
    }),
    configCleanupCandidates: [],
    composeEnvFileReferences,
  });
  // A legacy file git tracks may carry values teammates rely on; the values
  // now live only in this machine's local layers, so it is never offered
  // for deletion. Neither is one whose status git cannot report.
  const allowedCleanup = await filterUntrackedLegacyCleanupCandidates({
    projectRoot: opts.projectRoot,
    paths: cleanupCandidates.allowed,
  });
  const blockedCleanup = await filterUntrackedLegacyCleanupCandidates({
    projectRoot: opts.projectRoot,
    paths: cleanupCandidates.blocked,
  });

  return {
    wroteFiles,
    migratedOverlays: overlayNames,
    // These values are reported by the global-delivery note, not per key.
    movedPlainValues: [],
    legacyDetected: true,
    updatedProjectConfig: false,
    cleanupCandidates: allowedCleanup,
    blockedCleanupCandidates: blockedCleanup,
    composeEnvFileReferences,
    retainedEnvFiles: cleanupCandidates.retainedEnvFiles,
  };
}

/**
 * Whether `.hack/.env` is generated output, not a legacy source: its text must be
 * exactly what `hack env materialize` writes for the selection its state file
 * records. Migrating generated output would pin that selection's values into the
 * local base, possibly another env's.
 *
 * A valid state file alone proves nothing. It and `.env` are gitignored, so both
 * survive a switch to a branch without layers, and `.env` may hold real values by
 * then. With layers and different text, the file is either out of date or edited by
 * hand, which this can't tell apart, so it refuses instead of dropping or pinning.
 *
 * A state entry counts as absent only when nothing is at that path: a dangling link
 * or an unreadable entry is a state file this can't read, so it refuses too.
 */
async function legacyBaseDotenvIsGenerated(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
}): Promise<boolean> {
  const state = await classifyMaterializedDotenv(opts);
  if (state === "unknown") {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason:
        ".hack/.env's state file can't be read, so Hack can't tell whether .env is generated output or holds values of your own. If it's your own file, delete .hack/.env.state.json so it's read as a legacy file. If it's generated output you don't need, delete both files, then run `hack env materialize`. Don't delete only the state file of generated output, because its values would then migrate as your own.",
    });
  }
  if (state === "differs") {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PATH_CONFLICT",
      reason: `.hack/.env has a state file, but its text isn't what \`hack env materialize\` would write, so it may hold values of your own. If it's generated output, move any value of your own with \`hack env set --local\`, then run \`hack env materialize\`, which replaces the file. If it's your own file, delete .hack/.env.state.json so it's read as a legacy file. Don't do that for generated output, because its values would then migrate as your own.`,
    });
  }
  return state === "current";
}

/**
 * What `.hack/.env` is, judged by its state file and the current env layers:
 * - `absent`: no `.env`, no state file, or no env layers to compare with;
 * - `current`: exactly what `hack env materialize` writes now for the selection
 *   the state file records, so it holds nothing of the user's own;
 * - `differs`: a state file exists but the text differs (out of date, or edited);
 * - `unknown`: the state file exists but cannot be read.
 * Reads values to compare them; returns only the class, never a value.
 */
export async function classifyMaterializedDotenv(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly serviceNames: readonly string[];
  /**
   * Texts the caller already read safely; when given, neither file is
   * opened again (native start reads them with its own bounded reader).
   */
  readonly snapshots?: { readonly dotenv: string; readonly state: string };
}): Promise<"absent" | "current" | "differs" | "unknown"> {
  const statePath = resolveProjectEnvStatePath({ projectDir: opts.projectDir });
  let text: string;
  if (opts.snapshots) {
    text = opts.snapshots.dotenv;
  } else {
    const read = await readOptionalTextFile(
      resolve(opts.projectDir, PROJECT_ENV_FILENAME)
    );
    if (
      read.kind !== "text" ||
      (await readOptionalTextFile(statePath)).kind === "absent"
    ) {
      return "absent";
    }
    text = read.text;
  }
  const stateRead = opts.snapshots
    ? parseProjectEnvStateText(opts.snapshots.state)
    : await readProjectEnvStateFile({ statePath });
  const resolved = await resolveProjectEnvConfig({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: stateRead.ok ? stateRead.state.selectedOverlay : null,
    serviceNames: opts.serviceNames,
    // `hack env materialize` refuses an external reference, so a file it
    // wrote never holds one; leaving references out compares like with like.
    external: "omit",
  });
  if (!resolved) {
    return "absent";
  }
  if (!stateRead.ok) {
    return "unknown";
  }
  const generated = serializeDotEnv(
    selectProjectEnvValues({
      resolved,
      scopeName: stateRead.state.selectedService,
    })
  );
  return generated === text ? "current" : "differs";
}

/**
 * Entries of a legacy dotenv file; an absent file has none. One that exists
 * but cannot be read (for example mode 000, or a dangling symlink) refuses:
 * reading it as empty would drop its values and then offer it for deletion.
 */
async function readLegacyDotenvFile(opts: {
  readonly path: string;
}): Promise<Record<string, string>> {
  const text = await readLegacyDotenvText(opts);
  return text === null ? {} : parseDotEnv(text);
}

/** Text of a legacy dotenv file, null when absent; refuses like {@link readLegacyDotenvFile}. */
async function readLegacyDotenvText(opts: {
  readonly path: string;
}): Promise<string | null> {
  const read = await readOptionalTextFile(opts.path);
  if (read.kind === "unreadable") {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_PERMISSION",
      reason: `${opts.path} exists but cannot be read. Make it a readable regular file, then retry.`,
    });
  }
  return read.kind === "absent" ? null : read.text;
}

/** Keys and YAML inputs remain live after legacy migration, even if a backend named them. */
/**
 * The git-named inputs' locations: the shared key and the primary worktree.
 * With the family known, the primary worktree comes from the same common
 * directory (as resolveGitPrimaryWorktreeRoot derives it), never from a second
 * git call that could fail on its own. With `strictGit`, a checkout whose
 * family git cannot name throws instead of naming nothing.
 */
async function liveInputGitFamily(opts: {
  readonly projectRoot: string;
  readonly strictGit?: boolean;
}): Promise<{
  readonly shared: ProjectEnvSharedKeyLocation | null;
  readonly primaryRoot: string | null;
}> {
  const shared = await resolveProjectEnvSharedKeyLocation(opts);
  if (shared) {
    const commonDir = dirname(shared.path);
    return {
      shared,
      primaryRoot: commonDir.endsWith("/.git") ? dirname(commonDir) : null,
    };
  }
  if (opts.strictGit !== true) {
    return {
      shared: null,
      primaryRoot: await resolveGitPrimaryWorktreeRoot({
        repoRoot: opts.projectRoot,
      }),
    };
  }
  if (await isInsideGitCheckoutMarker({ startDir: opts.projectRoot })) {
    throw new Error(
      "Project env inputs are unknown: git could not name this checkout's shared inputs"
    );
  }
  return { shared: null, primaryRoot: null };
}

async function legacyCleanupLiveInputs(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  /**
   * Refuse instead of omitting git-named inputs (HACK-2165): in a checkout (a
   * `.git` marker, failing closed) git must name the repository family, and
   * that one answer names both the shared key and the primary worktree.
   */
  readonly strictGit?: boolean;
}): Promise<{
  readonly paths: ReadonlySet<string>;
  readonly identities: ReadonlySet<string>;
}> {
  const paths = new Set([resolveProjectEnvKeyPath(opts)]);
  const { shared, primaryRoot } = await liveInputGitFamily(opts);
  if (shared) {
    paths.add(shared.path);
  }
  const directories = new Set([
    opts.projectDir,
    resolve(opts.projectRoot, HACK_PROJECT_DIR_PRIMARY),
    resolve(opts.projectRoot, HACK_PROJECT_DIR_LEGACY),
  ]);
  if (primaryRoot && primaryRoot !== opts.projectRoot) {
    paths.add(resolveProjectEnvKeyPath({ projectRoot: primaryRoot }));
    directories.add(resolve(primaryRoot, HACK_PROJECT_DIR_PRIMARY));
    directories.add(resolve(primaryRoot, HACK_PROJECT_DIR_LEGACY));
  }
  for (const directory of directories) {
    paths.add(resolve(directory, PROJECT_CONFIG_FILENAME));
    const directoryInfo = await legacyCleanupInputStat({
      path: directory,
      follow: true,
    });
    if (!directoryInfo?.isDirectory()) {
      continue;
    }
    for (const name of await readdir(directory)) {
      if (
        name.startsWith(PROJECT_ENV_CONFIG_FILENAME_PREFIX) &&
        name.endsWith(PROJECT_ENV_CONFIG_FILENAME_SUFFIX)
      ) {
        paths.add(resolve(directory, name));
      }
    }
  }
  const identities = new Set<string>();
  for (const path of paths) {
    const info = await legacyCleanupInputStat({ path, follow: true });
    if (info) {
      identities.add(`${info.dev}:${info.ino}`);
    }
  }
  return { paths, identities };
}

/**
 * The paths current env resolution reads for a project: its key, the shared
 * key, the primary worktree's key, `hack.config.json` and every YAML layer in
 * the project and primary-worktree `.hack` directories (HACK-2165, the same
 * set legacy cleanup keeps). Any cleanup that deletes files must keep these.
 * Throws when an input cannot be inspected; a caller must then delete nothing.
 */
export async function projectEnvLiveInputPaths(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<ReadonlySet<string>> {
  return (await legacyCleanupLiveInputs({ ...opts, strictGit: true })).paths;
}

async function legacyCleanupInputStat(opts: {
  readonly path: string;
  readonly follow: boolean;
}) {
  try {
    return await (opts.follow ? stat(opts.path) : lstat(opts.path));
  } catch (error) {
    if (
      isRecord(error) &&
      (error.code === "ENOENT" || error.code === "ENOTDIR")
    ) {
      return null;
    }
    throw new ClosedCliError(
      "Refusing legacy env cleanup: live input identity could not be verified. Keep the files and check their paths and permissions (values omitted)."
    );
  }
}

async function legacyCleanupIsLiveInput(opts: {
  readonly path: string;
  readonly live: Awaited<ReturnType<typeof legacyCleanupLiveInputs>>;
}): Promise<boolean> {
  if (opts.live.paths.has(resolve(opts.path))) {
    return true;
  }
  const info = await legacyCleanupInputStat({ path: opts.path, follow: false });
  return info !== null && opts.live.identities.has(`${info.dev}:${info.ino}`);
}

async function assertLegacyCleanupDoesNotRemoveLiveInputs(opts: {
  readonly projectRoot: string;
  readonly paths: readonly string[];
}): Promise<void> {
  const live = await legacyCleanupLiveInputs({
    ...opts,
    projectDir: resolve(opts.projectRoot, HACK_PROJECT_DIR_PRIMARY),
  });
  for (const path of opts.paths) {
    if (await legacyCleanupIsLiveInput({ path, live })) {
      throw new LegacyEnvCleanupError({ reason: "live_input" });
    }
  }
}

export async function removeLegacyProjectEnvArtifacts(opts: {
  readonly projectRoot: string;
  readonly paths: readonly string[];
  readonly context?: LegacyEnvCleanupContext;
}): Promise<readonly string[]> {
  await assertLegacyProjectInputFamily({ projectRoot: opts.projectRoot });
  const removed: string[] = [];
  try {
    return await removeLegacyProjectEnvArtifactsUnderLocks({
      ...opts,
      removed,
    });
  } catch (error) {
    throw new LegacyEnvCleanupError({
      reason:
        error instanceof LegacyEnvCleanupError ? error.reason : "unverified",
      removedPaths: removed,
    });
  }
}

async function removeLegacyProjectEnvArtifactsUnderLocks(opts: {
  readonly projectRoot: string;
  readonly paths: readonly string[];
  readonly context?: LegacyEnvCleanupContext;
  readonly removed: string[];
}): Promise<readonly string[]> {
  await assertLegacyProjectInputFamily({ projectRoot: opts.projectRoot });
  await assertLegacyCleanupDoesNotRemoveLiveInputs(opts);
  if (opts.paths.length === 0) {
    return [];
  }
  const context = opts.context;
  if (!context) {
    throw legacyCleanupChanged();
  }
  // Take the same source and destination locks as their writers. Sorted order
  // avoids competing cleanup calls taking these locks in opposite orders.
  const layers = new Set([
    ...opts.paths,
    ...context.receipts.map((receipt) => receipt.path),
  ]);
  // Key writers have their own shared <key>.lock (HACK-2169). Take it as well
  // as the store lock; env-layer locks would create .internal beside the key.
  if (context.store && layers.has(context.store.keyPath)) {
    layers.add(context.store.path);
  }
  for (const envName of [null, ...context.overlayNames]) {
    layers.add(
      resolveProjectEnvConfigPath({ projectDir: context.projectDir, envName })
    );
    layers.add(
      resolveProjectEnvLocalConfigPath({
        projectDir: context.projectDir,
        envName,
      })
    );
    const metadata = await resolveProjectEnvMetadata({
      ...opts,
      ...context,
      envName,
    });
    for (const file of Object.values(metadata?.files ?? {})) {
      if (typeof file === "string") {
        layers.add(file);
      }
    }
  }
  const paths = [...layers].sort();
  const locked = async (index: number): Promise<readonly string[]> => {
    const path = paths[index];
    if (path === undefined) {
      await assertLegacyProjectInputFamily({ projectRoot: opts.projectRoot });
      await assertLegacyCleanupDoesNotRemoveLiveInputs(opts);
      await assertLegacyCleanupReceipts({ paths: opts.paths, context });
      await assertLegacyCleanupDelivery({ ...opts, context });
      // Keep a store readable if unlinking it fails: its key is always last.
      const targets = [
        ...opts.paths.filter((path) => path !== context.store?.keyPath),
        ...opts.paths.filter((path) => path === context.store?.keyPath),
      ];
      for (const target of targets) {
        if (!(await pathExists(target))) {
          continue;
        }
        const receipt = context.receipts.find((entry) => entry.path === target);
        if (!(receipt && (await legacyEnvCleanupReceiptMatches(receipt)))) {
          throw legacyCleanupChanged();
        }
        await assertLegacyCleanupDoesNotRemoveLiveInputs({
          ...opts,
          paths: [target],
        });
        await rm(target, { recursive: false, force: false });
        opts.removed.push(target);
      }
      return opts.removed;
    }
    const run = () => locked(index + 1);
    if (path === context.store?.keyPath) {
      return await withEncryptedFileKeyLock({ keyPath: path, run });
    }
    return path === context.store?.path
      ? await withEncryptedStoreMutation({ filePath: path, run })
      : await withEnvLayerLock({ layerPath: path, run });
  };
  return await locked(0);
}

const LEGACY_CLEANUP_RECOVERY =
  "Keep the remaining legacy copies and existing keys. Once YAML layers exist, rerunning migration may not import changed legacy values. Reconcile chosen values with hack env set KEY --value-stdin (use --local for machine-local values, add --secret for secrets and preserve --env/--service), check delivery, then remove only copies confirmed obsolete. Values omitted.";

/** A value-free cleanup outcome, including every removal confirmed before failure. */
export class LegacyEnvCleanupError extends ClosedCliError {
  readonly removedPaths: readonly string[];
  readonly reason: "changed" | "live_input" | "unverified";

  constructor(opts: {
    readonly reason: "changed" | "live_input" | "unverified";
    readonly removedPaths?: readonly string[];
    readonly recovery?: string;
  }) {
    const removedPaths = [...(opts.removedPaths ?? [])];
    const reasons = {
      changed:
        "Refusing legacy env cleanup: source inventory or current delivery changed.",
      live_input:
        "Refusing legacy env cleanup: a target is a current project env key, configuration or YAML layer.",
      unverified:
        "Legacy env cleanup could not be confirmed; a writer may still hold a lock, or an input may be unreadable.",
    };
    const outcome =
      removedPaths.length > 0
        ? `Confirmed removals: ${removedPaths.map((path) => JSON.stringify(path)).join(", ")}.`
        : "No removals were confirmed.";
    super(
      `${reasons[opts.reason]} ${outcome} ${opts.recovery ?? LEGACY_CLEANUP_RECOVERY}`
    );
    this.removedPaths = removedPaths;
    this.reason = opts.reason;
  }
}

function legacyCleanupChanged(): LegacyEnvCleanupError {
  return new LegacyEnvCleanupError({ reason: "changed" });
}

async function assertLegacyCleanupReceipts(opts: {
  readonly paths: readonly string[];
  readonly context: LegacyEnvCleanupContext;
}): Promise<void> {
  for (const path of new Set([
    ...opts.paths,
    ...opts.context.receipts.map((entry) => entry.path),
  ])) {
    if (!(await pathExists(path))) {
      continue;
    }
    const receipt = opts.context.receipts.find((entry) => entry.path === path);
    if (!(receipt && (await legacyEnvCleanupReceiptMatches(receipt)))) {
      throw legacyCleanupChanged();
    }
  }
}

/** Re-evaluate delivery without provisioning keys, including during read-only previews. */
async function assertLegacyCleanupDelivery(opts: {
  readonly projectRoot: string;
  readonly paths: readonly string[];
  readonly context: LegacyEnvCleanupContext;
}): Promise<void> {
  const context = {
    ...opts.context,
    serviceNames: await discoverComposeServiceNames({
      composeFile: resolve(opts.context.projectDir, PROJECT_COMPOSE_FILENAME),
    }),
  };
  const resolved = new Map<string | null, ProjectEnvResolvedConfig>();
  const preserves = async (
    key: string,
    value: string,
    envName: string | null
  ) => {
    let modern = resolved.get(envName);
    if (!modern) {
      modern =
        (await resolveProjectEnvConfig({
          ...context,
          projectRoot: opts.projectRoot,
          envName,
        })) ?? undefined;
      if (!modern) {
        throw legacyCleanupChanged();
      }
      resolved.set(envName, modern);
    }
    const scopes = context.contract.vars.find((entry) => entry.key === key)
      ?.services ?? ["global"];
    for (const scope of scopes.length > 0 ? scopes : ["global"]) {
      let actual: string | undefined;
      try {
        actual = selectProjectEnvValues({
          resolved: modern,
          scopeName: scope.trim() || "global",
        })[key];
      } catch {
        throw legacyCleanupChanged();
      }
      if (actual !== value) {
        throw legacyCleanupChanged();
      }
    }
  };
  const references = await inspectLegacyComposeEnvFileReferences({
    projectDir: context.projectDir,
    composeFile: resolve(context.projectDir, PROJECT_COMPOSE_FILENAME),
  });
  const contractSelected = opts.paths.includes(
    resolve(context.projectDir, PROJECT_ENV_CONTRACT_FILENAME)
  );
  for (const envName of [null, ...context.overlayNames]) {
    const path = resolveEnvFilePath({
      projectDir: context.projectDir,
      envName,
    });
    if (opts.paths.includes(path) && (await pathExists(path))) {
      if (references.some((entry) => entry.resolvedPath === path)) {
        throw legacyCleanupChanged();
      }
      for (const [key, value] of Object.entries(
        await readLegacyDotenvCleanupEntries({ path })
      )) {
        await preserves(key, value, envName);
      }
    }
    if (contractSelected || (envName === null && opts.paths.includes(path))) {
      const legacy = await resolveHackEnv({
        ...context,
        envName,
        allowKeyProvisioning: false,
      });
      if (contractSelected) {
        for (const entry of legacy.values) {
          if (entry.value !== null) {
            await preserves(entry.key, entry.value, envName);
          }
        }
      }
      if (envName === null && opts.paths.includes(path)) {
        const interpolated = await composeInterpolatedServiceOnlyKeys({
          projectDir: context.projectDir,
          resolvedValues: legacy.values,
        });
        const entries = await readLegacyDotenvCleanupEntries({ path });
        if (Object.keys(entries).some((key) => interpolated.has(key))) {
          throw legacyCleanupChanged();
        }
      }
    }
  }
  if (
    !(
      context.store &&
      opts.paths.some(
        (path) =>
          path === context.store?.path || path === context.store?.keyPath
      )
    )
  ) {
    return;
  }
  if (!(await pathExists(context.store.path))) {
    return;
  }
  if (!opts.paths.includes(context.store.path)) {
    throw legacyCleanupChanged();
  }
  const listing = await listFileSecretStoreEntries(context);
  if (
    listing.storePath !== context.store.path ||
    listing.kind !== "listed" ||
    listing.foreignEntryCount > 0
  ) {
    throw legacyCleanupChanged();
  }
  for (const [storeKey, value] of listing.ownEntries) {
    const parsed = parseStoreOverlayKey(storeKey);
    await preserves(parsed?.key ?? storeKey, value, parsed?.envName ?? null);
  }
}

/**
 * Drops the encrypted secret store pointer from `hack.config.json` once
 * doctor's cleanup has removed the store it names (`removed`). The migration
 * keeps the pointer while the store exists, so a declined or failed removal
 * leaves it in place; a `cloud` backend, which reads the pointer, keeps it.
 * Returns whether the config changed.
 */
export async function dropRemovedLegacySecretStorePointer(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly projectName: string;
  readonly removed: readonly string[];
}): Promise<boolean> {
  if (opts.removed.length === 0) {
    return false;
  }
  const plan = await planLegacyProjectConfigChanges({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
  });
  if (!plan.secretStorePointer) {
    return false;
  }
  const { storePath } = await listFileSecretStoreEntries({
    projectName: opts.projectName,
    projectDir: opts.projectDir,
  });
  if (!opts.removed.includes(storePath) || (await pathExists(storePath))) {
    return false;
  }
  const migrated = await migrateLegacyProjectConfig({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    keepStorePointer: false,
  });
  return migrated.changed;
}

/** Prepare the exact pointer repair before an explicit cleanup starts. No writes. */
export async function prepareLegacyEnvCleanupConfig(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
}): Promise<{
  readonly path: string;
  readonly text: string;
  readonly mode: number;
} | null> {
  const path = resolve(opts.projectDir, PROJECT_CONFIG_FILENAME);
  const existing = await readReplaceablePrivateFile({
    path,
    directories: [],
    refusal: legacyCleanupChanged,
  });
  if (!existing) {
    return null;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(existing.text);
  } catch {
    throw legacyCleanupChanged();
  }
  if (!isRecord(parsed)) {
    throw legacyCleanupChanged();
  }
  const normalized = normalizeLegacyProjectTopLevelConfig({
    parsed,
    projectRoot: opts.projectRoot,
    keepStorePointer: false,
  });
  return normalized.changed
    ? {
        path,
        text: `${JSON.stringify(normalized.config, null, 2)}\n`,
        mode: existing.mode & 0o777,
      }
    : null;
}

async function discoverLegacyOverlayNames(opts: {
  readonly projectDir: string;
  readonly includeSymlinks: boolean;
}): Promise<readonly string[]> {
  const names = new Set<string>();
  const entries = await readdir(opts.projectDir, { withFileTypes: true });
  for (const entry of entries) {
    if (!(entry.isFile() || (opts.includeSymlinks && entry.isSymbolicLink()))) {
      continue;
    }
    if (!entry.name.startsWith(`${PROJECT_ENV_FILENAME}.`)) {
      continue;
    }
    const envName = entry.name.slice(`${PROJECT_ENV_FILENAME}.`.length).trim();
    if (envName.length > 0) {
      names.add(envName);
    }
  }

  const defaultOverlay = await readProjectDefaultEnvConfig({
    projectDir: opts.projectDir,
  });
  if (defaultOverlay) {
    names.add(defaultOverlay);
  }

  return [...names].sort((left, right) => left.localeCompare(right));
}

function buildMigratedProjectEnvConfig(opts: {
  readonly environment: string;
  readonly values: ProjectEnvValuesByScope;
  /** The layer the values were sealed for; it carries the format and `id`. */
  readonly layer?: ProjectEnvConfig | null;
}): ProjectEnvConfig {
  const values =
    "global" in opts.values ? opts.values : { global: {}, ...opts.values };
  return opts.layer
    ? copyProjectEnvLayer(opts.layer, {
        environment: opts.environment,
        values,
      })
    : {
        version: PROJECT_ENV_CONFIG_VERSION,
        environment: opts.environment,
        secretsprovider: PROJECT_ENV_SECRETS_PROVIDER,
        values,
      };
}

/**
 * The empty layer migrated secrets are sealed for at `path`. Under a v2 key
 * it is format 2 with a fresh `id`; under a legacy key (or none) it is the
 * plain format-1 layer.
 */
function migratedSecretLayer(opts: {
  readonly path: string;
  readonly environment: string;
  readonly keyText: string | null;
}): ProjectEnvConfig {
  // Migrated secrets go to shared layers.
  const layer = labelProjectEnvLayer(
    defaultProjectEnvConfig({ environment: opts.environment }),
    opts.path,
    false
  );
  return opts.keyText === null
    ? layer
    : projectEnvLayerForSecretWrite(layer, opts.keyText);
}

/** A migrated shared layer: its secrets sealed for `path` in the key's format. */
function buildMigratedSecretConfig(opts: {
  readonly path: string;
  readonly environment: string;
  readonly resolvedValues: Parameters<
    typeof buildMigratedValues
  >[0]["resolvedValues"];
  readonly baseValues: ReadonlyMap<string, string | null> | null;
  readonly keyText: string | null;
}): ProjectEnvConfig {
  const layer = migratedSecretLayer(opts);
  const values = buildMigratedValues({ ...opts, layer });
  return buildMigratedProjectEnvConfig({
    environment: opts.environment,
    values,
    layer: hasSecretEntries({ config: copyProjectEnvLayer(layer, { values }) })
      ? layer
      : null,
  });
}

function buildMigratedValues(opts: {
  readonly resolvedValues: readonly {
    readonly key: string;
    readonly value: string | null;
    readonly source: "plain_env" | "keychain";
    readonly services: readonly string[] | null;
  }[];
  readonly baseValues: ReadonlyMap<string, string | null> | null;
  readonly keyText: string | null;
  /** The layer secrets are sealed for; needed when `keyText` is a v2 key. */
  readonly layer?: ProjectEnvConfig | null;
}): ProjectEnvValuesByScope {
  const values: ProjectEnvValuesByScope = {
    global: {},
  };

  for (const valueState of opts.resolvedValues) {
    if (valueState.value === null) {
      continue;
    }
    if (
      opts.baseValues &&
      opts.baseValues.get(valueState.key) === valueState.value
    ) {
      continue;
    }
    const scopes =
      valueState.services && valueState.services.length > 0
        ? valueState.services
        : ["global"];
    for (const scope of scopes) {
      const normalizedScope = scope.trim().length > 0 ? scope : "global";
      const scopeValues = values[normalizedScope] ?? {};
      scopeValues[valueState.key] =
        valueState.source === "keychain"
          ? {
              secure: encryptProjectEnvValue({
                plaintext: valueState.value,
                keyText:
                  opts.keyText ??
                  (() => {
                    throw new Error(
                      "Missing project env key for secret migration."
                    );
                  })(),
                context: projectEnvValueContext(
                  opts.layer,
                  normalizedScope,
                  valueState.key
                ),
              }),
            }
          : valueState.value;
      values[normalizedScope] = scopeValues;
    }
  }

  return values;
}

/** Cleanup requires readable contents, even when legacy resolution treated a read failure as absence. */
async function readLegacyDotenvCleanupEntries(opts: {
  readonly path: string;
}): Promise<Readonly<Record<string, string>>> {
  const source = await readOptionalTextFile(opts.path);
  if (source.kind !== "text") {
    throw new ClosedCliError(
      `Refusing legacy env cleanup: could not read ${opts.path}. No legacy files were removed; env layers may already have been written. Check read access before cleaning up manually (values omitted).`
    );
  }
  return parseDotEnv(source.text);
}

/**
 * Keys from the base `.hack/.env` that the contract migration moves only into
 * service scopes and that Compose may interpolate. Compose reads `.hack/.env`
 * from its project directory for interpolation on its own, while Hack passes
 * Compose only global values under their own names, so after the migration
 * that file is the only interpolation source for these keys.
 *
 * A key counts when its name appears anywhere in the Compose file or another
 * `env_file` it names (Compose expands variables there too), or when it is one
 * of Compose's own `COMPOSE_*` settings. Matching the name anywhere keeps the
 * file more often than it must, which is the safe direction. When the Compose
 * input can't be fully read here (an unreadable file, not one YAML document, or
 * an input {@link uncheckableComposeEnvInputs} names, such as `include`,
 * `extends` or an `env_file` path with a variable), every service-only key
 * counts. Key names only.
 */
async function composeInterpolatedServiceOnlyKeys(opts: {
  readonly projectDir: string;
  readonly resolvedValues: readonly {
    readonly key: string;
    readonly value: string | null;
    readonly services: readonly string[] | null;
  }[];
}): Promise<ReadonlySet<string>> {
  // Mirrors buildMigratedValues: no services, or a blank or `global` entry, reaches the global scope.
  const serviceOnly = opts.resolvedValues
    .filter(
      (entry) =>
        entry.value !== null &&
        entry.services !== null &&
        entry.services.length > 0 &&
        entry.services.every(
          (scope) => scope.trim().length > 0 && scope !== "global"
        )
    )
    .map((entry) => entry.key);
  if (serviceOnly.length === 0) {
    return new Set();
  }
  const composeFile = resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME);
  const composeRead = await readOptionalTextFile(composeFile);
  if (composeRead.kind === "absent") {
    return new Set();
  }
  const parsed =
    composeRead.kind === "text" ? await readComposeFile({ composeFile }) : null;
  if (composeRead.kind !== "text" || parsed === null) {
    return composeRead.kind === "text" && composeRead.text.trim().length === 0
      ? new Set()
      : new Set(serviceOnly);
  }
  const services = getRecord(parsed, "services") ?? {};
  const otherEnvFileText = await composeOtherEnvFileText({
    projectDir: opts.projectDir,
    services,
  });
  if (
    otherEnvFileText === null ||
    uncheckableComposeEnvInputs({
      projectDir: opts.projectDir,
      composeText: composeRead.text,
      parsed,
      services,
    }).length > 0
  ) {
    return new Set(serviceOnly);
  }
  const searchText = `${composeRead.text}\n${otherEnvFileText}`;
  return new Set(
    serviceOnly.filter(
      // Keys match PROJECT_ENV_KEY_PATTERN, so they are safe in a pattern.
      (key) =>
        COMPOSE_OWN_KEY_PATTERN.test(key) ||
        new RegExp(`(?<![A-Za-z0-9_])${key}(?![A-Za-z0-9_])`).test(searchText)
    )
  );
}

/** Why a legacy dotenv file must stay after its values were migrated, or null when it may go. */
function retainLegacyEnvFile(opts: {
  readonly path: string;
  readonly entries: Readonly<Record<string, string>>;
  readonly delivered: ReadonlyMap<string, string | null>;
  readonly interpolated: ReadonlySet<string> | undefined;
}): RetainedLegacyEnvFile | null {
  const undelivered = Object.entries(opts.entries)
    .filter(([key, value]) => opts.delivered.get(key) !== value)
    .map(([key]) => key)
    .sort();
  if (undelivered.length > 0) {
    return { path: opts.path, keys: undelivered, reason: "undelivered" };
  }
  const interpolated = Object.keys(opts.entries)
    .filter((key) => opts.interpolated?.has(key) === true)
    .sort();
  if (interpolated.length > 0) {
    return {
      path: opts.path,
      keys: interpolated,
      reason: "compose_interpolation",
    };
  }
  return null;
}

export async function collectLegacyProjectEnvCleanupCandidates(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
  readonly materialize: boolean;
  readonly deliveredValues: ReadonlyMap<
    string,
    ReadonlyMap<string, string | null>
  >;
  readonly configCleanupCandidates: readonly string[];
  readonly composeEnvFileReferences: readonly LegacyComposeEnvFileReference[];
  /**
   * Per legacy file, keys Compose still reads from that file for
   * interpolation that no env layer delivers to it. A file that sets one is
   * kept even when env layers hold all its values.
   */
  readonly composeInterpolatedKeys?: ReadonlyMap<string, ReadonlySet<string>>;
}): Promise<{
  readonly allowed: readonly string[];
  readonly blocked: readonly string[];
  readonly retainedEnvFiles: readonly RetainedLegacyEnvFile[];
}> {
  const candidates = new Set<string>();
  candidates.add(resolve(opts.projectDir, PROJECT_ENV_CONTRACT_FILENAME));
  if (!opts.materialize) {
    candidates.add(resolve(opts.projectDir, PROJECT_ENV_FILENAME));
  }
  for (const overlayName of opts.overlayNames) {
    candidates.add(
      resolve(opts.projectDir, `${PROJECT_ENV_FILENAME}.${overlayName}`)
    );
  }
  for (const path of opts.configCleanupCandidates) {
    candidates.add(path);
  }

  const blockedPaths = new Set(
    opts.composeEnvFileReferences.map((reference) => reference.resolvedPath)
  );
  const liveInputs = await legacyCleanupLiveInputs(opts);
  const retainedEnvFiles: RetainedLegacyEnvFile[] = [];
  const allowed: string[] = [];
  const blocked: string[] = [];
  for (const path of candidates) {
    if (await legacyCleanupIsLiveInput({ path, live: liveInputs })) {
      continue;
    }
    if (await pathExists(path)) {
      // Value retention is independent of Compose references: repairing Compose
      // must never promote a file holding undelivered values into cleanup.
      const delivered = opts.deliveredValues.get(path);
      if (delivered) {
        const retained = retainLegacyEnvFile({
          path,
          entries: await readLegacyDotenvCleanupEntries({ path }),
          delivered,
          interpolated: opts.composeInterpolatedKeys?.get(path),
        });
        if (retained) {
          retainedEnvFiles.push(retained);
          continue;
        }
      }
      if (blockedPaths.has(path)) {
        blocked.push(path);
      } else {
        allowed.push(path);
      }
    }
  }
  return {
    retainedEnvFiles,
    allowed: allowed.sort((left, right) => left.localeCompare(right)),
    blocked: blocked.sort((left, right) => left.localeCompare(right)),
  };
}

async function migrateLegacyProjectConfig(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  /** See {@link normalizeLegacyProjectSecretsConfig}. */
  readonly keepStorePointer: boolean;
}): Promise<{
  readonly changed: boolean;
  readonly cleanupCandidates: readonly string[];
}> {
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  await assertLegacyProjectInputFamily({ projectRoot: opts.projectRoot });
  const configPath = resolve(opts.projectDir, PROJECT_CONFIG_FILENAME);
  const text = await readTextFile(configPath);
  if (text === null) {
    return { changed: false, cleanupCandidates: [] };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return { changed: false, cleanupCandidates: [] };
  }
  if (!isRecord(parsed)) {
    return { changed: false, cleanupCandidates: [] };
  }

  const topLevel = normalizeLegacyProjectTopLevelConfig({
    parsed,
    projectRoot: opts.projectRoot,
    keepStorePointer: opts.keepStorePointer,
  });

  if (!topLevel.changed) {
    return {
      changed: false,
      cleanupCandidates: topLevel.cleanupCandidates,
    };
  }

  const nextText = `${JSON.stringify(topLevel.config, null, 2)}\n`;
  await assertLegacyProjectDirectory({ projectDir: opts.projectDir });
  const result = await writeTextFileIfChanged(configPath, nextText);
  return {
    changed: result.changed,
    cleanupCandidates: topLevel.cleanupCandidates,
  };
}

function normalizeLegacyProjectTopLevelConfig(opts: {
  readonly parsed: Record<string, unknown>;
  readonly projectRoot: string;
  readonly keepStorePointer: boolean;
}): {
  readonly config: Record<string, unknown>;
  readonly changed: boolean;
  readonly cleanupCandidates: readonly string[];
} {
  const {
    defaultEnvConfig,
    env: envRaw,
    controlPlane: controlPlaneRaw,
    ...rest
  } = opts.parsed;

  let changed = false;
  const config: Record<string, unknown> = { ...rest };

  if (envRaw !== undefined) {
    config.env = envRaw;
  }

  const defaultOverlay =
    typeof defaultEnvConfig === "string" ? defaultEnvConfig : null;
  if (defaultOverlay) {
    config.env = normalizeLegacyProjectEnvOverlay({
      envRaw,
      defaultOverlay,
    });
    changed = true;
  } else if (defaultEnvConfig !== undefined) {
    changed = true;
  }

  const controlPlane = normalizeLegacyProjectControlPlaneConfig({
    controlPlaneRaw,
    projectRoot: opts.projectRoot,
    keepStorePointer: opts.keepStorePointer,
  });
  if (controlPlane.value !== undefined) {
    config.controlPlane = controlPlane.value;
  }
  if (controlPlane.changed) {
    changed = true;
  }

  return {
    config,
    changed,
    cleanupCandidates: controlPlane.cleanupCandidates,
  };
}

function normalizeLegacyProjectEnvOverlay(opts: {
  readonly envRaw: unknown;
  readonly defaultOverlay: string;
}): Record<string, unknown> {
  const env = isRecord(opts.envRaw) ? { ...opts.envRaw } : {};
  if (getString(env, "defaultOverlay") !== opts.defaultOverlay) {
    env.defaultOverlay = opts.defaultOverlay;
  }
  return env;
}

function normalizeLegacyProjectControlPlaneConfig(opts: {
  readonly controlPlaneRaw: unknown;
  readonly projectRoot: string;
  readonly keepStorePointer: boolean;
}): {
  readonly value: Record<string, unknown> | undefined;
  readonly changed: boolean;
  readonly cleanupCandidates: readonly string[];
} {
  if (!isRecord(opts.controlPlaneRaw)) {
    return {
      value: undefined,
      changed: false,
      cleanupCandidates: [],
    };
  }

  const { secrets: secretsRaw, ...rest } = opts.controlPlaneRaw;
  const secrets = normalizeLegacyProjectSecretsConfig({
    secretsRaw,
    projectRoot: opts.projectRoot,
    keepStorePointer: opts.keepStorePointer,
  });

  const value: Record<string, unknown> = { ...rest };
  if (secrets.value !== undefined) {
    value.secrets = secrets.value;
  }

  return {
    value: Object.keys(value).length > 0 ? value : undefined,
    changed: secrets.changed,
    cleanupCandidates: secrets.cleanupCandidates,
  };
}

/**
 * Rewrites a project's legacy `controlPlane.secrets` for env layers. Legacy
 * keys are dropped, except the encrypted store pointer (`encryptedFile`, and
 * `backend: encrypted_file`) while `keepStorePointer` is set: the migration
 * keeps a store that still exists, so its entries stay readable through the
 * secret store without hand edits, and drops the pointer only once doctor's
 * cleanup has removed the store ({@link dropRemovedLegacySecretStorePointer}).
 * The `cloud` shim reads `encryptedFile` too, so with `backend: cloud` the
 * pointer always stays and its store and key file are never cleanup
 * candidates.
 */
function normalizeLegacyProjectSecretsConfig(opts: {
  readonly secretsRaw: unknown;
  readonly projectRoot: string;
  readonly keepStorePointer: boolean;
}): {
  readonly value: Record<string, unknown> | undefined;
  readonly changed: boolean;
  readonly cleanupCandidates: readonly string[];
} {
  if (!isRecord(opts.secretsRaw)) {
    return {
      value: undefined,
      changed: false,
      cleanupCandidates: [],
    };
  }

  const backend = getString(opts.secretsRaw, "backend");
  const cleanupCandidates =
    backend === "cloud"
      ? []
      : collectLegacyEncryptedBackendCleanupCandidates({
          secretsRaw: opts.secretsRaw,
          projectRoot: opts.projectRoot,
        });
  const keepPointer = opts.keepStorePointer || backend === "cloud";
  const encryptedFileRaw = opts.secretsRaw.encryptedFile;
  const allowEnvAuthRefs = opts.secretsRaw.allowEnvAuthRefs;
  const cloud = normalizeLegacyProjectSecretsCloudConfig({
    cloudRaw: opts.secretsRaw.cloud,
  });

  const value: Record<string, unknown> = {};
  if (allowEnvAuthRefs === false) {
    value.allowEnvAuthRefs = false;
  }
  if (backend === "cloud" || (keepPointer && backend === "encrypted_file")) {
    value.backend = backend;
  }
  if (keepPointer && isRecord(encryptedFileRaw)) {
    value.encryptedFile = { ...encryptedFileRaw };
  }
  if (cloud !== undefined) {
    value.cloud = cloud;
  }

  const changed =
    "storePlaintextInBackend" in opts.secretsRaw ||
    ("encryptedFile" in opts.secretsRaw &&
      !(keepPointer && isRecord(encryptedFileRaw))) ||
    (backend === "encrypted_file" && !keepPointer) ||
    allowEnvAuthRefs === true ||
    (isRecord(opts.secretsRaw.cloud) && cloud === undefined);

  return {
    value: Object.keys(value).length > 0 ? value : undefined,
    changed,
    cleanupCandidates,
  };
}

function normalizeLegacyProjectSecretsCloudConfig(opts: {
  readonly cloudRaw: unknown;
}): Record<string, unknown> | undefined {
  if (!isRecord(opts.cloudRaw)) {
    return undefined;
  }

  const cloudProvider = getString(opts.cloudRaw, "provider");
  const cloudProject = getString(opts.cloudRaw, "project");
  const cloudSecretPrefix = getString(opts.cloudRaw, "secretPrefix");
  if (!(cloudProvider || cloudProject) && cloudSecretPrefix === "hack") {
    return undefined;
  }

  return { ...opts.cloudRaw };
}

function collectLegacyEncryptedBackendCleanupCandidates(opts: {
  readonly secretsRaw: Record<string, unknown>;
  readonly projectRoot: string;
}): readonly string[] {
  const candidates = new Set<string>();
  const encryptedFileRaw = opts.secretsRaw.encryptedFile;
  if (!isRecord(encryptedFileRaw)) {
    return [];
  }

  const pathValue = getString(encryptedFileRaw, "path");
  const keyPathValue = getString(encryptedFileRaw, "keyPath");
  if (pathValue) {
    addProjectLocalCleanupCandidate({
      projectRoot: opts.projectRoot,
      path: resolveConfiguredProjectPath({
        projectRoot: opts.projectRoot,
        configuredPath: pathValue,
      }),
      target: candidates,
    });
  }
  if (keyPathValue) {
    addProjectLocalCleanupCandidate({
      projectRoot: opts.projectRoot,
      path: resolveConfiguredProjectPath({
        projectRoot: opts.projectRoot,
        configuredPath: keyPathValue,
      }),
      target: candidates,
    });
  }

  return [...candidates].sort((left, right) => left.localeCompare(right));
}

/**
 * Read-only preview for `hack upgrade snapshot` (HACK-2189): the legacy
 * overlays a migration of this project would convert into env layers, from
 * the migration's own selection (files plus overlays only the secret store
 * holds). Writes and provisions nothing, and returns names only. When the
 * contract is absent or the migration would refuse, the file-discovered
 * overlays (what an undeclared-dotenv migration converts).
 */
/**
 * Read-only (HACK-2189): the overlays a migration of this project finds
 * without its secret store: `.env.<name>` files and the configured default
 * overlay, exactly as the migration discovers them. Empty when the
 * directory cannot be read.
 */
export async function discoverLegacyMigrationOverlays(opts: {
  readonly projectDir: string;
}): Promise<readonly string[]> {
  return await discoverLegacyOverlayNames({
    projectDir: opts.projectDir,
    includeSymlinks: false,
  }).catch(() => [] as string[]);
}

/**
 * Read-only: every overlay a legacy (dotenv) project's `hack up` could have
 * selected, the same inputs its startup reads: `.hack/.env.<name>` files,
 * the configured default overlay, and overlays that only the encrypted file
 * secret store holds values for (contract keys stored in the backend).
 * `complete` is false when those inputs cannot all be listed (an unreadable
 * project directory or contract, a secret store that cannot be listed, such
 * as the keychain, or store entries no overlay name can carry): a caller
 * that must know the selection then cannot rule an overlay out. Names only;
 * never values.
 */
export async function listLegacyStartupOverlays(opts: {
  readonly projectDir: string;
  readonly projectName: string;
}): Promise<{ readonly names: readonly string[]; readonly complete: boolean }> {
  let discovered: readonly string[];
  try {
    discovered = await discoverLegacyOverlayNames({
      projectDir: opts.projectDir,
      includeSymlinks: false,
    });
  } catch {
    return { names: [], complete: false };
  }
  const contract = await readHackEnvContract({ projectDir: opts.projectDir });
  if (!contract.exists) {
    return { names: discovered, complete: true };
  }
  if (contract.parseError !== undefined) {
    return { names: discovered, complete: false };
  }
  const { storePlaintextInBackend } = await readHackEnvRuntimeConfig({
    projectDir: opts.projectDir,
  });
  const storeBacked = contract.contract.vars.some(
    (entry) => entry.source === "keychain" || storePlaintextInBackend
  );
  if (!storeBacked) {
    return { names: discovered, complete: true };
  }
  try {
    const listing = await listFileSecretStoreEntries({
      projectName: opts.projectName,
      projectDir: opts.projectDir,
    });
    if (listing.kind !== "listed") {
      return { names: discovered, complete: false };
    }
    return {
      names: withStoreOnlyLegacyOverlays({
        discovered,
        contract: contract.contract,
        storePlaintextInBackend,
        listing,
      }),
      complete: true,
    };
  } catch {
    return { names: discovered, complete: false };
  }
}

export async function previewLegacyMigrationOverlayNames(opts: {
  readonly projectDir: string;
  readonly projectName: string;
}): Promise<readonly string[]> {
  const discovered = await discoverLegacyOverlayNames({
    projectDir: opts.projectDir,
    includeSymlinks: false,
  }).catch(() => [] as string[]);
  const contract = await readHackEnvContract({ projectDir: opts.projectDir });
  if (!contract.exists || contract.parseError !== undefined) {
    return discovered;
  }
  try {
    return (
      await selectContractMigrationOverlays({
        projectDir: opts.projectDir,
        projectName: opts.projectName,
        contract: contract.contract,
        composeRepairFollows: true,
      })
    ).overlayNames;
  } catch {
    return discovered;
  }
}

/**
 * The legacy overlays a contract migration converts, checked before anything is
 * written or any key material can be provisioned:
 * - Discovered overlays are regular files only, plus the configured default
 *   overlay and overlays the secret store alone holds. A link that remains (the
 *   base file, or a configured default overlay) refuses wherever it points: a
 *   repository's symlink must not pull another file's values into this
 *   project's env layers, even one in .hack such as a machine-local .env.local.
 * - A legacy file that exists but can't be read refuses (`E_PERMISSION`): the
 *   contract read takes it for an empty one, which would migrate it without its
 *   values and then offer it for cleanup. A missing file still reads as empty.
 * - Compose must keep the values it loads from those files.
 * The secret-store listing is read-only and is also what later decides whether
 * the store may be offered for cleanup.
 */
async function selectContractMigrationOverlays(opts: {
  readonly projectDir: string;
  readonly projectName: string;
  readonly contract: HackEnvContract;
  readonly composeRepairFollows: boolean | undefined;
}): Promise<{
  readonly overlayNames: readonly string[];
  readonly secretStoreListing: FileSecretStoreListing;
}> {
  const secretStoreListing = await listFileSecretStoreEntries({
    projectName: opts.projectName,
    projectDir: opts.projectDir,
  });
  const overlayNames = withStoreOnlyLegacyOverlays({
    discovered: await discoverLegacyOverlayNames({
      projectDir: opts.projectDir,
      includeSymlinks: false,
    }),
    contract: opts.contract,
    storePlaintextInBackend: (
      await readHackEnvRuntimeConfig({ projectDir: opts.projectDir })
    ).storePlaintextInBackend,
    listing: secretStoreListing,
  });
  await assertNoLegacyDotenvLinks({
    projectDir: opts.projectDir,
    overlayNames,
  });
  for (const envName of [null, ...overlayNames]) {
    await readLegacyDotenvText({
      path: resolveEnvFilePath({ projectDir: opts.projectDir, envName }),
    });
  }
  await assertContractComposeOverlaysKeepValues({
    projectDir: opts.projectDir,
    overlayNames,
    contractKeys: new Set(opts.contract.vars.map((entry) => entry.key)),
    composeRepairFollows: opts.composeRepairFollows === true,
  });
  return { overlayNames, secretStoreListing };
}

/**
 * Splits a secret-store key named by `resolveEnvSecretKey` for an overlay
 * (`env.<overlay>.<KEY>`). Contract keys have no dots, so the last dot ends the
 * overlay name. Null for a base key.
 */
function parseStoreOverlayKey(
  storeKey: string
): { readonly envName: string; readonly key: string } | null {
  const prefix = "env.";
  const last = storeKey.lastIndexOf(".");
  if (!storeKey.startsWith(prefix) || last <= prefix.length) {
    return null;
  }
  return {
    envName: storeKey.slice(prefix.length, last),
    key: storeKey.slice(last + 1),
  };
}

/**
 * Adds the overlays a contract migration knows only from the encrypted secret
 * store: `hack env set KEY --secret --env <name>` wrote `env.<name>.KEY` there
 * without creating `.hack/.env.<name>`, so a list built from files alone would
 * leave that value in no layer. Only keys the contract reads from the store
 * count. A name that can't be an env layer name refuses before any write,
 * counting the names instead of quoting them.
 */
function withStoreOnlyLegacyOverlays(opts: {
  readonly discovered: readonly string[];
  readonly contract: HackEnvContract;
  readonly storePlaintextInBackend: boolean;
  readonly listing: FileSecretStoreListing;
}): readonly string[] {
  if (opts.listing.kind !== "listed") {
    return opts.discovered;
  }
  const storeKeys = new Set(
    opts.contract.vars
      .filter(
        (entry) => entry.source === "keychain" || opts.storePlaintextInBackend
      )
      .map((entry) => entry.key)
  );
  const names = new Set(opts.discovered);
  const unusable = new Set<string>();
  for (const storeKey of opts.listing.ownEntries.keys()) {
    const parsed = parseStoreOverlayKey(storeKey);
    if (
      parsed === null ||
      !storeKeys.has(parsed.key) ||
      names.has(parsed.envName)
    ) {
      continue;
    }
    if (
      NATIVE_ENV_OVERLAY_PATTERN.test(parsed.envName) &&
      !isReservedLegacyOverlayName(parsed.envName)
    ) {
      names.add(parsed.envName);
    } else {
      unusable.add(parsed.envName);
    }
  }
  if (unusable.size > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `the encrypted secret store holds contract values for ${countLabel({ count: unusable.size, noun: "overlay" })} whose name can't be an env layer name (lowercase letters, digits and single dashes, not default or local), so those values would reach no layer. Set them again under a valid overlay name with \`hack env set KEY --secret --env <name>\` and remove the old entries, then retry.`,
    });
  }
  return [...names].sort((left, right) => left.localeCompare(right));
}

/**
 * Refuses a contract migration that would change what a Compose service
 * receives from a legacy overlay it lists in `env_file`. After the migration
 * Hack delivers the layers a launch without `--env` selects, which outrank
 * `env_file`, so an overlay that isn't `env.defaultOverlay` would lose the
 * values it sets differently from `.hack/.env`; and the layers let the default
 * overlay win over `.hack/.env` whatever the `env_file` order. Only contract
 * keys move to layers, so only they are compared, unless the Compose repair
 * that removes the `env_file` entries follows, which drops every key. Names
 * files, services and keys, never values.
 */
async function assertContractComposeOverlaysKeepValues(opts: {
  readonly projectDir: string;
  readonly overlayNames: readonly string[];
  readonly contractKeys: ReadonlySet<string>;
  readonly composeRepairFollows: boolean;
}): Promise<void> {
  const legacyValues = new Map<string | null, Record<string, string>>();
  for (const envName of [null, ...opts.overlayNames]) {
    const entries = await readLegacyDotenvFile({
      path: resolveEnvFilePath({ projectDir: opts.projectDir, envName }),
    });
    legacyValues.set(
      envName,
      opts.composeRepairFollows
        ? entries
        : Object.fromEntries(
            Object.entries(entries).filter(([key]) =>
              opts.contractKeys.has(key)
            )
          )
    );
  }
  await assertComposeOverlaysStaySelected({
    projectDir: opts.projectDir,
    overlayNames: opts.overlayNames,
    legacyValues,
  });
  const parsed = await readComposeFile({
    composeFile: resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME),
  });
  if (parsed === null) {
    return;
  }
  const orderConflicts = composeLegacyEnvFileOrderConflicts({
    projectDir: opts.projectDir,
    services: getRecord(parsed, "services") ?? {},
    legacyValues,
    defaultOverlay: await readProjectDefaultEnvConfig({
      projectDir: opts.projectDir,
    }),
  });
  if (orderConflicts.length > 0) {
    throw new LegacyDotenvMigrationRefusalError({
      code: "E_CONFIG_INVALID",
      reason: `the order of Compose env_file gives ${orderConflicts.join(", ")} a different value from the migrated layers, where the default overlay wins over .hack/.env. List .env before the overlay, or make the files agree, then retry.`,
    });
  }
}

/**
 * Keeps a configured encrypted secret store, and its key file, out of cleanup
 * unless env layers now deliver every entry it holds. The store is removable
 * only when it was listed, every entry of this project matches what the
 * layers deliver for its env, and no other project has entries in it. The key
 * file is removable only when no store that needs it stays behind. Kept files
 * are reported with key names, never values.
 */
async function retainLegacySecretStoreFiles(opts: {
  readonly candidates: readonly string[];
  readonly listing: FileSecretStoreListing;
  readonly deliveredByEnv: ReadonlyMap<
    string | null,
    ReadonlyMap<string, string | null>
  >;
}): Promise<{
  readonly candidates: readonly string[];
  readonly retained: readonly RetainedLegacyEnvFile[];
}> {
  const { storePath, keyPath } = opts.listing;
  const storeIsCandidate = opts.candidates.includes(storePath);
  const keyIsCandidate =
    keyPath !== storePath && opts.candidates.includes(keyPath);
  if (!(storeIsCandidate || keyIsCandidate)) {
    return { candidates: opts.candidates, retained: [] };
  }
  const retained: RetainedLegacyEnvFile[] = [];
  const keptStore = storeIsCandidate
    ? await secretStoreRetention({
        listing: opts.listing,
        deliveredByEnv: opts.deliveredByEnv,
      })
    : null;
  if (keptStore !== null) {
    retained.push(keptStore);
  }
  const storeStays =
    (keptStore !== null || !storeIsCandidate) && (await pathExists(storePath));
  const keepKey = keyIsCandidate && storeStays;
  if (keepKey && (await pathExists(keyPath))) {
    retained.push({
      path: keyPath,
      keys: [],
      reason: "secret_store_key",
      storePath,
    });
  }
  return {
    candidates: opts.candidates.filter(
      (path) =>
        !(
          (path === storePath && keptStore !== null) ||
          (path === keyPath && keepKey)
        )
    ),
    retained,
  };
}

/** Why a configured encrypted store must be kept, or null when nothing in it would be lost. */
async function secretStoreRetention(opts: {
  readonly listing: FileSecretStoreListing;
  readonly deliveredByEnv: ReadonlyMap<
    string | null,
    ReadonlyMap<string, string | null>
  >;
}): Promise<RetainedLegacyEnvFile | null> {
  const path = opts.listing.storePath;
  if (opts.listing.kind === "inactive") {
    // The keychain backend doesn't read this store, and it isn't opened here.
    const read = await readOptionalTextFile(path);
    return read.kind === "absent" ||
      (read.kind === "text" && read.text.length === 0)
      ? null
      : { path, keys: [], reason: "secret_store_unlisted" };
  }
  if (opts.listing.kind === "unreadable") {
    return { path, keys: [], reason: "secret_store_unlisted" };
  }
  const undelivered: string[] = [];
  for (const [storeKey, value] of opts.listing.ownEntries) {
    const parsed = parseStoreOverlayKey(storeKey);
    const delivered =
      parsed !== null && opts.deliveredByEnv.has(parsed.envName)
        ? opts.deliveredByEnv.get(parsed.envName)?.get(parsed.key)
        : opts.deliveredByEnv.get(null)?.get(storeKey);
    if (delivered !== value) {
      undelivered.push(storeKey);
    }
  }
  if (undelivered.length > 0) {
    return {
      path,
      keys: undelivered.sort((left, right) => left.localeCompare(right)),
      reason: "undelivered",
    };
  }
  if (opts.listing.foreignEntryCount > 0) {
    return { path, keys: [], reason: "secret_store_shared" };
  }
  return null;
}

function resolveConfiguredProjectPath(opts: {
  readonly projectRoot: string;
  readonly configuredPath: string;
}): string {
  const raw = opts.configuredPath.trim();
  if (raw === "~") {
    return resolveUserHomeDir();
  }
  if (raw.startsWith("~/")) {
    return resolve(resolveUserHomeDir(), raw.slice(2));
  }
  if (raw.startsWith("/")) {
    return raw;
  }
  return resolve(opts.projectRoot, raw);
}

function addProjectLocalCleanupCandidate(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly target: Set<string>;
}): void {
  const projectRoot = resolve(opts.projectRoot);
  const candidate = resolve(opts.path);
  if (candidate === projectRoot || candidate.startsWith(`${projectRoot}/`)) {
    opts.target.add(candidate);
  }
}

/**
 * Splits a `KEY` or `scope.KEY` argument for `hack env set`, `unset` and
 * `explain`. Every refusal is a fixed, value-free `ClosedCliError`, so the CLI
 * prints it as one line under every logger and never echoes the argument.
 */
export function parseProjectEnvTarget(input: {
  readonly keyOrPath: string;
  readonly scopeOverride?: string | undefined;
}): {
  readonly scope: string;
  readonly key: string;
} {
  const trimmed = input.keyOrPath.trim();
  if (trimmed.length === 0) {
    throw new ClosedCliError("Env key is required.");
  }
  // Refuse `KEY=value` before any dotted-scope split, so no fragment of the
  // value can reach a scope or key error. Every refusal below is fixed text.
  if (trimmed.includes("=")) {
    throw new ClosedCliError(ENV_KEY_ASSIGNMENT_MESSAGE);
  }

  const dotIndex = trimmed.lastIndexOf(".");
  if (dotIndex > 0) {
    if (input.scopeOverride) {
      throw new ClosedCliError(
        "Do not combine dotted scope syntax with --service."
      );
    }
    const scope = trimmed.slice(0, dotIndex).trim();
    const key = trimmed.slice(dotIndex + 1).trim();
    assertValidProjectEnvScopeName({ scopeName: scope });
    if (!PROJECT_ENV_KEY_PATTERN.test(key)) {
      throw new ClosedCliError(ENV_KEY_INVALID_MESSAGE);
    }
    return { scope, key };
  }

  if (!PROJECT_ENV_KEY_PATTERN.test(trimmed)) {
    throw new ClosedCliError(ENV_KEY_INVALID_MESSAGE);
  }
  return {
    scope: assertValidProjectEnvScopeName({
      scopeName: input.scopeOverride,
    }),
    key: trimmed,
  };
}

export async function readMaterializedProjectEnv(opts: {
  readonly projectDir: string;
}): Promise<Record<string, string>> {
  const envPath = resolve(opts.projectDir, PROJECT_ENV_FILENAME);
  const text = await readTextFile(envPath);
  return text ? parseDotEnv(text) : {};
}
