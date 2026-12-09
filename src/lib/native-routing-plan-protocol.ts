import { isRecord } from "./guards.ts";
import type { NativeDeclaredWorkloads } from "./native-env-plan-protocol.ts";

const NAME = /^[a-z0-9][a-z0-9_.-]{0,62}$/;
const DNS_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const NUMERIC_LABEL = /^(?:\d+|0x[0-9a-f]*)$/;
const IPV4 = /^\d+\.\d+\.\d+\.\d+$/;

type OpenPreference = "auto" | "alias" | "dev";
type Protocol = "http" | "https";
export type NativeResolvedRoute = {
  readonly service: string;
  readonly port: number;
  readonly protocol: Protocol;
  readonly origin: string;
  readonly aliases: Readonly<Record<string, string>>;
};

/** Public origins are a preview, never evidence of DNS, trust, or OAuth acceptance. */
export type NativeRoutingResolution = {
  readonly domain: string;
  readonly domain_origin:
    | "default"
    | "global"
    | "project"
    | "primary_local"
    | "checkout_local"
    | "explicit";
  readonly project_origin: string;
  /**
   * `routes.origin` wins over `dev_host`, which wins over the generated host.
   * Absent in resolutions saved before dev_host was applied; those plans
   * never carry `dev_host`.
   */
  readonly project_origin_source?: "route_origin" | "dev_host" | "generated";
  /** The `dev_host` that `routes.origin` overrode, when both are set. */
  readonly overridden_dev_host?: string;
  /** The v4 OAuth alias origin derived from `oauth` (alias name `oauth`). */
  readonly derived_oauth_alias?: string;
  readonly aliases: Readonly<Record<string, string>>;
  readonly oauth_alias: string | null;
  readonly open_preference: OpenPreference;
  readonly open_preference_origin:
    | "default"
    | "project"
    | "primary_local"
    | "checkout_local";
  readonly open_origin: string;
  readonly routes: Readonly<Record<string, NativeResolvedRoute>>;
  readonly branch?: string;
};

function keys(
  value: Record<string, unknown>,
  allowed: readonly string[]
): boolean {
  return Object.keys(value).every((key) => allowed.includes(key));
}

function domain(value: unknown): value is string {
  if (typeof value !== "string" || value.length > 253) {
    return false;
  }
  const labels = value.split(".");
  return (
    (labels.length >= 2 || value === "hack") &&
    labels.every((label) => DNS_LABEL.test(label)) &&
    !NUMERIC_LABEL.test(labels.at(-1) ?? "")
  );
}

function relativeHost(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length <= 253 &&
    value.split(".").every((label) => DNS_LABEL.test(label))
  );
}

/** Check the compiler's canonical origin encoding without resolving a hostname. */
function origin(value: unknown): value is string {
  if (typeof value !== "string" || value.length > 2048) {
    return false;
  }
  try {
    const parsed = new URL(value);
    const host = parsed.hostname;
    return (
      (parsed.protocol === "http:" || parsed.protocol === "https:") &&
      parsed.origin === value &&
      parsed.username === "" &&
      parsed.password === "" &&
      parsed.pathname === "/" &&
      parsed.search === "" &&
      parsed.hash === "" &&
      (host.startsWith("[") || relativeHost(host))
    );
  } catch {
    return false;
  }
}

function preference(value: unknown): value is OpenPreference {
  return value === "auto" || value === "alias" || value === "dev";
}

function domainOrigin(
  value: unknown
): value is NativeRoutingResolution["domain_origin"] {
  return (
    value === "default" ||
    value === "global" ||
    value === "project" ||
    value === "primary_local" ||
    value === "checkout_local" ||
    value === "explicit"
  );
}

function openPreferenceOrigin(
  value: unknown
): value is NativeRoutingResolution["open_preference_origin"] {
  return (
    value === "default" ||
    value === "project" ||
    value === "primary_local" ||
    value === "checkout_local"
  );
}

function protocol(value: unknown): value is Protocol {
  return value === "http" || value === "https";
}

