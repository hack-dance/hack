import { isRecord } from "./guards.ts";

/**
 * The native graph adapter's refusal code for a native-format project outside
 * its supported subset (`refused()` in runtime-core's `project/native.rs`).
 * `hack up` reports it as `E_NATIVE_PROJECT_UNSUPPORTED`.
 */
export const NATIVE_START_SUBSET_CODE = "native_graph_subset";

/**
 * Top-level settings of a compiled plan that the native graph adapter refuses
 * whole for a native-format project (HACK-2908). Each entry mirrors one
 * condition in `compile_inputs`; `tests/native-authored-start-admission.test.ts`
 * fails when the adapter stops refusing one, so the entry is removed in the
 * same change. `routes` is not whole-setting any more: see
 * {@link nativeAuthoredRoute}.
 */
const REFUSED_SETTINGS = ["open"] as const;

export type NativeStartRefusedSetting =
  | (typeof REFUSED_SETTINGS)[number]
  | "routes";

/** What `config validate` reports when the native engine will refuse the start. */
export type NativeStartPreview = {
  readonly supported: false;
  readonly code: typeof NATIVE_START_SUBSET_CODE;
  readonly unsupported: readonly NativeStartRefusedSetting[];
  readonly message: string;
};

/** The route the native engine publishes for a native-format project. */
export type NativeAuthoredRouteIntent = {
  readonly service: string;
  /** The project host. */
  readonly hostname: string;
  /**
   * The host OAuth uses, when `oauth.enabled` derives one (HACK-3048): the
   * alias host, or the project host when the alias is that same host.
   * `hack open` prefers it.
   */
  readonly oauthHostname?: string;
  /** Every host of the route, sorted and distinct, as the runtime lowers them. */
  readonly hostnames: readonly string[];
  readonly port: number;
};

/**
 * One way a project's routes differ from the shape the native engine serves.
 * `open` is an `open` setting in the project configuration, which
 * {@link nativeStartRefusals} reports under its own setting.
 */
export type NativeRouteShapeProblem =
  | "routes"
  | "hostname"
  | "upstream"
  | "alias"
  | "open"
  | "local-open"
  | "branch"
  | "other";

/** The fixed sentence of each route shape that is not served yet. */
export const NATIVE_ROUTE_SHAPE_REASONS: Readonly<
  Record<Exclude<NativeRouteShapeProblem, "open">, string>
> = {
  routes:
    "it has more than one HTTP route, and the native engine serves one route yet",
  hostname:
    "its route is on a hostname other than the project hostname, which is not served yet",
  upstream:
    "its route's service port is HTTPS, and only a plain-HTTP port is served yet",
  alias:
    "it sets routes.aliases or routes.oauth_alias, and the only alias served yet is the one oauth.enabled derives",
  "local-open":
    "this checkout has a local open preference, which is not supported yet",
  branch:
    "its branch instance comes from this linked worktree, not from hack up --branch, and only an instance named with --branch is served with a route yet",
  other:
    "its route is not a shape the native engine serves yet (one HTTP route on the project hostname, on an HTTPS origin with the default port, to a port of one of the project's services)",
};

const HOSTNAME =
  /^(?=.{1,253}$)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*$/;
const IPV4 = /^\d{1,3}(?:\.\d{1,3}){3}$/;
/** The alias name the compiler gives the origin it derives from `oauth`. */
const DERIVED_OAUTH_ALIAS = "oauth";

function empty(value: unknown): boolean {
  return isRecord(value) && Object.keys(value).length === 0;
}

function absent(value: unknown): boolean {
  return value === undefined || value === null;
}

/** The entries of a record whose values are records; none for anything else. */
function records(
  value: unknown
): readonly (readonly [string, Record<string, unknown>])[] {
  return isRecord(value)
    ? Object.entries(value).flatMap(([name, entry]) =>
        isRecord(entry) ? [[name, entry] as const] : []
      )
    : [];
}

/** The canonical DNS name of an HTTPS origin on the default port, if it is one. */
function originHostname(origin: unknown): string | undefined {
  if (typeof origin !== "string" || !origin.startsWith("https://")) {
    return;
  }
  const hostname = origin.slice("https://".length);
  return HOSTNAME.test(hostname) && !IPV4.test(hostname) ? hostname : undefined;
}

