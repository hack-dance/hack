/**
 * Opt-in: give project containers the host's CA bundle.
 *
 * Some hosts end outbound TLS at a proxy that re-signs every certificate with
 * its own CA (a corporate gateway, or a cloud agent sandbox). The host trusts
 * that CA through `SSL_CERT_FILE` or `NODE_EXTRA_CA_CERTS`; containers get
 * neither the file nor the variables, so every HTTPS download inside one
 * fails verification (`SELF_SIGNED_CERT_IN_CHAIN`, `certificate verify
 * failed`).
 *
 * `containers.host_ca_bundle` in the global config (or `--host-ca-bundle` on
 * `hack up`) is `off` (default), `auto` or a path:
 *
 * - `auto` takes the file `SSL_CERT_FILE` names, else the one
 *   `NODE_EXTRA_CA_CERTS` names. A variable Hack's own `hack global trust`
 *   set is not a host CA and is skipped. Neither set: nothing is applied.
 * - A path names the bundle directly and is read like `SSL_CERT_FILE`.
 *
 * The file is copied, together with Hack's local CA when internal TLS is on,
 * into `<hack home>/host-ca-bundles/<digest>.pem`, and Hack's internal
 * Compose override mounts that copy read-only into every service and points
 * the usual CA variables at it. The copy is named by its content, so a
 * changed bundle is a new mount that `hack up` applies, and a file a running
 * container has mounted is never rewritten.
 *
 * A bundle that cannot be read refuses the start with `E_CONFIG_INVALID` and
 * a `reason` in `detail`; it is never skipped silently.
 *
 * Certificates are public: paths and counts may be logged, and the copy is
 * world-readable so a container's non-root user can read it.
 */
import { AsyncLocalStorage } from "node:async_hooks";
import { createHash } from "node:crypto";
import { stat } from "node:fs/promises";
import { homedir } from "node:os";
import { isAbsolute, join, resolve } from "node:path";
import { HackCliError } from "./cli-result.ts";
import { readGlobalConfig } from "./config.ts";
import { resolveGlobalHackDir } from "./config-paths.ts";
import { ensureDir, readTextFile, writeTextFileIfChanged } from "./fs.ts";
import { isRecord } from "./guards.ts";
import {
  resolveHackHostTrustBundlePath,
  resolveHackLocalCaCertPath,
} from "./local-ca.ts";
import {
  ensurePublicTrustFileReadable,
  PUBLIC_TRUST_FILE_MODE,
} from "./public-trust-file-mode.ts";

export const HOST_CA_BUNDLE_CONFIG_KEY = "containers.host_ca_bundle" as const;
export const HOST_CA_BUNDLE_FLAG = "--host-ca-bundle" as const;

/** Where the bundle is mounted in every service. */
export const HOST_CA_BUNDLE_CONTAINER_PATH =
  "/etc/hack/ca/host-ca-bundle.pem" as const;

/**
 * Variables that replace a tool's whole trust store. They may only point at
 * a complete bundle (public roots plus the extra CA).
 */
const REPLACE_VARIABLES = [
  "SSL_CERT_FILE",
  "REQUESTS_CA_BUNDLE",
  "CURL_CA_BUNDLE",
  "GIT_SSL_CAINFO",
] as const;

/** Every variable the setting can set, in the order it is written. */
export const HOST_CA_VARIABLES = [
  "SSL_CERT_FILE",
  "NODE_EXTRA_CA_CERTS",
  "REQUESTS_CA_BUNDLE",
  "CURL_CA_BUNDLE",
  "GIT_SSL_CAINFO",
] as const;

/** Named reasons in the `detail` of a refusal, and in the native notice. */
export type HostCaBundleRefusalReason =
  | "host_ca_bundle_missing"
  | "host_ca_bundle_not_a_file"
  | "host_ca_bundle_unreadable"
  | "host_ca_bundle_too_large"
  | "host_ca_bundle_not_pem";

/** Named reason for a native start, where the setting does not apply. */
export const HOST_CA_BUNDLE_NATIVE_REASON =
  "host_ca_bundle_native_unsupported" as const;