function port(value: unknown): value is number {
  return (
    typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value >= 1 &&
    value <= 65_535
  );
}

function origins(value: unknown): Readonly<Record<string, string>> | null {
  if (!isRecord(value)) {
    return null;
  }
  const entries: [string, string][] = [];
  for (const [name, item] of Object.entries(value)) {
    if (!(NAME.test(name) && origin(item))) {
      return null;
    }
    entries.push([name, item]);
  }
  return Object.fromEntries(entries);
}

/** Validate additive portable declarations; Rust still owns authored validation and selection. */
export function nativeRoutingPlanIsValid(opts: {
  readonly plan: Readonly<Record<string, unknown>>;
  readonly declared?: NativeDeclaredWorkloads;
}): boolean {
  const routes = opts.plan.routes;
  const open = opts.plan.open;
  if (
    open !== undefined &&
    !(isRecord(open) && keys(open, ["prefer"]) && preference(open.prefer))
  ) {
    return false;
  }
  if (routes === undefined) {
    return true;
  }
  if (
    !(
      isRecord(routes) &&
      keys(routes, ["domain", "origin", "aliases", "oauth_alias", "http"]) &&
      isRecord(routes.aliases) &&
      isRecord(routes.http)
    )
  ) {
    return false;
  }
  if (
    (routes.domain !== undefined && !domain(routes.domain)) ||
    (routes.origin !== undefined && !origin(routes.origin))
  ) {
    return false;
  }
  return (
    aliasDeclarationsValid(routes.aliases) &&
    (routes.oauth_alias === undefined ||
      (typeof routes.oauth_alias === "string" &&
        Object.hasOwn(routes.aliases, routes.oauth_alias))) &&
    routeDeclarationsValid(routes.http, opts.declared)
  );
}

function aliasDeclarationsValid(aliases: Record<string, unknown>): boolean {
  for (const [name, alias] of Object.entries(aliases)) {
    if (!(NAME.test(name) && isRecord(alias))) {
      return false;
    }
    const fields = Object.keys(alias);
    if (
      fields.length !== 1 ||
      !(fields[0] === "domain"
        ? domain(alias.domain)
        : fields[0] === "origin" && origin(alias.origin))
    ) {
      return false;
    }
  }
  return true;
}

function routeDeclarationsValid(
  routes: Record<string, unknown>,
  declared: NativeDeclaredWorkloads | undefined
): boolean {
  for (const [name, route] of Object.entries(routes)) {
    if (
      !(
        NAME.test(name) &&
        isRecord(route) &&
        keys(route, ["service", "port", "protocol", "hostname"]) &&
        typeof route.service === "string" &&
        declared?.[route.service] === "service" &&
        port(route.port) &&
        protocol(route.protocol) &&
        relativeHost(route.hostname)
      )
    ) {
      return false;
    }
  }
  return true;
}

function projectOriginSource(
  value: unknown
): value is NativeRoutingResolution["project_origin_source"] {
  return (
    value === "route_origin" || value === "dev_host" || value === "generated"
  );
}

/** Both fields are optional on read: resolutions saved before dev_host lack them. */
function originSourceFields(value: Record<string, unknown>): value is Record<
  string,
  unknown
> & {
  readonly project_origin_source?: NativeRoutingResolution["project_origin_source"];
  readonly overridden_dev_host?: string;
  readonly derived_oauth_alias?: string;
} {
  return (
    (value.project_origin_source === undefined ||
      projectOriginSource(value.project_origin_source)) &&
    (value.overridden_dev_host === undefined ||
      domain(value.overridden_dev_host)) &&
    (value.derived_oauth_alias === undefined ||
      origin(value.derived_oauth_alias))
  );
}

