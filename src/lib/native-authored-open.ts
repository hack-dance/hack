import { nativeAuthoredRouteAddress } from "../backends/native-authored-graph-protocol.ts";
import { resolveNativeHttpsSelection } from "../backends/native-project-settings.ts";
import { parseNativeHttpsSelection } from "../backends/native-project-start.ts";
import { CliUsageError } from "../cli/command.ts";
import { HackCliError } from "./cli-result.ts";
import { isRecord } from "./guards.ts";
import {
  nativeAuthoredOpenHostname,
  nativeAuthoredRoute,
  nativeStartRefusals,
} from "./native-authored-start-admission.ts";
import { NativeConfigCompilerError } from "./native-config-compiler.ts";
import { validateNativeProject } from "./native-project-validation.ts";

/** What `hack open` says for a native-format project that declares no route. */
export const NATIVE_AUTHORED_OPEN_NO_ROUTE =
  "This project has no HTTP route, so it has no address to open. Add one under routes.http in the project configuration.";

/** What `hack open` says for a target that is not the project's route. */
export const NATIVE_AUTHORED_OPEN_TARGET =
  "For a native-format project on the native engine, hack open takes no target or the name of the project's route. Values omitted.";

const PREFERENCES = ["auto", "alias", "dev"] as const;
type Preference = (typeof PREFERENCES)[number];

function preference(value: string | undefined): Preference {
  const found = PREFERENCES.find((known) => known === (value ?? "auto"));
  if (found === undefined) {
    throw new CliUsageError("--prefer must be 'auto', 'alias', or 'dev'");
  }
  return found;
}

function refused(message: string): never {
  throw new HackCliError({ code: "E_NATIVE_PROJECT_UNSUPPORTED", message });
}

/** Whether the compiled plan declares at least one HTTP route. */
function declaresRoute(plan: unknown): boolean {
  return (
    isRecord(plan) &&
    isRecord(plan.routes) &&
    isRecord(plan.routes.http) &&
    Object.keys(plan.routes.http).length > 0
  );
}

/** The name of the plan's only HTTP route; the served shape has exactly one. */
function routeName(plan: unknown): string | undefined {
  return isRecord(plan) && isRecord(plan.routes) && isRecord(plan.routes.http)
    ? Object.keys(plan.routes.http)[0]
    : undefined;
}

export type NativeAuthoredOpenTarget = {
  readonly url: string;
  readonly service: string;
  readonly devHost: string;
  readonly httpsPort: number | undefined;
  readonly preferredHostname: string;
};

/** Resolve the route address and target metadata for a native-format project. */
function nativeAuthoredOpenResolved(opts: {
  readonly plan: unknown;
  readonly resolution: unknown;
  readonly httpsPort: number | undefined;
  readonly target?: string;
  readonly prefer?: string;
  readonly instance?: string;
}): NativeAuthoredOpenTarget {
  const preferred = preference(opts.prefer);
  if (!declaresRoute(opts.plan)) {
    return refused(NATIVE_AUTHORED_OPEN_NO_ROUTE);
  }
  const reasons = nativeStartRefusals(opts.plan, opts.resolution ?? {}, {
    https: opts.httpsPort !== undefined,
    instance: opts.instance,
  }).map((refusal) => refusal.reason);
  const route = nativeAuthoredRoute({
    plan: opts.plan,
    resolution: opts.resolution,
    instance: opts.instance,
  });
  if (reasons.length > 0 || route === undefined) {
    return refused(
      `This project has no address on the native engine yet: ${reasons.join("; and ")}.`
    );
  }
  const target = opts.target?.trim() ?? "";
  if (!(target === "" || target === "www" || target === routeName(opts.plan))) {
    return refused(NATIVE_AUTHORED_OPEN_TARGET);
  }
  const hostname = nativeAuthoredOpenHostname(route, preferred);
  if (hostname === undefined) {
    throw new CliUsageError(
      "This project has no OAuth alias address. Use --prefer dev or leave --prefer out."
    );
  }
  const url =
    nativeAuthoredRouteAddress({
      route: { hostnames: route.hostnames, port: route.port },
      httpsPort: opts.httpsPort,
      preferred: hostname,
    }) ??
    refused(
      "This project has no address on the native engine yet: its route needs native HTTPS, which is not configured on this machine."
    );
  return {
    url,
    service: route.service,
    devHost: route.hostname,
    httpsPort: opts.httpsPort,
    preferredHostname: hostname,
  };
}

