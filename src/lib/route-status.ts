import { isIP } from "node:net";
import { YAML } from "bun";
import {
  DEFAULT_NEW_PROJECT_TLD,
  DEFAULT_OAUTH_ALIAS_ROOT,
  DEFAULT_PROJECT_TLD,
} from "../constants.ts";
import { isRecord } from "./guards.ts";
import type { ProxyBindScope } from "./managed-proxy-compose.ts";
import {
  isLoopbackAddress,
  proxyConnectAddress,
  renderedProxyBind,
} from "./proxy-loopback.ts";
import { exec } from "./shell.ts";

const WHITESPACE = /\s+/;
const TRAILING_DOT = /\.$/;
const BRACKET_EDGES = /^\[|\]$/g;
const DOCKER_PORT_ENTRY =
  /(?:(?<host>\[[^\]]+\]|[^:\s,]+):)?(?<pub>\d+)(?:-\d+)?->\d+(?:-\d+)?\/(?<proto>tcp|udp)/i;
const SHORT_COMPOSE_PORT =
  /^(?:(?<host>\[[^\]]+\]|[^:/]+):)?(?<pub>\d+)(?:-\d+)?:(?<target>\d+)(?:-\d+)?(?:\/(?<proto>tcp|udp))?$/i;

const HACK_MANAGED_SUFFIXES: readonly string[] = [
  DEFAULT_NEW_PROJECT_TLD,
  DEFAULT_PROJECT_TLD,
  DEFAULT_OAUTH_ALIAS_ROOT,
];

/** DNS resolution state for a route host (HACK-3261). */
export type RouteDnsState = "resolves" | "unconfigured" | "wrong_address";

/**
 * Per-route serving and DNS status emitted by `up`, `status`, and `open`
 * (both JSON and human output).
 */
export type RouteStatus = {
  readonly url: string;
  readonly host: string;
  readonly service: string | null;
  readonly serving: boolean;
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
  readonly serving: boolean;
  readonly directLoopbackPort?: number | null;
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
  if (isLoopbackAddress(opts.address)) {
    return true;
  }
  if (opts.expectedAddresses && opts.expectedAddresses.length > 0) {
    return opts.expectedAddresses.includes(opts.address);
  }
  if (opts.backend === "native") {
    return false;
  }
  return isPrivateContainerAddress(opts.address);
}

function nativeCustomDnsSuffix(hostname: string): string | null {
  const normalized = hostname.trim().toLowerCase().replace(TRAILING_DOT, "");
  if (
    normalized === DEFAULT_NEW_PROJECT_TLD ||
    normalized.endsWith(`.${DEFAULT_NEW_PROJECT_TLD}`) ||
    normalized === DEFAULT_PROJECT_TLD ||
    normalized.endsWith(`.${DEFAULT_PROJECT_TLD}`) ||
    normalized === DEFAULT_OAUTH_ALIAS_ROOT
  ) {
    return null;
  }
  const dotIndex = normalized.indexOf(".");
  if (dotIndex <= 0 || dotIndex >= normalized.length - 1) {
    return null;
  }
  const parent = normalized.slice(dotIndex + 1);
  if (HACK_MANAGED_SUFFIXES.includes(parent)) {
    return null;
  }
  return parent;
}

/**
 * The single command that configures or repairs local DNS for this route.
 */
export function dnsFixCommandForRoute(opts: {
  readonly hostname: string;
  readonly backend: "compose" | "native";
}): string {
  if (opts.backend === "native") {
    const customSuffix = nativeCustomDnsSuffix(opts.hostname);
    return customSuffix
      ? `hack global dns activate --domain ${customSuffix}`
      : "hack doctor --fix";
  }
  return "hack global install";
}

function isLoopbackBindHost(host: string | undefined): boolean {
  if (!host) {
    return true;
  }
  const stripped = host.replace(BRACKET_EDGES, "");
  return (
    stripped === "0.0.0.0" ||
    stripped === "::" ||
    stripped === "localhost" ||
    isLoopbackAddress(stripped)
  );
}

function parseValidPort(raw: string | number | undefined): number | null {
  const port = typeof raw === "number" ? raw : Number(raw);
  return Number.isInteger(port) && port >= 1 && port <= 65_535 ? port : null;
}

/**
 * Extract the first loopback-reachable published TCP host port from a Docker
 * `Ports` string (e.g. `"0.0.0.0:3000->3000/tcp, [::]:3000->3000/tcp"`).
 */
export function extractLoopbackPortFromDockerPorts(
  portsText: string
): number | null {
  for (const segment of portsText.split(",")) {
    const match = DOCKER_PORT_ENTRY.exec(segment.trim());
    if (!match?.groups) {
      continue;
    }
    if (match.groups.proto?.toLowerCase() !== "tcp") {
      continue;
    }
    if (!isLoopbackBindHost(match.groups.host)) {
      continue;
    }
    const port = parseValidPort(match.groups.pub);
    if (port !== null) {
      return port;
    }
  }
  return null;
}

