import { basename, dirname, resolve } from "node:path";
import {
  DEFAULT_NEW_PROJECT_TLD,
  DEFAULT_OAUTH_ALIAS_TLD,
  DEFAULT_PROJECT_TLD,
  type HACK_PROJECT_DIR_LEGACY,
  HACK_PROJECT_DIR_PRIMARY,
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
  PROJECT_CONFIG_LEGACY_FILENAME,
  PROJECT_ENV_FILENAME,
} from "../constants.ts";
import { parseDotEnv } from "./env.ts";
import { pathExists, readTextFile } from "./fs.ts";
import { getRecord, getString, isRecord } from "./guards.ts";
import {
  LIFECYCLE_RUNNER_CONFIG_ERROR,
  type LifecycleRunner,
  parseLifecycleRunner,
} from "./lifecycle-runner.ts";
import { parseLocalDirectories } from "./local-directories.ts";
import {
  type OpenHostPreference,
  parseOpenHostPreference,
} from "./open-host.ts";
import {
  assertLegacyProjectDirectory,
  discoverProjectInputs,
  inspectProjectInputsAtRoot,
  requireLegacyProjectInputs,
} from "./project-input-selection.ts";
import { normalizeProjectName } from "./project-name.ts";
import {
  type ProjectPrerequisiteValidation,
  validateProjectPrerequisites,
} from "./project-remotes-config.ts";
import {
  type ProjectSharedHelperConfig,
  parseProjectSharedHelpers,
} from "./project-shared-helpers.ts";
import { parseRuntimeEngine, readEngineSetting } from "./runtime-engine.ts";

export type ProjectDirName =
  | typeof HACK_PROJECT_DIR_PRIMARY
  | typeof HACK_PROJECT_DIR_LEGACY;

export interface ProjectContext {
  readonly projectRoot: string;
  /** A launch through a symlink keeps its original name. Never use this path for I/O. */
  readonly selectedRoot?: string;
  readonly projectDirName: ProjectDirName;
  readonly projectDir: string;
  readonly composeFile: string;
  readonly envFile: string;
  readonly configFile: string;
}

export async function findProjectContext(
  startDir: string
): Promise<ProjectContext | null> {
  const selected = await discoverProjectInputs({ startDir });
  if (!selected) {
    return null;
  }
  requireLegacyProjectInputs(selected);
  const directory = selected.composeDirectories[0];
  return directory
    ? buildProjectContext(selected.projectRoot, directory)
    : null;
}

/** Resolve a registered exact root, never an ancestor or a native fake Compose context. */
export async function findProjectContextAtRoot(opts: {
  readonly projectRoot: string;
  readonly projectDirName?: ProjectDirName;
}): Promise<ProjectContext | null> {
  const selected = await inspectProjectInputsAtRoot(opts);
  requireLegacyProjectInputs(selected);
  const directory = opts.projectDirName ?? selected.composeDirectories[0];
  return directory && selected.composeDirectories.includes(directory)
    ? buildProjectContext(selected.projectRoot, directory)
    : null;
}

export function buildProjectContext(
  projectRoot: string,
  dirName: ProjectDirName
): ProjectContext {
  const projectDir = resolve(projectRoot, dirName);
  return {
    projectRoot,
    projectDirName: dirName,
    projectDir,
    composeFile: resolve(projectDir, PROJECT_COMPOSE_FILENAME),
    envFile: resolve(projectDir, PROJECT_ENV_FILENAME),
    configFile: resolve(projectDir, PROJECT_CONFIG_FILENAME),
  };
}

export async function findRepoRootForInit(startDir: string): Promise<string> {
  let current = resolve(startDir);
  while (true) {
    const selected = await inspectProjectInputsAtRoot({ projectRoot: current });
    if (selected.kind === "native" || selected.kind === "conflict") {
      requireLegacyProjectInputs(selected);
    }
    if (await pathExists(resolve(current, "package.json"))) {
      return current;
    }
    if (await pathExists(resolve(current, ".git"))) {
      return current;
    }
    const parent = dirname(current);
    if (parent === current) {
      return resolve(startDir);
    }
    current = parent;
  }
}

/**
 * Find the repository root for format-agnostic project-scoped commands such as
 * `hack setup codex`, `hack setup mcp`, and `hack setup migrate`.
 *
 * Unlike {@link findRepoRootForInit}, this accepts native-format projects and
 * stops at the nearest native project boundary, `package.json`, or `.git`
 * boundary while still refusing conflicting native+legacy inputs.
 */
export async function findRepoRootForSetup(startDir: string): Promise<string> {
  let current = resolve(startDir);
  while (true) {
    const selected = await inspectProjectInputsAtRoot({ projectRoot: current });
    if (selected.kind === "conflict") {
      requireLegacyProjectInputs(selected);
    }
    if (selected.kind === "native") {
      return current;
    }
    if (await pathExists(resolve(current, "package.json"))) {
      return current;
    }
    if (await pathExists(resolve(current, ".git"))) {
      return current;
    }
    const parent = dirname(current);
    if (parent === current) {
      return resolve(startDir);
    }
    current = parent;
  }
}

export function sanitizeProjectSlug(input: string): string {
  return normalizeProjectName(input) ?? "project";
}

export function normalizeEnvConfigName(input: string): string | null {
  const normalized = input
    .trim()
    .toLowerCase()
    .replaceAll("_", "-")
    .replaceAll(" ", "-")
    .replaceAll("/", "-")
    .replaceAll(/[^a-z0-9-]/g, "")
    .replaceAll(/-+/g, "-")
    .replaceAll(/^-|-$/g, "");
  return normalized.length > 0 ? normalized : null;
}

/**
 * `--env` spellings (case-insensitive) that select the base layers and bypass
 * the configured default overlay. An overlay file named for one of these
 * spellings is never selected by name.
 */
export const ENV_BASE_SELECTION_ALIASES: ReadonlySet<string> = new Set([
  "base",
  "default",
  "none",
]);

/**
 * Canonical overlay name: the fixed point of `normalizeEnvConfigName`
 * (lowercase letters and digits joined by single hyphens).
 */
export const ENV_CONFIG_NAME_PATTERN = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

