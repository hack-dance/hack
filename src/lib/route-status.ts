import { isIP } from "node:net";
import { YAML } from "bun";
import {
  DEFAULT_NEW_PROJECT_TLD,
  DEFAULT_OAUTH_ALIAS_ROOT,
  DEFAULT_PROJECT_TLD,
} from "../constants.ts";
import { isCaddySiteLabel } from "./branch-hosts.ts";
import { isRecord } from "./guards.ts";
import { isLoopbackAddress } from "./proxy-loopback.ts";
import { concreteCaddySiteUrls } from "./runtime-host-metadata.ts";
import type { RuntimeContainer } from "./runtime-projects.ts";
import { exec } from "./shell.ts";

const WHITESPACE = /\s+/;
const TRAILING_DOT = /\.$/;
const BRACKET_EDGES = /^\[|\]$/g;
const DOCKER_PORT_ENTRY =
  /(?:(?<host>\[[^\]]+\]|[^:\s,]+):)?(?<pub>\d+)(?:-\d+)?->(?<target>\d+)(?:-\d+)?\/(?<proto>tcp|udp)/i;
const SHORT_COMPOSE_PORT =
  /^(?:(?<host>\[[^\]]+\]|[^:/]+):)?(?<pub>\d+)(?:-\d+)?:(?<target>\d+)(?:-\d+)?(?:\/(?<proto>tcp|udp))?$/i;
const CADDY_UPSTREAMS_PATTERN =
  /\{\{\s*upstreams\s+(?:(?<scheme>http|https|h2c)\s+)?(?<port>[1-9]\d{0,4})\s*\}\}/i;
const REVERSE_PROXY_PORT_PATTERN =
  /(?:(?<scheme>http|https|h2c):\/\/)?(?:\[[^\]]+\]|[^\s:/]*):(?<port>[1-9]\d{0,4})(?:$|\s|\/)/i;
const CADDY_HOST_SPLIT = /[\s,]+/;
const CADDY_PREFIX_PATTERN = /^(caddy(?:_\d+)?)\.reverse_proxy$/;

const HACK_MANAGED_SUFFIXES: readonly string[] = [
  DEFAULT_NEW_PROJECT_TLD,
  DEFAULT_PROJECT_TLD,
  DEFAULT_OAUTH_ALIAS_ROOT,
];

/** Serving state for a route: confirmed boolean or unknown when runtime could not be observed. */
export type RouteServingState = boolean | "unknown";

/** DNS resolution state for a route host (HACK-3261). */
export type RouteDnsState =
  | "resolves"
  | "unconfigured"
  | "wrong_address"
  | "unknown";

/** Upstream transport protocol parsed from a Caddy reverse_proxy directive. */
export type RouteUpstreamProtocol = "http" | "https" | "h2c";

/** Parsed upstream target port and protocol for a routed service. */
export type RouteUpstream = {
  readonly port: number;
  readonly protocol: RouteUpstreamProtocol;
};

/** Loopback endpoint reachable directly on the host without DNS. */
export type DirectLoopbackEndpoint = {
  readonly host: string;
  readonly port: number;
  readonly protocol?: "http" | "https";
};

/** Published host loopback TCP binding linked to its container target port. */
export type DirectLoopbackPublication = {
  readonly host: string;
  readonly port: number;
  readonly targetPort: number;
};

/** Parsed Caddy reverse_proxy upstream target ports and protocols for one Compose service. */
export type ServiceRouteUpstreams = {
  readonly byHost: ReadonlyMap<string, RouteUpstream>;
  readonly defaultUpstream: RouteUpstream | null;
};

/**
 * Per-route serving and DNS status emitted by `up`, `status`, and `open`
 * (both JSON and human output).
 */
export type RouteStatus = {
  readonly url: string;
  readonly host: string;
  readonly service: string | null;
  readonly serving: RouteServingState;
  readonly dns: RouteDnsState;
  readonly resolved_addresses?: readonly string[];
  readonly dns_fix_command?: string;
  readonly loopback_url?: string;
};

/** Raw system resolver lookup result for one hostname. */
export type HostAddressLookupResult =
  | { readonly state: "resolved"; readonly addresses: readonly string[] }
  | { readonly state: "no-answer" }
  | { readonly state: "unknown" };

