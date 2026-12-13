import { dirname, relative, resolve } from "node:path";
import { confirm, isCancel, password, select, text } from "@clack/prompts";
import { YAML } from "bun";
import type {
  AnyCommandSpec,
  CliContext,
  CommandHandlerFor,
} from "../cli/command.ts";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import {
  assertLegacyEnvScope,
  parseApplyServiceOption,
  parseEnvGetArguments,
  parseEnvScopeOption,
  parseExecutionScopeOptions,
  parseMaterializeScopeOption,
} from "../cli/env-arguments.ts";
import { resolveRequestedEnvName } from "../cli/env-selection.ts";
import {
  optBranch,
  optEnv,
  optJson,
  optPath,
  optProject,
} from "../cli/options.ts";
import {
  parseProjectSelectorOption,
  resolveRegisteredProjectOption,
} from "../cli/project-selector.ts";
import { readControlPlaneConfig } from "../control-plane/sdk/config.ts";
import {
  ClosedCliError,
  emitCliResult,
  HackCliError,
} from "../lib/cli-result.ts";
import { updateGlobalConfig } from "../lib/config.ts";
import { resolveGlobalConfigPath } from "../lib/config-paths.ts";
import { parseDotEnv } from "../lib/env.ts";
import {
  parseEnvHydrateInputFormat,
  readEnvHydrateInput,
} from "../lib/env-hydrate-input.ts";
import { reportLooseEnvLayerModes } from "../lib/env-layer-modes.ts";
import {
  assertEnvMigrationFinished,
  migrateLegacyEnvForCommand as migrateLegacyProjectEnv,
} from "../lib/env-migration.ts";
import {
  assertEnvValueStdinUsage,
  readEnvValueFromStdin,
} from "../lib/env-value-stdin.ts";
import { readTextFile } from "../lib/fs.ts";
import { ensureHackGitInfoExclude } from "../lib/git-info-exclude.ts";
import { isRecord } from "../lib/guards.ts";
import { resolveHackInvocation } from "../lib/hack-cli.ts";
import type {
  HackEnvStorageSummary,
  HackEnvValueState,
} from "../lib/hack-env.ts";
import {
  readHackEnvContract,
  readHackEnvRuntimeConfig,
  removeDotEnvKey,
  resolveEnvFilePath,
  resolveEnvSecretKey,
  resolveHackEnv,
  resolveHackEnvValue,
  selectHackEnvValues,
  upsertDotEnvValue,
  validateHackEnvMutationSource,
} from "../lib/hack-env.ts";
import {
  describeBackendStrategyStatus,
  describeEnvAggregateStatusForJson,
  describeValueStorageForJson as describeValueStorageForJsonShape,
  serializeEnvClassificationForJson,
  serializeEnvStorageForJson as serializeEnvStorageForJsonShape,
} from "../lib/hack-env-status.ts";
import { resolveUserHomeDir } from "../lib/home-dir.ts";
import { runObservedHostCommand } from "../lib/host-command-observation.ts";
import {
  canPrompt,
  confirmSafe,
  requireInteractive,
} from "../lib/interactivity.ts";
import { isKeychainDisabled } from "../lib/keychain.ts";
import { appendHackHostTrustEnvironment } from "../lib/local-ca.ts";
import { MACHINE_SCHEMAS, machineSuccess } from "../lib/machine-output.ts";
import { MissingProjectContextError } from "../lib/missing-project-error.ts";
import { readNativeConfigInput } from "../lib/native-config-compiler.ts";
import type { ProjectContext } from "../lib/project.ts";
import {
  buildProjectContext,
  defaultProjectSlugFromPath,
  findProjectContext,
  parseEnvConfigSelection,
  resolveEffectiveProjectName,
  sanitizeBranchSlug,
  sanitizeProjectSlug,
} from "../lib/project.ts";
import {
  assertMachineLocalFileGitPrivate,
  assertProjectEnvLayerPaths,
  assertValidProjectEnvScopeName,
  createProjectEnvOverlay,
  describeUnmigratedLegacyDotenv,
  discoverComposeServiceNames,
  ENV_KEY_INVALID_MESSAGE,
  findUnmigratedLegacyDotenv,
  finishImplicitLegacyEnvMigration,
  hasUnmigratedLegacyDotenv,
  hydrateProjectEnvLocalLayer,
  isProjectEnvReference,
  listProjectEnvOverlays,
  listProjectEnvPlaintextEntries,
  materializeProjectEnv,
  PROJECT_ENV_OVERLAY_NAME_INVALID_MESSAGE,
  type ProjectEnvExternalMode,
  type ProjectEnvKeySource,
  type ProjectEnvKeyState,
  type ProjectEnvOverlayEntry,
  ProjectEnvOverlayExistsError,
  type ProjectEnvResolvedMetadata,
  ProjectEnvSourceUnavailableError,
  parseProjectEnvTarget,
  probeProjectEnvKey,
  projectEnvConfigExists,
  projectEnvConfigExistsForMutation,
  protectProjectEnvEntries,
  readMaterializedProjectEnv,
  resolveProjectEnvConfig,
  resolveProjectEnvForTarget,
  resolveProjectEnvMetadata,
  resolveProjectEnvMetadataWithPlaintext,
  resolveProjectEnvValue,
  selectProjectEnvMetadata,
  selectProjectEnvValues,
  selectProjectEnvValuesForExecutionTarget,
  setProjectEnvReference,
  setProjectEnvValue,
  unsetProjectEnvValue,
} from "../lib/project-env-config.ts";
import {
  parseProjectEnvKeyOverride,
  runWithProjectEnvKeyOverride,
} from "../lib/project-env-key-override.ts";
import {
  discoverProjectInputs,
  inspectProjectInputsAtRoot,
} from "../lib/project-input-selection.ts";
import {
  readProjectsRegistry,
  selectRegisteredProjectByName,
} from "../lib/projects-registry.ts";
import {
  ProjectEnvSourceFailedError,
  resolveExternalEnvReferences,
} from "../lib/secret-source-resolution.ts";
import {
  SECRET_SOURCE_PROVIDERS,
  secretSourceProviderFor,
} from "../lib/secret-sources.ts";
import {
  formatSecretStoreDescriptor,
  provisionEncryptedFileKey,
  resolveSecretStore,
} from "../lib/secret-store.ts";
import { fixProjectEnvFilePerms } from "../lib/secrets-hygiene.ts";
import { run } from "../lib/shell.ts";
import { CONTAINER_ONLY_HOSTS, HOST_LOOPBACK } from "../lib/vetted-env.ts";
import { display } from "../ui/display.ts";
import { logger, setLoggerBackendOverride } from "../ui/logger.ts";
import { envMigrateCommand } from "./env-migrate.ts";
import { hostPsCommand } from "./host-ps.ts";

const optShowSecrets = defineOption({
  name: "showSecrets",
  type: "boolean",
  long: "--show-secrets",
  description: "Alias for --show-values (interactive terminal only)",
} as const);

const optSecret = defineOption({
  name: "secret",
  type: "boolean",
  long: "--secret",
  description: "Store value as an encrypted secure entry",
} as const);

const optShowValues = defineOption({
  name: "showValues",
  type: "boolean",
  long: "--show-values",
  description: "Reveal resolved values only in an interactive terminal",
} as const);

const optPlaintextValues = defineOption({
  name: "plaintextValues",
  type: "boolean",
  long: "--plaintext-values",
  description:
    "With --json, include values of plaintext entries only; secret values are never included (safe for pipes)",
} as const);

const optKeyFile = defineOption({
  name: "keyFile",
  type: "string",
  long: "--key-file",
  valueHint: "<path>",
  description:
    "Use this project env key file for this run instead of key discovery (pass a path, never the key)",
} as const);

const optKeyEnv = defineOption({
  name: "keyEnv",
  type: "string",
  long: "--key-env",
  valueHint: "<NAME>",
  description:
    "Use the key held by the environment variable NAME for this run instead of key discovery (pass the NAME, never the key)",
} as const);

const optAllowSecretArgv = defineOption({
  name: "allowSecretArgv",
  type: "boolean",
  long: "--allow-secret-argv",
  description:
    "Accept a secret value passed as an argument without the shell-history warning",
} as const);

const optValueStdin = defineOption({
  name: "valueStdin",
  type: "boolean",
  long: "--value-stdin",
  description:
    "Read the value from piped stdin (max 64 KiB, one trailing newline stripped) so it never appears in argv or shell history",
} as const);

const optRef = defineOption({
  name: "ref",
  type: "boolean",
  long: "--ref",
  description:
    "Store the value as a reference to a secret in an outside secret store, such as op://vault/item/field, instead of as a value. Checks the form only; contacts no provider",
} as const);

const optLocal = defineOption({
  name: "local",
  type: "boolean",
  long: "--local",
  description:
    "Write to the worktree-local env override file instead of the shared repo env file",
} as const);