/**
 * Longest accepted overlay name. An overlay name becomes part of several file
 * names in one directory; the longest is the env layer lock's staging name,
 * `hack.env.<name>.local.yaml.lock.<uuid>.owner` (the name plus 68 bytes),
 * which must fit the common 255-byte file name limit with room to spare.
 */
export const ENV_CONFIG_NAME_MAX_LENGTH = 128;

/**
 * Parse a requested overlay selection (CLI `--env`, daemon `env`).
 *
 * - `undefined` input: no selection.
 * - `null`: base layers only (empty, or a base alias in any case).
 * - `string`: the overlay name, exactly as given apart from surrounding
 *   whitespace.
 * - `undefined` for a non-empty input that is not a canonical overlay name
 *   or is longer than {@link ENV_CONFIG_NAME_MAX_LENGTH}: refused. A requested name is never
 *   slugged, so `X=secret` or `QA` cannot silently become `xsecret` or `qa`
 *   and then be printed or written into an overlay file name. Callers must
 *   refuse with fixed text that does not include the input.
 */
export function parseEnvConfigSelection(
  input: string | undefined
): string | null | undefined {
  if (input === undefined) {
    return undefined;
  }

  const trimmed = input.trim();
  if (trimmed.length === 0) {
    return null;
  }

  if (ENV_BASE_SELECTION_ALIASES.has(trimmed.toLowerCase())) {
    return null;
  }

  return trimmed.length <= ENV_CONFIG_NAME_MAX_LENGTH &&
    ENV_CONFIG_NAME_PATTERN.test(trimmed)
    ? trimmed
    : undefined;
}

export function sanitizeBranchSlug(input: string): string {
  const trimmed = input.trim().toLowerCase();
  const replaced = trimmed
    .replaceAll("_", "-")
    .replaceAll(" ", "-")
    .replaceAll("/", "-");
  const cleaned = replaced.replaceAll(/[^a-z0-9-]/g, "");
  return cleaned.replaceAll(/-+/g, "-").replaceAll(/^-|-$/g, "");
}

export function defaultProjectSlugFromPath(repoRoot: string): string {
  return sanitizeProjectSlug(basename(repoRoot));
}

/**
 * The project's effective name: its configured `name`, else the checkout
 * directory, as a sanitized slug. Legacy secret stores (keychain service and
 * encrypted-file scope) are keyed by this name, so every env read, write and
 * migration route must use it to find the same stored values.
 */
export async function resolveEffectiveProjectName(
  ctx: ProjectContext
): Promise<string> {
  const cfg = await readProjectConfig(ctx);
  return projectNameForConfig(cfg, ctx.projectRoot);
}

export function projectNameForConfig(
  cfg: ProjectConfig,
  projectRoot: string
): string {
  const derived = defaultProjectSlugFromPath(projectRoot);
  const raw = (cfg.name ?? derived).trim();
  return sanitizeProjectSlug(raw.length > 0 ? raw : derived);
}

export async function readProjectDevHost(
  ctx: ProjectContext
): Promise<string | null> {
  const cfg = await readProjectConfig(ctx);
  return cfg.devHost ?? (await readLegacyProjectDevHost(ctx));
}

export async function readLegacyProjectDevHost(
  ctx: ProjectContext
): Promise<string | null> {
  // Legacy fallback: older scaffolds wrote DEV_HOST into `.hack/.env`.
  const envText = await readTextFile(ctx.envFile);
  return legacyProjectDevHost(envText);
}

export function legacyProjectDevHost(envText: string | null): string | null {
  if (envText === null) {
    return null;
  }

  const env = parseDotEnv(envText);
  const host = env.DEV_HOST;
  return typeof host === "string" && host.length > 0 ? host : null;
}

/** Routing namespace used by base instances without a configured hostname. */
export function defaultProjectDevHost(projectRoot: string): string {
  return `${defaultProjectSlugFromPath(projectRoot)}.${DEFAULT_PROJECT_TLD}`;
}

export async function readProjectDefaultEnvConfig(opts: {
  readonly projectDir: string;
}): Promise<string | null> {
  // A native-format project selects its overlay as its start does: the
  // compiler's local resolution, including hack.local.json (HACK-2904).
  const { nativeEnvLocalSelection } = await import(
    "./native-env-local-selection.ts"
  );
  const native = await nativeEnvLocalSelection(
    dirname(resolve(opts.projectDir))
  );
  if (native) {
    return native.overlay;
  }
  const config = await readProjectConfig({
    projectRoot: opts.projectDir,
    projectDirName: HACK_PROJECT_DIR_PRIMARY,
    projectDir: opts.projectDir,
    composeFile: resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME),
    envFile: resolve(opts.projectDir, PROJECT_ENV_FILENAME),
    configFile: resolve(opts.projectDir, PROJECT_CONFIG_FILENAME),
  });
  return resolveProjectDefaultEnvOverlay(config);
}

export function resolveProjectDefaultEnvOverlay(
  config: ProjectConfig
): string | null {
  return (
    parseEnvConfigSelection(
      config.env?.defaultOverlay ?? config.defaultEnvConfig
    ) ?? null
  );
}

export interface ProjectConfig {
  readonly runtimeEngineSetting?: unknown;
  readonly prerequisites?: ProjectPrerequisiteValidation;
  readonly name?: string;
  readonly devHost?: string;
  readonly defaultEnvConfig?: string;
  readonly env?: {
    readonly defaultOverlay?: string;
  };
  readonly logs?: ProjectLogsConfig;
  readonly oauth?: ProjectOauthConfig;
  readonly open?: ProjectOpenConfig;
  readonly internal?: ProjectInternalConfig;
  readonly worktree?: ProjectWorktreeConfig;
  readonly sessions?: ProjectSessionsConfig;
  readonly lifecycle?: ProjectLifecycleConfig;
  /** Detached Compose start budgets; the host variables win over them. */
  readonly compose?: ProjectComposeConfig;
  /** Native start settings read by the frontend (HACK-2351). */
  readonly native?: ProjectNativeConfig;
  /**
   * `localDirectories` (HACK-2358): checkout directories, relative to the
   * project root, kept on the runtime's disk instead of the shared source.
   */
  readonly localDirectories?: readonly string[];
  /** Set when `localDirectories` is invalid; starts refuse it. */
  readonly localDirectoriesError?: string;
  readonly ownership: ProjectOwnershipConfig;
  readonly configPath?: string;
  readonly parseError?: string;
  /**
   * Set when `lifecycle.sharedHelpers` is invalid. Startup must refuse it
   * rather than run without helpers: several Compose commands only warn on
   * `parseError`, which would otherwise launch services with no helper.
   */
  readonly sharedHelpersError?: string;
  /** Invalid runner selection must refuse lifecycle effects, not fall back. */
  readonly lifecycleRunnerError?: string;
}

