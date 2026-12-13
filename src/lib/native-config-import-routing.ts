import { invalidNativeHttpProbeField } from "../backends/native-http-probe-admission.ts";
import { DEFAULT_INGRESS_NETWORK } from "../constants.ts";
import { isRecord } from "./guards.ts";
import { importPointer } from "./native-config-import-parser.ts";
import { resolveProjectOauthAliasHost } from "./project.ts";

const LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const DIGITS = /^\d+$/;
const HEX = /^0x[0-9a-f]*$/;
const UPSTREAM = /^\{\{upstreams (?:http )?([1-9][0-9]{0,4})\}\}$/;
const ROUTE_KEYS = [
  "caddy",
  "caddy.reverse_proxy",
  "caddy.tls",
  "caddy_ingress_network",
];

export type LegacyComposeRoutingIntent = {
  readonly version: 14;
  readonly devHost: string;
  readonly aliasHost: string | null;
  readonly openPreference: "auto" | "alias" | "dev";
  readonly openOrigin: string;
  readonly routes: readonly {
    readonly service: string;
    readonly hostname: string;
    readonly port: number;
    readonly origins: readonly string[];
    readonly labels: Readonly<Record<string, string>>;
  }[];
};
type Pointer = {
  readonly document: "config" | "compose";
  readonly source: string;
  readonly target: string;
};

function exact(
  value: Record<string, unknown>,
  allowed: readonly string[]
): boolean {
  return Object.keys(value).every((key) => allowed.includes(key));
}
function host(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length <= 253 &&
    value.includes(".") &&
    value.split(".").every((part) => LABEL.test(part))
  );
}
function labels(value: unknown): Readonly<Record<string, string>> | undefined {
  const result: Record<string, string> = Object.create(null);
  let entries: unknown[][] = [];
  if (isRecord(value)) {
    entries = Object.entries(value);
  } else if (Array.isArray(value)) {
    entries = value.map((item) =>
      typeof item === "string" && item.includes("=")
        ? [item.slice(0, item.indexOf("=")), item.slice(item.indexOf("=") + 1)]
        : []
    );
  }
  if (!entries.length) {
    return undefined;
  }
  for (const entry of entries) {
    const [key, raw] = entry;
    if (
      typeof key !== "string" ||
      typeof raw !== "string" ||
      !ROUTE_KEYS.includes(key) ||
      Object.hasOwn(result, key)
    ) {
      return undefined;
    }
    result[key] = raw;
  }
  return result;
}
function attached(value: unknown, routed: boolean): boolean {
  if (value === undefined) {
    return !routed;
  }
  const expected = routed
    ? [DEFAULT_INGRESS_NETWORK, "default"].sort()
    : ["default"];
  return (
    Array.isArray(value) &&
    value.every((item) => typeof item === "string") &&
    JSON.stringify([...value].sort()) === JSON.stringify(expected)
  );
}
function network(source: unknown): boolean {
  if (
    !(isRecord(source) && exact(source, [DEFAULT_INGRESS_NETWORK, "default"]))
  ) {
    return false;
  }
  const ingress = source[DEFAULT_INGRESS_NETWORK];
  const local = source.default;
  return (
    isRecord(ingress) &&
    exact(ingress, ["external"]) &&
    ingress.external === true &&
    (!Object.hasOwn(source, "default") ||
      local === null ||
      (isRecord(local) && Object.keys(local).length === 0))
  );
}

/**
 * Recognize the single routed checkout written by init --compose. Reuse the
 * retained route parser for host, alias, TLS and attachment checks, but never
 * issue a retained resource binding. The caller still reviews the original
 * healthcheck and must refuse the isolated bridge extension independently.
 */