/**
 * The address `hack open` gives for a native-format project on the native
 * engine (HACK-3024): a host of the project's one served route on the HTTPS
 * port the machine serves native routes on. Which host follows `--prefer`
 * (HACK-3048). It is read from the configuration alone,
 * so it is the same whether or not the project runs, and it is the address a
 * ready run shows in the `hack up` closing line and in `hack ps`
 * ({@link nativeAuthoredRouteAddress}).
 *
 * A project without a route, a route the native engine does not serve, a
 * machine without native HTTPS and a target that is not the route are each
 * refused with their reason: no address is invented. Pure.
 */
export function nativeAuthoredOpenAddress(opts: {
  /** The compiled plan of the project. */
  readonly plan: unknown;
  /** The routing resolution of the plan; undefined when it has no routes. */
  readonly resolution: unknown;
  /** The HTTPS port native routes are served on, when the machine has one. */
  readonly httpsPort: number | undefined;
  /** `hack open <target>`: empty, `www` or the route's name. */
  readonly target?: string;
  /**
   * `--prefer`: `dev` is the project host; `alias` is the OAuth host that
   * `oauth.enabled` derives; `auto`, the default, is the OAuth host when the
   * project has one and the project host otherwise (HACK-3048).
   */
  readonly prefer?: string;
  /**
   * `--branch`: the branch instance the resolution was made for (HACK-3048);
   * absent for the base instance.
   */
  readonly instance?: string;
}): string {
  return nativeAuthoredOpenResolved(opts).url;
}

type Environment = Readonly<Record<string, string | undefined>>;

/** The effects of {@link nativeAuthoredOpen}; production passes none. */
export type NativeAuthoredOpenSeams = {
  readonly resolve?: typeof validateNativeProject;
  readonly https?: typeof resolveNativeHttpsSelection;
};

/**
 * Resolve the route target of a native-format project for `hack open` on the
 * native engine, returning both the URL and the service/host metadata needed
 * for runtime and DNS inspection.
 */
export async function nativeAuthoredOpenTarget(
  opts: {
    readonly projectRoot: string;
    readonly instance?: string;
    readonly target?: string;
    readonly prefer?: string;
    readonly env: Environment;
  } & NativeAuthoredOpenSeams
): Promise<NativeAuthoredOpenTarget> {
  let result: Awaited<ReturnType<typeof validateNativeProject>>;
  try {
    result = await (opts.resolve ?? validateNativeProject)({
      startDir: opts.projectRoot,
      ...(opts.instance === undefined ? {} : { compilerBranch: opts.instance }),
    });
  } catch (error: unknown) {
    if (error instanceof HackCliError || error instanceof CliUsageError) {
      throw error;
    }
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: `The project configuration could not be read${error instanceof NativeConfigCompilerError ? ` (${error.code})` : ""}. Run hack config validate to see why. Values omitted.`,
    });
  }
  if (!result.ok) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message:
        "The project configuration is not valid. Run hack config validate to see why. Values omitted.",
    });
  }
  const name = result.plan.name;
  // A project without a route has no address on any port: do not read the
  // machine's settings for it.
  const https = declaresRoute(result.plan)
    ? await (typeof name === "string"
        ? (opts.https ?? resolveNativeHttpsSelection)({
            env: opts.env,
            projectName: name,
            projectRoot: opts.projectRoot,
          })
        : parseNativeHttpsSelection(opts.env))
    : undefined;
  return nativeAuthoredOpenResolved({
    plan: result.plan,
    resolution: result.routing_resolution,
    httpsPort: https?.httpsPort,
    target: opts.target,
    prefer: opts.prefer,
    ...(opts.instance === undefined ? {} : { instance: opts.instance }),
  });
}

/**
 * Resolve the address of a native-format project for `hack open` on the
 * native engine. Reads the project configuration through the compiler and the
 * machine's native HTTPS selection, as a start does; makes no runtime request,
 * starts nothing and reads no saved run. `--branch` is passed to the compiler
 * as a start passes it, so a branch instance gives its own branch-qualified
 * address (HACK-3048), and is refused for the reason a start refuses it.
 */
export async function nativeAuthoredOpen(
  opts: {
    readonly projectRoot: string;
    readonly instance?: string;
    readonly target?: string;
    readonly prefer?: string;
    readonly env: Environment;
  } & NativeAuthoredOpenSeams
): Promise<string> {
  return (await nativeAuthoredOpenTarget(opts)).url;
}