/**
 * `compose` in `.hack/hack.config.json` (HACK-2310). A value that is not an
 * integer is kept as NaN so the budget resolver refuses it with its range
 * message instead of ignoring it.
 */
export interface ProjectComposeConfig {
  /** `compose.startupTimeoutMs`, as `HACK_COMPOSE_STARTUP_TIMEOUT_MS`. */
  readonly startupTimeoutMs?: number;
  /** `compose.startupCeilingMs`, as `HACK_COMPOSE_STARTUP_CEILING_MS`. */
  readonly startupCeilingMs?: number;
  /** `compose.downTimeoutSeconds`, integer 0..600 passed to `docker compose down --timeout`. */
  readonly downTimeoutSeconds?: number;
}

/**
 * Frontend-read settings in `native` of `.hack/hack.config.json`. A value
 * that is not an integer is kept as NaN so its resolver refuses it with its
 * range message. (`native.sourceLimitMiB` is read by the runtime itself.)
 */
export interface ProjectNativeConfig {
  /** `native.startTimeoutSeconds`, as `HACK_NATIVE_START_TIMEOUT_SECONDS`. */
  readonly startTimeoutSeconds?: number;
}

function parseNativeConfig(
  value: Record<string, unknown> | undefined
): ProjectNativeConfig | undefined {
  const raw = value?.startTimeoutSeconds;
  if (raw === undefined) {
    return;
  }
  return {
    startTimeoutSeconds:
      typeof raw === "number" && Number.isSafeInteger(raw) ? raw : Number.NaN,
  };
}

function parseComposeConfig(
  value: Record<string, unknown> | undefined
): ProjectComposeConfig | undefined {
  if (!value) {
    return;
  }
  const read = (key: string): number | undefined => {
    const raw = value[key];
    if (raw === undefined) {
      return;
    }
    return typeof raw === "number" && Number.isSafeInteger(raw)
      ? raw
      : Number.NaN;
  };
  const startupTimeoutMs = read("startupTimeoutMs");
  const startupCeilingMs = read("startupCeilingMs");
  const downTimeoutSeconds = read("downTimeoutSeconds");
  if (
    startupTimeoutMs === undefined &&
    startupCeilingMs === undefined &&
    downTimeoutSeconds === undefined
  ) {
    return;
  }
  return {
    ...(startupTimeoutMs === undefined ? {} : { startupTimeoutMs }),
    ...(startupCeilingMs === undefined ? {} : { startupCeilingMs }),
    ...(downTimeoutSeconds === undefined ? {} : { downTimeoutSeconds }),
  };
}

export interface ProjectOpenConfig {
  /** Browser host preference for `hack open` and `hack branch open`. */
  readonly prefer?: OpenHostPreference;
}

export type ProjectOwnershipMode = "local" | "shared";
export type ProjectOwnershipOwnerType = "user" | "team" | "organization";
export type ProjectOwnershipManager = "local" | "broker";

export interface ProjectOwnershipConfig {
  readonly mode: ProjectOwnershipMode;
  readonly ownerType: ProjectOwnershipOwnerType;
  readonly ownerId: string | null;
  readonly managedBy: ProjectOwnershipManager;
}

type ParsedProjectOwnership = {
  readonly ownership: ProjectOwnershipConfig;
  readonly parseError?: string;
};

export interface ProjectSessionsConfig {
  /**
   * Mux backend for `hack session`.
   * - "auto" (default): detect tmux only.
   * - "tmux": require tmux.
   * - "none": disable sessions.
   */
  readonly mux?: string;
}

export interface ProjectLifecycleConfig {
  /** Persistent host-process runner; omitted means mux. */
  readonly runner?: LifecycleRunner;
  readonly up?: ProjectLifecycleHooks;
  readonly down?: ProjectLifecycleHooks;
  readonly processes?: readonly ProjectLifecycleProcess[];
  /** Identity-verified shared host helpers; see project-shared-helpers.ts. */
  readonly sharedHelpers?: readonly ProjectSharedHelperConfig[];
}

export type ProjectLifecycleSingletonConflictPolicy = "adopt" | "fail";

export interface ProjectLifecycleSingletonConfig {
  readonly ports: readonly number[];
  readonly onConflict?: ProjectLifecycleSingletonConflictPolicy;
}

export interface ProjectLifecycleHooks {
  readonly before?: readonly ProjectLifecycleCommand[];
  readonly after?: readonly ProjectLifecycleCommand[];
}

export interface ProjectLifecycleCommand {
  readonly name?: string;
  readonly command: string;
  readonly cwd?: string;
  readonly persistent?: boolean;
  readonly singleton?: ProjectLifecycleSingletonConfig;
}

export interface ProjectLifecycleProcess {
  readonly name: string;
  readonly command: string;
  readonly cwd?: string;
  readonly singleton?: ProjectLifecycleSingletonConfig;
}

interface ProjectStartupEntry {
  readonly name?: string;
  readonly run: string;
  readonly cwd?: string;
  readonly persistent?: boolean;
  readonly singleton?: ProjectLifecycleSingletonConfig;
}

export type LogsBackend = "compose" | "loki";

export interface ProjectLogsConfig {
  /**
   * Backend preference when following logs (lowest latency is `compose`).
   * If Loki is unreachable, the CLI may still fall back to docker compose logs unless explicitly forced.
   */
  readonly followBackend?: LogsBackend;

  /**
   * Backend preference when printing logs and exiting (queryable history).
   * If Loki is unreachable, the CLI may fall back to docker compose logs unless explicitly forced.
   */
  readonly snapshotBackend?: LogsBackend;

  /**
   * If true, `hack down` will request deletion of all Loki logs for this project.
   */
  readonly clearOnDown?: boolean;

  /**
   * Optional: keep only the most recent logs when `hack down` runs by pruning Loki logs older than this period.
   * Example: "24h", "168h", "7d"
   */
  readonly retentionPeriod?: string;
}