/** Larger than any real trust store; bounds what one start reads and copies. */
const MAX_BUNDLE_BYTES = 8 * 1024 * 1024;

const STORE_DIR_NAME = "host-ca-bundles";
const PEM_CERTIFICATE =
  /-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+?-----END CERTIFICATE-----/g;
const WHITESPACE = /\s+/g;

/** The same files `hack global trust` reads for its combined bundle. */
export const SYSTEM_CA_BUNDLE_CANDIDATES = [
  "/etc/ssl/certs/ca-certificates.crt",
  "/etc/pki/tls/certs/ca-bundle.crt",
  "/etc/ssl/ca-bundle.pem",
  "/etc/ssl/cert.pem",
] as const;

export type HostCaBundleSetting =
  | { readonly mode: "off" }
  | { readonly mode: "auto" }
  | { readonly mode: "path"; readonly path: string };

/**
 * A setting value: `off`, `auto` or a path. `false` and `true` read as `off`
 * and `auto`, since `hack config set` stores bare `false`/`true` as booleans.
 * A path is absolute, or starts with `~/`; with `cwd` (the command-line flag)
 * a relative path is resolved against it. Throws a plain `Error` whose
 * message is complete for the user.
 */
export function parseHostCaBundleSetting(
  value: unknown,
  opts?: { readonly cwd?: string; readonly home?: string }
): HostCaBundleSetting {
  if (value === false) {
    return { mode: "off" };
  }
  if (value === true) {
    return { mode: "auto" };
  }
  const invalid = `${HOST_CA_BUNDLE_CONFIG_KEY} must be off, auto or the path of a CA bundle file`;
  if (typeof value !== "string") {
    throw new Error(`${invalid} (got ${JSON.stringify(value)}).`);
  }
  const trimmed = value.trim();
  const keyword = trimmed.toLowerCase();
  if (keyword === "off" || keyword === "auto") {
    return { mode: keyword };
  }
  if (trimmed.length === 0) {
    throw new Error(`${invalid} (got an empty value).`);
  }
  if (trimmed === "~" || trimmed.startsWith("~/")) {
    return {
      mode: "path",
      path: resolve(opts?.home ?? homedir(), trimmed.slice(2)),
    };
  }
  if (isAbsolute(trimmed)) {
    return { mode: "path", path: resolve(trimmed) };
  }
  if (opts?.cwd !== undefined) {
    return { mode: "path", path: resolve(opts.cwd, trimmed) };
  }
  throw new Error(
    `${invalid}; a path must be absolute or start with ~/ (got ${JSON.stringify(value)}).`
  );
}

/** Where the bundle comes from, and how its variable is read by tools. */
export type HostCaBundleSource = {
  readonly path: string;
  /** The host variable that named the file; `null` for an explicit path. */
  readonly variable: "SSL_CERT_FILE" | "NODE_EXTRA_CA_CERTS" | null;
  /**
   * `replace`: a whole trust store (`SSL_CERT_FILE`, an explicit path).
   * `append`: extra CAs only (`NODE_EXTRA_CA_CERTS`), which need public
   * roots added before a replace-semantics variable may point at them.
   */
  readonly semantics: "replace" | "append";
};

/**
 * The source a setting selects, or `null` when nothing applies. Pure.
 *
 * `ownPaths` are files Hack itself exports through the same variables (its
 * local CA and its host trust bundle): they hold no host CA, and containers
 * already get them, so `auto` skips a variable that names one.
 */
export function selectHostCaBundleSource(opts: {
  readonly setting: HostCaBundleSetting;
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly ownPaths?: readonly string[];
}): HostCaBundleSource | null {
  if (opts.setting.mode === "off") {
    return null;
  }
  if (opts.setting.mode === "path") {
    return { path: opts.setting.path, variable: null, semantics: "replace" };
  }
  const own = new Set((opts.ownPaths ?? []).map((path) => resolve(path)));
  for (const [variable, semantics] of [
    ["SSL_CERT_FILE", "replace"],
    ["NODE_EXTRA_CA_CERTS", "append"],
  ] as const) {
    const value = opts.env[variable]?.trim();
    if (value && isAbsolute(value) && !own.has(resolve(value))) {
      return { path: resolve(value), variable, semantics };
    }
  }
  return null;
}