function parseComposePortEntry(entry: unknown): number | null {
  if (typeof entry === "string") {
    const match = SHORT_COMPOSE_PORT.exec(entry.trim());
    if (!match?.groups) {
      return null;
    }
    if (match.groups.proto && match.groups.proto.toLowerCase() !== "tcp") {
      return null;
    }
    if (!isLoopbackBindHost(match.groups.host)) {
      return null;
    }
    return parseValidPort(match.groups.pub);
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
  if (typeof entry.host_ip === "string" && !isLoopbackBindHost(entry.host_ip)) {
    return null;
  }
  return parseValidPort(
    typeof entry.published === "number" || typeof entry.published === "string"
      ? entry.published
      : undefined
  );
}

/**
 * Extract the first loopback-reachable published TCP host port declared on
 * each service in a `docker-compose.yml` file.
 */
export function extractComposeServiceLoopbackPorts(
  composeYaml: string
): ReadonlyMap<string, number> {
  const ports = new Map<string, number>();
  if (!composeYaml.trim()) {
    return ports;
  }
  let parsed: unknown;
  try {
    parsed = YAML.parse(composeYaml);
  } catch {
    return ports;
  }
  if (!(isRecord(parsed) && isRecord(parsed.services))) {
    return ports;
  }
  for (const [serviceName, serviceRaw] of Object.entries(parsed.services)) {
    if (!(isRecord(serviceRaw) && Array.isArray(serviceRaw.ports))) {
      continue;
    }
    for (const entry of serviceRaw.ports) {
      const port = parseComposePortEntry(entry);
      if (port !== null) {
        ports.set(serviceName, port);
        break;
      }
    }
  }
  return ports;
}

function isLocalHostname(hostname: string): boolean {
  const lower = hostname.toLowerCase();
  return (
    isIP(lower) !== 0 || lower === "localhost" || lower.endsWith(".localhost")
  );
}

/**
 * Build a loopback URL that works right now without DNS: prefers a direct
 * published host loopback port (`http://127.0.0.1:<port>`) when known, else
 * the local proxy/frontend loopback endpoint (`https://127.0.0.1[:<port>]`).
 */
export function buildLoopbackAlternativeUrl(opts: {
  readonly url: string;
  readonly directLoopbackPort?: number | null;
  readonly proxyConnectHost?: string | null;
}): string | null {
  const parsed = URL.parse(opts.url);
  if (!(parsed && ["http:", "https:"].includes(parsed.protocol))) {
    return null;
  }
  const hostname = parsed.hostname.replace(BRACKET_EDGES, "");
  if (isLocalHostname(hostname)) {
    return null;
  }
  const pathSuffix =
    parsed.pathname === "/" && !parsed.search && !parsed.hash
      ? ""
      : `${parsed.pathname}${parsed.search}${parsed.hash}`;
  if (
    typeof opts.directLoopbackPort === "number" &&
    Number.isInteger(opts.directLoopbackPort) &&
    opts.directLoopbackPort >= 1 &&
    opts.directLoopbackPort <= 65_535
  ) {
    return `http://127.0.0.1:${opts.directLoopbackPort}${pathSuffix}`;
  }
  const host = opts.proxyConnectHost ?? "127.0.0.1";
  const portSuffix = parsed.port ? `:${parsed.port}` : "";
  return `${parsed.protocol}//${host}${portSuffix}${pathSuffix}`;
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
  if (result.state !== "resolved") {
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
  readonly proxyBind?: ProxyBindScope | null;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<RouteStatus> {
  const parsed = URL.parse(opts.route.url);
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
  const dnsNeedsFix = dnsResult.dns !== "resolves";
  const fixCommand = dnsNeedsFix
    ? dnsFixCommandForRoute({ hostname: host, backend: opts.backend })
    : undefined;
  const proxyConnectHost =
    opts.backend === "compose"
      ? proxyConnectAddress(opts.proxyBind ?? null)
      : "127.0.0.1";
  const loopbackUrl =
    dnsNeedsFix && opts.route.serving
      ? (buildLoopbackAlternativeUrl({
          url: opts.route.url,
          directLoopbackPort: opts.route.directLoopbackPort,
          proxyConnectHost,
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
 * Inspect a batch of routes, caching DNS lookups per hostname and reading the
 * rendered proxy bind file at most once.
 */
export async function inspectRoutesStatus(opts: {
  readonly routes: readonly RouteCandidate[];
  readonly backend: "compose" | "native";
  readonly expectedAddresses?: readonly string[] | null;
  readonly readProxyBind?: () => Promise<ProxyBindScope | null>;
  readonly lookup?: (hostname: string) => Promise<HostAddressLookupResult>;
}): Promise<readonly RouteStatus[]> {
  if (opts.routes.length === 0) {
    return [];
  }
  const cache = new Map<string, Promise<HostAddressLookupResult>>();
  const baseLookup =
    opts.lookup ??
    ((hostname: string) => lookupSystemHostAddresses({ hostname }));
  const cachedLookup = (hostname: string) => {
    const key = hostname.toLowerCase();
    const existing = cache.get(key);
    if (existing) {
      return existing;
    }
    const pending = baseLookup(hostname);
    cache.set(key, pending);
    return pending;
  };
  const proxyBind =
    opts.backend === "compose"
      ? await (opts.readProxyBind ?? renderedProxyBind)().catch(() => null)
      : null;

  return await Promise.all(
    opts.routes.map((route) =>
      inspectRouteStatus({
        route,
        backend: opts.backend,
        expectedAddresses: opts.expectedAddresses,
        proxyBind,
        lookup: cachedLookup,
      })
    )
  );
}

/**
 * Build a concise actionable hint for a route whose DNS does not resolve or
 * whose backing service is not serving.
 */
export function buildRouteHint(route: RouteStatus): string | null {
  const parts: string[] = [];
  if (!route.serving) {
    parts.push(
      `${route.url} is not serving right now (project is stopped; start it with \`hack up\`).`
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
    const state = route.serving ? "serving" : "not serving";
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