const DEFAULT_ENCRYPTED_FILE_STORE_PATH = "~/.hack/secrets.enc.json";
const DEFAULT_ENCRYPTED_FILE_KEY_PATH = "~/.hack/secrets-file.key";
const LEGACY_RELATIVE_ENCRYPTED_FILE_STORE_PATH = ".hack-secrets.enc.json";
const LEGACY_RELATIVE_ENCRYPTED_FILE_KEY_PATH = ".hack-secrets-file.key";
const HOST_ENV_TARGET_VALUES = ["host", "compose"] as const;
const HOST_KEY_PATTERN = /(?:^|_)?(HOST|HOSTNAME)$/;
const URL_LIKE_KEY_PATTERN = /(?:^DATABASE_URL$|(?:^|_)(URL|URI|DSN)$)/;
const URL_LIKE_VALUE_PATTERN =
  /^(?<prefix>[a-z][a-z0-9+.-]*:\/\/(?:[^@/?#]+@)?)(?<host>[^:/?#]+)(?<suffix>.*)$/i;

const optService = defineOption({
  name: "service",
  type: "string",
  long: "--service",
  valueHint: "<global|service>",
  description: "Target scope (global or a discovered service name)",
} as const);

const optScope = defineOption({
  name: "scope",
  type: "string",
  long: "--scope",
  valueHint: "<global|service>",
  description:
    "Resolve values for one env scope while still running the command on the host",
} as const);

/**
 * `host exec` and `host shell` call the env scope `--scope`; every `hack env`
 * command calls it `--service`. Both names work on the host commands
 * (HACK-2938), so a command copied from `env exec` runs as typed.
 */
const optHostService = defineOption({
  ...optService,
  description: "Same as --scope: the name `hack env` commands use",
} as const);

/** The scope from `--scope` or `--service`; both at once must agree. */
export function hostScopeName(options: {
  readonly scope?: string;
  readonly service?: string;
}): string | undefined {
  if (
    options.scope !== undefined &&
    options.service !== undefined &&
    options.scope !== options.service
  ) {
    throw new CliUsageError(
      "--scope and --service name the same env scope; pass one of them."
    );
  }
  return options.scope ?? options.service;
}

const optTarget = defineOption({
  name: "target",
  type: "string",
  long: "--target",
  valueHint: "<host|compose>",
  description:
    "Env view for host commands (default: host rewrites container-oriented addresses for local host execution)",
} as const);

const optShellCommand = defineOption({
  name: "shellCommand",
  type: "string",
  long: "--shell",
  valueHint: "<command>",
  description:
    "Run a shell command string via /bin/sh -lc after env injection so `$VAR` expansion happens inside the child shell",
} as const);

const optHostTimeout = defineOption({
  name: "timeout",
  type: "number",
  long: "--timeout",
  valueHint: "<seconds>",
  description:
    "Bound a non-TTY host command; terminate its process group and return 124 on expiry",
} as const);
const optHostLifetime = defineOption({
  name: "lifetime",
  type: "string",
  long: "--lifetime",
  valueHint: "<command|persistent>",
  description:
    "Declare intended lifetime for diagnostics (default: command; does not detach)",
} as const);

const MODERN_ENV_STATUS_CLASSIFICATION = {
  trust_model: "repo_managed_env_config",
  custody: "repo_tracked_env_config",
  portability: "portable_with_out_of_band_key",
  shared_state: "repo_managed_overlay",
} as const;
const MODERN_LOCAL_PLAINTEXT_CLASSIFICATION = {
  trust_model: "compatibility_output",
  custody: "local_plaintext_file",
  portability: "local_only",
  shared_state: "compatibility_only",
} as const;
/**
 * An external secret reference: the layer holds a pointer, the value stays
 * with the provider, and no project key takes part.
 */
const MODERN_EXTERNAL_REFERENCE_CLASSIFICATION = {
  trust_model: "external_secret_reference",
  custody: "external_secret_provider",
  portability: "portable_with_provider_access",
  shared_state: "repo_managed_overlay",
} as const;
/** How one listed row is held: by a provider, under the project key, or as plain text. */
function modernEnvRowClassification(opts: {
  readonly external: boolean;
  readonly secret: boolean;
}):
  | typeof MODERN_EXTERNAL_REFERENCE_CLASSIFICATION
  | typeof MODERN_ENV_STATUS_CLASSIFICATION
  | typeof MODERN_LOCAL_PLAINTEXT_CLASSIFICATION {
  if (opts.external) {
    return MODERN_EXTERNAL_REFERENCE_CLASSIFICATION;
  }
  return opts.secret
    ? MODERN_ENV_STATUS_CLASSIFICATION
    : MODERN_LOCAL_PLAINTEXT_CLASSIFICATION;
}

/** What `--show-values` prints for a row; a reference is shown by provider, never resolved. */
function shownModernEnvValue(opts: {
  readonly external: { readonly provider: string } | undefined;
  readonly value: string | undefined;
}): string {
  return opts.external
    ? `<external:${opts.external.provider}>`
    : (opts.value ?? "");
}

const MODERN_LOCAL_SECRET_CLASSIFICATION = {
  trust_model: "local_secret_key",
  custody: "local_secret_key",
  portability: "local_only",
  shared_state: "local_only",
} as const;

const listSpec = defineCommand({
  name: "list",
  summary: "List env names, scopes, layers and set state",
  group: "Project",
  options: [
    optPath,
    optProject,
    optEnv,
    optJson,
    optShowValues,
    optShowSecrets,
    optPlaintextValues,
    optService,
    optKeyFile,
    optKeyEnv,
  ],
  positionals: [],
  subcommands: [],
} as const);

const getSpec = defineCommand({
  name: "get",
  summary: "Print one resolved env value without an added newline",
  description:
    "Read one global or service value without starting a runtime. Empty values succeed; missing values fail. Omit --env to use the configured default, or use --env default for base layers. Plaintext is written only to stdout; errors go to stderr.",
  group: "Project",
  options: [optPath, optProject, optEnv, optService, optKeyFile, optKeyEnv],
  positionals: [{ name: "key", required: true }],
  subcommands: [],
  sensitiveOutputError:
    "Unable to read env value. Check the key, arguments, project env configuration, and key/backend access. Use hack env get --help for usage.",
} as const);

const protectSpec = defineCommand({
  name: "protect",
  summary:
    "List plaintext keys, or encrypt chosen keys in their existing layers",
  description:
    "With no keys, list names, scopes and layers only. With keys, encrypt each matching plaintext entry in this checkout without moving it. An unqualified key selects every scope; scope.KEY or --service selects one scope. Omit --env to cover all overlays. Files commit independently, so retry after a partial failure.",
  group: "Project",
  options: [optPath, optProject, optEnv, optService, optJson],
  positionals: [{ name: "keys", required: false, multiple: true }],
  subcommands: [],
} as const);

const fixPermsSpec = defineCommand({
  name: "fix-perms",
  summary: "Tighten permissions on project env files to 0600",
  description:
    "Set mode 0600 on group/other-readable machine-local env layers, plaintext .hack/.env* files, and generated env/override files in .hack/ owned by the current user. Changes file permissions only and leaves file contents, .gitignore, symlinks, and adoption-pinned overrides untouched.",
  group: "Project",
  options: [optPath, optProject, optJson],
  positionals: [],
  subcommands: [],
} as const);

const explainSpec = defineCommand({
  name: "explain",
  summary: "Explain a resolved env value without revealing it",
  group: "Diagnostics",
  options: [optPath, optProject, optEnv, optJson, optService, optTarget],
  positionals: [{ name: "key", required: true }],
  subcommands: [],
} as const);

const applySpec = defineCommand({
  name: "apply",
  summary: "Recreate services with their resolved env",
  group: "Project",
  options: [optPath, optProject, optBranch, optEnv, optJson, optService],
  positionals: [],
  subcommands: [],
} as const);

const addSpec = defineCommand({
  name: "add",
  summary: "Add or update an env value",
  description:
    "Non-secret values may be passed as arguments. For secrets, pipe the value with --value-stdin (for example `<secret-source> | hack env add API_TOKEN --secret --value-stdin`) or omit the value in a terminal to use the hidden prompt, so the value never appears in argv, shell history, or process listings.",
  group: "Project",
  options: [
    optPath,
    optProject,
    optEnv,
    optSecret,
    optAllowSecretArgv,
    optValueStdin,
    optLocal,
    optService,
    optKeyFile,
    optKeyEnv,
  ],
  positionals: [
    { name: "key", required: false },
    { name: "value", required: false },
  ],
  subcommands: [],
} as const);

const setSpec = defineCommand({
  name: "set",
  summary: "Alias for env add",
  description:
    "Same value rules as `hack env add`: pipe secrets with --value-stdin or use the hidden prompt instead of passing them as arguments. With --ref, `hack env set --ref KEY=<reference>` stores a reference to a secret in an outside secret store instead of a value.",
  group: "Project",
  options: [
    optPath,
    optProject,
    optEnv,
    optSecret,
    optRef,
    optAllowSecretArgv,
    optValueStdin,
    optLocal,
    optService,
    optKeyFile,
    optKeyEnv,
  ],
  positionals: [
    { name: "key", required: false },
    { name: "value", required: false },
  ],
  subcommands: [],
} as const);

const optHydrateFile = defineOption({
  name: "file",
  type: "string",
  long: "--file",
  valueHint: "<path>",
  description:
    "Read entries from this file (or a pipe such as <(producer)) instead of stdin",
} as const);

const optHydrateFormat = defineOption({
  name: "format",
  type: "string",
  long: "--format",
  valueHint: "<env|json>",
  description:
    "Input format: KEY=value lines (env, default) or one JSON object of string values (json)",
} as const);

const hydrateSpec = defineCommand({
  name: "hydrate",
  summary: "Import many values into the machine-local env layer at once",
  description:
    "Reads KEY=value entries from piped stdin or --file (never from arguments) and writes them, in one atomic commit, to the worktree-local env file (`hack.env.local.yaml`, or `hack.env.<overlay>.local.yaml` with --env). Tracked env files are never written. Repeating an import with the same values changes nothing; other local entries are kept. Values are never printed.",
  group: "Project",
  options: [
    optPath,
    optProject,
    optEnv,
    optJson,
    optSecret,
    optService,
    optHydrateFile,
    optHydrateFormat,
  ],
  positionals: [],
  subcommands: [],
} as const);

const materializeSpec = defineCommand({
  name: "materialize",
  summary: "Write a compatibility .env file from the selected overlay",
  group: "Project",
  options: [optPath, optProject, optEnv, optService],
  positionals: [],
  subcommands: [],
} as const);

const execSpec = defineCommand({
  name: "exec",
  summary: "Run a host command with project env injected",
  group: "Project",
  description:
    'Inject the selected Hack env overlay directly into a one-off host command without materializing .hack/.env. To inspect a value, prefer `printenv KEY` or `sh -lc \'printf "%s\\n" "$KEY"\'`; `echo $KEY` expands in your current shell before Hack injects env.',
  options: [
    optPath,
    optProject,
    optEnv,
    optService,
    optTarget,
    optShellCommand,
    optHostTimeout,
    optHostLifetime,
  ],
  positionals: [
    { name: "command", required: false, multiple: true, passthrough: true },
  ],
  subcommands: [],
} as const);

const shellSpec = defineCommand({
  name: "shell",
  summary: "Open a host shell with project env injected",
  group: "Project",
  description:
    "Start an interactive host shell with the selected Hack env overlay injected into the process environment.",
  options: [optPath, optProject, optEnv, optService, optTarget],
  positionals: [],
  subcommands: [],
} as const);

const hostExecSpec = defineCommand({
  name: "exec",
  summary: "Run a host command with project env injected",
  group: "Project",
  description:
    'Run a one-off command on the host with the selected Hack env overlay injected. Use --scope when you want service-scoped values without running inside that service container. To inspect a value, prefer `printenv KEY` or `sh -lc \'printf "%s\\n" "$KEY"\'`; `echo $KEY` expands in your current shell before Hack injects env.',
  options: [
    optPath,
    optProject,
    optEnv,
    optScope,
    optHostService,
    optTarget,
    optShellCommand,
    optHostTimeout,
    optHostLifetime,
  ],
  positionals: [
    { name: "command", required: false, multiple: true, passthrough: true },
  ],
  subcommands: [],
} as const);

const hostShellSpec = defineCommand({
  name: "shell",
  summary: "Open a host shell with project env injected",
  group: "Project",
  description:
    "Start an interactive host shell with the selected Hack env overlay injected. Use --scope when you want service-scoped values without running inside that service container.",
  options: [optPath, optProject, optEnv, optScope, optHostService, optTarget],
  positionals: [],
  subcommands: [],
} as const);

const unsetSpec = defineCommand({
  name: "unset",
  summary: "Remove an env value from the canonical config",
  group: "Project",
  options: [optPath, optProject, optEnv, optLocal, optService],
  positionals: [{ name: "key", required: false }],
  subcommands: [],
} as const);

const optProvider = defineOption({
  name: "provider",
  type: "string",
  long: "--provider",
  valueHint: "<aws|gcp|azure|vault>",
  description: "Cloud secret provider when backend is cloud",
} as const);

const optStorePath = defineOption({
  name: "storePath",
  type: "string",
  long: "--store-path",
  valueHint: "<path>",
  description: "Encrypted file path when backend is encrypted_file",
} as const);

const optKeyPath = defineOption({
  name: "keyPath",
  type: "string",
  long: "--key-path",
  valueHint: "<path>",
  description: "Stable key file path when backend is encrypted_file",
} as const);

const optProvisionKey = defineOption({
  name: "provisionKey",
  type: "boolean",
  long: "--provision-key",
  description: "Provision a stable key file for encrypted_file backend",
} as const);

const optSecretProject = defineOption({
  name: "secretProject",
  type: "string",
  long: "--secret-project",
  valueHint: "<id>",
  description: "Optional cloud project/account identifier",
} as const);

const optSecretPrefix = defineOption({
  name: "secretPrefix",
  type: "string",
  long: "--secret-prefix",
  valueHint: "<prefix>",
  description: "Optional cloud secret name prefix",
} as const);

const backendSpec = defineCommand({
  name: "backend",
  summary: "Manage env/secret storage backend strategy",
  group: "Project",
  options: [],
  positionals: [],
  subcommands: [],
} as const);

const backendStatusSpec = defineCommand({
  name: "status",
  summary: "Show configured env/secret backend strategy",
  group: "Project",
  options: [optJson],
  positionals: [],
  subcommands: [],
} as const);

const backendUseSpec = defineCommand({
  name: "use",
  summary: "Select env/secret backend strategy",
  group: "Project",
  options: [
    optProvider,
    optStorePath,
    optKeyPath,
    optProvisionKey,
    optSecretProject,
    optSecretPrefix,
    optJson,
  ],
  positionals: [{ name: "backend", required: true }],
  subcommands: [],
} as const);

const ENV_KEY_PATTERN = /^[A-Z_][A-Z0-9_]*$/;
const SECRET_BACKEND_VALUES = ["keychain", "encrypted_file", "cloud"] as const;
const CLOUD_PROVIDER_VALUES = ["aws", "gcp", "azure", "vault"] as const;
const ENCRYPTED_FILE_KEY_ENV = "HACK_SECRETS_FILE_KEY";

function describeLocalSecretsForDisplay(input: {
  readonly storage: HackEnvStorageSummary["localSecrets"];
}): string {
  const descriptor = formatSecretStoreDescriptor({
    descriptor: input.storage,
  });
  if (input.storage.backend === "keychain") {
    return `${descriptor} (encrypted by the OS keychain; machine-local secret storage)`;
  }
  if (input.storage.backend === "encrypted_file") {
    return `${descriptor} (encrypted local file; machine-local secret storage)`;
  }
  return `${descriptor} (cloud shim today; values still land in a local encrypted file until provider-native transport ships)`;
}

function describePortableStateForDisplay(input: {
  readonly storage: HackEnvStorageSummary["portableState"];
}): string {
  return `${input.storage.status} (${input.storage.trustModel}) — ${input.storage.message}`;
}

function describeValueStorageForJson(input: {
  readonly value: Pick<HackEnvValueState, "source" | "resolvedFrom">;
  readonly storage: HackEnvStorageSummary;
}) {
  return describeValueStorageForJsonShape(input);
}

function describeValueStorageForDisplay(input: {
  readonly value: Pick<HackEnvValueState, "source" | "resolvedFrom">;
  readonly storage: HackEnvStorageSummary;
}): string {
  const storage = describeValueStorageForJson(input);
  if (storage.kind === "secret") {
    const providerSuffix =
      input.storage.localSecrets.backend === "cloud" &&
      input.storage.localSecrets.provider
        ? `:${input.storage.localSecrets.provider}`
        : "";
    const modeSuffix =
      input.storage.localSecrets.mode === "shim" ? " [shim]" : "";
    return `secret:${input.storage.localSecrets.backend}${providerSuffix}${modeSuffix}`;
  }

  if (storage.backend === "process_env") {
    return "plaintext:process_env";
  }

  if (input.value.resolvedFrom === "portable_backend") {
    const providerSuffix =
      input.storage.localSecrets.backend === "cloud" &&
      input.storage.localSecrets.provider
        ? `:${input.storage.localSecrets.provider}`
        : "";
    const modeSuffix =
      input.storage.localSecrets.mode === "shim" ? " [shim]" : "";
    return `plaintext:${input.storage.localSecrets.backend}${providerSuffix}${modeSuffix} [bundle]`;
  }

  return "plaintext:.hack/.env";
}

function describeBackendTrustStatus(input: {
  readonly backend: (typeof SECRET_BACKEND_VALUES)[number];
  readonly provider?: string | null;
  readonly storePlaintextInBackend: boolean;
}) {
  return describeBackendStrategyStatus(input);
}

function isSecretBackend(
  value: string
): value is (typeof SECRET_BACKEND_VALUES)[number] {
  return SECRET_BACKEND_VALUES.includes(
    value as (typeof SECRET_BACKEND_VALUES)[number]
  );
}

function isCloudProvider(
  value: string
): value is (typeof CLOUD_PROVIDER_VALUES)[number] {
  return CLOUD_PROVIDER_VALUES.includes(
    value as (typeof CLOUD_PROVIDER_VALUES)[number]
  );
}

async function persistBackendSelection(input: {
  readonly backend: (typeof SECRET_BACKEND_VALUES)[number];
  readonly storePath?: string;
  readonly keyPath?: string;
  readonly provider?: string;
  readonly secretProject?: string;
  readonly secretPrefix?: string;
}): Promise<void> {
  await updateGlobalConfig({
    path: "controlPlane.secrets.backend",
    value: input.backend,
  });

  if (input.backend === "encrypted_file" && input.storePath) {
    await updateGlobalConfig({
      path: "controlPlane.secrets.encryptedFile.path",
      value: normalizeGlobalEncryptedFileConfigPath({
        configuredPath: input.storePath,
        defaultPath: DEFAULT_ENCRYPTED_FILE_STORE_PATH,
        legacyRelativePath: LEGACY_RELATIVE_ENCRYPTED_FILE_STORE_PATH,
      }),
    });
  }

  if (input.backend === "encrypted_file" && input.keyPath) {
    await updateGlobalConfig({
      path: "controlPlane.secrets.encryptedFile.keyPath",
      value: normalizeGlobalEncryptedFileConfigPath({
        configuredPath: input.keyPath,
        defaultPath: DEFAULT_ENCRYPTED_FILE_KEY_PATH,
        legacyRelativePath: LEGACY_RELATIVE_ENCRYPTED_FILE_KEY_PATH,
      }),
    });
  }

  if (input.backend !== "cloud" || !input.provider) {
    return;
  }

  await updateGlobalConfig({
    path: "controlPlane.secrets.cloud.provider",
    value: input.provider,
  });

  if (input.secretProject) {
    await updateGlobalConfig({
      path: "controlPlane.secrets.cloud.project",
      value: input.secretProject,
    });
  }

  if (input.secretPrefix) {
    await updateGlobalConfig({
      path: "controlPlane.secrets.cloud.secretPrefix",
      value: input.secretPrefix,
    });
  }
}

function normalizeGlobalEncryptedFileConfigPath(input: {
  readonly configuredPath: string;
  readonly defaultPath: string;
  readonly legacyRelativePath: string;
}): string {
  const raw = input.configuredPath.trim();
  if (raw.length === 0) {
    return raw;
  }
  if (raw === input.legacyRelativePath) {
    return input.defaultPath;
  }
  if (raw === "~" || raw.startsWith("~/") || raw.startsWith("/")) {
    return raw;
  }

  const home = resolveUserHomeDir();
  const globalConfigDir = dirname(resolveGlobalConfigPath());
  const resolvedPath = resolve(globalConfigDir, raw);
  if (home.length > 0 && resolvedPath.startsWith(`${home}/`)) {
    return `~/${relative(home, resolvedPath)}`;
  }
  return resolvedPath;
}

async function resolveProjectForEnv(opts: {
  readonly ctx: CliContext;
  readonly pathOpt: string | undefined;
  readonly projectOpt: string | undefined;
  readonly allowUnmigrated?: boolean;
}): Promise<ProjectContext> {
  if (opts.pathOpt && opts.projectOpt !== undefined) {
    throw new CliUsageError("Use either --path or --project (not both).");
  }

  if (opts.projectOpt !== undefined) {
    const registered =
      (await registeredNativeFormatEnvProject(opts.projectOpt)) ??
      (await resolveRegisteredProjectOption({
        projectOpt: opts.projectOpt,
      }));
    if (opts.allowUnmigrated !== true) {
      await assertEnvMigrationFinished(registered);
    }
    return registered;
  }

  const startDir = opts.pathOpt
    ? resolve(opts.ctx.cwd, opts.pathOpt)
    : opts.ctx.cwd;
  const project =
    (await nativeFormatEnvProject(startDir)) ??
    (await findProjectContext(startDir));
  if (!project) {
    throw new MissingProjectContextError();
  }
  if (opts.allowUnmigrated !== true) {
    await assertEnvMigrationFinished(project);
  }
  return project;
}

/**
 * Native-format projects keep the same env layers under `.hack/` as Compose
 * projects (the native engine reads them there), so env commands select them
 * too (HACK-2904). Their service names come from the native file.
 */
const nativeEnvProjects = new WeakMap<
  ProjectContext,
  { readonly nativeFile: string }
>();

/** `--project <name>`: a registered exact root that is native-format. */
async function registeredNativeFormatEnvProject(
  projectOpt: string
): Promise<ProjectContext | null> {
  const selector = parseProjectSelectorOption({ projectOpt });
  const match = selectRegisteredProjectByName({
    projects: (await readProjectsRegistry()).projects,
    name: selector.name,
  });
  if (!match) {
    return null;
  }
  const selected = await inspectProjectInputsAtRoot({
    projectRoot: match.repoRoot,
  });
  return selected.kind === "native" ? nativeEnvProject(selected) : null;
}

function nativeEnvProject(selected: {
  readonly projectRoot: string;
  readonly nativeFile: string;
}): ProjectContext {
  const project = buildProjectContext(selected.projectRoot, ".hack");
  nativeEnvProjects.set(project, { nativeFile: selected.nativeFile });
  return project;
}

async function nativeFormatEnvProject(
  startDir: string
): Promise<ProjectContext | null> {
  const selected = await discoverProjectInputs({ startDir });
  return selected?.kind === "native" ? nativeEnvProject(selected) : null;
}

async function resolveProjectName(project: ProjectContext): Promise<string> {
  const native = nativeEnvProjects.get(project);
  if (native) {
    const name = (await readNativeEnvDocument(native.nativeFile)).name;
    return typeof name === "string" && name.trim().length > 0
      ? sanitizeProjectSlug(name.trim())
      : defaultProjectSlugFromPath(project.projectRoot);
  }
  return await resolveEffectiveProjectName(project);
}

async function readNativeEnvDocument(
  nativeFile: string
): Promise<Record<string, unknown>> {
  const bytes = await readNativeConfigInput({ path: nativeFile });
  try {
    const parsed: unknown = JSON.parse(new TextDecoder().decode(bytes));
    return isRecord(parsed) ? parsed : {};
  } catch {
    // An unparsable native file is `hack config validate`'s to report; env
    // commands then know no service names and fall back to the folder name.
    return {};
  }
}

/** Service names for `--service`: Compose services, or a native file's declared workloads. */
async function envServiceNames(
  project: ProjectContext
): Promise<readonly string[]> {
  const native = nativeEnvProjects.get(project);
  if (!native) {
    return await discoverComposeServiceNames({
      composeFile: project.composeFile,
    });
  }
  const document = await readNativeEnvDocument(native.nativeFile);
  return [
    ...new Set([
      ...(isRecord(document.services) ? Object.keys(document.services) : []),
      ...(isRecord(document.jobs) ? Object.keys(document.jobs) : []),
    ]),
  ].sort((left, right) => left.localeCompare(right));
}

/**
 * Whether a mutation uses the YAML env layers. A native-format project has
 * no legacy `.hack/.env` or keychain path (the native engine reads only the
 * layers), so its mutations always use the layers; the locked layer
 * writer creates the default layer on the first one.
 */
async function envLayersForMutation(project: ProjectContext): Promise<boolean> {
  // The locked layer writer creates the default layer on the first write.
  if (nativeEnvProjects.has(project)) {
    return true;
  }
  return await projectEnvConfigExistsForMutation({
    projectDir: project.projectDir,
  });
}

async function resolveConfiguredSecretStore(input: {
  readonly project: ProjectContext;
  readonly projectName: string;
}) {
  try {
    return await resolveSecretStore({
      projectName: input.projectName,
      projectDir: input.project.projectDir,
    });
  } catch (error: unknown) {
    const message =
      error instanceof Error
        ? error.message
        : "Unable to resolve secret store.";
    throw new CliUsageError(message);
  }
}

/**
 * The legacy `.hack/.env` (or overlay) a set or unset rewrites holds
 * plaintext values, so it gets the machine-local git gate (HACK-2165): after
 * the same `info/exclude` repair the writer makes, a file git tracks, can't
 * report on, or does not ignore is refused before any value is written. A
 * file that does not exist yet is checked by name too.
 */
async function assertLegacyDotenvGitPrivate(opts: {
  readonly project: ProjectContext;
  readonly envFile: string;
}): Promise<void> {
  await ensureHackGitInfoExclude({ projectDir: opts.project.projectDir });
  await assertMachineLocalFileGitPrivate({
    projectRoot: opts.project.projectRoot,
    path: opts.envFile,
  });
}

async function loadModernProjectEnv(input: {
  readonly project: ProjectContext;
  readonly envName: string | null | undefined;
  /**
   * `omit` for a command that only shows env state (list, explain): an
   * external reference is listed and never resolved. A command that hands
   * values to a process leaves the default, which refuses.
   */
  readonly external?: ProjectEnvExternalMode;
}): Promise<Awaited<ReturnType<typeof resolveProjectEnvConfig>>> {
  const serviceNames = await envServiceNames(input.project);
  const resolved = await resolveProjectEnvConfig({
    projectRoot: input.project.projectRoot,
    projectDir: input.project.projectDir,
    envName: input.envName,
    serviceNames,
    external: input.external,
  });
  // After a successful read, so a refusal stays one line.
  await reportLooseEnvLayerModes({ projectDir: input.project.projectDir });
  return resolved;
}

/**
 * The environment for one process the user starts, in a project that holds
 * external references. Only the references that win for this one target are
 * resolved, all of them before anything is returned, so the caller has
 * started nothing if any of them cannot be supplied. A reference another
 * service holds is neither resolved nor a reason to refuse.
 */
async function resolveEnvInjectionWithReferences(input: {
  readonly project: ProjectContext;
  readonly envName: string | null | undefined;
  readonly serviceName: string | null;
  readonly target: (typeof HOST_ENV_TARGET_VALUES)[number];
}): Promise<{
  readonly env: Record<string, string>;
  readonly effectiveEnvName: string | null;
}> {
  const serviceNames = await envServiceNames(input.project);
  const resolved = await resolveProjectEnvForTarget({
    projectRoot: input.project.projectRoot,
    projectDir: input.project.projectDir,
    envName: input.envName,
    serviceNames,
    scopeName: input.serviceName,
    target: input.target,
    resolveReferences: async (references) =>
      await resolveExternalEnvReferences({
        projectRoot: input.project.projectRoot,
        references,
      }),
  });
  // After a successful read, so a refusal stays one line.
  await reportLooseEnvLayerModes({ projectDir: input.project.projectDir });
  if (!resolved) {
    throw new CliUsageError("Unable to resolve project env state.");
  }
  return {
    env: await adaptEnvForHostExecution({
      env: resolved.env,
      target: input.target,
      serviceNames,
    }),
    effectiveEnvName: resolved.effectiveEnvName,
  };
}

async function resolveEnvInjection(input: {
  readonly project: ProjectContext;
  readonly projectName: string;
  readonly envName: string | null | undefined;
  readonly serviceName: string | null;
  readonly target: (typeof HOST_ENV_TARGET_VALUES)[number];
}): Promise<{
  readonly env: Record<string, string>;
  readonly effectiveEnvName: string | null;
}> {
  await maybeMigrateLegacyProjectEnv({
    project: input.project,
    projectName: input.projectName,
    reason: "runtime",
  });

  let modern: Awaited<ReturnType<typeof loadModernProjectEnv>>;
  try {
    modern = await loadModernProjectEnv({
      project: input.project,
      envName: input.envName,
    });
  } catch (error: unknown) {
    if (!(error instanceof ProjectEnvSourceUnavailableError)) {
      throw error;
    }
    // Some variable in the project is an external reference. A project
    // without one never gets here and resolves exactly as before.
    return await resolveEnvInjectionWithReferences(input);
  }
  if (modern) {
    const serviceNames = await envServiceNames(input.project);
    const env = selectProjectEnvValuesForExecutionTarget({
      resolved: modern,
      scopeName: input.serviceName,
      target: input.target,
    });
    return {
      env: await adaptEnvForHostExecution({
        env,
        target: input.target,
        serviceNames,
      }),
      effectiveEnvName: modern.selection.effectiveEnv,
    };
  }

  const resolved = await loadResolvedEnvState({
    projectDir: input.project.projectDir,
    projectName: input.projectName,
    envName: input.envName,
  });
  if (!resolved) {
    throw new CliUsageError("Unable to resolve project env state.");
  }

  const serviceNames = await envServiceNames(input.project);
  return {
    env: await adaptEnvForHostExecution({
      env: selectHackEnvValues({
        resolved,
        serviceName: input.serviceName,
      }),
      target: input.target,
      serviceNames,
    }),
    effectiveEnvName: resolved.envSelection.effectiveEnv,
  };
}

function resolveHostEnvTarget(input: {
  readonly targetOption: string | undefined;
}): (typeof HOST_ENV_TARGET_VALUES)[number] {
  const target = input.targetOption?.trim() || "host";
  if (
    HOST_ENV_TARGET_VALUES.includes(
      target as (typeof HOST_ENV_TARGET_VALUES)[number]
    )
  ) {
    return target as (typeof HOST_ENV_TARGET_VALUES)[number];
  }
  // Fixed text: the rejected argument may be a pasted value.
  throw new CliUsageError(
    `Invalid --target value. Expected one of: ${HOST_ENV_TARGET_VALUES.join(", ")}.`
  );
}

function adaptEnvForHostExecution(input: {
  readonly env: Readonly<Record<string, string>>;
  readonly target: (typeof HOST_ENV_TARGET_VALUES)[number];
  readonly serviceNames: readonly string[];
}): Promise<Record<string, string>> {
  if (input.target === "host") {
    const composeServiceNames = new Set(input.serviceNames);
    const out: Record<string, string> = {};
    for (const [key, value] of Object.entries(input.env)) {
      out[key] = rewriteEnvValueForHostExecution({
        key,
        value,
        composeServiceNames,
      });
    }
    return appendHackHostTrustEnvironment(out);
  }

  return appendHackHostTrustEnvironment(input.env);
}

function rewriteEnvValueForHostExecution(input: {
  readonly key: string;
  readonly value: string;
  readonly composeServiceNames: ReadonlySet<string>;
}): string {
  const trimmedValue = input.value.trim();
  if (HOST_KEY_PATTERN.test(input.key)) {
    const rewrittenHost = rewriteHostTokenForHostExecution({
      value: trimmedValue,
      composeServiceNames: input.composeServiceNames,
    });
    if (rewrittenHost) {
      return rewrittenHost;
    }
  }

  if (URL_LIKE_KEY_PATTERN.test(input.key)) {
    const rewrittenUrl = rewriteUrlLikeValueForHostExecution({
      value: input.value,
      composeServiceNames: input.composeServiceNames,
    });
    if (rewrittenUrl) {
      return rewrittenUrl;
    }
  }

  return input.value;
}

function rewriteHostTokenForHostExecution(input: {
  readonly value: string;
  readonly composeServiceNames: ReadonlySet<string>;
}): string | null {
  if (CONTAINER_ONLY_HOSTS.has(input.value)) {
    return HOST_LOOPBACK;
  }
  if (input.composeServiceNames.has(input.value)) {
    return HOST_LOOPBACK;
  }
  return null;
}

function rewriteUrlLikeValueForHostExecution(input: {
  readonly value: string;
  readonly composeServiceNames: ReadonlySet<string>;
}): string | null {
  const match = URL_LIKE_VALUE_PATTERN.exec(input.value);
  const host = match?.groups?.host;
  const prefix = match?.groups?.prefix;
  const suffix = match?.groups?.suffix;
  if (!(host && prefix && suffix !== undefined)) {
    return null;
  }

  const rewrittenHost = rewriteHostTokenForHostExecution({
    value: host,
    composeServiceNames: input.composeServiceNames,
  });
  if (!rewrittenHost) {
    return null;
  }
  return `${prefix}${rewrittenHost}${suffix}`;
}

/**
 * @deprecated v2→v3 legacy `.env`→`hack.env` migration shim. Only fires for
 * projects that still carry a v2 env contract without the v3 config files.
 * The underlying migrator is `migrateLegacyProjectEnv` in
 * `src/lib/project-env-config.ts`.
 *
 * TODO(remove: v3.2): drop this migration path (and its callers in
 * project/doctor/session command flows) once v2 projects are no longer
 * supported.
 */
async function maybeMigrateLegacyProjectEnv(input: {
  readonly project: ProjectContext;
  readonly projectName: string;
  readonly reason: "mutation" | "runtime";
}): Promise<boolean> {
  // A native-format project's env is its layers; there is nothing to migrate.
  if (nativeEnvProjects.has(input.project)) {
    return false;
  }
  await assertEnvMigrationFinished(input.project);
  if (
    await projectEnvConfigExists({
      projectDir: input.project.projectDir,
    })
  ) {
    return false;
  }

  const contract = await readHackEnvContract({
    projectDir: input.project.projectDir,
  });
  if (!contract.exists) {
    return false;
  }

  const serviceNames = await envServiceNames(input.project);

  if (canPrompt() && input.reason === "runtime") {
    const ok = await confirm({
      message:
        "Legacy env format detected. Migrate to the new Hack env config files now?",
      initialValue: true,
    });
    if (isCancel(ok)) {
      throw new CliUsageError("Canceled.");
    }
    if (!ok) {
      return false;
    }
  }

  const migrated = await migrateLegacyProjectEnv({
    projectRoot: input.project.projectRoot,
    projectDir: input.project.projectDir,
    projectName: input.projectName,
    serviceNames,
    materialize: false,
  });
  const report = await finishImplicitLegacyEnvMigration({
    projectRoot: input.project.projectRoot,
    projectDir: input.project.projectDir,
    migrated,
  });
  for (const line of report.lines) {
    logger.info({ message: line });
  }
  return migrated.legacyDetected;
}

async function promptForEnvAddInput(input: {
  readonly project: ProjectContext;
  readonly envName: string | null | undefined;
}): Promise<{
  readonly secret: boolean;
  readonly scope: string;
  readonly key: string;
  readonly value: string;
}> {
  if (!canPrompt()) {
    requireInteractive({
      what: "hack env add needs a key and value",
      hint: "Pass the key as an argument and pipe the value on stdin: `<value-source> | hack env add <scope>/<KEY> --value-stdin` (add --secret for secrets). Non-secret values may also be passed as `hack env add <scope>/<KEY> <value>`; never pass secret values as arguments.",
    });
  }

  const secretChoice = await select({
    message: "Value kind:",
    options: [
      { label: "Plaintext", value: "plain" },
      { label: "Secret", value: "secret" },
    ],
  });
  if (isCancel(secretChoice)) {
    throw new CliUsageError("Canceled.");
  }

  const serviceNames = await envServiceNames(input.project);
  const scopeChoice = await select({
    message: "Target scope:",
    options: [
      { label: "global", value: "global" },
      ...serviceNames.map((service) => ({
        label: service,
        value: service,
      })),
      { label: "custom scope", value: "__custom__" },
    ],
  });
  if (isCancel(scopeChoice)) {
    throw new CliUsageError("Canceled.");
  }

  let scope = scopeChoice;
  if (scopeChoice === "__custom__") {
    const customScope = await text({
      message: "Custom scope name:",
      validate: (value) =>
        (value?.trim().length ?? 0) > 0 ? undefined : "Required",
    });
    if (isCancel(customScope)) {
      throw new CliUsageError("Canceled.");
    }
    scope = customScope.trim();
  }

  const key = await text({
    message: "Env key:",
    validate: (value) =>
      ENV_KEY_PATTERN.test(value?.trim() ?? "") ? undefined : "Invalid env key",
  });
  if (isCancel(key)) {
    throw new CliUsageError("Canceled.");
  }

  const valuePrompt =
    secretChoice === "secret"
      ? await password({
          message: "Secret value:",
          validate: (value) =>
            (value?.trim().length ?? 0) > 0 ? undefined : "Required",
        })
      : await text({
          message: "Value:",
          validate: (value) =>
            (value?.trim().length ?? 0) > 0 ? undefined : "Required",
        });
  if (isCancel(valuePrompt)) {
    throw new CliUsageError("Canceled.");
  }

  return {
    secret: secretChoice === "secret",
    scope,
    key: key.trim(),
    value: valuePrompt,
  };
}

const handleEnvGet: CommandHandlerFor<typeof getSpec> = async ({
  ctx,
  args,
}) => {
  const { key, scope } = parseEnvGetArguments({
    key: args.positionals.key,
    serviceName: args.options.service,
  });
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const envName = resolveRequestedEnvName({ envOption: args.options.env });
  const serviceNames = await envServiceNames(project);
  const modern = await resolveProjectEnvValue({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName,
    serviceNames,
    scope,
    key,
    // Only this key's reference is resolved, so an unrelated reference that
    // cannot be supplied does not block the read.
    resolveReference: async (entry) =>
      (
        await resolveExternalEnvReferences({
          projectRoot: project.projectRoot,
          references: [entry],
        })
      ).get(entry.key) ?? "",
  }).catch((error: unknown) => {
    if (
      error instanceof ProjectEnvSourceUnavailableError ||
      error instanceof ProjectEnvSourceFailedError
    ) {
      // This command's other failures share one fixed text. These name only
      // the variable, its provider and a fixed reason, and say what to do,
      // so they are reported as they are; stdout stays empty.
      return error;
    }
    throw error;
  });
  if (modern instanceof HackCliError) {
    process.stderr.write(`${modern.code}: ${modern.message}\n`);
    return 1;
  }
  const value =
    modern === null
      ? await resolveHackEnvValue({
          projectDir: project.projectDir,
          projectName: await resolveProjectName(project),
          envName,
          scope,
          key,
        })
      : modern.value;
  if (value === null) {
    process.stderr.write(
      "Env value is not set in the selected scope and overlay.\n"
    );
    return 1;
  }
  // This command is an explicit single-value disclosure. Do not log, decorate,
  // trim, materialize, or add a newline; empty values are successful zero bytes.
  process.stdout.write(value);
  return 0;
};

const handleEnvProtect: CommandHandlerFor<typeof protectSpec> = async ({
  ctx,
  args,
}) => {
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  if (!(await envLayersForMutation(project))) {
    throw new CliUsageError(
      "This command requires YAML env layers. Run hack doctor --migrate-env-config first."
    );
  }
  const envName =
    args.options.env === undefined
      ? undefined
      : resolveRequestedEnvName({ envOption: args.options.env });
  const targets = (args.positionals.keys ?? []).map((key) => {
    const target = parseProjectEnvTarget({
      keyOrPath: key,
      scopeOverride: args.options.service,
    });
    return {
      key: target.key,
      ...(args.options.service !== undefined || key.includes(".")
        ? { scope: target.scope }
        : {}),
    };
  });
  const options = {
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName,
  };
  const entries =
    targets.length > 0
      ? await protectProjectEnvEntries({ ...options, targets })
      : (await listProjectEnvPlaintextEntries(options)).filter(
          (entry) =>
            args.options.service === undefined ||
            entry.scope ===
              assertValidProjectEnvScopeName({
                scopeName: args.options.service,
              })
        );
  if (args.options.json) {
    process.stdout.write(
      `${JSON.stringify({ operation: targets.length > 0 ? "protect" : "inventory", entries }, null, 2)}\n`
    );
  } else {
    for (const entry of entries) {
      process.stdout.write(
        `${entry.key}\t${entry.scope}\t${entry.environment ?? "default"}\t${entry.filePath}\n`
      );
    }
    if (entries.length === 0) {
      process.stdout.write("No matching plaintext entries.\n");
    }
  }
  return 0;
};

const handleEnvList: CommandHandlerFor<typeof listSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const projectName = await resolveProjectName(project);
  const showSecrets =
    args.options.showSecrets === true || args.options.showValues === true;
  if (showSecrets && !canPrompt()) {
    throw new CliUsageError(
      "Revealing env values requires --show-values in an interactive terminal. Use hack env get KEY for an explicit single-value read."
    );
  }
  const json = args.options.json === true;
  const plaintextValues = args.options.plaintextValues === true;
  if (plaintextValues && !json) {
    throw new CliUsageError(
      "--plaintext-values requires --json. It never includes secret values; use hack env get KEY for one explicit value."
    );
  }
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });
  const selectedScopeOption = parseEnvScopeOption({
    scopeName: args.options.service,
  });

  const revealedModern = showSecrets
    ? await loadModernProjectEnv({ project, envName, external: "omit" })
    : null;
  const withPlaintext = showSecrets
    ? null
    : await loadEnvListMetadata({
        project,
        envName,
        scope: selectedScopeOption,
        plaintextValues,
      });
  const modern = showSecrets ? revealedModern : withPlaintext?.metadata;
  if (modern) {
    const selectedScope = selectedScopeOption;
    const selectedMetadata = selectProjectEnvMetadata({
      resolved: modern,
      scopeName: selectedScope,
    });
    const envValues = revealedModern
      ? selectProjectEnvValues({
          resolved: revealedModern,
          scopeName: selectedScope,
        })
      : {};
    const sourceFiles = Object.fromEntries(
      await Promise.all(
        Object.entries(selectedMetadata).map(
          async ([key, entry]) =>
            [
              key,
              await findModernEnvSourceFile({
                files: modern.files,
                scope: entry.scope,
                key,
              }),
            ] as const
        )
      )
    );
    const materialized = await readMaterializedProjectEnv({
      projectDir: project.projectDir,
    });
    const materializedExists = Object.keys(materialized).length > 0;
    const keyProbe = await probeProjectEnvKey({
      projectRoot: project.projectRoot,
    });
    const keyState = keyProbe.state;
    if (json) {
      // Best effort: an unlistable project dir must not fail the listing.
      const overlays = await listProjectEnvOverlays({
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
      }).catch(() => {
        process.stderr.write(
          "WARN: Could not list env overlays; overlays is empty. Run hack doctor.\n"
        );
        return [] as const;
      });
      process.stdout.write(
        `${JSON.stringify(
          buildModernEnvJsonPayload({
            project,
            projectName,
            modern,
            selectedScope,
            envValues,
            plaintextValues: withPlaintext?.plaintextValues ?? null,
            sourceFiles,
            showSecrets,
            materialized,
            materializedExists,
            keyState,
            keySource: keyProbe.source,
            overlays,
          }),
          null,
          2
        )}\n`
      );
      return 0;
    }

    await display.kv({
      title: "Env config",
      entries: [
        [
          "env_selection",
          modern.selection.effectiveEnv ?? "default (base only)",
        ],
        ["selected_scope", selectedScope],
        ["files", modern.files.join(", ")],
        ["project_key", keyState],
        [
          "key_source",
          describeProjectEnvKeySourceForDisplay({
            project,
            source: keyProbe.source,
          }),
        ],
        [
          "unknown_scopes",
          modern.unknownScopes.length > 0
            ? modern.unknownScopes.join(", ")
            : "none",
        ],
      ],
    });
    await display.section("Resolved env vars");
    for (const [key, entry] of Object.entries(selectedMetadata)) {
      const shown = shownModernEnvValue({
        external: entry.external,
        value: envValues[key],
      });
      const value = showSecrets ? `\t${shown}` : "";
      process.stdout.write(
        `${key}\t${entry.scope}\tset\t${sourceFiles[key] ?? "unknown"}${value}\n`
      );
    }
    return 0;
  }

  const resolved = await loadResolvedEnvState({
    projectDir: project.projectDir,
    projectName,
    envName,
  });
  if (resolved === null) {
    return 1;
  }

  const selectedScope = parseEnvScopeOption({
    scopeName: args.options.service,
  });
  const relevant = (value: { readonly services: readonly string[] | null }) =>
    args.options.service === undefined ||
    value.services === null ||
    (selectedScope !== "global" && value.services.includes(selectedScope));
  const selectedResolved = {
    ...resolved,
    values: resolved.values.filter(relevant),
    missingRequired: resolved.missingRequired.filter(relevant),
    contract: {
      ...resolved.contract,
      vars: resolved.contract.vars.filter(relevant),
    },
  };
  const overlayKeys = new Set(
    Object.keys(
      resolved.envSelection.overlayPath
        ? parseDotEnv(
            (await readTextFile(resolved.envSelection.overlayPath)) ?? ""
          )
        : {}
    )
  );
  const layersByKey = Object.fromEntries(
    selectedResolved.values.map((value) => {
      const dotenvLayer = overlayKeys.has(value.key)
        ? resolved.envSelection.overlayPath
        : resolved.envPath;
      return [
        value.key,
        value.resolvedFrom === "dotenv" ? dotenvLayer : value.resolvedFrom,
      ];
    })
  );
  if (json) {
    writeEnvListJson({
      projectName,
      resolved: selectedResolved,
      layersByKey,
      showSecrets,
      plaintextValues,
    });
    return selectedResolved.missingRequired.length > 0 ? 1 : 0;
  }

  return await renderEnvListDisplay({
    resolved: selectedResolved,
    layersByKey,
    projectDir: project.projectDir,
    showSecrets,
  });
};