export function previewCheckoutRouting(opts: {
  readonly config: Record<string, unknown>;
  readonly compose: Record<string, unknown>;
}) {
  const { config, compose } = opts;
  if (
    typeof config.name !== "string" ||
    compose.name !== config.name ||
    !isRecord(compose.networks) ||
    Object.keys(compose.networks).length !== 1 ||
    !isRecord(compose.services) ||
    Object.keys(compose.services).length !== 1
  ) {
    return;
  }
  const name = Object.keys(compose.services)[0];
  const service = name && compose.services[name];
  const ingress = compose.networks[DEFAULT_INGRESS_NETWORK];
  if (
    !(name && isRecord(service)) ||
    service.working_dir !== "/app" ||
    !Array.isArray(service.volumes) ||
    service.volumes.length !== 1 ||
    service.volumes[0] !== "..:/app" ||
    !isRecord(ingress) ||
    ingress.external !== true ||
    !exact(ingress, ["external", "x-hack-isolated"]) ||
    (Object.hasOwn(ingress, "x-hack-isolated") &&
      ingress["x-hack-isolated"] !== true)
  ) {
    return;
  }
  const { healthcheck, ...routed } = service;
  if (healthcheck !== undefined && !checkoutHttpProbe(healthcheck)) {
    return;
  }
  const routing = mapLegacyComposeRouting({
    config,
    compose: {
      services: { [name]: routed },
      networks: { [DEFAULT_INGRESS_NETWORK]: { external: true } },
    },
  });
  if (
    !routing ||
    routing.candidate.dev_host !== config.dev_host ||
    (routing.intent.aliasHost !== null &&
      numericLastLabel(routing.intent.aliasHost))
  ) {
    return;
  }
  return {
    name,
    candidate: routing.candidate,
    pointers: routing.pointers,
    httpProbe: healthcheck !== undefined,
    isolated: ingress["x-hack-isolated"] === true,
  };
}

// Only attribute the entire subtree to the HTTP contract when it has no
// unrelated options. Edited health checks keep their own refusal rows.
function checkoutHttpProbe(healthcheck: unknown): boolean {
  if (!(isRecord(healthcheck) && exact(healthcheck, ["x-hack-http"]))) {
    return false;
  }
  const probe = healthcheck["x-hack-http"];
  return (
    isRecord(probe) &&
    !Object.hasOwn(probe, "start_interval_ms") &&
    invalidNativeHttpProbeField(probe) === undefined
  );
}

/** Closed static route conversion. Literal origins preserve the original host even
 * when it differs from the Compose name. This grants no ingress/resource authority. */