/** Candidate route before DNS & loopback inspection. */
export type RouteCandidate = {
  readonly url: string;
  readonly service: string | null;
  readonly serving: RouteServingState;
  readonly directLoopback?: DirectLoopbackEndpoint | null;
  readonly devHost?: string | null;
};

/**
 * Human-readable label for a {@link RouteDnsState}.
 */
export function formatRouteDnsState(dns: RouteDnsState): string {
  return dns === "wrong_address" ? "wrong address" : dns;
}

/**
 * Query the OS resolver (hosts file and local overrides included) for all
 * addresses of `hostname` in a bounded child process.
 */
export async function lookupSystemHostAddresses(opts: {
  readonly hostname: string;
  readonly platform?: NodeJS.Platform;
  readonly execute?: typeof exec;
}): Promise<HostAddressLookupResult> {
  const mac = (opts.platform ?? process.platform) === "darwin";
  try {
    const result = await (opts.execute ?? exec)(
      mac
        ? ["/usr/bin/dscacheutil", "-q", "host", "-a", "name", opts.hostname]
        : ["getent", "ahosts", opts.hostname],
      { timeoutMs: 500, stdin: "ignore", maxStdoutBytes: 16_384 }
    );
    if (result.exitCode !== 0) {
      return !mac && result.exitCode === 2
        ? { state: "no-answer" }
        : { state: "unknown" };
    }
    const addresses = parseSystemResolverOutput({
      stdout: result.stdout,
      mac,
    });
    return addresses.length > 0
      ? { state: "resolved", addresses }
      : { state: "no-answer" };
  } catch {
    return { state: "unknown" };
  }
}

/**
 * Create a cached, bounded-concurrency resolver lookup pool so multi-project
 * `status` scans never spawn an unbounded burst of resolver processes.
 */
export function createRouteDnsLookupPool(opts?: {
  readonly concurrency?: number;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): (hostname: string) => Promise<HostAddressLookupResult> {
  const limit = Math.max(1, opts?.concurrency ?? 4);
  const baseLookup =
    opts?.lookup ??
    ((hostname: string) => lookupSystemHostAddresses({ hostname }));
  const cache = new Map<string, Promise<HostAddressLookupResult>>();
  const queue: Array<() => void> = [];
  let active = 0;

  const acquire = async (): Promise<void> => {
    if (active < limit) {
      active += 1;
      return;
    }
    await new Promise<void>((resolveWait) => {
      queue.push(() => {
        active += 1;
        resolveWait();
      });
    });
  };

  const release = (): void => {
    active = Math.max(0, active - 1);
    const next = queue.shift();
    if (next) {
      next();
    }
  };

  return (hostname: string) => {
    const key = hostname.toLowerCase();
    const existing = cache.get(key);
    if (existing) {
      return existing;
    }
    const pending = (async () => {
      await acquire();
      try {
        return await baseLookup(hostname);
      } finally {
        release();
      }
    })();
    cache.set(key, pending);
    return pending;
  };
}

function parseSystemResolverOutput(opts: {
  readonly stdout: string;
  readonly mac: boolean;
}): string[] {
  const seen = new Set<string>();
  for (const line of opts.stdout.split("\n")) {
    const fields = line.trim().split(WHITESPACE);
    if (
      opts.mac &&
      !["ip_address:", "ipv6_address:"].includes(fields[0] ?? "")
    ) {
      continue;
    }
    const address = fields[opts.mac ? 1 : 0];
    if (address && isIP(address) !== 0) {
      seen.add(address);
    }
  }
  return [...seen];
}

function isPrivateContainerAddress(address: string): boolean {
  if (isIP(address) === 6) {
    const lower = address.toLowerCase();
    return lower.startsWith("fc") || lower.startsWith("fd");
  }
  if (isIP(address) !== 4) {
    return false;
  }
  const parts = address.split(".").map((part) => Number(part));
  const [a, b] = parts;
  if (a === undefined || b === undefined) {
    return false;
  }
  return (
    a === 10 ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 198 && (b === 18 || b === 19))
  );
}