export interface ProjectOauthConfig {
  /**
   * When enabled, the CLI scaffolder will additionally expose each routed service on a public-suffix alias
   * (e.g. `*.hack.gy`) so OAuth providers like Google accept the redirect origin/URI.
   */
  readonly enabled?: boolean;

  /**
   * Optional override for the alias TLD.
   * Example: `gy` → `sickemail.hack.gy`
   */
  readonly tld?: string;
}

export interface ProjectInternalConfig {
  /**
   * When enabled, containers use CoreDNS to resolve *.hack to the Caddy proxy.
   */
  readonly dns?: boolean;

  /**
   * When enabled, mount the Caddy Local CA into containers and set common SSL env vars.
   */
  readonly tls?: boolean;

  /**
   * Optional extra_hosts to inject into every Compose service via the generated
   * `.hack/.internal/compose.override.yml`.
   *
   * Useful when containers need to reach host-local tunnels (e.g. SSM port-forwards)
   * while preserving the original hostname for TLS SNI/certificate validation.
   *
   * Example:
   * {
   *   "content.staging.example.test": "host-gateway",
   *   "api.staging.example.test": "host-gateway"
   * }
   */
  readonly extraHosts?: Record<string, string>;
}

export interface ProjectWorktreeConfig {
  /**
   * When true (default), project commands run from a linked git worktree with
   * no explicit `--branch` default to a branch instance named after the
   * sanitized current git branch. Set to false (`worktree.auto_branch`) to
   * target the base instance from linked worktrees.
   */
  readonly autoBranch?: boolean;
  /** Read eligible primary local env/aliases; false keeps this checkout isolated. */
  readonly inheritLocal?: boolean;
}

/**
 * Resolves whether worktree branch auto-defaulting is enabled (default: true).
 */
export function resolveWorktreeAutoBranch(
  cfg: Pick<ProjectConfig, "worktree"> | undefined
): boolean {
  return cfg?.worktree?.autoBranch !== false;
}

const OAUTH_TLD_LABEL = /^[a-z0-9][a-z0-9-]*$/;

export function parseOauthTld(raw: string | undefined): string | null {
  const label = raw?.trim().toLowerCase();
  return label && OAUTH_TLD_LABEL.test(label) ? label : null;
}

export function resolveProjectOauthTld(
  cfg: ProjectOauthConfig | undefined
): string | null {
  if (!cfg?.enabled) {
    return null;
  }
  return parseOauthTld(cfg.tld) ?? DEFAULT_OAUTH_ALIAS_TLD;
}

/**
 * Returns the OAuth alias only when Hack's generated Caddy routes can serve it.
 * Custom development hosts outside the managed `.hack`/`.hack.local` namespaces retain their
 * primary host unless the project declares and routes an alias itself.
 */
export function resolveProjectOauthAliasHost(opts: {
  readonly devHost: string;
  readonly oauth: ProjectOauthConfig | undefined;
}): string | null {
  const tld = resolveProjectOauthTld(opts.oauth);
  if (!tld) {
    return null;
  }
  if (opts.devHost.endsWith(`.${DEFAULT_NEW_PROJECT_TLD}`)) {
    const prefix = opts.devHost.slice(0, -DEFAULT_NEW_PROJECT_TLD.length);
    return `${prefix}${DEFAULT_PROJECT_TLD}.${tld}`;
  }
  return opts.devHost.endsWith(`.${DEFAULT_PROJECT_TLD}`)
    ? `${opts.devHost}.${tld}`
    : null;
}

/**
 * Every host a branch instance must not share with the base instance: the
 * project's whole managed route family, whatever form `dev_host` is written in
 * (HACK-2284). For a managed project `<p>` that is `<p>.hack`, `<p>.hack.local`
 * and the OAuth alias forms `<p>.hack.<tld>` (the default `gy`, plus the tld of
 * an alias form `dev_host` or of `aliasHost`). A custom `dev_host` outside these
 * namespaces keeps just itself and `aliasHost`. These bases rewrite existing
 * labels; they do not create or claim any routes.
 */
export function resolveProjectRouteBaseHosts(opts: {
  readonly devHost: string;
  readonly aliasHost: string | null;
}): string[] {
  // Host names are case-insensitive; label sites are compared in lowercase.
  const hosts = [opts.devHost, ...(opts.aliasHost ? [opts.aliasHost] : [])].map(
    (host) => host.toLowerCase()
  );
  const project = managedRouteProject(opts.devHost);
  if (project) {
    hosts.push(
      `${project.stem}.${DEFAULT_PROJECT_TLD}`,
      `${project.stem}.${DEFAULT_NEW_PROJECT_TLD}`,
      `${project.stem}.${DEFAULT_PROJECT_TLD}.${DEFAULT_OAUTH_ALIAS_TLD}`,
      ...(project.aliasTld
        ? [`${project.stem}.${DEFAULT_PROJECT_TLD}.${project.aliasTld}`]
        : [])
    );
  }
  return [...new Set(hosts)];
}

const ALIAS_FORM_HOST = /^(?<stem>.+)\.hack\.(?<tld>[a-z0-9-]+)$/;

/** `<p>` and the alias tld of a `<p>.hack`, `<p>.hack.local` or `<p>.hack.<tld>` host. */
function managedRouteProject(
  devHost: string
): { readonly stem: string; readonly aliasTld: string | null } | null {
  const host = devHost.toLowerCase();
  for (const suffix of [
    `.${DEFAULT_NEW_PROJECT_TLD}`,
    `.${DEFAULT_PROJECT_TLD}`,
  ]) {
    if (host.endsWith(suffix) && host.length > suffix.length) {
      return { stem: host.slice(0, -suffix.length), aliasTld: null };
    }
  }
  const alias = ALIAS_FORM_HOST.exec(host);
  return alias?.groups?.stem && alias.groups.tld
    ? { stem: alias.groups.stem, aliasTld: alias.groups.tld }
    : null;
}

export async function readProjectConfig(
  ctx: ProjectContext
): Promise<ProjectConfig> {
  return await readProjectConfigInDirectory(ctx.projectDir);
}

/**
 * `readProjectConfig` for a project directory alone: `hack.config.json`,
 * else the legacy TOML file, else defaults.
 */