export function parseNativeRoutingResolution(
  value: unknown
): NativeRoutingResolution | null {
  if (
    !(
      isRecord(value) &&
      keys(value, [
        "domain",
        "domain_origin",
        "project_origin",
        "project_origin_source",
        "overridden_dev_host",
        "derived_oauth_alias",
        "aliases",
        "oauth_alias",
        "open_preference",
        "open_preference_origin",
        "open_origin",
        "routes",
        "branch",
      ]) &&
      domain(value.domain) &&
      domainOrigin(value.domain_origin) &&
      origin(value.project_origin) &&
      originSourceFields(value) &&
      preference(value.open_preference) &&
      openPreferenceOrigin(value.open_preference_origin) &&
      origin(value.open_origin) &&
      isRecord(value.routes)
    )
  ) {
    return null;
  }
  if (
    value.branch !== undefined &&
    !(typeof value.branch === "string" && DNS_LABEL.test(value.branch))
  ) {
    return null;
  }
  const aliases = origins(value.aliases);
  if (
    !(
      aliases &&
      (value.oauth_alias === null ||
        (typeof value.oauth_alias === "string" &&
          Object.hasOwn(aliases, value.oauth_alias)))
    )
  ) {
    return null;
  }
  if (
    new Set([value.project_origin, ...Object.values(aliases)]).size !==
    Object.keys(aliases).length + 1
  ) {
    return null;
  }
  const entries: [string, NativeResolvedRoute][] = [];
  for (const [name, route] of Object.entries(value.routes)) {
    if (
      !(
        NAME.test(name) &&
        isRecord(route) &&
        keys(route, ["service", "port", "protocol", "origin", "aliases"]) &&
        typeof route.service === "string" &&
        NAME.test(route.service) &&
        port(route.port) &&
        protocol(route.protocol) &&
        origin(route.origin)
      )
    ) {
      return null;
    }
    const routeAliases = origins(route.aliases);
    if (!routeAliases) {
      return null;
    }
    entries.push([
      name,
      {
        service: route.service,
        port: route.port,
        protocol: route.protocol,
        origin: route.origin,
        aliases: routeAliases,
      },
    ]);
  }
  return {
    domain: value.domain,
    domain_origin: value.domain_origin,
    project_origin: value.project_origin,
    ...(value.project_origin_source === undefined
      ? {}
      : { project_origin_source: value.project_origin_source }),
    ...(typeof value.overridden_dev_host === "string"
      ? { overridden_dev_host: value.overridden_dev_host }
      : {}),
    ...(typeof value.derived_oauth_alias === "string"
      ? { derived_oauth_alias: value.derived_oauth_alias }
      : {}),
    aliases,
    oauth_alias: value.oauth_alias,
    open_preference: value.open_preference,
    open_preference_origin: value.open_preference_origin,
    open_origin: value.open_origin,
    routes: Object.fromEntries(entries),
    ...(typeof value.branch === "string" ? { branch: value.branch } : {}),
  };
}

function sameNames(
  left: Record<string, unknown>,
  right: Readonly<Record<string, unknown>>
): boolean {
  const names = Object.keys(left);
  return (
    names.length === Object.keys(right).length &&
    names.every((name) => Object.hasOwn(right, name))
  );
}

/** Cross-check declaration/selection cardinality so stale or foreign routes cannot enter the report. */
export function nativeRoutingSelectionMatches(opts: {
  readonly plan: Readonly<Record<string, unknown>>;
  readonly declared?: NativeDeclaredWorkloads;
  readonly resolution?: NativeRoutingResolution;
  readonly required?: boolean;
  readonly branch?: string;
  readonly explicitDomain?: string;
  readonly globalDomain?: string;
}): boolean {
  if (!nativeRoutingPlanIsValid(opts)) {
    return false;
  }
  const resolution = opts.resolution;
  if (!resolution) {
    return (
      !opts.required &&
      opts.plan.routes === undefined &&
      opts.plan.open === undefined
    );
  }
  if (
    resolution.branch !== opts.branch ||
    (opts.explicitDomain !== undefined &&
      (resolution.domain !== opts.explicitDomain ||
        resolution.domain_origin !== "explicit")) ||
    (resolution.domain_origin === "explicit" &&
      opts.explicitDomain === undefined) ||
    (resolution.domain_origin === "global" &&
      resolution.domain !== opts.globalDomain) ||
    (resolution.domain_origin === "default" &&
      resolution.domain !== "hack.local")
  ) {
    return false;
  }
  const routes = opts.plan.routes;
  const declaredRoutes =
    isRecord(routes) && isRecord(routes.http) ? routes.http : {};
  const aliases = expectedAliases({ routes, resolution });
  const selected = opts.plan.services;
  if (
    !(
      isRecord(selected) &&
      sameNames(aliases, resolution.aliases) &&
      resolution.derived_oauth_alias ===
        derivedOauthAlias({ plan: opts.plan, resolution })
    )
  ) {
    return false;
  }
  return (
    selectedRoutesMatch({
      declaredRoutes,
      aliases,
      selected,
      resolution,
      devHost: opts.plan.dev_host,
    }) &&
    routingOriginsMatch({
      plan: opts.plan,
      routes,
      aliases,
      resolution,
      projectName: opts.plan.name,
      devHost: opts.plan.dev_host,
    }) &&
    openSelectionMatches(opts.plan.open, resolution)
  );
}

