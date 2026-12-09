import type {
  HttpRoute,
  Project,
  Workload,
} from "../../packages/config-compiler/generated/native-config.ts";
import { DEFAULT_OAUTH_ALIAS_TLD } from "../constants.ts";
import {
  INIT_DEFAULT_SERVICE_IMAGE,
  type InitComposeBackend,
  type PlannedServiceRole,
  TODO_IMAGE_PLACEHOLDER,
  TODO_IMAGE_SENTINEL,
} from "./compose.ts";

/** Route hostname the native format reads as the project origin itself. */
const PROJECT_HOSTNAME = "project";

/** Port a routed draft without one proxies to, as in the Compose scaffold. */
const DEFAULT_HTTP_PORT = 3000;

/**
 * One service as `hack init` drafts it, before it is written in either
 * project format. It is the part of the init wizard draft that both formats
 * read, so the same drafts render the Compose scaffold and the native one.
 */
export type NativeInitServiceDraft = {
  /** Service key; also the name of its route. */
  readonly name: string;
  readonly role: PlannedServiceRole;
  /** Container port a routed (`http`) service listens on (default 3000). */
  readonly port?: number;
  /**
   * Host label under the dev host for a routed service. Empty or omitted
   * means the dev host itself.
   */
  readonly subdomain?: string;
  /** Absolute directory inside the container; the checkout is at `/app`. */
  readonly workingDir: string;
  /** Shell command line that starts the service. */
  readonly command: string;
  /** Image reference; omitted means the init default image. */
  readonly image?: string;
};

export type NativeInitConfigInput = {
  readonly name: string;
  readonly devHost: string;
  readonly oauth: { readonly enabled: boolean; readonly tld: string };
  readonly services: readonly NativeInitServiceDraft[];
  /**
   * Active runtime engine the scaffold targets (default `"compose"`).
   * Compose mounts `/app` read-write so dev servers such as `next dev` can
   * write build caches into their working directory; the native engine admits
   * only read-only host-mounted checkout sources.
   */
  readonly backend?: InitComposeBackend;
};

/**
 * Render the native-format `.hack/hack.config.json` for the services
 * `hack init` drafted: the one project file, with no Compose file beside it.
 *
 * Each service mounts the checkout at `/app` and runs its command through a
 * shell, as the Compose scaffold does. On the default Compose backend the
 * mount is `read-write` so discovered dev servers can write build directories
 * (such as `.next`) into their working directory; when `backend` is `"native"`,
 * the mount is `read-only` to match the native engine's source-mount admission.
 * Each routed service gets one HTTP route named after it: the service whose
 * subdomain is empty (else the first routed service without one) is served at
 * the dev host, the others under their subdomain. A routed service left
 * without a subdomain after that takes its own name, numbered when the name is
 * already a route host. The native format reads the hostname `project` as the
 * dev host itself, so no service can be served under that subdomain: one that
 * asks for it is numbered too (`project-2`).
 *
 * The file leaves out defaults and settings that either engine refuses or does
 * not apply: `$schema` (an unknown field), `open` (defaults to `auto`, and an
 * explicit `open` setting is refused by the native engine), disabled `oauth`
 * (defaults to disabled; emitted only when enabled), `logs` and `internal`
 * (accepted, not applied, and reported on every start), and readiness (the
 * Compose backend refuses `http` and `tcp` probes). The function is pure and
 * does not validate names: a service name or subdomain the format rejects is
 * reported by `hack config validate`.
 */
export function renderNativeProjectConfigJson(
  input: NativeInitConfigInput
): string {
  const services: Record<string, Workload> = {};
  const routes: Record<string, HttpRoute> = {};
  const hostnames = routeHostnames(input.services);
  const sourceAccess = input.backend === "native" ? "read-only" : "read-write";

  for (const draft of input.services) {
    services[draft.name] = {
      image: draftImage(draft),
      working_directory: draft.workingDir,
      command: { shell: draft.command },
      mounts: [{ source: ".", target: "/app", access: sourceAccess }],
    };
    const hostname = hostnames.get(draft);
    if (hostname !== undefined) {
      routes[draft.name] = {
        service: draft.name,
        port: draft.port ?? DEFAULT_HTTP_PORT,
        hostname,
      };
    }
  }

  const tld = input.oauth.tld.trim();
  const routed = hostnames.size > 0;
  const config: Project = {
    schema_version: 1,
    name: input.name,
    dev_host: input.devHost,
    ...(input.oauth.enabled
      ? {
          oauth: {
            enabled: true,
            tld: tld.length > 0 ? tld : DEFAULT_OAUTH_ALIAS_TLD,
          },
        }
      : {}),
    services,
    ...(routed ? { routes: { http: routes } } : {}),
  };

  return `${JSON.stringify(config, null, 2)}\n`;
}

function draftImage(draft: NativeInitServiceDraft): string {
  if (draft.image === undefined) {
    return INIT_DEFAULT_SERVICE_IMAGE;
  }
  return draft.image === TODO_IMAGE_SENTINEL
    ? TODO_IMAGE_PLACEHOLDER
    : draft.image;
}

/** The route hostname of every routed draft; unrouted drafts are absent. */
function routeHostnames(
  drafts: readonly NativeInitServiceDraft[]
): ReadonlyMap<NativeInitServiceDraft, string> {
  const routed = drafts.filter((draft) => draft.role === "http");
  const primary =
    routed.find((draft) => draft.subdomain === "") ??
    routed.find((draft) => draft.subdomain === undefined);
  const used = new Set<string>(
    routed.flatMap((draft) => ownSubdomain(draft) ?? [])
  );

  const hostnames = new Map<NativeInitServiceDraft, string>();
  for (const draft of routed) {
    if (draft === primary) {
      hostnames.set(draft, PROJECT_HOSTNAME);
      continue;
    }
    const subdomain = ownSubdomain(draft);
    if (subdomain !== undefined) {
      hostnames.set(draft, subdomain);
      continue;
    }
    const hostname = unusedHostname({
      base: draft.subdomain || draft.name,
      used,
    });
    used.add(hostname);
    hostnames.set(draft, hostname);
  }
  return hostnames;
}

/**
 * The subdomain a draft asks for that a route hostname can express: not an
 * empty one, and not `project`, which as a route hostname means the dev host.
 */
function ownSubdomain(draft: NativeInitServiceDraft): string | undefined {
  return draft.subdomain && draft.subdomain !== PROJECT_HOSTNAME
    ? draft.subdomain
    : undefined;
}

function unusedHostname(opts: {
  readonly base: string;
  readonly used: ReadonlySet<string>;
}): string {
  if (opts.base !== PROJECT_HOSTNAME && !opts.used.has(opts.base)) {
    return opts.base;
  }
  let suffix = 2;
  while (opts.used.has(`${opts.base}-${suffix}`)) {
    suffix += 1;
  }
  return `${opts.base}-${suffix}`;
}