function isExpectedRouteAddress(opts: {
  readonly address: string;
  readonly backend: "compose" | "native";
  readonly expectedAddresses?: readonly string[] | null;
}): boolean {
  if (opts.backend === "native") {
    if (opts.expectedAddresses && opts.expectedAddresses.length > 0) {
      return opts.expectedAddresses.includes(opts.address);
    }
    // Native HTTPS frontend binds exclusively to 127.0.0.1 (src/backends/native-project-https.ts).
    return opts.address === "127.0.0.1";
  }
  if (isLoopbackAddress(opts.address)) {
    return true;
  }
  if (opts.expectedAddresses && opts.expectedAddresses.length > 0) {
    return opts.expectedAddresses.includes(opts.address);
  }
  return isPrivateContainerAddress(opts.address);
}

function normalizeHostname(raw: string): string {
  return raw.trim().toLowerCase().replace(TRAILING_DOT, "");
}

function isBuiltInHackHostname(normalized: string): boolean {
  return (
    normalized === DEFAULT_NEW_PROJECT_TLD ||
    normalized.endsWith(`.${DEFAULT_NEW_PROJECT_TLD}`) ||
    normalized === DEFAULT_PROJECT_TLD ||
    normalized.endsWith(`.${DEFAULT_PROJECT_TLD}`) ||
    normalized === DEFAULT_OAUTH_ALIAS_ROOT
  );
}

function suffixFromHost(normalized: string): string | null {
  const dotIndex = normalized.indexOf(".");
  if (dotIndex <= 0 || dotIndex >= normalized.length - 1) {
    return null;
  }
  const parent = normalized.slice(dotIndex + 1);
  return HACK_MANAGED_SUFFIXES.includes(parent) ? null : parent;
}

function nativeCustomDnsSuffix(opts: {
  readonly hostname: string;
  readonly devHost?: string | null;
}): string | null {
  const normalized = normalizeHostname(opts.hostname);
  if (isBuiltInHackHostname(normalized)) {
    return null;
  }
  if (opts.devHost) {
    const normalizedDevHost = normalizeHostname(opts.devHost);
    if (
      normalized === normalizedDevHost ||
      normalized.endsWith(`.${normalizedDevHost}`)
    ) {
      return isBuiltInHackHostname(normalizedDevHost)
        ? null
        : suffixFromHost(normalizedDevHost);
    }
  }
  return suffixFromHost(normalized);
}

/**
 * The single command that configures or repairs local DNS for this route.
 */
export function dnsFixCommandForRoute(opts: {
  readonly hostname: string;
  readonly backend: "compose" | "native";
  readonly devHost?: string | null;
}): string {
  if (opts.backend === "native") {
    const customSuffix = nativeCustomDnsSuffix({
      hostname: opts.hostname,
      devHost: opts.devHost,
    });
    return customSuffix
      ? `hack global dns activate --domain ${customSuffix}`
      : "hack doctor --fix";
  }
  return "hack global install";
}

function normalizeLoopbackBindHost(host: string | undefined): string | null {
  if (!host) {
    return "127.0.0.1";
  }
  const stripped = host.trim().replace(BRACKET_EDGES, "");
  if (
    stripped === "" ||
    stripped === "0.0.0.0" ||
    stripped === "::" ||
    stripped.toLowerCase() === "localhost"
  ) {
    return "127.0.0.1";
  }
  return isLoopbackAddress(stripped) ? stripped : null;
}

function parseValidPort(raw: string | number | undefined): number | null {
  const port = typeof raw === "number" ? raw : Number(raw);
  return Number.isInteger(port) && port >= 1 && port <= 65_535 ? port : null;
}

/**
 * Extract all loopback-reachable published TCP host bindings (preserving bind
 * address, published host port, and container target port) from a Docker
 * `Ports` string.
 */
export function extractLoopbackPublicationsFromDockerPorts(
  portsText: string
): readonly DirectLoopbackPublication[] {
  const results: DirectLoopbackPublication[] = [];
  for (const segment of portsText.split(",")) {
    const match = DOCKER_PORT_ENTRY.exec(segment.trim());
    if (!match?.groups) {
      continue;
    }
    if (match.groups.proto?.toLowerCase() !== "tcp") {
      continue;
    }
    const host = normalizeLoopbackBindHost(match.groups.host);
    const port = parseValidPort(match.groups.pub);
    const targetPort = parseValidPort(match.groups.target);
    if (host && port !== null && targetPort !== null) {
      results.push({ host, port, targetPort });
    }
  }
  return results;
}

