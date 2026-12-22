import { DEFAULT_INGRESS_NETWORK } from "../constants.ts";
import { isRecord } from "./guards.ts";
import {
  type NativeComposeEngineReader,
  nativeComposeCommandEngineAdmissions,
} from "./native-compose-engine-identity.ts";

const PROJECT_LABEL = "com.docker.compose.project";
const SERVICE_LABEL = "com.docker.compose.service";
const ONEOFF_LABEL = "com.docker.compose.oneoff";
const PREFIX = "io.hack.native-config";
const OBJECT_ID = /^[a-f0-9]{64}$/;
const NAME = /^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/;
const LABEL_FILTER = /^label=([a-z0-9.-]+)=([a-zA-Z0-9][a-zA-Z0-9_.-]*)$/;
const API_VERSION = /^1\.[0-9]{1,3}$/;
/** One Engine API response; the rendered text still counts against the probe's own budget. */
const RESPONSE_LIMIT = 32 * 1024 * 1024;
const MAX_REFERENCES = 256;

/**
 * The Docker CLI `--format` templates of the routing and ownership reads. Each
 * one is listed here beside the function that renders the same row from the
 * Engine API response, so a template cannot change without its renderer.
 */
const NETWORK_FIELDS = '"id":{{json .Id}},"name":{{json .Name}}';
const PROXY_FIELDS = `"id":{{json .Id}},"project":{{json (index .Config.Labels "${PROJECT_LABEL}")}},"service":{{json (index .Config.Labels "${SERVICE_LABEL}")}},"running":{{json .State.Running}},"network":{{with (index .NetworkSettings.Networks "${DEFAULT_INGRESS_NETWORK}")}}{{json .NetworkID}}{{else}}null{{end}},"ip":{{with (index .NetworkSettings.Networks "${DEFAULT_INGRESS_NETWORK}")}}{{json .IPAddress}}{{else}}null{{end}}`;
const BIRTH_FIELD = ',"created":{{json .Created}}';
export const NATIVE_COMPOSE_INGRESS_FORMATS = {
  network: `{${NETWORK_FIELDS}}`,
  proxy: `{${PROXY_FIELDS}}`,
  /** The same object read, with its creation time: one inspect returns the
   * identity and the birth together, so the two cannot name different objects. */
  networkBirth: `{${NETWORK_FIELDS}${BIRTH_FIELD}}`,
  proxyBirth: `{${PROXY_FIELDS}${BIRTH_FIELD}}`,
} as const;
export const NATIVE_COMPOSE_ID_LIST_FORMAT = "{{json .ID}}";
export const NATIVE_COMPOSE_OWNERSHIP_FORMATS = {
  container: {
    list: `{"id":{{json .ID}},"name":{{json .Names}},"project":{{json (.Label "${PROJECT_LABEL}")}}}`,
    inspect: `{"id":{{json .Id}},"name":{{json .Name}},"project":{{json (index .Config.Labels "${PROJECT_LABEL}")}},"version":{{json (index .Config.Labels "${PREFIX}.version")}},"instance":{{json (index .Config.Labels "${PREFIX}.instance")}},"owner":{{json (index .Config.Labels "${PREFIX}.owner")}},"generation":{{json (index .Config.Labels "${PREFIX}.generation")}},"service":{{json (index .Config.Labels "${SERVICE_LABEL}")}},"oneoff":{{json (index .Config.Labels "${ONEOFF_LABEL}")}},"state":{{json .State.Status}},"exitCode":{{json .State.ExitCode}},"health":{{with (index .State "Health")}}{{json .Status}}{{else}}null{{end}},"networks":{{json .NetworkSettings.Networks}}}`,
  },
  volume: {
    // Docker volumes have a name, rather than an immutable engine object ID.
    list: `{"id":{{json .Name}},"name":{{json .Name}},"project":{{json (.Label "${PROJECT_LABEL}")}}}`,
    inspect: `{"id":{{json .Name}},"name":{{json .Name}},"project":{{json (index .Labels "${PROJECT_LABEL}")}},"version":{{json (index .Labels "${PREFIX}.version")}},"instance":{{json (index .Labels "${PREFIX}.instance")}},"owner":{{json (index .Labels "${PREFIX}.owner")}},"storage":{{json (index .Labels "${PREFIX}.storage")}},"createdAt":{{json .CreatedAt}}}`,
  },
  network: {
    list: `{"id":{{json .ID}},"name":{{json .Name}},"project":{{json (.Label "${PROJECT_LABEL}")}}}`,
    inspect: `{"id":{{json .Id}},"name":{{json .Name}},"project":{{json (index .Labels "${PROJECT_LABEL}")}},"version":{{json (index .Labels "${PREFIX}.version")}},"instance":{{json (index .Labels "${PREFIX}.instance")}},"owner":{{json (index .Labels "${PREFIX}.owner")}},"driver":{{json .Driver}},"internal":{{json .Internal}},"containers":{{json .Containers}}}`,
  },
} as const;
// Read only root site labels. Never fetch full config, environment, images or
// unrelated labels; site values are untrusted and never included in diagnostics.
export const NATIVE_COMPOSE_ONEOFF_LABEL_FORMAT =
  '{"id":{{json .Id}},"routeLabels":[{{range $key,$value := .Config.Labels}}{{if or (eq $key "caddy") (and (ge (len $key) 6) (eq (slice $key 0 6) "caddy.")) (and (ge (len $key) 6) (eq (slice $key 0 6) "caddy_"))}}{{json $key}},{{end}}{{end}}null]}';