function selectedRoutesMatch(opts: {
  readonly declaredRoutes: Record<string, unknown>;
  readonly aliases: Record<string, unknown>;
  readonly selected: Record<string, unknown>;
  readonly resolution: NativeRoutingResolution;
  readonly devHost: unknown;
}): boolean {
  const { declaredRoutes, aliases, selected, resolution } = opts;
  const expected = Object.entries(declaredRoutes).filter(
    ([, route]) =>
      isRecord(route) &&
      typeof route.service === "string" &&
      Object.hasOwn(selected, route.service)
  );
  if (expected.length !== Object.keys(resolution.routes).length) {
    return false;
  }
  const seen = new Set<string>();
  for (const [name, route] of expected) {
    const item = resolution.routes[name];
    if (
      !(isRecord(route) && item) ||
      item.service !== route.service ||
      item.port !== route.port ||
      item.protocol !== route.protocol ||
      !sameNames(aliases, item.aliases) ||
      !scopedOriginsMatch({
        route,
        item,
        resolution,
        seen,
        devHost: opts.devHost,
      })
    ) {
      return false;
    }
  }
  return true;
}

function scopedOriginsMatch(opts: {
  readonly route: Record<string, unknown>;
  readonly item: NativeResolvedRoute;
  readonly resolution: NativeRoutingResolution;
  readonly seen: Set<string>;
  readonly devHost: unknown;
}): boolean {
  if (
    typeof opts.route.hostname !== "string" ||
    opts.item.origin !==
      scopedOrigin(
        opts.route.hostname,
        routeBase({
          hostname: opts.route.hostname,
          resolution: opts.resolution,
          devHost: opts.devHost,
        })
      )
  ) {
    return false;
  }
  for (const [name, base] of Object.entries(opts.resolution.aliases)) {
    if (
      opts.item.aliases[name] !==
      scopedOrigin(
        opts.route.hostname,
        aliasBase({
          name,
          base,
          hostname: opts.route.hostname,
          resolution: opts.resolution,
          devHost: opts.devHost,
        })
      )
    ) {
      return false;
    }
  }
  for (const value of [opts.item.origin, ...Object.values(opts.item.aliases)]) {
    if (opts.seen.has(value)) {
      return false;
    }
    opts.seen.add(value);
  }
  return true;
}

/**
 * The origin a route hostname expands under. As legacy branch hosts, under
 * dev_host a hostname already ending in `.<branch>` is not qualified again.
 */
function routeBase(opts: {
  readonly hostname: string;
  readonly resolution: NativeRoutingResolution;
  readonly devHost: unknown;
}): string {
  const { resolution } = opts;
  if (
    resolution.project_origin_source === "dev_host" &&
    typeof opts.devHost === "string" &&
    resolution.branch !== undefined &&
    opts.hostname.endsWith(`.${resolution.branch}`)
  ) {
    return `https://${opts.devHost}`;
  }
  return resolution.project_origin;
}

/**
 * As for the primary route: under dev_host, a hostname already ending in
 * `.<branch>` expands under the unbranched derived OAuth alias.
 */