function parseComposePsPublisher(
  publisher: unknown
): DirectLoopbackPublication | null {
  if (!isRecord(publisher)) {
    return null;
  }
  const proto =
    typeof publisher.Protocol === "string"
      ? publisher.Protocol.toLowerCase()
      : "tcp";
  if (proto !== "tcp") {
    return null;
  }
  const host = normalizeLoopbackBindHost(
    typeof publisher.URL === "string" ? publisher.URL : undefined
  );
  const port = parseValidPort(
    typeof publisher.PublishedPort === "number" ||
      typeof publisher.PublishedPort === "string"
      ? publisher.PublishedPort
      : undefined
  );
  const targetPort = parseValidPort(
    typeof publisher.TargetPort === "number" ||
      typeof publisher.TargetPort === "string"
      ? publisher.TargetPort
      : undefined
  );
  return host && port !== null && targetPort !== null
    ? { host, port, targetPort }
    : null;
}

/**
 * Extract observed loopback-reachable published TCP host bindings from one
 * `docker compose ps --format json` entry (`Publishers` array or `Ports` text).
 */
export function extractLoopbackPublicationsFromComposePsEntry(
  entry: Readonly<Record<string, unknown>>
): readonly DirectLoopbackPublication[] {
  if (Array.isArray(entry.Publishers)) {
    const results: DirectLoopbackPublication[] = [];
    for (const publisher of entry.Publishers) {
      const parsed = parseComposePsPublisher(publisher);
      if (parsed) {
        results.push(parsed);
      }
    }
    if (results.length > 0) {
      return results;
    }
  }
  return typeof entry.Ports === "string"
    ? extractLoopbackPublicationsFromDockerPorts(entry.Ports)
    : [];
}

function parseComposePortPublication(
  entry: unknown
): DirectLoopbackPublication | null {
  if (typeof entry === "string") {
    const match = SHORT_COMPOSE_PORT.exec(entry.trim());
    if (!match?.groups) {
      return null;
    }
    if (match.groups.proto && match.groups.proto.toLowerCase() !== "tcp") {
      return null;
    }
    const host = normalizeLoopbackBindHost(match.groups.host);
    const port = parseValidPort(match.groups.pub);
    const targetPort = parseValidPort(match.groups.target);
    return host && port !== null && targetPort !== null
      ? { host, port, targetPort }
      : null;
  }
  if (!isRecord(entry)) {
    return null;
  }
  if (
    typeof entry.protocol === "string" &&
    entry.protocol.toLowerCase() !== "tcp"
  ) {
    return null;
  }
  const host = normalizeLoopbackBindHost(
    typeof entry.host_ip === "string" ? entry.host_ip : undefined
  );
  const port = parseValidPort(
    typeof entry.published === "number" || typeof entry.published === "string"
      ? entry.published
      : undefined
  );
  const targetPort = parseValidPort(
    typeof entry.target === "number" || typeof entry.target === "string"
      ? entry.target
      : undefined
  );
  return host && port !== null && targetPort !== null
    ? { host, port, targetPort }
    : null;
}

/**
 * Extract all loopback-reachable published TCP host bindings declared on each
 * service in a `docker-compose.yml` file.
 */
export function extractComposeServiceLoopbackPublications(
  composeYaml: string
): ReadonlyMap<string, readonly DirectLoopbackPublication[]> {
  const map = new Map<string, readonly DirectLoopbackPublication[]>();
  if (!composeYaml.trim()) {
    return map;
  }
  let parsed: unknown;
  try {
    parsed = YAML.parse(composeYaml);
  } catch {
    return map;
  }
  if (!(isRecord(parsed) && isRecord(parsed.services))) {
    return map;
  }
  for (const [serviceName, serviceRaw] of Object.entries(parsed.services)) {
    if (!(isRecord(serviceRaw) && Array.isArray(serviceRaw.ports))) {
      continue;
    }
    const pubs: DirectLoopbackPublication[] = [];
    for (const entry of serviceRaw.ports) {
      const pub = parseComposePortPublication(entry);
      if (pub) {
        pubs.push(pub);
      }
    }
    if (pubs.length > 0) {
      map.set(serviceName, pubs);
    }
  }
  return map;
}