/**
 * Names-only metadata for `hack env list`, plus plaintext values from the
 * same single read when requested (R25). Secret entries are never decrypted
 * on this path and no key is acquired.
 */
async function loadEnvListMetadata(input: {
  readonly project: ProjectContext;
  readonly envName: string | null | undefined;
  readonly scope: string;
  readonly plaintextValues: boolean;
}): Promise<{
  readonly metadata: ProjectEnvResolvedMetadata | null;
  readonly plaintextValues: Readonly<Record<string, string>> | null;
}> {
  const options = {
    projectRoot: input.project.projectRoot,
    projectDir: input.project.projectDir,
    envName: input.envName,
    fileDiagnostics: true,
    serviceNames: await envServiceNames(input.project),
  };
  if (!input.plaintextValues) {
    return {
      metadata: await resolveProjectEnvMetadata(options),
      plaintextValues: null,
    };
  }
  const resolved = await resolveProjectEnvMetadataWithPlaintext({
    ...options,
    scope: input.scope,
  });
  return {
    metadata: resolved?.metadata ?? null,
    plaintextValues: resolved?.plaintextValues ?? null,
  };
}

type EnvExplainPayload = {
  readonly key: string;
  readonly available: boolean;
  readonly secret: boolean;
  /**
   * How the winning entry is stored in an env layer; `null` when the key is
   * not available. Absent for the legacy env contract, which has no layers.
   */
  readonly kind?: "plain" | "encrypted" | "external" | null;
  /** Present only for an external reference: stored text, never a value. */
  readonly external?: { readonly provider: string; readonly ref: string };
  readonly format: "project_env_config_v1" | "legacy_env_contract";
  readonly environment: string | null;
  readonly requested_scope: string;
  readonly effective_scope: string | null;
  readonly target: "host" | "compose";
  readonly delivered_to: readonly string[];
  readonly source: string | null;
  readonly precedence: readonly string[];
};