function aliasBase(opts: {
  readonly name: string;
  readonly base: string;
  readonly hostname: string;
  readonly resolution: NativeRoutingResolution;
  readonly devHost: unknown;
}): string {
  const { resolution } = opts;
  const branch = resolution.branch;
  const prefix = `https://${branch}.`;
  if (
    opts.name === DERIVED_OAUTH_ALIAS &&
    resolution.derived_oauth_alias === opts.base &&
    resolution.project_origin_source === "dev_host" &&
    typeof opts.devHost === "string" &&
    branch !== undefined &&
    opts.hostname.endsWith(`.${branch}`) &&
    opts.base.startsWith(prefix)
  ) {
    return `https://${opts.base.slice(prefix.length)}`;
  }
  return opts.base;
}

/** Verify the fixed wire relation only; Rust owns route admission and domain precedence. */
function scopedOrigin(hostname: string, base: string): string | null {
  if (hostname === "project") {
    return base;
  }
  const parsed = new URL(base);
  if (parsed.hostname.startsWith("[") || IPV4.test(parsed.hostname)) {
    return null;
  }
  const result = `${parsed.protocol}//${hostname}.${parsed.host}`;
  return origin(result) ? result : null;
}

function routingOriginsMatch(opts: {
  readonly plan: Readonly<Record<string, unknown>>;
  readonly routes: unknown;
  readonly aliases: Record<string, unknown>;
  readonly resolution: NativeRoutingResolution;
  readonly projectName: unknown;
  readonly devHost: unknown;
}): boolean {
  const { routes, aliases, resolution } = opts;
  const oauthAlias = isRecord(routes)
    ? (routes.oauth_alias ?? derivedOauthName(resolution, opts.plan))
    : derivedOauthName(resolution, opts.plan);
  if (
    oauthAlias !== resolution.oauth_alias ||
    (isRecord(routes) &&
      routes.origin !== undefined &&
      routes.origin !== resolution.project_origin)
  ) {
    return false;
  }
  if (typeof opts.projectName !== "string") {
    return false;
  }
  const namespace = `${resolution.branch === undefined ? "" : `${resolution.branch}.`}${opts.projectName}`;
  if (
    !projectOriginMatches({
      routes,
      resolution,
      namespace,
      devHost: opts.devHost,
    })
  ) {
    return false;
  }
  if (
    resolution.domain_origin === "project" &&
    (!isRecord(routes) || routes.domain !== resolution.domain)
  ) {
    return false;
  }
  for (const [name, alias] of Object.entries(aliases)) {
    if (
      isRecord(alias) &&
      alias.origin !== undefined &&
      resolution.aliases[name] !== alias.origin
    ) {
      return false;
    }
    if (
      isRecord(alias) &&
      typeof alias.domain === "string" &&
      resolution.aliases[name] !== `https://${namespace}.${alias.domain}`
    ) {
      return false;
    }
  }
  return true;
}

/**
 * The OAuth origin a resolution selects: its `oauth_alias`, or a derived
 * OAuth origin that is the project origin itself (one host serving both).
 */
export function nativeOauthOrigin(
  resolution: NativeRoutingResolution
): string | undefined {
  if (resolution.oauth_alias !== null) {
    return resolution.aliases[resolution.oauth_alias];
  }
  return resolution.derived_oauth_alias === resolution.project_origin
    ? resolution.derived_oauth_alias
    : undefined;
}

/** The alias name a derived OAuth alias takes, as in v4. */
const DERIVED_OAUTH_ALIAS = "oauth";
const DEFAULT_OAUTH_TLD = "gy";
const OAUTH_TLD_LABEL = /^[a-z0-9][a-z0-9-]*$/;

/**
 * The OAuth alias name the compiler selects without routes.oauth_alias: the
 * derived alias, or a declared alias named `oauth` when oauth is enabled.
 */