/** The certificates in PEM text, in order, without anything between them. */
export function pemCertificates(text: string): string[] {
  return text.match(PEM_CERTIFICATE) ?? [];
}

/**
 * One PEM file with every certificate of `texts`, in order, each once. Two
 * blocks are the same certificate when their base64 bodies match.
 */
export function mergePemBundles(texts: readonly string[]): string {
  const seen = new Set<string>();
  const kept: string[] = [];
  for (const text of texts) {
    for (const certificate of pemCertificates(text)) {
      const body = certificate.replace(WHITESPACE, "");
      if (!seen.has(body)) {
        seen.add(body);
        kept.push(certificate.trim());
      }
    }
  }
  return kept.length === 0 ? "" : `${kept.join("\n")}\n`;
}

/**
 * The variables Hack sets for one service. With an incomplete bundle only
 * the append-semantics `NODE_EXTRA_CA_CERTS` is set, so no tool loses its
 * public roots. A variable the service sets itself under `environment` is
 * left out: the project file wins.
 */
export function hostCaBundleEnvironment(opts: {
  readonly complete: boolean;
  readonly serviceKeys?: readonly string[];
}): Record<string, string> {
  const own = new Set(opts.serviceKeys ?? []);
  const environment: Record<string, string> = {};
  for (const variable of HOST_CA_VARIABLES) {
    const replaces = (REPLACE_VARIABLES as readonly string[]).includes(
      variable
    );
    if (own.has(variable) || (replaces && !opts.complete)) {
      continue;
    }
    environment[variable] = HOST_CA_BUNDLE_CONTAINER_PATH;
  }
  return environment;
}

/**
 * The variable names a Compose service sets under `environment`, in either
 * the mapping or the list form. `env_file` entries are not read.
 */
export function composeServiceEnvironmentKeys(definition: unknown): string[] {
  if (!isRecord(definition)) {
    return [];
  }
  const environment = definition.environment;
  if (Array.isArray(environment)) {
    return environment
      .filter((item): item is string => typeof item === "string")
      .map((item) => item.split("=", 1)[0]?.trim() ?? "")
      .filter((key) => key.length > 0);
  }
  return isRecord(environment) ? Object.keys(environment) : [];
}

/** What a start mounts: the copy's host path and whether it is complete. */
export type HostCaBundleMount = {
  /** Absolute host path of Hack's copy. */
  readonly hostPath: string;
  /** True when replace-semantics variables may point at the copy. */
  readonly complete: boolean;
  readonly source: HostCaBundleSource;
  /** Number of certificates in the copy. */
  readonly certificates: number;
};

/** The request of the running command; `undefined` outside `hack up`. */
type HostCaBundleRequest = {
  readonly setting: HostCaBundleSetting;
};

// One invocation only: the flag never becomes an environment override that a
// project's own nested Hack commands would inherit.
const requestScope = new AsyncLocalStorage<HostCaBundleRequest>();

/** Runs `fn` with `--host-ca-bundle` taking precedence over the config key. */
export function withHostCaBundleRequest<T>(
  setting: HostCaBundleSetting,
  fn: () => T
): T {
  return requestScope.run({ setting }, fn);
}

/** The effective setting and where it came from. */
export async function readHostCaBundleSetting(): Promise<{
  readonly setting: HostCaBundleSetting;
  readonly origin: "flag" | "config" | "default";
}> {
  const request = requestScope.getStore();
  if (request) {
    return { setting: request.setting, origin: "flag" };
  }
  const configured = await readGlobalConfig({
    path: HOST_CA_BUNDLE_CONFIG_KEY,
  });
  if (configured === undefined) {
    return { setting: { mode: "off" }, origin: "default" };
  }
  try {
    return { setting: parseHostCaBundleSetting(configured), origin: "config" };
  } catch (error) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: `${error instanceof Error ? error.message : String(error)} Fix it with: hack config set --global ${HOST_CA_BUNDLE_CONFIG_KEY} off`,
      detail: { reason: "host_ca_bundle_setting_invalid" },
    });
  }
}