export const NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT = `{"id":{{json .Id}},"project":{{json (index .Config.Labels "${PROJECT_LABEL}")}},"owner":{{json (index .Config.Labels "${PREFIX}.owner")}},"instance":{{json (index .Config.Labels "${PREFIX}.instance")}},"generation":{{json (index .Config.Labels "${PREFIX}.generation")}},"sites":[{{range $key,$value := .Config.Labels}}{{if or (eq $key "caddy") (and (ge (len $key) 7) (eq (slice $key 0 6) "caddy_") (eq (len (split $key ".")) 1) (ne $key "caddy_ingress_network"))}}{{json $value}},{{end}}{{end}}null]}`;
export const NATIVE_COMPOSE_PROXY_ROUTE_FORMAT = `{"id":{{json .Id}},"project":{{json (index .Config.Labels "${PROJECT_LABEL}")}},"owner":{{json (index .Config.Labels "${PREFIX}.owner")}},"instance":{{json (index .Config.Labels "${PREFIX}.instance")}},"generation":{{json (index .Config.Labels "${PREFIX}.generation")}},"service":{{json (index .Config.Labels "${SERVICE_LABEL}")}},"oneoff":{{json (index .Config.Labels "${ONEOFF_LABEL}")}},"running":{{json .State.Running}},"network":{{with (index .NetworkSettings.Networks "${DEFAULT_INGRESS_NETWORK}")}}{{json .NetworkID}}{{else}}null{{end}},"ip":{{with (index .NetworkSettings.Networks "${DEFAULT_INGRESS_NETWORK}")}}{{json .IPAddress}}{{else}}null{{end}}}`;
/** The API version the Docker CLI negotiated for the engine it selected. */
export const NATIVE_COMPOSE_API_VERSION_QUERY = [
  "version",
  "--format",
  "{{json .Client.APIVersion}}",
] as const;

/**
 * One Docker CLI read as the Engine API requests the CLI itself sends for it,
 * and the text the CLI prints for their responses.
 */
export type NativeComposeEngineReadPlan = {
  /** Request paths without the API version prefix, in the CLI's order. */
  readonly paths: readonly string[];
  /** Throws wherever the CLI's template would fail on the same response. */
  readonly render: (values: readonly unknown[]) => string;
};
type Row = Record<string, unknown>;
type Renderer = (value: unknown) => Row | string;

function fail(): never {
  throw new Error("Engine read could not be rendered; values omitted.");
}
function record(value: unknown): Record<string, unknown> {
  return isRecord(value) ? value : fail();
}
function text(value: unknown): string {
  return typeof value === "string" ? value : fail();
}
function list(value: unknown): readonly unknown[] {
  if (value === null || value === undefined) {
    return [];
  }
  return Array.isArray(value) ? value : fail();
}

/*
 * Inspect templates. Every inspect template here names `.Id`, which is not a
 * field of the CLI's typed inspect result (that field is `ID`), or indexes a
 * struct. The CLI then runs the template on the decoded response JSON with
 * `missingkey=error`. The three functions below are that evaluation.
 */