/** Whether `aliases` holds exactly the derived alias, at `origin`. */
function onlyDerived(aliases: unknown, origin: string): boolean {
  return (
    isRecord(aliases) &&
    Object.keys(aliases).length === 1 &&
    aliases[DERIVED_OAUTH_ALIAS] === origin
  );
}

/**
 * The alias the compiler derives from `oauth.enabled` (HACK-3048), as the
 * runtime's `derived_alias_origin` admits it: `{}` when the route has no
 * alias, the OAuth host when it has exactly the derived one, and undefined
 * for a resolution that disagrees with the plan or with itself.
 */
function derivedAlias(
  plan: Record<string, unknown>,
  resolution: Record<string, unknown>,
  target: Record<string, unknown>
): { readonly oauthHostname?: string } | undefined {
  const unaliased =
    empty(resolution.aliases) &&
    absent(resolution.oauth_alias) &&
    empty(target.aliases);
  const derived = resolution.derived_oauth_alias;
  if (absent(derived)) {
    return unaliased ? {} : undefined;
  }
  const oauthHostname = originHostname(derived);
  if (
    typeof derived !== "string" ||
    oauthHostname === undefined ||
    !(isRecord(plan.oauth) && plan.oauth.enabled === true)
  ) {
    return;
  }
  if (derived === resolution.project_origin) {
    return unaliased ? { oauthHostname } : undefined;
  }
  return resolution.oauth_alias === DERIVED_OAUTH_ALIAS &&
    onlyDerived(resolution.aliases, derived) &&
    onlyDerived(target.aliases, derived)
    ? { oauthHostname }
    : undefined;
}

/**
 * What the plan and the resolution say besides the one route itself.
 * `instance` is the branch instance the command selected (`--branch`), or
 * null for the base instance.
 */
function settingProblems(
  plan: Record<string, unknown>,
  routes: Record<string, unknown>,
  resolution: Record<string, unknown>,
  instance: string | null
): NativeRouteShapeProblem[] {
  const found: NativeRouteShapeProblem[] = [];
  if (
    !(
      (absent(routes.aliases) || empty(routes.aliases)) &&
      absent(routes.oauth_alias)
    )
  ) {
    found.push("alias");
  }
  const origin = resolution.open_preference_origin;
  if (plan.open !== undefined) {
    found.push("open");
  } else if (typeof origin === "string" && origin !== "default") {
    // A worktree-local `open` preference never reaches `plan.open`.
    found.push("local-open");
  }
  // A branch instance is served on its own hosts (HACK-3048) when its
  // routing branch is the instance the command runs: the runtime plans the
  // run's hosts from that instance. A linked worktree's automatic branch
  // names hosts while the run is the checkout's base instance, so the two
  // would disagree; it stays refused.
  if ((resolution.branch ?? null) !== instance) {
    found.push("branch");
  }
  return found;
}

/** Whether the authored route and its resolution agree on a served target. */
function targetAgrees(
  plan: Record<string, unknown>,
  route: Record<string, unknown>,
  target: Record<string, unknown>
): boolean {
  return (
    typeof target.service === "string" &&
    route.service === target.service &&
    typeof target.port === "number" &&
    Number.isSafeInteger(target.port) &&
    target.port >= 1 &&
    target.port <= 65_535 &&
    route.port === target.port &&
    isRecord(plan.services) &&
    Object.hasOwn(plan.services, target.service)
  );
}

type RouteShape = {
  readonly problems: readonly NativeRouteShapeProblem[];
  readonly intent?: NativeAuthoredRouteIntent;
};

/** The one route of a plan against its resolution: its problems, or its intent. */
function oneRouteShape(opts: {
  readonly plan: Record<string, unknown>;
  readonly resolution: Record<string, unknown>;
  readonly authored: readonly [string, Record<string, unknown>];
  readonly resolved: readonly [string, Record<string, unknown>];
  readonly settings: readonly NativeRouteShapeProblem[];
}): RouteShape {
  const [name, route] = opts.authored;
  const [resolvedName, target] = opts.resolved;
  const problems = [...opts.settings];
  if (route.hostname !== "project") {
    problems.push("hostname");
  }
  if (
    !(route.protocol === undefined || route.protocol === "http") ||
    target.protocol !== "http"
  ) {
    problems.push("upstream");
  }
  const hostname = originHostname(target.origin);
  // Authored aliases are reported by name; the derived one is judged only
  // without them.
  const alias = problems.includes("alias")
    ? {}
    : derivedAlias(opts.plan, opts.resolution, target);
  if (
    name !== resolvedName ||
    typeof opts.resolution.open_preference_origin !== "string" ||
    !targetAgrees(opts.plan, route, target) ||
    target.origin !== opts.resolution.project_origin ||
    hostname === undefined ||
    alias === undefined
  ) {
    return { problems: [...problems, "other"] };
  }
  if (problems.length > 0) {
    return { problems };
  }
  const service = target.service as string;
  const port = target.port as number;
  const hostnames = [...new Set([hostname, alias.oauthHostname ?? hostname])];
  return {
    problems,
    intent: { service, hostname, ...alias, hostnames: hostnames.sort(), port },
  };
}