/** Files Hack exports through the CA variables itself; never a host CA. */
function hackOwnTrustPaths(): string[] {
  const bundle = resolveHackHostTrustBundlePath();
  return [
    bundle,
    resolveHackLocalCaCertPath(),
    resolve(bundle, "..", "caddy-verified-authority.crt"),
  ];
}

/**
 * The source the effective setting selects from this process's environment,
 * or `null`. Reads the global config; touches no bundle file.
 */
export async function resolveHostCaBundleSource(opts?: {
  readonly env?: Readonly<Record<string, string | undefined>>;
}): Promise<{
  readonly source: HostCaBundleSource | null;
  readonly origin: "flag" | "config" | "default";
}> {
  const { setting, origin } = await readHostCaBundleSetting();
  return {
    source: selectHostCaBundleSource({
      setting,
      env: opts?.env ?? process.env,
      ownPaths: hackOwnTrustPaths(),
    }),
    origin,
  };
}

function describeSource(opts: {
  readonly source: HostCaBundleSource;
  readonly origin: "flag" | "config" | "default";
}): string {
  const setting =
    opts.origin === "flag" ? HOST_CA_BUNDLE_FLAG : HOST_CA_BUNDLE_CONFIG_KEY;
  return opts.source.variable === null
    ? `${setting} names ${opts.source.path}`
    : `${setting} is auto and ${opts.source.variable} names ${opts.source.path}`;
}

function refusal(opts: {
  readonly reason: HostCaBundleRefusalReason;
  readonly problem: string;
  readonly source: HostCaBundleSource;
  readonly origin: "flag" | "config" | "default";
}): HackCliError {
  const fix =
    opts.origin === "flag"
      ? `Pass a readable PEM bundle to ${HOST_CA_BUNDLE_FLAG}, or drop the flag.`
      : `Point it at a readable PEM bundle, or turn it off with: hack config set --global ${HOST_CA_BUNDLE_CONFIG_KEY} off`;
  return new HackCliError({
    code: "E_CONFIG_INVALID",
    message: `Host CA bundle refused (${opts.reason}): ${describeSource(opts)}, ${opts.problem}. No service was started or changed. ${fix}`,
    detail: {
      reason: opts.reason,
      path: opts.source.path,
      variable: opts.source.variable,
      setting: opts.origin,
    },
  });
}

async function readSourceBundle(opts: {
  readonly source: HostCaBundleSource;
  readonly origin: "flag" | "config" | "default";
}): Promise<string> {
  const refuse = (reason: HostCaBundleRefusalReason, problem: string) =>
    refusal({ ...opts, reason, problem });
  let size: number;
  try {
    const info = await stat(opts.source.path);
    if (!info.isFile()) {
      throw refuse("host_ca_bundle_not_a_file", "which is not a file");
    }
    size = info.size;
  } catch (error) {
    if (error instanceof HackCliError) {
      throw error;
    }
    const code = isRecord(error) ? error.code : undefined;
    throw code === "ENOENT" || code === "ENOTDIR"
      ? refuse("host_ca_bundle_missing", "which does not exist")
      : refuse("host_ca_bundle_unreadable", "which cannot be read");
  }
  if (size > MAX_BUNDLE_BYTES) {
    throw refuse(
      "host_ca_bundle_too_large",
      `which is larger than ${MAX_BUNDLE_BYTES / (1024 * 1024)} MiB`
    );
  }
  const text = await readTextFile(opts.source.path);
  if (text === null) {
    throw refuse("host_ca_bundle_unreadable", "which cannot be read");
  }
  if (pemCertificates(text).length === 0) {
    throw refuse("host_ca_bundle_not_pem", "which holds no PEM certificate");
  }
  return text;
}

