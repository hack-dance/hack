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

/** The one route the native engine publishes for a native-format project. */
export type NativeAuthoredRouteIntent = {
  readonly service: string;
  readonly hostname: string;
  readonly port: number;
};

const HOSTNAME =
  /^(?=.{1,253}$)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*$/;
const IPV4 = /^\d{1,3}(?:\.\d{1,3}){3}$/;

function empty(value: unknown): boolean {
  return isRecord(value) && Object.keys(value).length === 0;
}

/** The only route of a record with exactly one entry. */
function only(
  value: unknown
): readonly [string, Record<string, unknown>] | undefined {
  if (!isRecord(value)) {
    return;
  }
  const entries = Object.entries(value);
  const first = entries[0];
  return entries.length === 1 && first && isRecord(first[1])
    ? [first[0], first[1]]
    : undefined;
}

/**
 * The route shape the native engine serves for a native-format project, or
 * undefined for every other shape. It mirrors the runtime's `route_intent`
 * (`packages/runtime-core/src/project/native.rs`), which stays the authority:
 * exactly one `routes.http` entry, on the project hostname, to a plain-HTTP
 * port of a selected service, on an HTTPS origin with the default port; no
 * alias (authored, or derived from `oauth`), no `open` preference (authored
 * or worktree-local) and no branch instance. Pure: no runtime or state access.
 */
export function nativeAuthoredRoute(opts: {
  readonly plan: unknown;
  readonly resolution: unknown;
}): NativeAuthoredRouteIntent | undefined {
  const { plan, resolution } = opts;
  if (!(isRecord(plan) && isRecord(plan.routes) && isRecord(resolution))) {
    return;
  }
  const routes = plan.routes;
  const authored = only(routes.http);
  const resolved = only(resolution.routes);
  if (!(authored && resolved)) {
    return;
  }
  const [name, route] = authored;
  const [resolvedName, target] = resolved;
  if (
    plan.open !== undefined ||
    name !== resolvedName ||
    !(routes.aliases === undefined || empty(routes.aliases)) ||
    (routes.oauth_alias !== undefined && routes.oauth_alias !== null) ||
    !empty(resolution.aliases) ||
    resolution.oauth_alias !== null ||
    resolution.derived_oauth_alias !== undefined ||
    resolution.branch !== undefined ||
    resolution.open_preference_origin !== "default" ||
    !empty(target.aliases) ||
    route.hostname !== "project" ||
    !(route.protocol === undefined || route.protocol === "http") ||
    target.protocol !== "http" ||
    typeof target.service !== "string" ||
    route.service !== target.service ||
    typeof target.port !== "number" ||
    !Number.isSafeInteger(target.port) ||
    target.port < 1 ||
    target.port > 65_535 ||
    route.port !== target.port ||
    !(
      isRecord(plan.services) && Object.hasOwn(plan.services, target.service)
    ) ||
    typeof target.origin !== "string" ||
    target.origin !== resolution.project_origin ||
    !target.origin.startsWith("https://")
  ) {
    return;
  }
  const hostname = target.origin.slice("https://".length);
  if (!HOSTNAME.test(hostname) || IPV4.test(hostname)) {
    return;
  }
  return { service: target.service, hostname, port: target.port };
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
 * and then still needs native HTTPS on the machine and a project without
 * host processes or host bindings. Without a routing resolution (validation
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
    if (nativeAuthoredRoute({ plan, resolution }) === undefined) {
      found.push({
        setting: "routes",
        reason:
          "its routes are not the one shape the native engine serves yet (one HTTP route on the project hostname, with no alias, oauth, open preference or branch instance)",
      });
    } else {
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