function renderEnvExplain(payload: EnvExplainPayload, json: boolean): void {
  if (json) {
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
    return;
  }
  process.stdout.write(
    `${[
      `key\t${payload.key}`,
      `available\t${payload.available ? "yes" : "no"}`,
      `secret\t${payload.secret ? "yes" : "no"}`,
      ...(payload.kind === undefined
        ? []
        : [`kind\t${payload.kind ?? "none"}`]),
      ...(payload.external ? [`reference\t${payload.external.ref}`] : []),
      `environment\t${payload.environment ?? "base"}`,
      `requested_scope\t${payload.requested_scope}`,
      `effective_scope\t${payload.effective_scope ?? "none"}`,
      `target\t${payload.target}`,
      `delivered_to\t${payload.delivered_to.join(",") || "none"}`,
      `source\t${payload.source ?? "none"}`,
      `precedence\t${payload.precedence.join(" -> ") || "none"}`,
    ].join("\n")}\n`
  );
}

function explainStoredKind(
  metadata:
    | { readonly secret: boolean; readonly external?: unknown }
    | undefined
): "plain" | "encrypted" | "external" | null {
  if (!metadata) {
    return null;
  }
  if (metadata.external) {
    return "external";
  }
  return metadata.secret ? "encrypted" : "plain";
}

function resolveEnvExplainDelivery(opts: {
  readonly available: boolean;
  readonly target: "host" | "compose";
}): readonly string[] {
  if (!opts.available) {
    return [];
  }
  return opts.target === "host" ? ["host", "lifecycle"] : ["compose"];
}

async function findModernEnvSourceFile(opts: {
  readonly files: readonly string[];
  readonly scope: string;
  readonly key: string;
}): Promise<string | null> {
  return (await findModernEnvWinner(opts))?.file ?? null;
}

type ModernEnvWinner = {
  readonly file: string;
  /** The stored external reference text, when the winning entry is one. */
  readonly reference: string | null;
};

async function findModernEnvWinner(opts: {
  readonly files: readonly string[];
  readonly scope: string;
  readonly key: string;
}): Promise<ModernEnvWinner | null> {
  for (const file of [...opts.files].reverse()) {
    const text = await readTextFile(file);
    if (!text) {
      continue;
    }
    try {
      const parsed: unknown = YAML.parse(text);
      const values = isRecord(parsed) ? parsed.values : undefined;
      const scopes = isRecord(values) ? values : undefined;
      const candidate = scopes?.[opts.scope];
      const scope = isRecord(candidate) ? candidate : null;
      if (scope && Object.hasOwn(scope, opts.key)) {
        const stored = scope[opts.key];
        return {
          file,
          reference:
            isRecord(stored) && typeof stored.ref === "string"
              ? stored.ref
              : null,
        };
      }
    } catch {
      // The resolver already reports malformed env files; explanation stays redacted and best-effort.
    }
  }
  return null;
}