export async function readProjectConfigInDirectory(
  projectDir: string
): Promise<ProjectConfig> {
  await assertLegacyProjectDirectory({ projectDir });
  return await readProjectConfigFiles(projectDir);
}

/**
 * The config files alone (`hack.config.json`, else `hack.toml`), with no
 * project-family check: for messages about native-marked projects that may
 * still carry a legacy config file. Not for deciding what a start does.
 */
export async function readProjectConfigFiles(
  projectDir: string
): Promise<ProjectConfig> {
  const ctx = { projectDir };
  const jsonPath = resolve(ctx.projectDir, PROJECT_CONFIG_FILENAME);
  const jsonText = await readTextFile(jsonPath);
  if (jsonText !== null) {
    return parseProjectConfigJson({ text: jsonText, path: jsonPath });
  }

  const tomlPath = resolve(ctx.projectDir, PROJECT_CONFIG_LEGACY_FILENAME);
  const tomlText = await readTextFile(tomlPath);
  if (tomlText !== null) {
    return parseProjectConfigToml({ text: tomlText, path: tomlPath });
  }

  return {
    ownership: defaultProjectOwnership(),
  };
}

function parseProjectConfigJson(opts: {
  readonly text: string;
  readonly path: string;
}): ProjectConfig {
  let parsed: unknown;
  try {
    parsed = JSON.parse(opts.text);
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : "Invalid JSON";
    return {
      parseError: message,
      configPath: opts.path,
      ownership: defaultProjectOwnership(),
    };
  }
  return parseProjectConfigRecord(parsed, opts.path);
}

function parseProjectConfigToml(opts: {
  readonly text: string;
  readonly path: string;
}): ProjectConfig {
  let parsed: unknown;
  try {
    parsed = Bun.TOML.parse(opts.text);
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : "Invalid TOML";
    return {
      parseError: message,
      configPath: opts.path,
      ownership: defaultProjectOwnership(),
    };
  }
  return parseProjectConfigRecord(parsed, opts.path);
}

/** Return the authored overlay settings before normalization. */
export function readAuthoredProjectOverlaySettings(
  value: Record<string, unknown>
) {
  const envConfig = getRecord(value, "env");
  return {
    legacy: [
      getString(value, "defaultEnvConfig"),
      getString(value, "default_env_config"),
    ],
    current: [
      envConfig ? getString(envConfig, "defaultOverlay") : undefined,
      envConfig ? getString(envConfig, "default_overlay") : undefined,
    ],
  } as const;
}

/** Parse an already bounded configuration observation without additional file reads. */
// biome-ignore lint/complexity/noExcessiveCognitiveComplexity: Project config parsing keeps schema migration and legacy compatibility explicit in one parser.
export function parseProjectConfigRecord(
  value: unknown,
  path: string
): ProjectConfig {
  if (!isRecord(value)) {
    return {
      configPath: path,
      parseError: "Project config root must be an object.",
      ownership: defaultProjectOwnership(),
    };
  }

  const hasPrerequisites = [
    "requires",
    "remotes",
    "min_cli_version",
    "tools",
  ].some((key) => value[key] !== undefined);
  const prerequisites = hasPrerequisites
    ? validateProjectPrerequisites(value)
    : undefined;
  const name = getString(value, "name");
  const devHost = getString(value, "dev_host");
  const { legacy, current } = readAuthoredProjectOverlaySettings(value);
  const defaultEnvConfigRaw = legacy[0] ?? legacy[1];
  const envDefaultOverlayRaw = current[0] ?? current[1];
  const logs = parseLogsConfig(getRecord(value, "logs"));
  const oauth = parseOauthConfig(getRecord(value, "oauth"));
  const parsedOpen = parseOpenConfig(getRecord(value, "open"));
  const internal = parseInternalConfig(getRecord(value, "internal"));
  const worktree = parseWorktreeConfig(getRecord(value, "worktree"));
  const sessions = parseSessionsConfig(getRecord(value, "sessions"));
  const compose = parseComposeConfig(getRecord(value, "compose"));
  const native = parseNativeConfig(getRecord(value, "native"));
  const runtimeEngineSetting = readEngineSetting(value);
  const localDirectories =
    value.localDirectories === undefined
      ? undefined
      : parseLocalDirectories(value.localDirectories);
  const localDirectoriesError =
    localDirectories && "error" in localDirectories
      ? localDirectories.error
      : undefined;
  const lifecycleRecord = getRecord(value, "lifecycle");
  const lifecycleRunnerError =
    lifecycleRecord?.runner !== undefined &&
    parseLifecycleRunner(lifecycleRecord.runner) === null
      ? LIFECYCLE_RUNNER_CONFIG_ERROR
      : undefined;
  const lifecycleBase = parseLifecycleConfig(lifecycleRecord);
  const sharedHelpers = parseProjectSharedHelpers(
    lifecycleRecord?.sharedHelpers
  );
  const startup = parseStartupEntries(value.startup);
  const lifecycleMerged = mergeLifecycleWithStartup({
    lifecycle: lifecycleBase,
    startup,
  });
  const lifecycle = sharedHelpers.helpers
    ? { ...lifecycleMerged, sharedHelpers: sharedHelpers.helpers }
    : lifecycleMerged;
  const parsedOwnership = parseProjectOwnership(value.ownership);
  const defaultEnvConfig =
    typeof defaultEnvConfigRaw === "string"
      ? normalizeEnvConfigName(defaultEnvConfigRaw)
      : null;
  const envDefaultOverlay =
    typeof envDefaultOverlayRaw === "string"
      ? normalizeEnvConfigName(envDefaultOverlayRaw)
      : null;
  const parseErrors = [
    ...(prerequisites?.error ? [prerequisites.error.message] : []),
    ...(defaultEnvConfigRaw && defaultEnvConfig === null
      ? [
          "Project defaultEnvConfig/default_env_config must be a non-empty env name.",
        ]
      : []),
    ...(envDefaultOverlayRaw && envDefaultOverlay === null
      ? [
          "Project env.defaultOverlay/default_overlay must be a non-empty env name.",
        ]
      : []),
    ...(parsedOwnership.parseError ? [parsedOwnership.parseError] : []),
    ...(parsedOpen.parseError ? [parsedOpen.parseError] : []),
    ...sharedHelpers.errors,
    ...(lifecycleRunnerError ? [lifecycleRunnerError] : []),
    ...(runtimeEngineSetting !== undefined &&
    !parseRuntimeEngine(runtimeEngineSetting)
      ? ["Project runtime.engine must be compose or native."]
      : []),
    // Kept in parseError so doctor, autostart and project views see an
    // invalid config; up, restart and run refuse before they print it.
    ...(localDirectoriesError ? [localDirectoriesError] : []),
  ];

  return {
    ...(prerequisites ? { prerequisites } : {}),
    ...(name ? { name } : {}),
    ...(devHost ? { devHost } : {}),
    ...(defaultEnvConfig ? { defaultEnvConfig } : {}),
    ...(envDefaultOverlay
      ? { env: { defaultOverlay: envDefaultOverlay } }
      : {}),
    ...(logs ? { logs } : {}),
    ...(oauth ? { oauth } : {}),
    ...(parsedOpen.config ? { open: parsedOpen.config } : {}),
    ...(internal ? { internal } : {}),
    ...(worktree ? { worktree } : {}),
    ...(sessions ? { sessions } : {}),
    ...(lifecycle ? { lifecycle } : {}),
    ...(compose ? { compose } : {}),
    ...(native ? { native } : {}),
    ...(runtimeEngineSetting === undefined ? {} : { runtimeEngineSetting }),
    ...(localDirectories && "entries" in localDirectories
      ? { localDirectories: localDirectories.entries }
      : {}),
    ...(localDirectoriesError ? { localDirectoriesError } : {}),
    ownership: parsedOwnership.ownership,
    ...(parseErrors.length > 0 ? { parseError: parseErrors.join(" ") } : {}),
    ...(sharedHelpers.errors.length > 0
      ? { sharedHelpersError: sharedHelpers.errors.join(" ") }
      : {}),
    ...(lifecycleRunnerError ? { lifecycleRunnerError } : {}),
    configPath: path,
  };
}