function derivedOauthName(
  resolution: NativeRoutingResolution,
  plan?: Readonly<Record<string, unknown>>
): string | null {
  if (
    resolution.derived_oauth_alias !== undefined &&
    resolution.derived_oauth_alias !== resolution.project_origin
  ) {
    return DERIVED_OAUTH_ALIAS;
  }
  const routes = plan?.routes;
  return isRecord(plan?.oauth) &&
    plan.oauth.enabled === true &&
    isRecord(routes) &&
    isRecord(routes.aliases) &&
    Object.hasOwn(routes.aliases, DERIVED_OAUTH_ALIAS)
    ? DERIVED_OAUTH_ALIAS
    : null;
}

/** Declared aliases, plus the derived OAuth alias when the compiler added one. */
function expectedAliases(opts: {
  readonly routes: unknown;
  readonly resolution: NativeRoutingResolution;
}): Record<string, unknown> {
  const declared =
    isRecord(opts.routes) && isRecord(opts.routes.aliases)
      ? opts.routes.aliases
      : {};
  // A derived origin equal to the project origin adds no second alias.
  return opts.resolution.derived_oauth_alias === undefined ||
    opts.resolution.derived_oauth_alias === opts.resolution.project_origin
    ? declared
    : {
        ...declared,
        [DERIVED_OAUTH_ALIAS]: { origin: opts.resolution.derived_oauth_alias },
      };
}

/** v4's OAuth alias host: `<p>.hack` and `<p>.hack.local` map to `<p>.hack.<tld>`. */
export function oauthAliasHost(host: string, tld: string): string | null {
  let alias: string | null = null;
  if (host.endsWith(".hack.local")) {
    alias = `${host.slice(0, -"local".length)}${tld}`;
  } else if (host.endsWith(".hack")) {
    alias = `${host}.${tld}`;
  }
  // As the compiler: a label v4 accepts but that cannot form an origin (a
  // trailing hyphen, an all-numeric last label) gives no alias.
  return alias !== null && aliasHostIsValid(alias) ? alias : null;
}

/** The compiler's host checks for a derived alias, branch prefix included. */
export function aliasHostIsValid(host: string): boolean {
  const labels = host.split(".");
  return (
    host.length <= 253 &&
    labels.every((label) => DNS_LABEL.test(label)) &&
    !NUMERIC_LABEL.test(labels.at(-1) ?? "")
  );
}

/** The OAuth tld as v4 reads it; anything but one label falls back to `gy`. */
export function oauthTld(raw: unknown): string {
  const label = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  return OAUTH_TLD_LABEL.test(label) ? label : DEFAULT_OAUTH_TLD;
}

/** The derived OAuth alias the compiler must report for this plan (HACK-2854). */
function derivedOauthAlias(opts: {
  readonly plan: Readonly<Record<string, unknown>>;
  readonly resolution: NativeRoutingResolution;
}): string | undefined {
  const { plan, resolution } = opts;
  const oauth = plan.oauth;
  const routes = plan.routes;
  if (
    !(isRecord(oauth) && oauth.enabled === true) ||
    (isRecord(routes) &&
      (routes.oauth_alias !== undefined ||
        (isRecord(routes.aliases) &&
          Object.hasOwn(routes.aliases, DERIVED_OAUTH_ALIAS))))
  ) {
    return;
  }
  const pinned = isRecord(routes) && typeof routes.origin === "string";
  const base = oauthBaseHost({ plan, resolution, pinned });
  const alias =
    base === null ? null : oauthAliasHost(base, oauthTld(oauth.tld));
  if (alias === null) {
    return;
  }
  const branch =
    !pinned && resolution.branch !== undefined ? `${resolution.branch}.` : "";
  const host = `${branch}${alias}`;
  const value = `https://${host}`;
  // As the compiler: the final host must be valid. An alias equal to the
  // project origin is still reported; it adds no second alias.
  return aliasHostIsValid(host) ? value : undefined;
}

function oauthBaseHost(opts: {
  readonly plan: Readonly<Record<string, unknown>>;
  readonly resolution: NativeRoutingResolution;
  readonly pinned: boolean;
}): string | null {
  if (opts.pinned) {
    const host = new URL(opts.resolution.project_origin).host;
    return host.includes(":") || host.includes("[") ? null : host;
  }
  if (typeof opts.plan.dev_host === "string") {
    return opts.plan.dev_host;
  }
  // v4 derives from <checkout>.hack whatever the routing domain; native uses
  // `name` in place of the checkout directory name.
  return typeof opts.plan.name === "string" ? `${opts.plan.name}.hack` : null;
}