async function resolveModernEnvExplain(opts: {
  readonly modern: NonNullable<
    Awaited<ReturnType<typeof loadModernProjectEnv>>
  >;
  readonly key: string;
  readonly scope: string;
  readonly target: "host" | "compose";
}): Promise<EnvExplainPayload> {
  const metadata = (
    opts.target === "host"
      ? opts.modern.hostEffectiveMetadata
      : opts.modern.effectiveMetadata
  )[opts.scope]?.[opts.key];
  const effectiveScope = metadata?.scope ?? null;
  const winner =
    effectiveScope === null
      ? null
      : await findModernEnvWinner({
          files: opts.modern.files,
          scope: effectiveScope,
          key: opts.key,
        });
  const sourceFile = winner?.file ?? null;
  // Explain is the one view that shows the reference itself: it is what the
  // reader needs to find the item, and it is stored text, never a value.
  const external =
    metadata?.external && winner?.reference
      ? { provider: metadata.external.provider, ref: winner.reference }
      : undefined;
  return {
    key: opts.key,
    available: metadata !== undefined,
    secret: metadata?.secret ?? false,
    kind: explainStoredKind(metadata),
    ...(external ? { external } : {}),
    format: "project_env_config_v1",
    environment: opts.modern.selection.effectiveEnv,
    requested_scope: opts.scope,
    effective_scope: effectiveScope,
    target: opts.target,
    delivered_to: resolveEnvExplainDelivery({
      available: metadata !== undefined,
      target: opts.target,
    }),
    source:
      effectiveScope === null
        ? null
        : `${effectiveScope}:${sourceFile ?? "project env"}`,
    precedence: opts.modern.files,
  };
}

const handleEnvExplain: CommandHandlerFor<typeof explainSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  // Refuse malformed arguments with fixed text before any project file is read.
  const envName = resolveRequestedEnvName({ envOption: args.options.env });
  const parsed = parseProjectEnvTarget({
    keyOrPath: args.positionals.key,
    scopeOverride: args.options.service,
  });
  const target = resolveHostEnvTarget({ targetOption: args.options.target });
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const projectName = await resolveProjectName(project);
  const modern = await loadModernProjectEnv({
    project,
    envName,
    external: "omit",
  });
  if (modern) {
    renderEnvExplain(
      await resolveModernEnvExplain({
        modern,
        key: parsed.key,
        scope: parsed.scope,
        target,
      }),
      args.options.json === true
    );
    return 0;
  }

  const resolved = await loadResolvedEnvState({
    projectDir: project.projectDir,
    projectName,
    envName,
  });
  if (!resolved) {
    return 1;
  }
  const state = resolved.values.find((value) => value.key === parsed.key);
  const relevant =
    state !== undefined &&
    (state.services === null || state.services.includes(parsed.scope));
  renderEnvExplain(
    {
      key: parsed.key,
      available: relevant && state?.value !== null,
      secret: state?.source === "keychain",
      format: "legacy_env_contract",
      environment: resolved.envSelection.effectiveEnv,
      requested_scope: parsed.scope,
      effective_scope: relevant ? parsed.scope : null,
      target,
      delivered_to: resolveEnvExplainDelivery({
        available: relevant && state?.value !== null,
        target,
      }),
      source: relevant ? (state?.resolvedFrom ?? state?.source ?? null) : null,
      precedence: [
        resolved.contractPath,
        resolved.envPath,
        "process environment",
        "secret backend",
      ],
    },
    args.options.json === true
  );
  return 0;
};

const handleEnvApply: CommandHandlerFor<typeof applySpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  // Validate --env and --service before project discovery so value-bearing
  // arguments are refused without echoing them or touching project files.
  const envName = resolveRequestedEnvName({ envOption: args.options.env });
  const service = parseApplyServiceOption({
    serviceName: args.options.service,
  });
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const trimmedBranch = args.options.branch?.trim() ?? "";
  let branchArg: string | null = null;
  if (trimmedBranch.length > 0) {
    branchArg = trimmedBranch.startsWith("-")
      ? sanitizeBranchSlug(trimmedBranch) || "branch"
      : trimmedBranch;
  }
  // The same CLI restarts the instance: a different `hack` on PATH may not
  // read this project at all (HACK-2927).
  const invocation = await resolveHackInvocation({ self: true });
  const command = [
    invocation.bin,
    ...invocation.args,
    "restart",
    ...(service ? [service] : []),
    "--path",
    project.projectRoot,
  ];
  if (branchArg !== null) {
    command.push("--branch", branchArg);
  }
  // Forward only the validated selection, never the raw argument.
  if (envName !== undefined) {
    command.push("--env", envName ?? "base");
  }
  if (args.options.json) {
    command.push("--json");
  }
  return await run(command, { cwd: project.projectRoot, hackReexec: true });
};

/**
 * `key_state` in `hack env list --json`: whether the project env key can be
 * read (see {@link probeProjectEnvKey}), or `not_checked` for the legacy
 * contract format, which does not use that key. Never carries key material.
 */
type EnvListKeyState = ProjectEnvKeyState | "not_checked";

/**
 * `key_source` in `hack env list --json` (R26): where the project env key
 * comes from, never the key. `relative_path` is relative to the checkout,
 * or null when the file lies outside it.
 */
function serializeProjectEnvKeySourceForJson(input: {
  readonly project: ProjectContext;
  readonly source: ProjectEnvKeySource | null;
}) {
  if (input.source === null) {
    return null;
  }
  if (input.source.kind === "file") {
    const relativePath =
      input.source.path === null
        ? ""
        : relative(input.project.projectRoot, input.source.path);
    return {
      kind: "file" as const,
      origin: input.source.origin,
      path: input.source.path,
      relative_path:
        relativePath.startsWith("..") || relativePath === ""
          ? null
          : relativePath,
    };
  }
  if (input.source.kind === "env") {
    return {
      kind: "env" as const,
      origin: input.source.origin,
      name: input.source.name,
    };
  }
  return { kind: "none" as const };
}

function describeProjectEnvKeySourceForDisplay(input: {
  readonly project: ProjectContext;
  readonly source: ProjectEnvKeySource | null;
}): string {
  const source = serializeProjectEnvKeySourceForJson(input);
  if (source === null) {
    return "unknown";
  }
  if (source.kind === "file") {
    return `file ${source.relative_path ?? source.path ?? "(not found)"} (${source.origin})`;
  }
  if (source.kind === "env") {
    return `env ${source.name} (${source.origin})`;
  }
  return "none";
}

/** One `overlays[]` entry (R24); names and paths only. */
function serializeProjectEnvOverlayForJson(input: {
  readonly overlay: ProjectEnvOverlayEntry;
}) {
  return {
    name: input.overlay.name,
    path: input.overlay.path,
    exists: input.overlay.exists,
    local_path: input.overlay.localPath,
    local_exists: input.overlay.localExists,
    inherited_local_path: input.overlay.inheritedLocalPath,
    inherited_local_exists: input.overlay.inheritedLocalExists,
    default: input.overlay.isDefault,
  };
}

function buildModernEnvJsonPayload(input: {
  readonly project: ProjectContext;
  readonly projectName: string;
  readonly modern: ProjectEnvResolvedMetadata;
  readonly selectedScope: string;
  readonly envValues: Readonly<Record<string, string>>;
  /** Plaintext entries only (R25); null when not requested. Never secrets. */
  readonly plaintextValues: Readonly<Record<string, string>> | null;
  readonly sourceFiles: Readonly<Record<string, string | null>>;
  readonly showSecrets: boolean;
  readonly materialized: Record<string, string>;
  readonly materializedExists: boolean;
  readonly keyState: ProjectEnvKeyState;
  readonly keySource: ProjectEnvKeySource | null;
  readonly overlays: readonly ProjectEnvOverlayEntry[];
}) {
  return {
    project: input.projectName,
    env_selection: {
      requested: input.modern.selection.requestedEnv,
      default: input.modern.selection.defaultEnv,
      effective: input.modern.selection.effectiveEnv,
      overlay_path: input.modern.selection.overlayPath,
      overlay_exists: input.modern.selection.overlayExists,
    },
    format: "project_env_config_v1",
    key_state: input.keyState,
    key_source: serializeProjectEnvKeySourceForJson({
      project: input.project,
      source: input.keySource,
    }),
    overlays: input.overlays.map((overlay) =>
      serializeProjectEnvOverlayForJson({ overlay })
    ),
    status: {
      ...MODERN_ENV_STATUS_CLASSIFICATION,
      summary: "Project env config overlays",
      detail:
        "Hack is reading canonical .hack/hack.env.default.yaml and optional .hack/hack.env.<overlay>.yaml files directly. Runtime injection is the default path; .hack/.env is only a manual compatibility output.",
    },
    storage: {
      local_plaintext: {
        path: input.project.envFile,
        exists: input.materializedExists,
        trust_model: MODERN_LOCAL_PLAINTEXT_CLASSIFICATION.trust_model,
        mirrored_to_backend: false,
        fallback: {
          enabled: false,
          source: "none",
          trust_model: "none",
          classification: MODERN_LOCAL_PLAINTEXT_CLASSIFICATION,
        },
        classification: MODERN_LOCAL_PLAINTEXT_CLASSIFICATION,
      },
      local_secrets: {
        backend: "project_key",
        location: `${resolve(input.project.projectRoot, ".hack.secret.key")} or HACK_ENV_SECRET_KEY`,
        mode: "file_or_env",
        provider: null,
        trust_model: MODERN_LOCAL_SECRET_CLASSIFICATION.trust_model,
        classification: MODERN_LOCAL_SECRET_CLASSIFICATION,
      },
      portable_state: {
        status: "repo_overlay_files",
        trust_model: MODERN_ENV_STATUS_CLASSIFICATION.trust_model,
        message:
          "Canonical values live in .hack/hack.env.default.yaml and optional overlay files. Share the decryption key out of band with .hack.secret.key or HACK_ENV_SECRET_KEY.",
        classification: MODERN_ENV_STATUS_CLASSIFICATION,
      },
      compatibility_mode: {
        plaintext_target: input.project.envFile,
        secret_backend: "project_key",
        plaintext_mirrored_to_backend: false,
        summary:
          "Runtime injects env directly from hack.env.*.yaml by default; .hack/.env is only written by `hack env materialize`.",
      },
    },
    files: input.modern.files,
    scopes: input.modern.declaredScopes,
    unknown_scopes: input.modern.unknownScopes,
    selected_scope: input.selectedScope,
    vars: Object.keys(
      selectProjectEnvMetadata({
        resolved: input.modern,
        scopeName: input.selectedScope,
      })
    ).map((key) => {
      const value = input.envValues[key];
      const resolvedValue = resolveModernStoredValue({
        modern: input.modern,
        scope: input.selectedScope,
        key,
      });
      const secret = resolvedValue?.secret ?? false;
      const services =
        resolvedValue?.scope && resolvedValue.scope !== "global"
          ? [resolvedValue.scope]
          : null;
      const classification = modernEnvRowClassification({
        external: resolvedValue?.external !== undefined,
        secret,
      });
      return {
        key,
        required: false,
        // `source` and `storage.kind` keep their two compatibility labels: a
        // reference is sensitive, so it reads as a secret; `external` and the
        // classification say what it really is.
        source: secret ? "keychain" : "plain_env",
        services,
        resolved_from: "project_env_config",
        storage: {
          kind: secret ? "secret" : "plaintext",
          backend: "project_env_config",
          location: input.modern.files.join(", "),
          mode: "yaml",
          trust_model: classification.trust_model,
          classification,
        },
        has_value: true,
        layer: input.sourceFiles[key],
        scope: resolvedValue?.scope ?? input.selectedScope,
        // An external reference is listed by provider; it is never resolved
        // here, so it has no `value` in any mode.
        ...(resolvedValue?.external
          ? { external: resolvedValue.external }
          : {}),
        ...(input.showSecrets && !resolvedValue?.external ? { value } : {}),
        ...(!(input.showSecrets || secret) &&
        input.plaintextValues !== null &&
        Object.hasOwn(input.plaintextValues, key)
          ? { value: input.plaintextValues[key] }
          : {}),
      };
    }),
    missing_required: [],
    ...(input.showSecrets
      ? { materialized: input.materialized }
      : { materialized_keys: Object.keys(input.materialized).sort() }),
  };
}

function resolveModernStoredValue(input: {
  readonly modern: ProjectEnvResolvedMetadata;
  readonly scope: string;
  readonly key: string;
}): {
  readonly scope: string;
  readonly secret: boolean;
  readonly external?: { readonly provider: string };
} | null {
  return input.modern.effectiveMetadata[input.scope]?.[input.key] ?? null;
}

function serializeEnvStorageForJson(input: {
  readonly storage: HackEnvStorageSummary;
}) {
  return serializeEnvStorageForJsonShape(input);
}

async function loadResolvedEnvState(input: {
  readonly projectDir: string;
  readonly projectName: string;
  readonly envName: string | null | undefined;
}): Promise<Awaited<ReturnType<typeof resolveHackEnv>> | null> {
  try {
    return await resolveHackEnv({
      projectDir: input.projectDir,
      projectName: input.projectName,
      envName: input.envName,
    });
  } catch (error: unknown) {
    logger.error({
      message:
        error instanceof Error ? error.message : "Unable to resolve env state.",
    });
    return null;
  }
}

async function renderEnvListDisplay(input: {
  readonly resolved: Awaited<ReturnType<typeof resolveHackEnv>>;
  readonly projectDir: string;
  readonly showSecrets: boolean;
  readonly layersByKey: Readonly<Record<string, string | null>>;
}): Promise<number> {
  await display.kv({
    title: "Env storage",
    entries: [
      [
        "env_selection",
        input.resolved.envSelection.effectiveEnv
          ? `${input.resolved.envSelection.effectiveEnv} (base .hack/.env overlaid by ${input.resolved.envSelection.overlayPath})`
          : "base (.hack/.env only)",
      ],
      [
        "contract",
        `${input.resolved.storage.contract.path} (committed metadata only; no values are stored here)`,
      ],
      [
        "local_plaintext",
        `${input.resolved.storage.localPlaintext.path} (${input.resolved.storage.localPlaintext.exists ? "present" : "missing"} plaintext compatibility file for plain_env; existing .env-style workflows still work and gitignore is recommended but not enforced)`,
      ],
      [
        "local_fallback",
        `${input.resolved.storage.localPlaintext.fallback.source} (ambient plaintext fallback when .hack/.env does not provide a plain_env value)`,
      ],
      [
        "local_secrets",
        describeLocalSecretsForDisplay({
          storage: input.resolved.storage.localSecrets,
        }),
      ],
      [
        "compatibility_mode",
        "Plaintext values materialize to .hack/.env. Secret values materialize to the configured secret backend. This preserves current local runtime behavior while portable env stays opt-in.",
      ],
      [
        "portable_state",
        describePortableStateForDisplay({
          storage: input.resolved.storage.portableState,
        }),
      ],
    ],
  });

  if (input.resolved.contract.vars.length === 0) {
    logger.info({
      message: `No ${input.projectDir}/hack.env.json contract found (or it has no vars).`,
    });
    return 0;
  }

  await printEnvWarnings({ warnings: input.resolved.warnings });
  await display.section("Resolved env vars");

  for (const v of input.resolved.values) {
    const state = v.value === null ? "unset" : "set";
    const value = input.showSecrets ? (v.value ?? "") : state;
    const required = v.required ? "required" : "optional";
    const source = v.source;
    const from = v.resolvedFrom ?? "missing";
    const storage = describeValueStorageForDisplay({
      value: v,
      storage: input.resolved.storage,
    });
    const services = v.services ? v.services.join(",") : "*";
    process.stdout.write(
      `${v.key}\t${required}\t${source}\t${storage}\t${from}\t${services}\t${value}\t${input.layersByKey[v.key] ?? "unknown"}\n`
    );
  }

  if (input.resolved.missingRequired.length > 0) {
    logger.warn({
      message: `Missing required env: ${input.resolved.missingRequired.map((v) => v.key).join(", ")}`,
    });
    return 1;
  }

  return 0;
}