function parseOpenConfig(value: Record<string, unknown> | undefined): {
  readonly config?: ProjectOpenConfig;
  readonly parseError?: string;
} {
  if (!value || value.prefer === undefined) {
    return {};
  }
  const prefer = parseOpenHostPreference(value.prefer);
  if (!prefer) {
    return {
      parseError: "Project open.prefer must be 'auto', 'alias', or 'dev'.",
    };
  }
  return { config: { prefer } };
}

export function defaultProjectOwnership(): ProjectOwnershipConfig {
  return {
    mode: "local",
    ownerType: "user",
    ownerId: null,
    managedBy: "local",
  };
}

function parseProjectOwnership(value: unknown): ParsedProjectOwnership {
  if (value === undefined) {
    return { ownership: defaultProjectOwnership() };
  }
  if (!isRecord(value)) {
    return {
      ownership: defaultProjectOwnership(),
      parseError: "Project ownership must be an object.",
    };
  }

  const modeValue = value.mode;
  const mode = parseProjectOwnershipMode(
    typeof modeValue === "string" ? modeValue : undefined
  );
  if (modeValue !== undefined && mode === undefined) {
    return {
      ownership: defaultProjectOwnership(),
      parseError: "Project ownership.mode must be 'local' or 'shared'.",
    };
  }
  if (modeValue === undefined) {
    if (value.owner_type !== undefined || value.owner_id !== undefined) {
      return {
        ownership: defaultProjectOwnership(),
        parseError:
          "Project ownership.mode is required when ownership.owner_type or ownership.owner_id is set.",
      };
    }
    return { ownership: defaultProjectOwnership() };
  }
  if (mode === "local") {
    return { ownership: defaultProjectOwnership() };
  }

  const ownerTypeValue = value.owner_type;
  const ownerType = parseProjectOwnershipOwnerType(
    typeof ownerTypeValue === "string" ? ownerTypeValue : undefined
  );
  if (ownerType === undefined) {
    return {
      ownership: defaultProjectOwnership(),
      parseError:
        "Project ownership.owner_type must be 'user', 'team', or 'organization'.",
    };
  }
  if (ownerType === "user") {
    return {
      ownership: defaultProjectOwnership(),
      parseError:
        "Project shared ownership.owner_type must be 'team' or 'organization'.",
    };
  }

  const ownerIdValue = value.owner_id;
  if (
    ownerIdValue !== undefined &&
    ownerIdValue !== null &&
    typeof ownerIdValue !== "string"
  ) {
    return {
      ownership: defaultProjectOwnership(),
      parseError: "Project ownership.owner_id must be a string when provided.",
    };
  }
  const ownerId = normalizeProjectOwnerId(ownerIdValue);
  if (ownerId === null) {
    return {
      ownership: defaultProjectOwnership(),
      parseError:
        "Project shared ownership.owner_id must be a non-empty string.",
    };
  }

  return {
    ownership: {
      mode: "shared",
      ownerType,
      ownerId,
      managedBy: "broker",
    },
  };
}

function parseProjectOwnershipMode(
  value: string | undefined
): ProjectOwnershipMode | undefined {
  if (value === "local" || value === "shared") {
    return value;
  }
  return undefined;
}

function parseProjectOwnershipOwnerType(
  value: string | undefined
): ProjectOwnershipOwnerType | undefined {
  if (value === "user" || value === "team" || value === "organization") {
    return value;
  }
  return undefined;
}

function normalizeProjectOwnerId(
  value: string | null | undefined
): string | null {
  const trimmed = value?.trim() ?? "";
  return trimmed.length > 0 ? trimmed : null;
}

function parseStartupEntries(
  value: unknown
): readonly ProjectStartupEntry[] | undefined {
  if (!Array.isArray(value)) {
    return undefined;
  }

  const out: ProjectStartupEntry[] = [];
  for (const entry of value) {
    const parsed = parseStartupEntry(entry);
    if (parsed) {
      out.push(parsed);
    }
  }
  return out.length > 0 ? out : undefined;
}

function parseStartupEntry(value: unknown): ProjectStartupEntry | null {
  if (typeof value === "string") {
    const run = value.trim();
    return run.length > 0 ? { run } : null;
  }
  if (!isRecord(value)) {
    return null;
  }

  const run =
    getString(value, "run")?.trim() ?? getString(value, "command")?.trim();
  if (!run) {
    return null;
  }
  const name = getString(value, "name")?.trim();
  const cwd = getString(value, "cwd")?.trim();
  const persistent = value.persistent === true ? true : undefined;
  const singleton = parseLifecycleSingletonConfig(
    getRecord(value, "singleton")
  );

  return {
    ...(name && name.length > 0 ? { name } : {}),
    run,
    ...(cwd && cwd.length > 0 ? { cwd } : {}),
    ...(persistent ? { persistent } : {}),
    ...(singleton ? { singleton } : {}),
  };
}