function normalizeComposeLabels(labelsRaw: unknown): Record<string, string> {
  const labels: Record<string, string> = {};
  if (Array.isArray(labelsRaw)) {
    for (const entry of labelsRaw) {
      if (typeof entry !== "string") {
        continue;
      }
      const eq = entry.indexOf("=");
      if (eq <= 0) {
        continue;
      }
      labels[entry.slice(0, eq).trim()] = entry.slice(eq + 1).trim();
    }
    return labels;
  }
  if (isRecord(labelsRaw)) {
    for (const [key, value] of Object.entries(labelsRaw)) {
      if (typeof value === "string" || typeof value === "number") {
        labels[key] = String(value);
      }
    }
  }
  return labels;
}

function parseUpstreamProtocol(raw: string | undefined): RouteUpstreamProtocol {
  const lower = raw?.toLowerCase();
  if (lower === "https" || lower === "h2c") {
    return lower;
  }
  return "http";
}

function parseReverseProxyUpstream(opts: {
  readonly value: string;
  readonly transportTls: boolean;
}): RouteUpstream | null {
  const upstreamsMatch = CADDY_UPSTREAMS_PATTERN.exec(opts.value);
  if (upstreamsMatch?.groups?.port) {
    const port = parseValidPort(upstreamsMatch.groups.port);
    if (port === null) {
      return null;
    }
    let protocol = parseUpstreamProtocol(upstreamsMatch.groups.scheme);
    if (protocol === "http" && opts.transportTls) {
      protocol = "https";
    }
    return { port, protocol };
  }
  const directMatch = REVERSE_PROXY_PORT_PATTERN.exec(opts.value.trim());
  if (!directMatch?.groups?.port) {
    return null;
  }
  const port = parseValidPort(directMatch.groups.port);
  if (port === null) {
    return null;
  }
  let protocol = parseUpstreamProtocol(directMatch.groups.scheme);
  if (protocol === "http" && opts.transportTls) {
    protocol = "https";
  }
  return { port, protocol };
}

function parseCaddyHostTokens(raw: string): readonly string[] {
  const hosts: string[] = [];
  for (const token of raw.split(CADDY_HOST_SPLIT)) {
    const trimmed = token.trim();
    if (!trimmed) {
      continue;
    }
    const parsed = URL.parse(
      trimmed.includes("://") ? trimmed : `https://${trimmed}`
    );
    const host = parsed
      ? normalizeHostname(parsed.hostname.replace(BRACKET_EDGES, ""))
      : normalizeHostname(trimmed);
    if (host) {
      hosts.push(host);
    }
  }
  return hosts;
}

function siteUpstream(opts: {
  readonly labels: Readonly<Record<string, string>>;
  readonly prefix: string;
  readonly value: string;
}): RouteUpstream | null {
  const { labels, prefix, value } = opts;
  const transportTls = Object.keys(labels).some(
    (key) =>
      key === `${prefix}.reverse_proxy.transport.tls` ||
      key.startsWith(`${prefix}.reverse_proxy.transport.tls_`)
  );
  return parseReverseProxyUpstream({ value, transportTls });
}

function extractSingleServiceRouteUpstreams(
  labelsRaw: unknown
): ServiceRouteUpstreams | null {
  const labels = normalizeComposeLabels(labelsRaw);
  const byHost = new Map<string, RouteUpstream>();
  const uniqueUpstreams = new Map<string, RouteUpstream>();
  for (const [key, value] of Object.entries(labels)) {
    const match = CADDY_PREFIX_PATTERN.exec(key);
    const prefix = match?.[1];
    if (!prefix) {
      continue;
    }
    const upstream = siteUpstream({ labels, prefix, value });
    if (!upstream) {
      continue;
    }
    uniqueUpstreams.set(`${upstream.protocol}:${upstream.port}`, upstream);
    const hostLabel = labels[prefix];
    if (hostLabel) {
      for (const host of parseCaddyHostTokens(hostLabel)) {
        byHost.set(host, upstream);
      }
    }
  }
  if (byHost.size === 0 && uniqueUpstreams.size === 0) {
    return null;
  }
  return {
    byHost,
    defaultUpstream:
      uniqueUpstreams.size === 1
        ? ([...uniqueUpstreams.values()][0] ?? null)
        : null,
  };
}