function writeEnvListJson(input: {
  readonly projectName: string;
  readonly resolved: Awaited<ReturnType<typeof resolveHackEnv>>;
  readonly showSecrets: boolean;
  readonly plaintextValues: boolean;
  readonly layersByKey: Readonly<Record<string, string | null>>;
}): void {
  process.stdout.write(
    `${JSON.stringify(
      {
        project: input.projectName,
        env_selection: {
          requested: input.resolved.envSelection.requestedEnv,
          default: input.resolved.envSelection.defaultEnv,
          effective: input.resolved.envSelection.effectiveEnv,
          overlay_path: input.resolved.envSelection.overlayPath,
          overlay_exists: input.resolved.envSelection.overlayExists,
        },
        status: describeEnvAggregateStatusForJson({
          storage: input.resolved.storage,
        }),
        // The legacy contract does not use the project env key; secret values
        // live in the configured secret store.
        key_state: "not_checked" satisfies EnvListKeyState,
        key_source: {
          kind: "secret_store",
          backend: input.resolved.storage.localSecrets.backend,
        },
        storage: serializeEnvStorageForJson({
          storage: input.resolved.storage,
        }),
        warnings: input.resolved.warnings.map((warning) => ({
          kind: warning.kind,
          key: warning.key,
          overlay_path: warning.overlayPath,
          services: warning.services,
          message: warning.message,
        })),
        vars: input.resolved.values.map((v) => ({
          key: v.key,
          required: v.required,
          source: v.source,
          storage: describeValueStorageForJson({
            value: v,
            storage: input.resolved.storage,
          }),
          services: v.services,
          resolved_from: v.resolvedFrom,
          has_value: v.value !== null,
          scope: v.services ?? ["global"],
          layer: input.layersByKey[v.key],
          ...(input.showSecrets ||
          (input.plaintextValues &&
            v.source === "plain_env" &&
            v.resolvedFrom === "dotenv")
            ? { value: v.value }
            : {}),
        })),
        missing_required: input.resolved.missingRequired.map((v) => v.key),
      },
      null,
      2
    )}\n`
  );
}

async function printEnvWarnings(input: {
  readonly warnings: Awaited<ReturnType<typeof resolveHackEnv>>["warnings"];
}): Promise<void> {
  if (input.warnings.length === 0) {
    return;
  }

  await display.section("Warnings");
  for (const warning of input.warnings) {
    logger.warn({ message: warning.message });
  }
}

const handleEnvAdd: CommandHandlerFor<typeof addSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const keyArg = args.positionals.key?.trim();
  const valueArg = args.positionals.value;
  const valueStdin = args.options.valueStdin === true;
  // --value-stdin: refuse bad combinations and read the bounded value before
  // any project file is migrated or written, so a refusal stores nothing.
  if (valueStdin) {
    assertEnvValueStdinUsage({
      hasKey: Boolean(keyArg),
      hasPositionalValue:
        valueArg !== undefined || keyArg?.includes("=") === true,
    });
  }
  // Validate a key argument with fixed, value-free refusals before stdin is
  // read or any project file is migrated or written.
  const interactive = !(valueStdin || keyArg || valueArg);
  const argTarget = interactive
    ? null
    : parseProjectEnvTarget({
        keyOrPath: keyArg ?? "",
        scopeOverride: args.options.service,
      });
  warnSecretArgv({
    secret: args.options.secret === true,
    hasPositionalValue:
      valueArg !== undefined || keyArg?.includes("=") === true,
    allow: args.options.allowSecretArgv === true,
  });
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });

  await assertProjectEnvLayerPaths({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
  });
  const stdinValue = valueStdin ? await readEnvValueFromStdin() : null;
  const projectName = await resolveProjectName(project);
  await maybeMigrateLegacyProjectEnv({
    project,
    projectName,
    reason: "mutation",
  });

  const prompted = interactive
    ? await promptForEnvAddInput({
        project,
        envName,
      })
    : null;

  const parsedTarget = prompted
    ? { scope: prompted.scope, key: prompted.key }
    : argTarget;
  if (!parsedTarget) {
    throw new CliUsageError("Env key is required.");
  }
  const value =
    prompted?.value ??
    stdinValue ??
    (await resolveEnvValue({
      key: parsedTarget.key,
      value: valueArg ?? null,
      secret: args.options.secret === true,
    }));
  const secret = prompted ? prompted.secret : args.options.secret === true;

  const result = await setProjectEnvValue({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: envName ?? null,
    scope: parsedTarget.scope,
    key: parsedTarget.key,
    value,
    secret,
    local: args.options.local === true,
  });

  logger.success({
    message: [
      result.changed
        ? `Updated ${result.filePath}`
        : `No changes needed in ${result.filePath}`,
      result.local ? "worktree-local override" : "shared repo env",
      `scope=${result.scope}`,
      result.createdKey ? "generated project env key" : null,
    ]
      .filter((value): value is string => typeof value === "string")
      .join(" • "),
  });
  return 0;
};

const ENV_SET_REF_USAGE =
  "Usage: hack env set --ref KEY=<reference>, for example hack env set --ref API_TOKEN=op://vault/item/field";

/**
 * `hack env set --ref`: store a reference, not a value. Every refusal comes
 * before the project is read, and none repeats the reference, which can name
 * a vault or an item. No provider is contacted and no key is read or made.
 */
async function setEnvReference(input: {
  readonly ctx: Parameters<CommandHandlerFor<typeof setSpec>>[0]["ctx"];
  readonly key: string;
  readonly reference: string | null;
  readonly options: Parameters<
    CommandHandlerFor<typeof setSpec>
  >[0]["args"]["options"];
}): Promise<number> {
  const { options } = input;
  if (
    options.secret === true ||
    options.valueStdin === true ||
    options.allowSecretArgv === true
  ) {
    throw new CliUsageError(
      "--ref stores a reference, not a value, so it cannot be combined with --secret, --value-stdin or --allow-secret-argv."
    );
  }
  if (input.key === "" || input.reference === null || input.reference === "") {
    throw new CliUsageError(ENV_SET_REF_USAGE);
  }
  const target = parseProjectEnvTarget({
    keyOrPath: input.key,
    scopeOverride: options.service,
  });
  const reference = input.reference;
  const provider = isProjectEnvReference(reference)
    ? secretSourceProviderFor(reference)
    : null;
  if (provider === null) {
    throw new ClosedCliError(
      `Refusing to store this reference: it must be <provider>:<reference> on one printable line, with a provider this version knows (${SECRET_SOURCE_PROVIDERS.map((known) => known.id).join(", ")}). Nothing was written.`
    );
  }
  const reason = provider.validate(reference);
  if (reason !== null) {
    throw new ClosedCliError(
      `Refusing to store this reference: ${reason}. Nothing was written.`
    );
  }
  const envName = resolveRequestedEnvName({ envOption: options.env });
  const project = await resolveProjectForEnv({
    ctx: input.ctx,
    pathOpt: options.path,
    projectOpt: options.project,
  });
  await assertProjectEnvLayerPaths({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
  });
  // Storing a reference never moves a project off the legacy env files as a
  // side effect: that move reads the project's existing secrets and can
  // create a project key. The owner makes it first, on purpose.
  await assertEnvMigrationFinished(project);
  if (
    !(await projectEnvConfigExists({ projectDir: project.projectDir })) &&
    (await readHackEnvContract({ projectDir: project.projectDir })).exists
  ) {
    throw new ClosedCliError(
      "Refusing to store this reference: this project still uses the legacy env files, and a reference lives in the env layer files. Move the project first with `hack doctor --migrate-env-config`, then run this again. Nothing was written."
    );
  }
  const result = await setProjectEnvReference({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: envName ?? null,
    scope: target.scope,
    key: target.key,
    reference,
    local: options.local === true,
  });
  logger.success({
    message: [
      result.changed
        ? `Updated ${result.filePath}`
        : `No changes needed in ${result.filePath}`,
      result.local ? "worktree-local override" : "shared repo env",
      `scope=${result.scope}`,
      `external reference (${provider.id})`,
    ].join(" • "),
  });
  return 0;
}

const handleEnvSet: CommandHandlerFor<typeof setSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const rawKey = (args.positionals.key ?? "").trim();
  const rawValue = args.positionals.value;
  const [keyFromSpec, valueFromSpec] = parseKeyValueSpec(
    rawValue === undefined ? rawKey : `${rawKey}=${rawValue}`
  );
  const valueFromStdin = args.options.valueStdin === true;
  if (args.options.ref === true) {
    // The reference is taken exactly as typed: nothing is trimmed, so a
    // trailing space that belongs to a field name is kept and a trailing
    // line feed is refused instead of quietly dropped.
    const typed = args.positionals.key ?? "";
    const equals = typed.indexOf("=");
    const [key, reference] =
      rawValue !== undefined || equals === -1
        ? [typed.trim(), rawValue ?? null]
        : [typed.slice(0, equals).trim(), typed.slice(equals + 1)];
    return await setEnvReference({
      ctx,
      key,
      reference,
      options: args.options,
    });
  }
  if (valueFromStdin) {
    assertEnvValueStdinUsage({
      hasKey: keyFromSpec.length > 0,
      hasPositionalValue: valueFromSpec !== null,
    });
  }
  warnSecretArgv({
    secret: args.options.secret === true,
    hasPositionalValue: valueFromSpec !== null,
    allow: args.options.allowSecretArgv === true,
  });

  // Refuse an invalid scope in either env format before the project is read,
  // with the same closed one-line refusal as `env add`.
  const scope = assertValidProjectEnvScopeName({
    scopeName: args.options.service,
  });

  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });

  await assertProjectEnvLayerPaths({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
  });
  const projectName = await resolveProjectName(project);
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });

  // A layer entry that is not a usable file is refused here instead of
  // silently selecting the legacy .hack/.env.
  const modernExists = await envLayersForMutation(project);
  if (modernExists) {
    return await handleEnvAdd({
      ctx,
      args: {
        ...args,
        positionals: {
          key: args.positionals.key,
          value: args.positionals.value,
        },
      } as never,
    });
  }

  // The legacy .hack/.env has no per-service values: refuse a scope rather
  // than write the global value, before stdin is read.
  assertLegacyEnvScope({ scope });
  const storeSecret = args.options.secret === true;
  const runtimeConfig = await readHackEnvRuntimeConfig({
    projectDir: project.projectDir,
  });
  const key = await resolveEnvKey({ key: keyFromSpec });
  const mutationSource = storeSecret ? "keychain" : "plain_env";
  const sourceValidation = await validateHackEnvMutationSource({
    projectDir: project.projectDir,
    key,
    attemptedSource: mutationSource,
  });
  if (!sourceValidation.ok) {
    logger.error({ message: sourceValidation.message });
    return 1;
  }
  const value = valueFromStdin
    ? await readEnvValueFromStdin()
    : await resolveEnvValue({
        key,
        value: valueFromSpec,
        secret: storeSecret,
      });

  if (storeSecret) {
    const store = await resolveConfiguredSecretStore({ project, projectName });
    await store.set({
      key: resolveEnvSecretKey({ key, envName }),
      value,
    });
    logger.success({
      message: `Stored secret "${key}" in ${formatSecretStoreDescriptor({ descriptor: store.descriptor })}${envName ? ` (env ${envName})` : ""}`,
    });
    if (!(await legacyContractDeclares({ project, key }))) {
      logger.warn({
        message: `Hack will not read ${key} from the secret store: ${LEGACY_UNDECLARED}`,
      });
    }
    return 0;
  }

  const envFile = resolveEnvFilePath({
    projectDir: project.projectDir,
    envName,
  });
  await assertLegacyDotenvGitPrivate({ project, envFile });
  const [result, mirroredToBackend] = await Promise.all([
    upsertDotEnvValue({ envFile, key, value }),
    runtimeConfig.storePlaintextInBackend
      ? resolveConfiguredSecretStore({ project, projectName }).then(
          async (store) => {
            await store.set({
              key: resolveEnvSecretKey({ key, envName }),
              value,
            });
            return formatSecretStoreDescriptor({
              descriptor: store.descriptor,
            });
          }
        )
      : Promise.resolve<string | null>(null),
  ]);
  logger.success({
    message: [
      result.changed ? `Updated ${envFile}` : `No changes needed in ${envFile}`,
      mirroredToBackend
        ? `Mirrored portable plaintext to ${mirroredToBackend}`
        : null,
    ]
      .filter((entry): entry is string => typeof entry === "string")
      .join(" • "),
  });
  if (!(await legacyContractDeclares({ project, key }))) {
    logger.warn({
      message: `Hack will not read ${key} from ${envFile}: ${LEGACY_UNDECLARED} Compose may still use that file itself, when the Compose file substitutes \${${key}} from it or a service lists it under env_file.`,
    });
  }
  return 0;
};

/**
 * Why Hack ignores a legacy value it has just stored (HACK-2961). Hack reads
 * the legacy `.hack/.env` and secret store only for variables the legacy
 * contract (`hack.env.json`) declares, so a write for any other variable
 * succeeds and no Hack command sees it.
 */
const LEGACY_UNDECLARED =
  "this project has no env layers, and its legacy env contract does not declare the variable, so `hack env get`, `hack env explain`, `hack env exec` and the env Hack gives to services leave it out. Hack manages and delivers values that live in env layers; `hack env migrate --json` shows whether this project can be moved to them and what would change.";

/** An unreadable contract is refused before any write and counts as declaring. */
async function legacyContractDeclares(opts: {
  readonly project: ProjectContext;
  readonly key: string;
}): Promise<boolean> {
  const contract = await readHackEnvContract({
    projectDir: opts.project.projectDir,
  });
  return (
    contract.parseError !== undefined ||
    contract.contract.vars.some((entry) => entry.key === opts.key)
  );
}

const handleEnvHydrate: CommandHandlerFor<typeof hydrateSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  // Refuse bad options, select the project, and read and parse the whole
  // input before anything is migrated or written, so a refusal stores nothing.
  const format = parseEnvHydrateInputFormat(args.options.format);
  const scope = parseEnvScopeOption({ scopeName: args.options.service });
  const envName = resolveRequestedEnvName({ envOption: args.options.env });
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });

  await assertProjectEnvLayerPaths({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
  });
  const entries = await readEnvHydrateInput({
    format,
    filePath:
      args.options.file === undefined
        ? null
        : resolve(ctx.cwd, args.options.file),
  });

  const projectName = await resolveProjectName(project);
  await maybeMigrateLegacyProjectEnv({
    project,
    projectName,
    reason: "mutation",
  });

  const result = await hydrateProjectEnvLocalLayer({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: envName ?? null,
    scope,
    entries,
    secret: args.options.secret === true,
  });

  if (args.options.json === true) {
    process.stdout.write(
      `${JSON.stringify(
        {
          file: result.filePath,
          local: true,
          scope: result.scope,
          secret: args.options.secret === true,
          changed: result.changed,
          created_key: result.createdKey,
          added: result.added,
          updated: result.updated,
          unchanged: result.unchanged,
        },
        null,
        2
      )}\n`
    );
    return 0;
  }

  logger.success({
    message: [
      result.changed
        ? `Hydrated ${result.filePath}`
        : `No changes needed in ${result.filePath}`,
      "worktree-local override",
      `scope=${result.scope}`,
      `${result.added.length} added, ${result.updated.length} updated, ${result.unchanged.length} unchanged`,
      result.createdKey ? "generated project env key" : null,
    ]
      .filter((value): value is string => typeof value === "string")
      .join(" • "),
  });
  return 0;
};