function legacyOriginSource(
  routeOrigin: unknown
): "route_origin" | "generated" {
  return routeOrigin === undefined ? "generated" : "route_origin";
}

/** routes.origin, then dev_host (branch-qualified as legacy), then generated. */
function projectOriginMatches(opts: {
  readonly routes: unknown;
  readonly resolution: NativeRoutingResolution;
  readonly namespace: string;
  readonly devHost: unknown;
}): boolean {
  const { resolution } = opts;
  const routeOrigin = isRecord(opts.routes) ? opts.routes.origin : undefined;
  const devHost = typeof opts.devHost === "string" ? opts.devHost : undefined;
  if (opts.devHost !== undefined && devHost === undefined) {
    return false;
  }
  // A resolution without a source predates dev_host: valid only for a plan
  // without dev_host, under the earlier origin-or-generated rule.
  const source =
    resolution.project_origin_source ??
    (devHost === undefined ? legacyOriginSource(routeOrigin) : undefined);
  if (source === undefined) {
    return false;
  }
  if (routeOrigin !== undefined) {
    return (
      source === "route_origin" && resolution.overridden_dev_host === devHost
    );
  }
  if (resolution.overridden_dev_host !== undefined) {
    return false;
  }
  if (devHost !== undefined) {
    const branch =
      resolution.branch === undefined ? "" : `${resolution.branch}.`;
    return (
      source === "dev_host" &&
      resolution.project_origin === `https://${branch}${devHost}`
    );
  }
  return (
    source === "generated" &&
    resolution.project_origin ===
      `https://${opts.namespace}.${resolution.domain}`
  );
}

function openSelectionMatches(
  open: unknown,
  resolution: NativeRoutingResolution
): boolean {
  if (
    resolution.open_preference_origin === "project" &&
    (!isRecord(open) || open.prefer !== resolution.open_preference)
  ) {
    return false;
  }
  if (
    resolution.open_preference_origin === "default" &&
    resolution.open_preference !== "auto"
  ) {
    return false;
  }
  const aliasOrigin = nativeOauthOrigin(resolution);
  const expectedOpen =
    resolution.open_preference === "dev"
      ? resolution.project_origin
      : (aliasOrigin ?? resolution.project_origin);
  return (
    !(resolution.open_preference === "alias" && aliasOrigin === undefined) &&
    resolution.open_origin === expectedOpen
  );
}

/**
 * The human line that says which input set the project origin, when the
 * project sets dev_host (HACK-2854): dev_host itself, or routes.origin
 * winning over it. Null for projects without dev_host.
 */
export function projectOriginSourceLine(routing: {
  readonly project_origin: string;
  readonly project_origin_source?: string;
  readonly overridden_dev_host?: string;
  readonly derived_oauth_alias?: string;
}): string | null {
  const oauth =
    routing.derived_oauth_alias === undefined
      ? ""
      : ` OAuth alias: ${routing.derived_oauth_alias} from oauth, as in v4.`;
  if (routing.overridden_dev_host !== undefined) {
    return `Project origin: ${routing.project_origin} from routes.origin, which wins over dev_host ${routing.overridden_dev_host}.${oauth}`;
  }
  if (routing.project_origin_source === "dev_host") {
    return `Project origin: ${routing.project_origin} from dev_host.${oauth}`;
  }
  return oauth === "" ? null : oauth.trimStart();
}

/**
 * The human line for a dev_host that no routing uses: it still sets the
 * development host in runtime metadata, as in the legacy file, but no route
 * serves it. Null when the plan has no dev_host.
 */
export function unroutedDevHostLine(plan: unknown): string | null {
  if (!(isRecord(plan) && typeof plan.dev_host === "string")) {
    return null;
  }
  return `dev_host ${plan.dev_host} sets HACK_DEV_HOST; no routes are declared, so nothing is served at it.`;
}