/**
 * How a plan's routes compare with the route shape the native engine serves
 * for a native-format project. It mirrors the runtime's `route_intent`
 * (`packages/runtime-core/src/project/native.rs`), which stays the authority:
 * exactly one `routes.http` entry, on the project hostname, to a plain-HTTP
 * port of a selected service, on an HTTPS origin with the default port;
 * alone, or with the alias the compiler derives from `oauth.enabled`
 * (HACK-3048). A branch instance selected with `--branch` is served on the
 * branch-qualified hosts the compiler resolves for it (HACK-3048). Not served
 * yet: an authored alias (`routes.aliases`, `routes.oauth_alias`), an `open`
 * preference (authored or worktree-local) and a linked worktree's automatic
 * branch instance. Pure: no runtime or state access.
 */
function routeShape(opts: RouteSelection): RouteShape {
  const { plan, resolution } = opts;
  if (!(isRecord(plan) && isRecord(plan.routes) && isRecord(resolution))) {
    return { problems: ["other"] };
  }
  const settings = settingProblems(
    plan,
    plan.routes,
    resolution,
    opts.instance ?? null
  );
  const authored = records(plan.routes.http);
  const resolved = records(resolution.routes);
  if (isRecord(plan.routes.http) && Object.keys(plan.routes.http).length > 1) {
    return { problems: ["routes", ...settings] };
  }
  const [first] = authored;
  const [target] = resolved;
  if (!(first && target) || authored.length !== 1 || resolved.length !== 1) {
    return { problems: [...settings, "other"] };
  }
  return oneRouteShape({
    plan,
    resolution,
    authored: first,
    resolved: target,
    settings,
  });
}

/** A plan, its routing resolution and the instance they were resolved for. */
type RouteSelection = {
  readonly plan: unknown;
  readonly resolution: unknown;
  /**
   * The branch instance the command runs (`--branch`), or null for the base
   * instance. The resolution must be for this instance.
   */
  readonly instance?: string | null;
};

/**
 * The route the native engine serves for a native-format project, or
 * undefined for every shape it does not serve yet; see {@link routeShape}.
 */
export function nativeAuthoredRoute(
  opts: RouteSelection
): NativeAuthoredRouteIntent | undefined {
  return routeShape(opts).intent;
}

/**
 * The host of a served route that `hack open` gives for a preference
 * (HACK-3048), as the compiler selects the open origin: `auto` is the OAuth
 * host when `oauth.enabled` derives one and the project host otherwise, `dev`
 * is the project host, and `alias` is the OAuth host or undefined when the
 * project has none.
 */
export function nativeAuthoredOpenHostname(
  route: NativeAuthoredRouteIntent,
  preference: "auto" | "alias" | "dev"
): string | undefined {
  if (preference === "dev") {
    return route.hostname;
  }
  return (
    route.oauthHostname ?? (preference === "auto" ? route.hostname : undefined)
  );
}

/**
 * What the caller knows about the machine and the project besides the plan.
 * Each member is optional: an unknown fact is not reported.
 */
export type NativeStartContext = {
  /** Whether native HTTPS is configured on this machine (HACK-2960). */
  readonly https?: boolean;
  /**
   * Whether the project has host processes or host bindings; such a project
   * cannot publish a route yet. Lifecycle hooks alone do not refuse one
   * (HACK-2947).
   */
  readonly hostProcesses?: boolean;
  /**
   * The branch instance the command runs (`--branch`); absent or null for
   * the base instance (HACK-3048). `config validate` checks the base.
   */
  readonly instance?: string | null;
};

/**
 * Why a served route is still refused: the project has host processes or host
 * bindings. A project with lifecycle hooks only publishes its route.
 */