/**
 * Extract Caddy `reverse_proxy` upstream container ports and protocols per
 * service (and per declared route hostname) from a `docker-compose.yml` file.
 */
export function extractComposeServiceRouteUpstreams(
  composeYaml: string
): ReadonlyMap<string, ServiceRouteUpstreams> {
  const map = new Map<string, ServiceRouteUpstreams>();
  if (!composeYaml.trim()) {
    return map;
  }
  let parsed: unknown;
  try {
    parsed = YAML.parse(composeYaml);
  } catch {
    return map;
  }
  if (!(isRecord(parsed) && isRecord(parsed.services))) {
    return map;
  }
  for (const [serviceName, serviceRaw] of Object.entries(parsed.services)) {
    if (!isRecord(serviceRaw) || serviceRaw.labels === undefined) {
      continue;
    }
    const entry = extractSingleServiceRouteUpstreams(serviceRaw.labels);
    if (entry) {
      map.set(serviceName, entry);
    }
  }
  return map;
}

/**
 * Resolve the routed container upstream port and protocol for a service +
 * route URL using parsed Compose Caddy labels.
 */
export function resolveRouteUpstream(opts: {
  readonly upstreams: ReadonlyMap<string, ServiceRouteUpstreams>;
  readonly service: string | null;
  readonly url: string;
}): RouteUpstream | null {
  if (!opts.service) {
    return null;
  }
  const info = opts.upstreams.get(opts.service);
  if (!info) {
    return null;
  }
  const parsed = URL.parse(opts.url);
  const host = parsed
    ? normalizeHostname(parsed.hostname.replace(BRACKET_EDGES, ""))
    : null;
  if (host) {
    const exact = info.byHost.get(host);
    if (exact !== undefined) {
      return exact;
    }
  }
  return info.defaultUpstream;
}

/**
 * Pick the published host loopback endpoint that actually reaches a route's
 * application upstream port and browser-compatible protocol. When `upstream`
 * is known, only bindings targeting `upstream.port` qualify, HTTPS upstreams
 * preserve `protocol: "https"`, and non-browser protocols such as `h2c` omit
 * loopback fallback. When `upstream` is unknown, a binding is used only if all
 * loopback publications target one unambiguous container port.
 */
export function selectDirectLoopbackEndpoint(opts: {
  readonly publications: readonly DirectLoopbackPublication[];
  readonly upstream: RouteUpstream | null;
}): DirectLoopbackEndpoint | null {
  if (opts.publications.length === 0) {
    return null;
  }
  if (opts.upstream?.protocol === "h2c") {
    return null;
  }
  let matching: readonly DirectLoopbackPublication[];
  if (opts.upstream !== null) {
    matching = opts.publications.filter(
      (pub) => pub.targetPort === opts.upstream?.port
    );
  } else {
    const distinctTargets = new Set(
      opts.publications.map((pub) => pub.targetPort)
    );
    if (distinctTargets.size !== 1) {
      return null;
    }
    matching = opts.publications;
  }
  if (matching.length === 0) {
    return null;
  }
  const preferred =
    matching.find((pub) => pub.host === "127.0.0.1") ?? matching[0];
  if (!preferred) {
    return null;
  }
  return opts.upstream?.protocol === "https"
    ? { host: preferred.host, port: preferred.port, protocol: "https" }
    : { host: preferred.host, port: preferred.port };
}

/**
 * Branch labels can differ from the primary checkout. Keep each full site URL
 * with the same container's state, matching reverse_proxy and published ports.
 */