/** `.Key`: the key must exist, and its owner must be an object. */
function field(value: unknown, key: string): unknown {
  const owner = record(value);
  return Object.hasOwn(owner, key) && owner[key] !== undefined
    ? owner[key]
    : fail();
}
/** `index .Map "key"`: an absent key is null; a map that is null is an error. */
function index(value: unknown, key: string): unknown {
  const owner = record(value);
  return (Object.hasOwn(owner, key) ? owner[key] : null) ?? null;
}
/** The template truth of a decoded JSON value; numbers decode as nonempty text. */
function truthy(value: unknown): boolean {
  if (value === null || value === undefined || value === false) {
    return false;
  }
  if (typeof value === "string" || Array.isArray(value)) {
    return value.length > 0;
  }
  return isRecord(value) ? Object.keys(value).length > 0 : true;
}
/** `{{with (index .Map "key")}}{{json .Field}}{{else}}null{{end}}`. */
function within(owner: unknown, key: string, name: string): unknown {
  const selected = index(owner, key);
  return truthy(selected) ? field(selected, name) : null;
}
function containerLabels(value: unknown, names: Record<string, string>): Row {
  const labels = field(field(value, "Config"), "Labels");
  const row: Row = {};
  for (const [name, label] of Object.entries(names)) {
    row[name] = index(labels, label);
  }
  return row;
}
function ingressEndpoint(value: unknown): Row {
  const networks = field(field(value, "NetworkSettings"), "Networks");
  return {
    network: within(networks, DEFAULT_INGRESS_NETWORK, "NetworkID"),
    ip: within(networks, DEFAULT_INGRESS_NETWORK, "IPAddress"),
  };
}
function ingressProxy(value: unknown): Row {
  return {
    id: field(value, "Id"),
    ...containerLabels(value, {
      project: PROJECT_LABEL,
      service: SERVICE_LABEL,
    }),
    running: field(field(value, "State"), "Running"),
    ...ingressEndpoint(value),
  };
}
function ingressNetwork(value: unknown): Row {
  return { id: field(value, "Id"), name: field(value, "Name") };
}
const OWNER_LABELS = {
  project: PROJECT_LABEL,
  owner: `${PREFIX}.owner`,
  instance: `${PREFIX}.instance`,
  generation: `${PREFIX}.generation`,
};
const RESOURCE_LABELS = {
  project: PROJECT_LABEL,
  version: `${PREFIX}.version`,
  instance: `${PREFIX}.instance`,
  owner: `${PREFIX}.owner`,
};
/** A root site label key of the proxy's label scheme; lengths are in bytes, as in the template. */
function siteLabel(key: string): boolean {
  return (
    key === "caddy" ||
    (Buffer.byteLength(key) >= 7 &&
      key.startsWith("caddy_") &&
      !key.includes(".") &&
      key !== "caddy_ingress_network")
  );
}
function routeInventory(value: unknown): Row {
  const row = {
    id: field(value, "Id"),
    ...containerLabels(value, OWNER_LABELS),
  };
  const labels = record(field(field(value, "Config"), "Labels"));
  // `range` visits a map in byte order of its keys.
  const keys = Object.keys(labels)
    .filter(siteLabel)
    .sort((left, right) => Buffer.from(left).compare(Buffer.from(right)));
  return { ...row, sites: [...keys.map((key) => labels[key]), null] };
}
function proxyRoute(value: unknown): Row {
  return {
    id: field(value, "Id"),
    ...containerLabels(value, {
      ...OWNER_LABELS,
      service: SERVICE_LABEL,
      oneoff: ONEOFF_LABEL,
    }),
    running: field(field(value, "State"), "Running"),
    ...ingressEndpoint(value),
  };
}
function ownedContainer(value: unknown): Row {
  const state = field(value, "State");
  return {
    id: field(value, "Id"),
    name: field(value, "Name"),
    ...containerLabels(value, {
      ...RESOURCE_LABELS,
      generation: `${PREFIX}.generation`,
      service: SERVICE_LABEL,
      oneoff: ONEOFF_LABEL,
    }),
    state: field(state, "Status"),
    exitCode: field(state, "ExitCode"),
    health: within(state, "Health", "Status"),
    networks: field(field(value, "NetworkSettings"), "Networks"),
  };
}
function ownedNetwork(value: unknown): Row {
  const labels = field(value, "Labels");
  const row: Row = { id: field(value, "Id"), name: field(value, "Name") };
  for (const [name, label] of Object.entries(RESOURCE_LABELS)) {
    row[name] = index(labels, label);
  }
  return {
    ...row,
    driver: field(value, "Driver"),
    internal: field(value, "Internal"),
    containers: field(value, "Containers"),
  };
}

/*
 * Templates the CLI runs on its typed values: every list row, and the volume
 * inspect. There a label is text, and an absent label or label map is "".
 */