const handleEnvMaterialize: CommandHandlerFor<typeof materializeSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  // Validate before migration or file access so a refused scope changes nothing.
  const serviceName = parseMaterializeScopeOption({
    serviceName: args.options.service,
  });
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const projectName = await resolveProjectName(project);
  await maybeMigrateLegacyProjectEnv({
    project,
    projectName,
    reason: "mutation",
  });
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });
  const serviceNames = await envServiceNames(project);
  // Materialize replaces only `.hack/.env`, so overlay values stay where they are.
  const unmigrated = await findUnmigratedLegacyDotenv({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    serviceNames,
    baseOnly: true,
  });
  if (hasUnmigratedLegacyDotenv(unmigrated)) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: `Refusing to materialize: this checkout ${describeUnmigratedLegacyDotenv(unmigrated)} in its legacy .hack/.env files, and the env layers don't deliver those values, so they could be lost. Run \`hack doctor --migrate-env-config\` first, or remove what you don't need.`,
    });
  }
  const result = await materializeProjectEnv({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName,
    serviceName,
    serviceNames,
  });
  logger.success({
    message: `${result.changed ? "Updated" : "No changes needed in"} ${result.envPath}`,
  });
  return 0;
};

function resolveInteractiveShellCommand(): readonly string[] {
  const shellPath = process.env.SHELL?.trim() || "/bin/sh";
  return [shellPath, "-l"];
}

function resolveShellCommandCommand(input: {
  readonly command: string;
}): readonly string[] {
  return ["/bin/sh", "-lc", input.command];
}

async function runHostCommandWithInjectedEnv(input: {
  readonly ctx: CliContext;
  readonly pathOpt: string | undefined;
  readonly projectOpt: string | undefined;
  readonly envOpt: string | undefined;
  readonly scopeName?: string;
  readonly serviceName?: string;
  readonly targetOpt: string | undefined;
  readonly command: readonly string[];
  readonly shellCommandOpt?: string;
  readonly timeout?: number;
  readonly lifetime?: string;
}): Promise<number> {
  const executionScope = parseExecutionScopeOptions({
    scopeName: input.scopeName,
    serviceName: input.serviceName,
  });
  if (
    input.timeout !== undefined &&
    (!Number.isFinite(input.timeout) ||
      input.timeout <= 0 ||
      input.timeout * 1000 > 2_147_483_647)
  ) {
    throw new CliUsageError(
      "--timeout must be a positive number of seconds, at most 2147483."
    );
  }
  if (
    input.lifetime !== undefined &&
    !["command", "persistent"].includes(input.lifetime)
  ) {
    throw new CliUsageError("--lifetime must be command or persistent.");
  }
  if (input.timeout !== undefined && input.lifetime === "persistent") {
    throw new CliUsageError(
      "--timeout cannot be combined with --lifetime persistent."
    );
  }
  if (input.timeout !== undefined && process.stdin.isTTY) {
    throw new CliUsageError(
      "--timeout requires non-TTY stdin; pipe input or redirect from /dev/null for a finite job."
    );
  }
  const envName = resolveRequestedEnvName({
    envOption: input.envOpt,
  });
  const target = resolveHostEnvTarget({
    targetOption: input.targetOpt,
  });
  const project = await resolveProjectForEnv({
    ctx: input.ctx,
    pathOpt: input.pathOpt,
    projectOpt: input.projectOpt,
  });
  const projectName = await resolveProjectName(project);
  const shellCommand = input.shellCommandOpt?.trim();
  const positionalCommand = input.command;
  if (shellCommand && positionalCommand.length > 0) {
    throw new CliUsageError("Use either <command...> or --shell, not both.");
  }
  if (!shellCommand && positionalCommand.length === 0) {
    throw new CliUsageError("Command is required.");
  }

  const envState = await resolveEnvInjection({
    project,
    projectName,
    envName,
    serviceName: executionScope,
    target,
  });
  const declaredLifetime =
    input.lifetime === "persistent" ? "persistent" : "command";
  return await runObservedHostCommand({
    command: shellCommand
      ? resolveShellCommandCommand({ command: shellCommand })
      : positionalCommand,
    project: projectName,
    projectRoot: project.projectRoot,
    lifetime: input.timeout !== undefined ? "bounded" : declaredLifetime,
    runOptions: {
      cwd: project.projectRoot,
      env: envState.env,
      stdin: "inherit",
      forwardSignals: true,
      timeoutMs: input.timeout === undefined ? undefined : input.timeout * 1000,
    },
  });
}

async function openHostShellWithInjectedEnv(input: {
  readonly ctx: CliContext;
  readonly pathOpt: string | undefined;
  readonly projectOpt: string | undefined;
  readonly envOpt: string | undefined;
  readonly scopeName?: string;
  readonly serviceName?: string;
  readonly targetOpt: string | undefined;
}): Promise<number> {
  const executionScope = parseExecutionScopeOptions({
    scopeName: input.scopeName,
    serviceName: input.serviceName,
  });
  const envName = resolveRequestedEnvName({
    envOption: input.envOpt,
  });
  const target = resolveHostEnvTarget({
    targetOption: input.targetOpt,
  });
  const project = await resolveProjectForEnv({
    ctx: input.ctx,
    pathOpt: input.pathOpt,
    projectOpt: input.projectOpt,
  });
  const projectName = await resolveProjectName(project);
  const envState = await resolveEnvInjection({
    project,
    projectName,
    envName,
    serviceName: executionScope,
    target,
  });

  return await run(resolveInteractiveShellCommand(), {
    cwd: project.projectRoot,
    env: envState.env,
    stdin: "inherit",
  });
}

const handleEnvExec: CommandHandlerFor<typeof execSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  return await runHostCommandWithInjectedEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    envOpt: args.options.env,
    serviceName: args.options.service,
    targetOpt: args.options.target,
    command: args.positionals.command,
    shellCommandOpt: args.options.shellCommand,
    timeout: args.options.timeout,
    lifetime: args.options.lifetime,
  });
};

const handleEnvShell: CommandHandlerFor<typeof shellSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  return await openHostShellWithInjectedEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    envOpt: args.options.env,
    serviceName: args.options.service,
    targetOpt: args.options.target,
  });
};

const handleHostExec: CommandHandlerFor<typeof hostExecSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  return await runHostCommandWithInjectedEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    envOpt: args.options.env,
    scopeName: hostScopeName(args.options),
    targetOpt: args.options.target,
    command: args.positionals.command,
    shellCommandOpt: args.options.shellCommand,
    timeout: args.options.timeout,
    lifetime: args.options.lifetime,
  });
};

const handleHostShell: CommandHandlerFor<typeof hostShellSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  return await openHostShellWithInjectedEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    envOpt: args.options.env,
    scopeName: hostScopeName(args.options),
    targetOpt: args.options.target,
  });
};

const handleEnvUnset: CommandHandlerFor<typeof unsetSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });

  await assertProjectEnvLayerPaths({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
  });
  const projectName = await resolveProjectName(project);
  const envName = resolveRequestedEnvName({
    envOption: args.options.env,
  });

  const modernExists = await envLayersForMutation(project);
  if (!modernExists) {
    // The legacy .hack/.env has no per-service values: refuse a scope rather
    // than remove the global value. Validate the scope and key before
    // resolving a secret store, so a refused argument never reaches a backend.
    assertLegacyEnvScope({
      scope: assertValidProjectEnvScopeName({
        scopeName: args.options.service,
      }),
    });
    const key = await resolveEnvKey({
      key: (args.positionals.key ?? "").trim(),
    });
    const store = await resolveConfiguredSecretStore({ project, projectName });

    const okLegacy = await confirmSafe({
      message: `Unset "${key}" from ${resolveEnvFilePath({ projectDir: project.projectDir, envName })} and ${formatSecretStoreDescriptor({ descriptor: store.descriptor })}${envName ? ` (env ${envName})` : ""}?`,
      initialValue: true,
      nonInteractive: "accept-default",
    });
    if (!okLegacy) {
      return 0;
    }

    const envFile = resolveEnvFilePath({
      projectDir: project.projectDir,
      envName,
    });
    await assertLegacyDotenvGitPrivate({ project, envFile });
    // With keychain access switched off, the keychain backend cannot be
    // asked. The file is still cleaned, and the result says the keychain was
    // not checked instead of failing with a stack trace (HACK-2961). Only
    // that case is skipped: any other backend is asked, and its failures
    // are reported as before.
    const keychainOff =
      store.descriptor.backend === "keychain" && isKeychainDisabled();
    const [dotenvResult, secretDeleted] = await Promise.all([
      removeDotEnvKey({ envFile, key }),
      keychainOff
        ? Promise.resolve(false)
        : store.delete({ key: resolveEnvSecretKey({ key, envName }) }),
    ]);

    const fileOutcome = dotenvResult.changed
      ? `Updated ${envFile}`
      : `No ${key} in ${envFile}`;
    if (keychainOff) {
      const contract = await readHackEnvContract({
        projectDir: project.projectDir,
      });
      // Hack reads the keychain for a declared variable that is a secret,
      // or any declared variable when plaintext is mirrored to the backend.
      const mirrored = (
        await readHackEnvRuntimeConfig({ projectDir: project.projectDir })
      ).storePlaintextInBackend;
      // A contract that cannot be read says nothing about the variable, so
      // it counts as one Hack may read from the keychain.
      const backendRead =
        contract.parseError !== undefined ||
        contract.contract.vars.some(
          (entry) =>
            entry.key === key && (entry.source === "keychain" || mirrored)
        );
      const unchecked =
        "Secret store not checked: keychain access is disabled by HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK";
      if (backendRead) {
        // Hack would read this variable from the keychain, so its value may
        // still be there and come back: not a successful unset.
        const why =
          contract.parseError === undefined
            ? `Hack reads ${key} from the keychain in this project`
            : `The env contract ${contract.path} cannot be read, so Hack cannot tell whether ${key} lives in the keychain`;
        logger.error({
          message: `${fileOutcome} • ${unchecked}. ${why}, so its value may still be there. Run this again with keychain access enabled.`,
        });
        return 1;
      }
      logger.success({ message: `${fileOutcome} • ${unchecked}` });
      return 0;
    }
    logger.success({
      message: [
        fileOutcome,
        secretDeleted
          ? `Deleted from ${formatSecretStoreDescriptor({ descriptor: store.descriptor })}`
          : "No secret entry",
      ].join(" • "),
    });
    return 0;
  }

  const parsedTarget = parseProjectEnvTarget({
    keyOrPath: (args.positionals.key ?? "").trim(),
    scopeOverride: args.options.service,
  });

  const ok = await confirmSafe({
    message: `Unset "${parsedTarget.key}" from ${parsedTarget.scope} in ${envName ?? "default"}?`,
    initialValue: true,
    nonInteractive: "accept-default",
  });
  if (!ok) {
    return 0;
  }

  const result = await unsetProjectEnvValue({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: envName ?? null,
    scope: parsedTarget.scope,
    key: parsedTarget.key,
    local: args.options.local === true,
  });

  logger.success({
    message: result.changed
      ? `Updated ${result.filePath}`
      : `No ${parsedTarget.scope}.${parsedTarget.key} entry to remove`,
  });
  return 0;
};

const handleEnvBackendStatus: CommandHandlerFor<
  typeof backendStatusSpec
> = async ({ ctx, args }): Promise<number> => {
  const project =
    (await nativeFormatEnvProject(ctx.cwd)) ??
    (await findProjectContext(ctx.cwd));
  const controlPlane = await readControlPlaneConfig({
    ...(project ? { projectDir: project.projectDir } : {}),
  });
  const secretsConfig = controlPlane.config.secrets;
  const backendStatus = describeBackendTrustStatus({
    backend: secretsConfig.backend,
    provider: secretsConfig.cloud.provider ?? null,
    storePlaintextInBackend: secretsConfig.storePlaintextInBackend,
  });
  if (args.options.json) {
    process.stdout.write(
      `${JSON.stringify(
        {
          backend: secretsConfig.backend,
          allow_env_auth_refs: secretsConfig.allowEnvAuthRefs,
          store_plaintext_in_backend: secretsConfig.storePlaintextInBackend,
          encrypted_file: secretsConfig.encryptedFile,
          encrypted_file_key_env: ENCRYPTED_FILE_KEY_ENV,
          cloud: secretsConfig.cloud,
          status: {
            storage_mode: backendStatus.storageMode,
            trust_model: backendStatus.trustModel,
            portability: backendStatus.portability,
            plaintext_compatibility: backendStatus.plaintextCompatibility,
            classification: serializeEnvClassificationForJson({
              classification: backendStatus.classification,
            }),
          },
        },
        null,
        2
      )}\n`
    );
    return 0;
  }

  await display.kv({
    title: "Env/secret backend strategy",
    entries: [
      ["backend", secretsConfig.backend],
      [
        "allow_env_auth_refs",
        secretsConfig.allowEnvAuthRefs ? "true" : "false",
      ],
      [
        "store_plaintext_in_backend",
        secretsConfig.storePlaintextInBackend ? "true" : "false",
      ],
      ["encrypted_file_path", secretsConfig.encryptedFile.path],
      ["encrypted_file_key_path", secretsConfig.encryptedFile.keyPath],
      ["encrypted_file_key_env", ENCRYPTED_FILE_KEY_ENV],
      ["cloud_provider", secretsConfig.cloud.provider ?? ""],
      ["cloud_project", secretsConfig.cloud.project ?? ""],
      ["cloud_secret_prefix", secretsConfig.cloud.secretPrefix],
      ["storage_mode", backendStatus.storageMode],
      ["trust_model", backendStatus.trustModel],
      ["portability", backendStatus.portability],
      ["plaintext_compatibility", backendStatus.plaintextCompatibility],
    ],
  });
  return 0;
};