export function observedBranchRoutes(opts: {
  readonly containers: readonly RuntimeContainer[];
  readonly devHost: string | null;
  readonly serving: RouteServingState;
}): readonly RouteCandidate[] {
  const routes = new Map<string, RouteCandidate>();
  for (const container of opts.containers) {
    const labels = container.labels ?? {};
    const serving =
      opts.serving === true ? container.state === "running" : opts.serving;
    const publications =
      serving === true
        ? extractLoopbackPublicationsFromDockerPorts(container.ports)
        : [];
    for (const [prefix, label] of Object.entries(labels)) {
      if (!isCaddySiteLabel(prefix)) {
        continue;
      }
      const value = labels[`${prefix}.reverse_proxy`];
      const upstream = value ? siteUpstream({ labels, prefix, value }) : null;
      const directLoopback =
        value && !upstream
          ? null
          : selectDirectLoopbackEndpoint({ publications, upstream });
      for (const url of concreteCaddySiteUrls({ label })) {
        const previous = routes.get(url);
        if (
          previous?.serving === true &&
          (!directLoopback || previous.directLoopback)
        ) {
          continue;
        }
        routes.set(url, {
          url,
          service: container.service,
          serving,
          directLoopback,
          devHost: opts.devHost,
        });
      }
    }
  }
  return [...routes.values()];
}

function isLocalHostname(hostname: string): boolean {
  const lower = hostname.toLowerCase();
  return (
    isIP(lower) !== 0 || lower === "localhost" || lower.endsWith(".localhost")
  );
}

/**
 * Build a direct loopback URL that works right now without DNS when a serving
 * container publishes a host loopback TCP port matching the route's upstream
 * (e.g. `http://127.0.0.1:<port>`, `https://127.0.0.1:<port>`, or
 * `http://[::1]:<port>`). Returns `null` for proxy-only routes because a bare
 * proxy IP loses the TLS SNI and HTTP Host needed to select the routed
 * application.
 */
export function buildLoopbackAlternativeUrl(opts: {
  readonly url: string;
  readonly directLoopback?: DirectLoopbackEndpoint | null;
}): string | null {
  const parsed = URL.parse(opts.url);
  if (!(parsed && ["http:", "https:"].includes(parsed.protocol))) {
    return null;
  }
  const hostname = parsed.hostname.replace(BRACKET_EDGES, "");
  if (isLocalHostname(hostname)) {
    return null;
  }
  const direct = opts.directLoopback;
  if (!direct) {
    return null;
  }
  const bindHost = normalizeLoopbackBindHost(direct.host);
  const port = parseValidPort(direct.port);
  if (!(bindHost && port !== null)) {
    return null;
  }
  const scheme = direct.protocol === "https" ? "https" : "http";
  const hostLiteral = isIP(bindHost) === 6 ? `[${bindHost}]` : bindHost;
  const pathSuffix =
    parsed.pathname === "/" && !parsed.search && !parsed.hash
      ? ""
      : `${parsed.pathname}${parsed.search}${parsed.hash}`;
  return `${scheme}://${hostLiteral}:${port}${pathSuffix}`;
}