function label(labels: unknown, key: string): string {
  if (labels === null || labels === undefined) {
    return "";
  }
  const owner = record(labels);
  return Object.hasOwn(owner, key) ? text(owner[key]) : "";
}
function ownedVolume(value: unknown): Row {
  const volume = record(value);
  const name = text(volume.Name);
  return {
    id: name,
    name,
    project: label(volume.Labels, PROJECT_LABEL),
    version: label(volume.Labels, `${PREFIX}.version`),
    instance: label(volume.Labels, `${PREFIX}.instance`),
    owner: label(volume.Labels, `${PREFIX}.owner`),
    storage: label(volume.Labels, `${PREFIX}.storage`),
    createdAt: volume.CreatedAt === undefined ? "" : text(volume.CreatedAt),
  };
}
function listedContainerId(value: unknown): string {
  return text(record(value).Id);
}
function listedContainer(value: unknown): Row {
  const container = record(value);
  return {
    id: text(container.Id),
    // Without truncation the CLI joins every name, each without its leading slash.
    name: list(container.Names)
      .map((name) =>
        text(name).startsWith("/") ? text(name).slice(1) : fail()
      )
      .join(","),
    project: label(container.Labels, PROJECT_LABEL),
  };
}
function listedVolume(value: unknown): Row {
  const volume = record(value);
  const name = text(volume.Name);
  return { id: name, name, project: label(volume.Labels, PROJECT_LABEL) };
}
function listedNetwork(value: unknown): Row {
  const network = record(value);
  return {
    id: text(network.Id),
    name: text(network.Name),
    project: label(network.Labels, PROJECT_LABEL),
  };
}

const withCreated =
  (render: (value: unknown) => Row) =>
  (value: unknown): Row => ({
    ...render(value),
    created: field(value, "Created"),
  });
const CONTAINER_LISTS = new Map<string, Renderer>([
  [NATIVE_COMPOSE_ID_LIST_FORMAT, listedContainerId],
  [NATIVE_COMPOSE_OWNERSHIP_FORMATS.container.list, listedContainer],
]);
type Inspect = {
  readonly reference: (value: string) => boolean;
  readonly path: (reference: string) => string;
  readonly formats: ReadonlyMap<string, Renderer>;
};
const INSPECTS = new Map<string, Inspect>([
  [
    "container",
    {
      reference: (value) => OBJECT_ID.test(value),
      path: (reference) => `/containers/${reference}/json`,
      formats: new Map<string, Renderer>([
        [NATIVE_COMPOSE_INGRESS_FORMATS.proxy, ingressProxy],
        [NATIVE_COMPOSE_INGRESS_FORMATS.proxyBirth, withCreated(ingressProxy)],
        [NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT, routeInventory],
        [NATIVE_COMPOSE_PROXY_ROUTE_FORMAT, proxyRoute],
        [NATIVE_COMPOSE_OWNERSHIP_FORMATS.container.inspect, ownedContainer],
      ]),
    },
  ],
  [
    "network",
    {
      reference: (value) => NAME.test(value),
      path: (reference) => `/networks/${reference}`,
      formats: new Map<string, Renderer>([
        [NATIVE_COMPOSE_INGRESS_FORMATS.network, ingressNetwork],
        [
          NATIVE_COMPOSE_INGRESS_FORMATS.networkBirth,
          withCreated(ingressNetwork),
        ],
        [NATIVE_COMPOSE_OWNERSHIP_FORMATS.network.inspect, ownedNetwork],
      ]),
    },
  ],
  [
    "volume",
    {
      reference: (value) => NAME.test(value),
      path: (reference) => `/volumes/${reference}`,
      formats: new Map<string, Renderer>([
        [NATIVE_COMPOSE_OWNERSHIP_FORMATS.volume.inspect, ownedVolume],
      ]),
    },
  ],
]);

function lines(values: readonly unknown[], render: Renderer): string {
  return values.map((value) => `${JSON.stringify(render(value))}\n`).join("");
}
function listPlan(
  path: string,
  render: Renderer,
  rows: (value: unknown) => readonly unknown[] = list
): NativeComposeEngineReadPlan {
  return { paths: [path], render: ([value]) => lines(rows(value), render) };
}
function containerList(
  flags: readonly string[]
): NativeComposeEngineReadPlan | null {
  let next = 0;
  const all = flags[next] === "--all";
  next += all ? 1 : 0;
  if (flags[next++] !== "--no-trunc") {
    return null;
  }
  const labels: Record<string, true> = {};
  for (; flags[next] === "--filter"; next += 2) {
    const filter = LABEL_FILTER.exec(flags[next + 1] ?? "");
    if (!filter) {
      return null;
    }
    labels[`${filter[1]}=${filter[2]}`] = true;
  }
  const render = CONTAINER_LISTS.get(flags[next + 1] ?? "");
  if (flags[next] !== "--format" || flags.length !== next + 2 || !render) {
    return null;
  }
  const query = [
    ...(all ? ["all=1"] : []),
    ...(Object.keys(labels).length
      ? [`filters=${encodeURIComponent(JSON.stringify({ label: labels }))}`]
      : []),
  ];
  return listPlan(
    `/containers/json${query.length ? `?${query.join("&")}` : ""}`,
    render
  );
}