function mergeLifecycleWithStartup(opts: {
  readonly lifecycle: ProjectLifecycleConfig | undefined;
  readonly startup: readonly ProjectStartupEntry[] | undefined;
}): ProjectLifecycleConfig | undefined {
  const startup = mapStartupEntriesToLifecycle({
    entries: opts.startup ?? [],
  });
  if (
    !opts.lifecycle &&
    startup.before.length === 0 &&
    startup.processes.length === 0
  ) {
    return undefined;
  }

  const lifecycleUpBefore = opts.lifecycle?.up?.before ?? [];
  const lifecycleUpAfter = opts.lifecycle?.up?.after;
  const lifecycleDownBefore = opts.lifecycle?.down?.before;
  const lifecycleDownAfter = opts.lifecycle?.down?.after;
  const lifecycleProcesses = opts.lifecycle?.processes ?? [];

  const upBefore = [...lifecycleUpBefore, ...startup.before];
  const processes = [...lifecycleProcesses, ...startup.processes];

  return buildLifecycleConfig({
    runner: opts.lifecycle?.runner,
    upBefore,
    upAfter: lifecycleUpAfter,
    downBefore: lifecycleDownBefore,
    downAfter: lifecycleDownAfter,
    processes,
  });
}

function mapStartupEntriesToLifecycle(opts: {
  readonly entries: readonly ProjectStartupEntry[];
}): {
  readonly before: readonly ProjectLifecycleCommand[];
  readonly processes: readonly ProjectLifecycleProcess[];
} {
  const before: ProjectLifecycleCommand[] = [];
  const processes: ProjectLifecycleProcess[] = [];
  let generatedProcessIndex = 0;

  for (const entry of opts.entries) {
    if (entry.persistent) {
      generatedProcessIndex += 1;
      processes.push({
        name: entry.name ?? `startup-${generatedProcessIndex}`,
        command: entry.run,
        ...(entry.cwd ? { cwd: entry.cwd } : {}),
        ...(entry.singleton ? { singleton: entry.singleton } : {}),
      });
      continue;
    }

    before.push({
      ...(entry.name ? { name: entry.name } : {}),
      command: entry.run,
      ...(entry.cwd ? { cwd: entry.cwd } : {}),
      ...(entry.singleton ? { singleton: entry.singleton } : {}),
    });
  }

  return { before, processes };
}

function buildLifecycleConfig(opts: {
  readonly runner?: LifecycleRunner;
  readonly upBefore: readonly ProjectLifecycleCommand[];
  readonly upAfter: readonly ProjectLifecycleCommand[] | undefined;
  readonly downBefore: readonly ProjectLifecycleCommand[] | undefined;
  readonly downAfter: readonly ProjectLifecycleCommand[] | undefined;
  readonly processes: readonly ProjectLifecycleProcess[];
}): ProjectLifecycleConfig | undefined {
  const lifecycle: ProjectLifecycleConfig = {
    ...(opts.runner ? { runner: opts.runner } : {}),
    ...(opts.upBefore.length > 0 || opts.upAfter
      ? {
          up: {
            ...(opts.upBefore.length > 0 ? { before: opts.upBefore } : {}),
            ...(opts.upAfter ? { after: opts.upAfter } : {}),
          },
        }
      : {}),
    ...(opts.downBefore || opts.downAfter
      ? {
          down: {
            ...(opts.downBefore ? { before: opts.downBefore } : {}),
            ...(opts.downAfter ? { after: opts.downAfter } : {}),
          },
        }
      : {}),
    ...(opts.processes.length > 0 ? { processes: opts.processes } : {}),
  };

  return Object.keys(lifecycle).length > 0 ? lifecycle : undefined;
}

function parseLifecycleConfig(
  value: Record<string, unknown> | undefined
): ProjectLifecycleConfig | undefined {
  if (!value) {
    return undefined;
  }

  const up = parseLifecycleHooks(getRecord(value, "up"));
  const down = parseLifecycleHooks(getRecord(value, "down"));
  const processes = parseLifecycleProcesses(value.processes);
  const runner = parseLifecycleRunner(value.runner);

  const out: ProjectLifecycleConfig = {
    ...(runner ? { runner } : {}),
    ...(up ? { up } : {}),
    ...(down ? { down } : {}),
    ...(processes ? { processes } : {}),
  };
  return Object.keys(out).length > 0 ? out : undefined;
}

function parseLifecycleHooks(
  value: Record<string, unknown> | undefined
): ProjectLifecycleHooks | undefined {
  if (!value) {
    return undefined;
  }

  const before = parseLifecycleCommands(value.before);
  const after = parseLifecycleCommands(value.after);
  const out: ProjectLifecycleHooks = {
    ...(before ? { before } : {}),
    ...(after ? { after } : {}),
  };
  return Object.keys(out).length > 0 ? out : undefined;
}

function parseLifecycleCommands(
  value: unknown
): readonly ProjectLifecycleCommand[] | undefined {
  if (!Array.isArray(value)) {
    return undefined;
  }

  const out: ProjectLifecycleCommand[] = [];
  for (const entry of value) {
    const parsed = parseLifecycleCommand(entry);
    if (parsed) {
      out.push(parsed);
    }
  }

  return out.length > 0 ? out : undefined;
}

function parseLifecycleCommand(value: unknown): ProjectLifecycleCommand | null {
  if (typeof value === "string") {
    const command = value.trim();
    return command.length > 0 ? { command } : null;
  }
  if (!isRecord(value)) {
    return null;
  }

  const command = getString(value, "command")?.trim();
  if (!command) {
    return null;
  }
  const name = getString(value, "name")?.trim();
  const cwd = getString(value, "cwd")?.trim();
  const persistent = value.persistent === true ? true : undefined;
  const singleton = parseLifecycleSingletonConfig(
    getRecord(value, "singleton")
  );

  return {
    ...(name && name.length > 0 ? { name } : {}),
    command,
    ...(cwd && cwd.length > 0 ? { cwd } : {}),
    ...(persistent ? { persistent } : {}),
    ...(singleton ? { singleton } : {}),
  };
}