async function classifyRouteDns(opts: {
  readonly hostname: string;
  readonly backend: "compose" | "native";
  readonly expectedAddresses?: readonly string[] | null;
  readonly lookup: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<{
  readonly dns: RouteDnsState;
  readonly resolvedAddresses?: readonly string[];
}> {
  if (isLocalHostname(opts.hostname)) {
    return { dns: "resolves" };
  }
  const result = await opts.lookup(opts.hostname);
  if (result.state === "unknown") {
    return { dns: "unknown" };
  }
  if (result.state === "no-answer") {
    return { dns: "unconfigured" };
  }
  const valid = result.addresses.every((address) =>
    isExpectedRouteAddress({
      address,
      backend: opts.backend,
      expectedAddresses: opts.expectedAddresses,
    })
  );
  return {
    dns: valid ? "resolves" : "wrong_address",
    resolvedAddresses: result.addresses,
  };
}

/**
 * Inspect serving state, DNS state, fix command, and loopback alternative for
 * a single route.
 */
export async function inspectRouteStatus(opts: {
  readonly route: RouteCandidate;
  readonly backend: "compose" | "native";
  readonly expectedAddresses?: readonly string[] | null;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<RouteStatus> {
  const parsed = opts.route.url.includes("://")
    ? URL.parse(opts.route.url)
    : URL.parse(`http://${opts.route.url}`);
  const host = parsed
    ? parsed.hostname.replace(BRACKET_EDGES, "")
    : opts.route.url;
  const lookup =
    opts.lookup ??
    ((hostname: string) => lookupSystemHostAddresses({ hostname }));
  const dnsResult = await classifyRouteDns({
    hostname: host,
    backend: opts.backend,
    expectedAddresses: opts.expectedAddresses,
    lookup,
  });
  const dnsNeedsFix =
    dnsResult.dns === "unconfigured" || dnsResult.dns === "wrong_address";
  const fixCommand = dnsNeedsFix
    ? dnsFixCommandForRoute({
        hostname: host,
        backend: opts.backend,
        devHost: opts.route.devHost,
      })
    : undefined;
  const loopbackUrl =
    dnsNeedsFix && opts.route.serving === true
      ? (buildLoopbackAlternativeUrl({
          url: opts.route.url,
          directLoopback: opts.route.directLoopback,
        }) ?? undefined)
      : undefined;

  return {
    url: opts.route.url,
    host,
    service: opts.route.service,
    serving: opts.route.serving,
    dns: dnsResult.dns,
    ...(dnsResult.resolvedAddresses && dnsResult.dns === "wrong_address"
      ? { resolved_addresses: dnsResult.resolvedAddresses }
      : {}),
    ...(fixCommand ? { dns_fix_command: fixCommand } : {}),
    ...(loopbackUrl ? { loopback_url: loopbackUrl } : {}),
  };
}

/**
 * Inspect a batch of routes, deduplicating and bounding DNS lookups per
 * hostname.
 */
export async function inspectRoutesStatus(opts: {
  readonly routes: readonly RouteCandidate[];
  readonly backend: "compose" | "native";
  readonly expectedAddresses?: readonly string[] | null;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<readonly RouteStatus[]> {
  if (opts.routes.length === 0) {
    return [];
  }
  const pooledLookup = createRouteDnsLookupPool({ lookup: opts.lookup });

  return await Promise.all(
    opts.routes.map((route) =>
      inspectRouteStatus({
        route,
        backend: opts.backend,
        expectedAddresses: opts.expectedAddresses,
        lookup: pooledLookup,
      })
    )
  );
}

/**
 * Build a concise actionable hint for a route whose DNS does not resolve or
 * whose backing service is positively observed as not serving.
 */
export function buildRouteHint(route: RouteStatus): string | null {
  const parts: string[] = [];
  if (route.serving === false) {
    parts.push(
      `${route.url} is not serving right now. Check \`hack ps\` for the service state.`
    );
  }
  if (route.dns === "unconfigured") {
    parts.push(
      `DNS for ${route.host} is unconfigured. Fix it with: ${route.dns_fix_command ?? "hack global install"}.`
    );
  } else if (route.dns === "wrong_address") {
    const got = route.resolved_addresses?.join(", ") ?? "an unexpected address";
    parts.push(
      `DNS for ${route.host} resolves to the wrong address (${got}). Fix it with: ${route.dns_fix_command ?? "hack global install"}.`
    );
  }
  if (route.loopback_url) {
    parts.push(`Working loopback URL: ${route.loopback_url}`);
  }
  return parts.length > 0 ? parts.join(" ") : null;
}

function formatRouteServingLabel(serving: RouteServingState): string {
  if (serving === true) {
    return "serving";
  }
  if (serving === false) {
    return "not serving";
  }
  return "serving unknown";
}

/**
 * Format concise human-readable lines summarizing each route's serving state,
 * DNS state, fix command, and working loopback URL (when applicable).
 */
export function formatRouteStatusLines(
  routes: readonly RouteStatus[]
): readonly string[] {
  if (routes.length === 0) {
    return [];
  }
  const lines: string[] = [];
  const fixCommands = new Set<string>();
  for (const route of routes) {
    const state = formatRouteServingLabel(route.serving);
    const dnsLabel = formatRouteDnsState(route.dns);
    const serviceSuffix = route.service ? ` [${route.service}]` : "";
    const loopbackSuffix = route.loopback_url
      ? ` -> loopback: ${route.loopback_url}`
      : "";
    lines.push(
      `  ${route.url}${serviceSuffix}  ${state} · dns: ${dnsLabel}${loopbackSuffix}`
    );
    if (route.dns_fix_command) {
      fixCommands.add(route.dns_fix_command);
    }
  }
  for (const cmd of fixCommands) {
    lines.push(`  Fix DNS: ${cmd}`);
  }
  return lines;
}