export function mapLegacyComposeRouting(opts: {
  readonly config: Record<string, unknown> | undefined;
  readonly compose: Record<string, unknown> | undefined;
}):
  | {
      readonly intent: LegacyComposeRoutingIntent;
      readonly candidate: Readonly<Record<string, unknown>>;
      readonly pointers: readonly Pointer[];
    }
  | undefined {
  const { config, compose } = opts;
  if (
    !(
      config &&
      compose &&
      host(config.dev_host) &&
      isRecord(compose.services) &&
      network(compose.networks)
    )
  ) {
    return undefined;
  }
  const devHost = config.dev_host;
  let aliasHost: string | null = null;
  let oauth: { readonly enabled?: boolean; readonly tld?: string } | undefined;
  if (Object.hasOwn(config, "oauth")) {
    if (
      !(
        isRecord(config.oauth) &&
        exact(config.oauth, ["enabled", "tld"]) &&
        (!Object.hasOwn(config.oauth, "enabled") ||
          typeof config.oauth.enabled === "boolean") &&
        (!Object.hasOwn(config.oauth, "tld") ||
          (typeof config.oauth.tld === "string" &&
            LABEL.test(config.oauth.tld)))
      )
    ) {
      return undefined;
    }
    oauth = Object.freeze({
      ...(typeof config.oauth.enabled === "boolean"
        ? { enabled: config.oauth.enabled }
        : {}),
      ...(typeof config.oauth.tld === "string"
        ? { tld: config.oauth.tld }
        : {}),
    });
    aliasHost = resolveProjectOauthAliasHost({ devHost, oauth });
    if (aliasHost !== null && !host(aliasHost)) {
      return undefined;
    }
  }
  let openPreference: "auto" | "alias" | "dev" = "auto";
  if (Object.hasOwn(config, "open")) {
    if (!(isRecord(config.open) && exact(config.open, ["prefer"]))) {
      return undefined;
    }
    if (Object.hasOwn(config.open, "prefer")) {
      const value = config.open.prefer;
      if (value !== "auto" && value !== "alias" && value !== "dev") {
        return undefined;
      }
      openPreference = value;
    }
  }
  if (openPreference === "alias" && aliasHost === null) {
    return undefined;
  }
  const routes: LegacyComposeRoutingIntent["routes"][number][] = [];
  const pointers: Pointer[] = [
    { document: "config", source: "/dev_host", target: "/dev_host" },
    { document: "compose", source: "/networks", target: "/existing_ingress" },
  ];
  if (Object.hasOwn(config, "oauth")) {
    pointers.push({
      document: "config",
      source: "/oauth",
      target: "/oauth",
    });
  }
  if (Object.hasOwn(config, "open")) {
    pointers.push({ document: "config", source: "/open", target: "/open" });
  }
  const occupied = new Set<string>();
  for (const [service, raw] of Object.entries(compose.services).sort(
    ([a], [b]) => a.localeCompare(b)
  )) {
    if (
      !(isRecord(raw) && LABEL.test(service)) ||
      [
        "build",
        "profiles",
        "depends_on",
        "healthcheck",
        "ports",
        "deploy",
        "configs",
        "secrets",
      ].some((key) => Object.hasOwn(raw, key))
    ) {
      return undefined;
    }
    const selected = Object.hasOwn(raw, "labels")
      ? labels(raw.labels)
      : undefined;
    if (Object.hasOwn(raw, "labels") && !selected) {
      return undefined;
    }
    if (!attached(raw.networks, selected !== undefined)) {
      return undefined;
    }
    const servicePointer = importPointer("/services", service);
    if (Object.hasOwn(raw, "networks")) {
      pointers.push({
        document: "compose",
        source: `${servicePointer}/networks`,
        target: "/existing_ingress/attachments",
      });
    }
    if (!selected) {
      continue;
    }
    const sites = selected.caddy?.split(",").map((site) => site.trim());
    const upstream =
      typeof selected["caddy.reverse_proxy"] === "string"
        ? UPSTREAM.exec(selected["caddy.reverse_proxy"])
        : null;
    const port = Number(upstream?.[1]);
    if (
      !(
        sites?.length &&
        sites.every(host) &&
        new Set(sites).size === sites.length &&
        upstream &&
        port <= 65_535 &&
        selected["caddy.tls"] === "internal" &&
        (!Object.hasOwn(selected, "caddy_ingress_network") ||
          selected.caddy_ingress_network === DEFAULT_INGRESS_NETWORK)
      )
    ) {
      return undefined;
    }
    const primary = sites.find(
      (site) => site === devHost || site.endsWith(`.${devHost}`)
    );
    if (!primary) {
      return undefined;
    }
    const prefix =
      primary === devHost ? "" : primary.slice(0, -(devHost.length + 1));
    // The compiler reserves "project" as its apex sentinel, not a literal prefix.
    if (prefix === "project" || (prefix !== "" && !LABEL.test(prefix))) {
      return undefined;
    }
    const aliases = aliasHost
      ? [prefix ? `${prefix}.${aliasHost}` : aliasHost]
      : [];
    if (
      JSON.stringify([...sites].sort()) !==
        JSON.stringify([primary, ...aliases].sort()) ||
      sites.some((site) => occupied.has(site))
    ) {
      return undefined;
    }
    for (const site of sites) {
      occupied.add(site);
    }
    routes.push({
      service,
      hostname: prefix || "project",
      port,
      origins: sites.map((site) => `https://${site}`).sort(),
      labels: Object.freeze({ ...selected }),
    });
    pointers.push({
      document: "compose",
      source: `${servicePointer}/labels`,
      target: `/routes/http/${service}`,
    });
  }
  if (!routes.some((route) => route.hostname === "project")) {
    return undefined;
  }
  const openOrigin = `https://${openPreference !== "dev" && aliasHost ? aliasHost : devHost}`;
  return {
    intent: Object.freeze({
      version: 14,
      devHost,
      aliasHost,
      openPreference,
      openOrigin,
      routes: Object.freeze(routes),
    }),
    ...retainedRoutingCandidate(pointers, {
      dev_host: devHost,
      ...(oauth ? { oauth } : {}),
      routes: {
        http: Object.fromEntries(
          routes.map((route) => [
            route.service,
            {
              service: route.service,
              port: route.port,
              hostname: route.hostname,
            },
          ])
        ),
      },
      open: { prefer: openPreference },
    }),
  };
}