function parseLifecycleProcesses(
  value: unknown
): readonly ProjectLifecycleProcess[] | undefined {
  if (!Array.isArray(value)) {
    return undefined;
  }

  const out: ProjectLifecycleProcess[] = [];
  for (const entry of value) {
    const parsed = parseLifecycleProcess(entry);
    if (parsed) {
      out.push(parsed);
    }
  }

  return out.length > 0 ? out : undefined;
}

function parseLifecycleProcess(value: unknown): ProjectLifecycleProcess | null {
  if (!isRecord(value)) {
    return null;
  }

  const name = getString(value, "name")?.trim();
  const command = getString(value, "command")?.trim();
  if (!(name && command)) {
    return null;
  }
  const cwd = getString(value, "cwd")?.trim();
  const singleton = parseLifecycleSingletonConfig(
    getRecord(value, "singleton")
  );

  return {
    name,
    command,
    ...(cwd && cwd.length > 0 ? { cwd } : {}),
    ...(singleton ? { singleton } : {}),
  };
}

function parseLifecycleSingletonConfig(
  value: Record<string, unknown> | undefined
): ProjectLifecycleSingletonConfig | undefined {
  if (!value) {
    return undefined;
  }

  const portsRaw = value.ports;
  if (!Array.isArray(portsRaw)) {
    return undefined;
  }

  const ports = [
    ...new Set(
      portsRaw.flatMap((entry) => {
        if (typeof entry !== "number" || !Number.isInteger(entry)) {
          return [];
        }
        return entry > 0 ? [entry] : [];
      })
    ),
  ];
  if (ports.length === 0) {
    return undefined;
  }

  const onConflictRaw = getString(value, "onConflict")?.trim();
  const onConflict =
    onConflictRaw === "adopt" || onConflictRaw === "fail"
      ? onConflictRaw
      : undefined;

  return {
    ports,
    ...(onConflict ? { onConflict } : {}),
  };
}

function parseWorktreeConfig(
  value: Record<string, unknown> | undefined
): ProjectWorktreeConfig | undefined {
  if (!value) {
    return undefined;
  }

  const autoBranch = parseOptionalBoolean(
    value.auto_branch ?? value.autoBranch
  );

  const inheritLocal = parseOptionalBoolean(
    value.inherit_local ?? value.inheritLocal
  );
  const out: ProjectWorktreeConfig = {
    ...(inheritLocal !== undefined ? { inheritLocal } : {}),
    ...(autoBranch !== undefined ? { autoBranch } : {}),
  };
  return Object.keys(out).length > 0 ? out : undefined;
}

function parseSessionsConfig(
  value: Record<string, unknown> | undefined
): ProjectSessionsConfig | undefined {
  if (!value) {
    return undefined;
  }

  const mux = getString(value, "mux");
  const out: ProjectSessionsConfig = {
    ...(mux ? { mux } : {}),
  };
  return Object.keys(out).length > 0 ? out : undefined;
}

function parseLogsConfig(
  value: Record<string, unknown> | undefined
): ProjectLogsConfig | undefined {
  if (!value) {
    return undefined;
  }

  const followBackend = parseLogsBackend(getString(value, "follow_backend"));
  const snapshotBackend = parseLogsBackend(
    getString(value, "snapshot_backend")
  );
  const clearOnDown = value.clear_on_down === true ? true : undefined;
  const retentionPeriod = getString(value, "retention_period");

  const out: ProjectLogsConfig = {
    ...(followBackend ? { followBackend } : {}),
    ...(snapshotBackend ? { snapshotBackend } : {}),
    ...(clearOnDown ? { clearOnDown } : {}),
    ...(retentionPeriod ? { retentionPeriod } : {}),
  };

  return Object.keys(out).length > 0 ? out : undefined;
}

function parseLogsBackend(value: string | undefined): LogsBackend | undefined {
  if (value === "compose") {
    return "compose";
  }
  if (value === "loki") {
    return "loki";
  }
  return undefined;
}

function parseOauthConfig(
  value: Record<string, unknown> | undefined
): ProjectOauthConfig | undefined {
  if (!value) {
    return undefined;
  }

  const enabled = value.enabled === true ? true : undefined;
  const tld = getString(value, "tld")?.trim();

  const out: ProjectOauthConfig = {
    ...(enabled ? { enabled } : {}),
    ...(tld && tld.length > 0 ? { tld } : {}),
  };

  return Object.keys(out).length > 0 ? out : undefined;
}

function parseInternalConfig(
  value: Record<string, unknown> | undefined
): ProjectInternalConfig | undefined {
  if (!value) {
    return undefined;
  }

  const dns = parseOptionalBoolean(value.dns);
  const tls = parseOptionalBoolean(value.tls);
  const extraHosts = parseStringMap(getRecord(value, "extra_hosts"));

  const out: ProjectInternalConfig = {
    ...(dns !== undefined ? { dns } : {}),
    ...(tls !== undefined ? { tls } : {}),
    ...(extraHosts ? { extraHosts } : {}),
  };

  return Object.keys(out).length > 0 ? out : undefined;
}

function parseStringMap(
  value: Record<string, unknown> | undefined
): Record<string, string> | undefined {
  if (!value) {
    return undefined;
  }

  const out: Record<string, string> = {};
  for (const [keyRaw, valueRaw] of Object.entries(value)) {
    const key = keyRaw.trim();
    if (key.length === 0) {
      continue;
    }
    if (typeof valueRaw !== "string") {
      continue;
    }
    const next = valueRaw.trim();
    if (next.length === 0) {
      continue;
    }
    out[key] = next;
  }

  return Object.keys(out).length > 0 ? out : undefined;
}

function parseOptionalBoolean(value: unknown): boolean | undefined {
  if (value === true) {
    return true;
  }
  if (value === false) {
    return false;
  }
  return undefined;
}

export async function hasHackProjectDir(
  repoRoot: string,
  dirName: ProjectDirName
): Promise<boolean> {
  return await pathExists(resolve(repoRoot, dirName));
}

export function projectDirDisplayName(ctx: ProjectContext): string {
  return basename(dirname(ctx.composeFile));
}