const handleEnvBackendUse: CommandHandlerFor<typeof backendUseSpec> = async ({
  args,
}): Promise<number> => {
  const backend = args.positionals.backend.trim();
  if (!isSecretBackend(backend)) {
    throw new CliUsageError(
      `Invalid backend "${backend}". Expected one of: ${SECRET_BACKEND_VALUES.join(", ")}`
    );
  }

  const providerRaw = args.options.provider?.trim();
  if (providerRaw && !isCloudProvider(providerRaw)) {
    throw new CliUsageError(
      `Invalid --provider "${providerRaw}". Expected one of: ${CLOUD_PROVIDER_VALUES.join(", ")}`
    );
  }

  if (backend === "cloud" && !providerRaw) {
    throw new CliUsageError(
      "Cloud backend requires --provider <aws|gcp|azure|vault>."
    );
  }

  await persistBackendSelection({
    backend,
    storePath: args.options.storePath?.trim() || undefined,
    keyPath: args.options.keyPath?.trim() || undefined,
    provider: providerRaw,
    secretProject: args.options.secretProject?.trim() || undefined,
    secretPrefix: args.options.secretPrefix?.trim() || undefined,
  });

  const controlPlane = await readControlPlaneConfig({});
  const secretsConfig = controlPlane.config.secrets;
  let provisionedKey: {
    readonly keyPath: string;
    readonly source: "env" | "file" | "keychain" | "generated";
  } | null = null;
  if (backend === "encrypted_file" && args.options.provisionKey) {
    provisionedKey = await provisionEncryptedFileKey({
      keyPath: secretsConfig.encryptedFile.keyPath,
      storePath: secretsConfig.encryptedFile.path,
    });
  }
  if (args.options.json) {
    process.stdout.write(
      `${JSON.stringify(
        {
          backend: secretsConfig.backend,
          allow_env_auth_refs: secretsConfig.allowEnvAuthRefs,
          store_plaintext_in_backend: secretsConfig.storePlaintextInBackend,
          encrypted_file: secretsConfig.encryptedFile,
          encrypted_file_key_env: ENCRYPTED_FILE_KEY_ENV,
          encrypted_file_key_provisioned: provisionedKey,
          cloud: secretsConfig.cloud,
        },
        null,
        2
      )}\n`
    );
    return 0;
  }

  await display.kv({
    title: "Env/secret backend updated",
    entries: [
      ["backend", secretsConfig.backend],
      ["encrypted_file_path", secretsConfig.encryptedFile.path],
      ["encrypted_file_key_path", secretsConfig.encryptedFile.keyPath],
      ["encrypted_file_key_env", ENCRYPTED_FILE_KEY_ENV],
      ["encrypted_file_key_source", provisionedKey?.source ?? ""],
      ["cloud_provider", secretsConfig.cloud.provider ?? ""],
      ["cloud_project", secretsConfig.cloud.project ?? ""],
      ["cloud_secret_prefix", secretsConfig.cloud.secretPrefix],
    ],
  });
  if (backend === "encrypted_file") {
    logger.info({
      message: provisionedKey
        ? `Provisioned stable encrypted backend key at ${provisionedKey.keyPath} (${provisionedKey.source}).`
        : `Set ${ENCRYPTED_FILE_KEY_ENV} or provision ${secretsConfig.encryptedFile.keyPath} to avoid repeated macOS keychain prompts for encrypted file backend key access.`,
    });
  } else {
    logger.info({
      message:
        "Secret writes now use the configured backend for keychain-sourced env values.",
    });
  }
  return 0;
};

function parseKeyValueSpec(spec: string): readonly [string, string | null] {
  const trimmed = spec.trim();
  if (trimmed.length === 0) {
    return ["", null];
  }

  const idx = trimmed.indexOf("=");
  if (idx === -1) {
    return [trimmed, null];
  }

  const key = trimmed.slice(0, idx).trim();
  const value = trimmed.slice(idx + 1);
  return [key, value];
}

async function resolveEnvKey(opts: { readonly key: string }): Promise<string> {
  const fromPos = opts.key.trim();
  if (fromPos.length > 0) {
    if (!ENV_KEY_PATTERN.test(fromPos)) {
      throw new CliUsageError(ENV_KEY_INVALID_MESSAGE);
    }
    return fromPos;
  }

  if (!canPrompt()) {
    requireInteractive({
      what: "an env key is required",
      hint: "Pass the key as an argument (e.g. `hack env set AWS_PROFILE <value>`).",
    });
  }

  const key = await text({
    message: "Env key:",
    validate: (value) => {
      const v = value?.trim();
      if (!v) {
        return "Required";
      }
      if (!ENV_KEY_PATTERN.test(v)) {
        return "Use uppercase snake-case (e.g. AWS_PROFILE)";
      }
      return undefined;
    },
  });
  if (isCancel(key)) {
    throw new Error("Canceled");
  }
  return key.trim();
}

/**
 * A secret typed as an argument is accepted, with a value-free warning: the
 * value stays in shell history and is briefly visible to other local processes.
 * The hidden prompt (omit the value) and `--value-stdin` avoid both.
 * `--allow-secret-argv` silences the warning for scripts that chose argv.
 */
function warnSecretArgv(opts: {
  readonly secret: boolean;
  readonly hasPositionalValue: boolean;
  readonly allow: boolean;
}): void {
  if (opts.secret && opts.hasPositionalValue && !opts.allow) {
    logger.warn({
      message:
        "The secret value was passed as an argument, so it is in your shell history. Next time, omit the value for a hidden prompt, or pipe it with --value-stdin.",
    });
  }
}

async function resolveEnvValue(opts: {
  readonly key: string;
  readonly value: string | null;
  readonly secret: boolean;
}): Promise<string> {
  const fromSpec = opts.value;
  if (typeof fromSpec === "string" && fromSpec.length > 0) {
    return fromSpec;
  }

  if (!canPrompt()) {
    requireInteractive({
      what: `a value for "${opts.key}" is required`,
      hint: "Pipe the value on stdin with --value-stdin (e.g. `<secret-source> | hack env add KEY --secret --value-stdin`), or run in a terminal to use the hidden prompt. Never pass secret values as arguments.",
    });
  }

  if (opts.secret) {
    const v = await password({
      message: `Value for secret "${opts.key}":`,
      validate: (value) =>
        !value || value.length === 0 ? "Required" : undefined,
    });
    if (isCancel(v)) {
      throw new Error("Canceled");
    }
    return v;
  }

  const v = await text({
    message: `Value for "${opts.key}":`,
    validate: (value) =>
      !value || value.length === 0 ? "Required" : undefined,
  });
  if (isCancel(v)) {
    throw new Error("Canceled");
  }
  return v;
}

/**
 * Run an env handler with the one-run key override from `--key-file` or
 * `--key-env` (R26). The override carries a path or a variable NAME, never
 * the key; see `project-env-key-override.ts` for its invariant.
 */
function withEnvKeyOverride<C extends AnyCommandSpec>(
  handler: CommandHandlerFor<C>
): CommandHandlerFor<C> {
  return async (input) => {
    const options: Record<string, unknown> = input.args.options;
    const override = parseProjectEnvKeyOverride({
      keyFile:
        typeof options.keyFile === "string" ? options.keyFile : undefined,
      keyEnv: typeof options.keyEnv === "string" ? options.keyEnv : undefined,
      cwd: input.ctx.cwd,
    });
    return await runWithProjectEnvKeyOverride({
      override,
      run: async () => await handler(input),
    });
  };
}

const overlaySpec = defineCommand({
  name: "overlay",
  summary: "List or create env overlays",
  description:
    "An overlay is a named layer, .hack/hack.env.<name>.yaml, selected with --env <name>. Its machine-local layer, .hack/hack.env.<name>.local.yaml, stays ignored by git.",
  group: "Project",
  options: [],
  positionals: [],
  subcommands: [],
} as const);

const overlayListSpec = defineCommand({
  name: "list",
  summary: "List every env overlay of the project (names and paths only)",
  group: "Project",
  options: [optPath, optProject, optJson],
  positionals: [],
  subcommands: [],
} as const);

const overlayAddSpec = defineCommand({
  name: "add",
  summary: "Create an empty env overlay file",
  description:
    "Creates .hack/hack.env.<name>.yaml with no values and refuses a name that already exists. Add values with hack env set --env <name>.",
  group: "Project",
  options: [optPath, optProject, optJson],
  positionals: [{ name: "name", required: true }],
  subcommands: [],
} as const);

const ENV_OVERLAYS_SCHEMA = MACHINE_SCHEMAS.envOverlays;

const handleEnvOverlayList: CommandHandlerFor<typeof overlayListSpec> = async ({
  ctx,
  args,
}) => {
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const overlays = await listProjectEnvOverlays({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
  });
  if (args.options.json === true) {
    emitCliResult({
      result: machineSuccess({
        schema: ENV_OVERLAYS_SCHEMA,
        data: {
          project: await resolveProjectName(project),
          overlays: overlays.map((overlay) =>
            serializeProjectEnvOverlayForJson({ overlay })
          ),
        },
      }),
    });
    return 0;
  }
  if (overlays.length === 0) {
    process.stdout.write("No env overlays.\n");
    return 0;
  }
  for (const overlay of overlays) {
    const state = [
      overlay.exists ? "committed" : null,
      overlay.localExists ? "local" : null,
      overlay.inheritedLocalExists ? "inherited" : null,
      overlay.isDefault ? "default" : null,
    ]
      .filter((value): value is string => value !== null)
      .join(",");
    process.stdout.write(
      `${overlay.name}\t${state || "configured"}\t${relative(project.projectRoot, overlay.path)}\n`
    );
  }
  return 0;
};

const handleEnvOverlayAdd: CommandHandlerFor<typeof overlayAddSpec> = async ({
  ctx,
  args,
}) => {
  // The name becomes a file name, so it is never slugged; a refusal names the
  // grammar, not the argument.
  const name = args.positionals.name.trim();
  const selection = parseEnvConfigSelection(name);
  if (selection !== name || name === "local") {
    throw new CliUsageError(PROJECT_ENV_OVERLAY_NAME_INVALID_MESSAGE);
  }
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  const json = args.options.json === true;
  // With --json, migration and warning lines go to stderr; stdout holds only
  // the envelope.
  if (json) {
    setLoggerBackendOverride({ backend: "console" });
  }
  let created: Awaited<ReturnType<typeof createProjectEnvOverlay>>;
  try {
    // The first YAML layer would hide a legacy hack.env.json project from
    // implicit migration, so migrate first, as the other env writes do.
    const migrated = await maybeMigrateLegacyProjectEnv({
      project,
      projectName: await resolveProjectName(project),
      reason: "mutation",
    });
    try {
      created = await createProjectEnvOverlay({
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        name,
      });
    } catch (error) {
      if (migrated && error instanceof ProjectEnvOverlayExistsError) {
        throw new ProjectEnvOverlayExistsError(error.path, {
          afterMigration: true,
        });
      }
      throw error;
    }
  } finally {
    if (json) {
      setLoggerBackendOverride({ backend: null });
    }
  }
  if (json) {
    emitCliResult({
      result: machineSuccess({
        schema: ENV_OVERLAYS_SCHEMA,
        data: {
          project: await resolveProjectName(project),
          created: serializeProjectEnvOverlayForJson({
            overlay: created.overlay,
          }),
          committed_path_ignored: created.committedIgnored,
          local_path_ignored: created.localIgnored,
        },
      }),
    });
    return 0;
  }
  process.stdout.write(
    `Created ${relative(project.projectRoot, created.overlay.path)}\n`
  );
  if (created.committedIgnored === true) {
    process.stderr.write(
      "WARN: git ignores the new overlay file, so it will not be committed. Check your .gitignore rules.\n"
    );
  }
  if (created.localIgnored === false) {
    process.stderr.write(
      "WARN: git does not ignore the overlay's machine-local layer. Run hack doctor --fix to restore .hack/.gitignore.\n"
    );
  }
  return 0;
};

const handleEnvFixPerms: CommandHandlerFor<typeof fixPermsSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  const project = await resolveProjectForEnv({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    allowUnmigrated: true,
  });
  const result = await fixProjectEnvFilePerms({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
  });
  if (args.options.json === true) {
    process.stdout.write(
      `${JSON.stringify(
        {
          project: await resolveProjectName(project),
          fixed: result.fixed.map((item) => ({
            path: item.path,
            previous_mode: item.previousMode,
            mode: item.mode,
          })),
          already_private: result.alreadyPrivate.map((item) => ({
            path: item.path,
            mode: item.mode,
          })),
          skipped: result.skipped.map((item) => ({
            path: item.path,
            mode: item.mode,
            reason: item.reason,
          })),
          errors: result.errors.map((item) => ({
            path: item.path,
            mode: item.mode,
            reason: item.reason,
          })),
        },
        null,
        2
      )}\n`
    );
    return result.errors.length > 0 ? 1 : 0;
  }

  for (const item of result.fixed) {
    process.stdout.write(
      `Fixed ${item.path} (${item.previousMode} -> ${item.mode})\n`
    );
  }
  for (const item of result.skipped) {
    process.stdout.write(`Skipped ${item.path}: ${item.reason}\n`);
  }
  for (const item of result.errors) {
    process.stderr.write(`Failed ${item.path}: ${item.reason}\n`);
  }
  if (
    result.fixed.length === 0 &&
    result.skipped.length === 0 &&
    result.errors.length === 0
  ) {
    process.stdout.write(
      result.alreadyPrivate.length > 0
        ? "All project env files are already private (0600).\n"
        : "No loose project env files found.\n"
    );
  }
  return result.errors.length > 0 ? 1 : 0;
};

export const envCommand = defineCommand({
  name: "env",
  summary: "Set project env vars and local secrets",
  group: "Integrations",
  expandInRootHelp: true,
  options: [],
  positionals: [],
  subcommands: [
    envMigrateCommand,
    withHandler(listSpec, withEnvKeyOverride(handleEnvList)),
    withHandler(protectSpec, handleEnvProtect),
    withHandler(fixPermsSpec, handleEnvFixPerms),
    withHandler(getSpec, withEnvKeyOverride(handleEnvGet)),
    withHandler(explainSpec, handleEnvExplain),
    withHandler(applySpec, handleEnvApply),
    withHandler(addSpec, withEnvKeyOverride(handleEnvAdd)),
    withHandler(setSpec, withEnvKeyOverride(handleEnvSet)),
    withHandler(hydrateSpec, handleEnvHydrate),
    withHandler(materializeSpec, handleEnvMaterialize),
    withHandler(execSpec, handleEnvExec),
    withHandler(shellSpec, handleEnvShell),
    withHandler(unsetSpec, handleEnvUnset),
    withHandler(
      defineCommand({
        ...overlaySpec,
        subcommands: [
          withHandler(overlayListSpec, handleEnvOverlayList),
          withHandler(overlayAddSpec, handleEnvOverlayAdd),
        ],
      } as const),
      async () => {
        await display.panel({
          title: "Env overlay commands",
          tone: "info",
          lines: [
            "hack env overlay list [--json]",
            "hack env overlay add <name> [--json]",
          ],
        });
        return 0;
      }
    ),
    withHandler(
      defineCommand({
        ...backendSpec,
        subcommands: [
          withHandler(backendStatusSpec, handleEnvBackendStatus),
          withHandler(backendUseSpec, handleEnvBackendUse),
        ],
      } as const),
      async () => {
        await display.panel({
          title: "Env backend commands",
          tone: "info",
          lines: [
            "hack env backend status [--json]",
            "hack env backend use <keychain|encrypted_file|cloud> [--store-path <path>] [--provider <aws|gcp|azure|vault>] [--secret-project <id>] [--secret-prefix <prefix>]",
          ],
        });
        return 0;
      }
    ),
  ],
} as const);

export const hostCommand = defineCommand({
  name: "host",
  summary: "Run host-side commands with project env injected",
  group: "Integrations",
  expandInRootHelp: true,
  description:
    "Use hack host when a command should run on your host machine, not inside the compose network, but still needs Hack-resolved env and host-local rewrites.",
  options: [],
  positionals: [],
  subcommands: [
    hostPsCommand,
    withHandler(hostExecSpec, handleHostExec),
    withHandler(hostShellSpec, handleHostShell),
  ],
} as const);