/**
 * dev_host and oauth keep their own keys and meaning (HACK-2854): the
 * compiler derives the same project origin and OAuth alias v4 serves. A
 * dev_host native cannot take (an IPv4 address or other numeric last label;
 * see the compiler's `routing::domain`) keeps the earlier pinned
 * `routes.origin` form, which serves the same single origin and no alias.
 */
function retainedRoutingCandidate(
  pointers: readonly Pointer[],
  candidate: Readonly<Record<string, unknown>> & { readonly dev_host: string }
): {
  readonly candidate: Readonly<Record<string, unknown>>;
  readonly pointers: readonly Pointer[];
} {
  const folded = numericLastLabel(candidate.dev_host)
    ? legacyFoldedRoutingCandidate(candidate)
    : undefined;
  if (!folded) {
    return {
      candidate: Object.freeze(candidate),
      pointers: Object.freeze(pointers),
    };
  }
  const targets: Readonly<Record<string, string>> = {
    "/dev_host": "/routes/origin",
    "/oauth": "/routes/aliases",
  };
  return {
    candidate: Object.freeze(folded),
    pointers: Object.freeze(
      pointers.map((pointer) =>
        pointer.document === "config" && targets[pointer.source]
          ? { ...pointer, target: targets[pointer.source] ?? pointer.target }
          : pointer
      )
    ),
  };
}

/** The compiler's rule: a domain's last label is not all digits or 0x-hex. */
function numericLastLabel(value: string): boolean {
  const last = value.slice(value.lastIndexOf(".") + 1);
  return DIGITS.test(last) || HEX.test(last);
}

/** Storage admission remains the existing default-bridge/named-volume contract;
 * the separately verified routing owner owns the removed shared attachment. */
export function legacyRoutingStorageDocument(
  compose: Record<string, unknown>
): Record<string, unknown> {
  const result: Record<string, unknown> = { ...compose };
  Reflect.deleteProperty(result, "networks");
  if (isRecord(compose.services)) {
    result.services = Object.fromEntries(
      Object.entries(compose.services).map(([name, value]) => {
        if (!isRecord(value)) {
          return [name, value];
        }
        const service = { ...value };
        Reflect.deleteProperty(service, "networks");
        return [name, service];
      })
    );
  }
  return result;
}

/**
 * The retained-routing candidate shape that adoptions prepared before
 * HACK-2854 saved: dev_host and oauth folded into `routes.origin` and a
 * declared `oauth` alias, in the same key order. Saved generations keep their
 * bytes, so a generation prepared by an earlier CLI still matches; both
 * shapes resolve to the same origins. Returns undefined for any other shape.
 */
export function legacyFoldedRoutingCandidate(
  candidate: Readonly<Record<string, unknown>>
): Record<string, unknown> | undefined {
  const { dev_host: devHost, oauth, routes } = candidate;
  if (
    !(
      host(devHost) &&
      isRecord(routes) &&
      exact(routes, ["http"]) &&
      (oauth === undefined || isRecord(oauth))
    )
  ) {
    return undefined;
  }
  const aliasHost = oauth
    ? resolveProjectOauthAliasHost({ devHost, oauth })
    : null;
  const folded = {
    origin: `https://${devHost}`,
    ...(aliasHost
      ? {
          aliases: { oauth: { origin: `https://${aliasHost}` } },
          oauth_alias: "oauth",
        }
      : {}),
    http: routes.http,
  };
  const result: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(candidate)) {
    if (key === "dev_host") {
      result.routes = folded;
    } else if (key !== "oauth" && key !== "routes") {
      result[key] = value;
    }
  }
  return result;
}