async function firstReadable(
  candidates: readonly string[]
): Promise<string | null> {
  for (const candidate of candidates) {
    const text = await readTextFile(candidate);
    if (text !== null && pemCertificates(text).length > 0) {
      return text;
    }
  }
  return null;
}

/**
 * The bundle a start mounts, or `null` when the setting is off or selects
 * nothing. Reads the source, adds public roots to an append-semantics source
 * and Hack's local CA when given, and writes the copy into Hack's home.
 * Refuses a source that cannot be used.
 */
export async function prepareHostCaBundleMount(opts: {
  /** Hack's local CA certificate, when internal TLS trust is on. */
  readonly localCaPath: string | null;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly hackHome?: string;
  readonly systemBundleCandidates?: readonly string[];
}): Promise<HostCaBundleMount | null> {
  const { source, origin } = await resolveHostCaBundleSource({
    env: opts.env,
  });
  if (source === null) {
    return null;
  }
  const hostPem = await readSourceBundle({ source, origin });
  // Extra CAs alone would strip public roots from every tool that reads a
  // replace-semantics variable, so complete them from the system bundle.
  const systemPem =
    source.semantics === "append"
      ? await firstReadable(
          opts.systemBundleCandidates ?? SYSTEM_CA_BUNDLE_CANDIDATES
        )
      : null;
  const localCaPem =
    opts.localCaPath === null ? null : await readTextFile(opts.localCaPath);
  const text = mergePemBundles([
    ...(systemPem === null ? [] : [systemPem]),
    hostPem,
    ...(localCaPem === null ? [] : [localCaPem]),
  ]);
  const digest = createHash("sha256").update(text).digest("hex").slice(0, 16);
  const directory = join(
    opts.hackHome ?? resolveGlobalHackDir(),
    STORE_DIR_NAME
  );
  const hostPath = join(directory, `${digest}.pem`);
  await ensureDir(directory, 0o755);
  await writeTextFileIfChanged(hostPath, text, PUBLIC_TRUST_FILE_MODE);
  // A strict umask masks the create mode; an unchanged copy is not rewritten.
  await ensurePublicTrustFileReadable(hostPath);
  return {
    hostPath,
    complete: source.semantics === "replace" || systemPem !== null,
    source,
    certificates: pemCertificates(text).length,
  };
}

/** One line for a native start that the setting would otherwise change. */
export function hostCaBundleNativeNotice(source: HostCaBundleSource): string {
  return `${HOST_CA_BUNDLE_CONFIG_KEY} is not applied on the native backend (${HOST_CA_BUNDLE_NATIVE_REASON}): services do not get ${source.path}. Use the Compose backend where containers need the host's CA bundle.`;
}

/**
 * The doctor hint: the host names a CA bundle and the setting is off, so a
 * container behind a re-signing proxy would fail TLS verification. `null`
 * when the setting is on, or the host names no bundle of its own. Pure.
 */
export function hostCaBundleHint(opts: {
  readonly setting: HostCaBundleSetting;
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly ownPaths?: readonly string[];
}): string | null {
  if (opts.setting.mode !== "off") {
    return null;
  }
  const source = selectHostCaBundleSource({
    setting: { mode: "auto" },
    env: opts.env,
    ownPaths: opts.ownPaths,
  });
  if (source === null || source.variable === null) {
    return null;
  }
  return `Host sets ${source.variable}, and containers do not get that CA bundle. If HTTPS fails inside a container (SELF_SIGNED_CERT_IN_CHAIN, certificate verify failed), run: hack config set --global ${HOST_CA_BUNDLE_CONFIG_KEY} auto`;
}

/** {@link hostCaBundleHint} for this host: its config and environment. */
export async function readHostCaBundleHint(): Promise<string | null> {
  const { setting } = await readHostCaBundleSetting();
  return hostCaBundleHint({
    setting,
    env: process.env,
    ownPaths: hackOwnTrustPaths(),
  });
}