export const NATIVE_ROUTE_HOST_PROCESSES_REASON =
  "its route cannot be published yet while the project has host processes or host bindings (lifecycle hooks alone are supported)";

/** One cause of a refused start: the setting to change and a fixed sentence. */
export type NativeStartRefusal = {
  readonly setting: NativeStartRefusedSetting;
  readonly reason: string;
};

/**
 * Why the native engine refuses to start a native-format project, one entry
 * per cause, in a fixed order. Empty when it starts. `open` is refused whole.
 * `routes` is refused unless {@link nativeAuthoredRoute} accepts its shape,
 * with one sentence per way the shape differs
 * ({@link NATIVE_ROUTE_SHAPE_REASONS}), and then still needs native HTTPS on
 * the machine and a project without host processes or host bindings. Without a routing resolution (validation
 * of one explicit file) the shape cannot be judged and is not reported. This
 * covers only these refusals, not the rest of the native subset (images,
 * mounts, readiness).
 */
export function nativeStartRefusals(
  plan: unknown,
  resolution?: unknown,
  context: NativeStartContext = {}
): readonly NativeStartRefusal[] {
  if (!isRecord(plan)) {
    return [];
  }
  const present = (key: string) =>
    plan[key] !== undefined && plan[key] !== null;
  const found: NativeStartRefusal[] = [];
  if (present("routes") && resolution !== undefined) {
    const shape = routeShape({
      plan,
      resolution,
      instance: context.instance,
    });
    for (const problem of shape.problems) {
      // An `open` setting is reported once, under its own setting, below.
      if (problem !== "open") {
        found.push({
          setting: "routes",
          reason: NATIVE_ROUTE_SHAPE_REASONS[problem],
        });
      }
    }
    // What a served route still needs; a refused shape is reported as that.
    if (shape.problems.length === 0) {
      if (context.https === false) {
        found.push({
          setting: "routes",
          reason:
            "its route needs native HTTPS, which is not configured on this machine",
        });
      }
      if (context.hostProcesses === true) {
        found.push({
          setting: "routes",
          reason: NATIVE_ROUTE_HOST_PROCESSES_REASON,
        });
      }
    }
  }
  for (const setting of REFUSED_SETTINGS) {
    if (present(setting)) {
      found.push({
        setting,
        reason: `it sets ${setting}, which the native engine does not support for a native-format project`,
      });
    }
  }
  return found;
}

/** The refused settings, each once, in the order {@link nativeStartRefusals} gives. */
export function nativeStartRefusedSettings(
  plan: unknown,
  resolution?: unknown,
  context?: NativeStartContext
): readonly NativeStartRefusedSetting[] {
  return unsupportedSettings(nativeStartRefusals(plan, resolution, context));
}

function unsupportedSettings(
  refusals: readonly NativeStartRefusal[]
): readonly NativeStartRefusedSetting[] {
  return [...new Set(refusals.map((refusal) => refusal.setting))];
}

/**
 * The machine-readable members `hack up --json` adds to `error.detail` of a
 * subset refusal (HACK-2963): `unsupported` is the list `config validate
 * --json` gives in `native_start.unsupported`, and `reasons` has one fixed
 * sentence per cause, in the order of the message. Undefined when no cause is
 * known here, so the members are absent rather than empty.
 */
export function nativeStartRefusalDetail(
  refusals: readonly NativeStartRefusal[] | undefined
):
  | {
      readonly unsupported: readonly NativeStartRefusedSetting[];
      readonly reasons: readonly string[];
    }
  | undefined {
  if (refusals === undefined || refusals.length === 0) {
    return;
  }
  return {
    unsupported: unsupportedSettings(refusals),
    reasons: refusals.map((refusal) => refusal.reason),
  };
}

/** The validate preview for a plan, or undefined when the start is not refused here. */
export function nativeStartPreview(
  plan: unknown,
  resolution?: unknown,
  context?: NativeStartContext
): NativeStartPreview | undefined {
  const refusals = nativeStartRefusals(plan, resolution, context);
  if (refusals.length === 0) {
    return;
  }
  return {
    supported: false,
    code: NATIVE_START_SUBSET_CODE,
    unsupported: unsupportedSettings(refusals),
    message: `This project will not start on the native engine yet: ${refusals
      .map((refusal) => refusal.reason)
      .join(
        "; and "
      )}. hack up refuses it with E_NATIVE_PROJECT_UNSUPPORTED (${NATIVE_START_SUBSET_CODE}).`,
  };
}