/**
 * The plan of one exact routing or ownership read, or null for every other
 * argument list, which then keeps the Docker CLI. Only the argument orders the
 * callers send and only the templates above are recognized; references must be
 * whole object IDs or plain names. Row order of the volume and network lists is
 * the engine's, not the CLI's name order: their one caller keys rows by ID.
 */
export function planNativeComposeEngineRead(
  args: readonly string[]
): NativeComposeEngineReadPlan | null {
  const [kind, verb, ...rest] = args;
  if (verb === "ls") {
    if (kind === "container") {
      return containerList(rest);
    }
    const [first, second, third] = rest;
    if (
      kind === "network" &&
      rest.length === 3 &&
      first === "--no-trunc" &&
      second === "--format" &&
      third === NATIVE_COMPOSE_OWNERSHIP_FORMATS.network.list
    ) {
      return listPlan("/networks", listedNetwork);
    }
    if (
      kind === "volume" &&
      rest.length === 2 &&
      first === "--format" &&
      second === NATIVE_COMPOSE_OWNERSHIP_FORMATS.volume.list
    ) {
      return listPlan("/volumes", listedVolume, (value) =>
        list(record(value).Volumes)
      );
    }
    return null;
  }
  const inspect = verb === "inspect" ? INSPECTS.get(kind ?? "") : undefined;
  const [flag, format, ...references] = rest;
  const render = inspect?.formats.get(format ?? "");
  if (
    !(inspect && render) ||
    flag !== "--format" ||
    references.length < 1 ||
    references.length > MAX_REFERENCES ||
    !references.every(inspect.reference)
  ) {
    return null;
  }
  return {
    paths: references.map(inspect.path),
    render: (values) => lines(values, render),
  };
}

type Environment = Readonly<Record<string, string | undefined>>;
type Admissions = {
  readonly reader: (opts: {
    readonly signal?: AbortSignal;
    readonly timeoutMs: number;
    readonly environment: Environment;
  }) => NativeComposeEngineReader | null;
};

/**
 * Run a planned read on the engine socket the Docker CLI selected, when this
 * command already trusts that socket (`createNativeComposeEngineAdmissions`).
 * Resolves undefined when it does not, and the caller then runs the CLI.
 *
 * The requests carry the API version the CLI negotiated, read once per binding
 * through the caller's CLI probe; a binding whose version read fails keeps the
 * CLI. Under a trusted binding with a version, a failed request, a response the
 * template would fail on and a changed binding all reject: there is no fallback
 * after the first request is sent.
 */
export function createNativeComposeEngineReads(
  admissions: Admissions = nativeComposeCommandEngineAdmissions
): (opts: {
  readonly plan: NativeComposeEngineReadPlan;
  readonly cli: (args: readonly string[]) => Promise<string>;
  readonly environment: Environment;
  readonly signal?: AbortSignal;
  readonly timeoutMs: number;
}) => Promise<string | undefined> {
  const versions = new Map<string, Promise<string | null>>();
  return async (opts) => {
    const timeoutMs = Math.min(60_000, Math.floor(opts.timeoutMs));
    if (!(timeoutMs >= 1)) {
      return;
    }
    const reader = admissions.reader({
      signal: opts.signal,
      timeoutMs,
      environment: opts.environment,
    });
    if (reader === null) {
      return;
    }
    let negotiated = versions.get(reader.key);
    if (negotiated === undefined) {
      negotiated = opts.cli(NATIVE_COMPOSE_API_VERSION_QUERY).then((output) => {
        const version: unknown = JSON.parse(output);
        return typeof version === "string" && API_VERSION.test(version)
          ? version
          : null;
      });
      negotiated = negotiated.catch(() => null);
      versions.set(reader.key, negotiated);
    }
    const version = await negotiated;
    if (version === null) {
      return;
    }
    const values: unknown[] = [];
    for (const path of opts.plan.paths) {
      const response = await reader.get(`/v${version}${path}`, {
        limit: RESPONSE_LIMIT,
        signal: opts.signal,
      });
      values.push(response.value);
    }
    return opts.plan.render(values);
  };
}

/** One version table per CLI process, on the command's admission table. */
export const nativeComposeCommandEngineReads = createNativeComposeEngineReads();
