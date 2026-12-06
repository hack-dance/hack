import { isIP } from "node:net";
import { DEFAULT_INGRESS_NETWORK } from "../constants.ts";
import { isRecord } from "./guards.ts";
import { createNativeComposeEngineIdentityObserver } from "./native-compose-engine-identity.ts";
import { createNativeComposeProbe } from "./native-compose-ownership.ts";
import { NativeComposeRoutingError } from "./native-compose-routing.ts";

const ENGINE_ID = /^[A-Za-z0-9:-]{1,128}$/;
const OBJECT_ID = /^[a-f0-9]{64}$/;
const PROJECT = "hack-dev-proxy";
const CREATED = /^\d{4}-\d\d-\d\dT/;
const NETWORK_FIELDS = '"id":{{json .Id}},"name":{{json .Name}}';
const PROXY_FIELDS =
  '"id":{{json .Id}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"running":{{json .State.Running}},"network":{{with (index .NetworkSettings.Networks "hack-dev")}}{{json .NetworkID}}{{else}}null{{end}},"ip":{{with (index .NetworkSettings.Networks "hack-dev")}}{{json .IPAddress}}{{else}}null{{end}}';
const BIRTH_FIELD = ',"created":{{json .Created}}';
const NETWORK_FORMAT = `{${NETWORK_FIELDS}}`;
const PROXY_FORMAT = `{${PROXY_FIELDS}}`;
/** The same object read, with its creation time: one inspect returns the
 * identity and the birth together, so the two cannot name different objects. */
const NETWORK_BIRTH_FORMAT = `{${NETWORK_FIELDS}${BIRTH_FIELD}}`;
const PROXY_BIRTH_FORMAT = `{${PROXY_FIELDS}${BIRTH_FIELD}}`;

export type NativeComposeIngressBinding = {
  readonly engineId: string;
  readonly networkId: string;
  readonly proxyId: string;
  readonly proxyIp: string;
};
/** The ingress binding with the creation times of its proxy and network. */
export type NativeComposeIngressBirths = {
  readonly binding: NativeComposeIngressBinding;
  readonly proxyCreatedAt: string;
  readonly networkCreatedAt: string;
};

function refused(): never {
  throw new NativeComposeRoutingError();
}

function row(text: string): Record<string, unknown> {
  const parsed: unknown = JSON.parse(text);
  return isRecord(parsed) ? parsed : refused();
}

function exactKeys(value: Record<string, unknown>, keys: readonly string[]) {
  return Object.keys(value).sort().join() === [...keys].sort().join();
}

function sameBinding(
  left: NativeComposeIngressBinding,
  right: NativeComposeIngressBinding
): boolean {
  return (
    left.engineId === right.engineId &&
    left.networkId === right.networkId &&
    left.proxyId === right.proxyId &&
    left.proxyIp === right.proxyIp
  );
}

/**
 * Bind to an already running same-engine global proxy. This never starts or repairs
 * global services, publishes a port, changes DNS/trust or reads container environment.
 * The caller rechecks this public identity immediately before its owned effects.
 *
 * Without `expected` the binding is read twice and both reads must agree. With
 * `expected` the caller's earlier observation is the first read, so this reads
 * once and compares every field with it.
 */
export async function observeNativeComposeIngress(
  opts: {
    readonly expected?: NativeComposeIngressBinding;
    readonly signal?: AbortSignal;
  } = {}
): Promise<NativeComposeIngressBinding> {
  try {
    const read = reader(opts.signal, false);
    const result = await read();
    const reference = opts.expected ?? (await read()).binding;
    if (!sameBinding(result.binding, reference)) {
      return refused();
    }
    return result.binding;
  } catch {
    return refused();
  }
}

/**
 * {@link observeNativeComposeIngress} with the proxy's and the network's
 * creation times taken from the same inspects that return their identities.
 * Every field of the binding and both creation times are compared: with the
 * second read, or with `expected` when the caller already holds a first read.
 */
export async function observeNativeComposeIngressBirths(
  opts: {
    readonly expected?: NativeComposeIngressBirths;
    readonly signal?: AbortSignal;
  } = {}
): Promise<NativeComposeIngressBirths> {
  try {
    const read = reader(opts.signal, true);
    const result = await read();
    const reference = opts.expected ?? (await read());
    if (
      !sameBinding(result.binding, reference.binding) ||
      result.proxyCreatedAt === null ||
      result.networkCreatedAt === null ||
      result.proxyCreatedAt !== reference.proxyCreatedAt ||
      result.networkCreatedAt !== reference.networkCreatedAt
    ) {
      return refused();
    }
    return Object.freeze({
      binding: result.binding,
      proxyCreatedAt: result.proxyCreatedAt,
      networkCreatedAt: result.networkCreatedAt,
    });
  } catch {
    return refused();
  }
}

function reader(signal: AbortSignal | undefined, births: boolean) {
  const probe = createNativeComposeProbe({ signal });
  const identity = createNativeComposeEngineIdentityObserver({ signal });
  return () => inspectIngress(probe, identity, births);
}

function created(value: unknown): string {
  return typeof value === "string" &&
    CREATED.test(value) &&
    Number.isFinite(Date.parse(value))
    ? value
    : refused();
}

async function inspectIngress(
  probe: ReturnType<typeof createNativeComposeProbe>,
  identity: (() => Promise<string>) | null,
  births: boolean
): Promise<{
  readonly binding: NativeComposeIngressBinding;
  readonly proxyCreatedAt: string | null;
  readonly networkCreatedAt: string | null;
}> {
  const engineId: unknown = identity
    ? await identity()
    : JSON.parse(await probe(["info", "--format", "{{json .ID}}"]));
  if (typeof engineId !== "string" || !ENGINE_ID.test(engineId)) {
    return refused();
  }
  const network = row(
    await probe([
      "network",
      "inspect",
      "--format",
      births ? NETWORK_BIRTH_FORMAT : NETWORK_FORMAT,
      DEFAULT_INGRESS_NETWORK,
    ])
  );
  if (
    !exactKeys(network, ["id", "name", ...(births ? ["created"] : [])]) ||
    typeof network.id !== "string" ||
    !OBJECT_ID.test(network.id) ||
    network.name !== DEFAULT_INGRESS_NETWORK
  ) {
    return refused();
  }
  const ids = (
    await probe([
      "container",
      "ls",
      "--no-trunc",
      "--filter",
      `label=com.docker.compose.project=${PROJECT}`,
      "--filter",
      "label=com.docker.compose.service=caddy",
      "--format",
      "{{json .ID}}",
    ])
  )
    .trim()
    .split("\n")
    .filter(Boolean);
  if (ids.length !== 1) {
    return refused();
  }
  const id: unknown = JSON.parse(ids[0] ?? "null");
  if (typeof id !== "string" || !OBJECT_ID.test(id)) {
    return refused();
  }
  const proxy = row(
    await probe([
      "container",
      "inspect",
      "--format",
      births ? PROXY_BIRTH_FORMAT : PROXY_FORMAT,
      id,
    ])
  );
  if (
    !exactKeys(proxy, [
      "id",
      "project",
      "service",
      "running",
      "network",
      "ip",
      ...(births ? ["created"] : []),
    ]) ||
    proxy.id !== id ||
    proxy.project !== PROJECT ||
    proxy.service !== "caddy" ||
    proxy.running !== true ||
    proxy.network !== network.id ||
    typeof proxy.ip !== "string" ||
    isIP(proxy.ip) !== 4
  ) {
    return refused();
  }
  return {
    binding: Object.freeze({
      engineId,
      networkId: network.id,
      proxyId: id,
      proxyIp: proxy.ip,
    }),
    proxyCreatedAt: births ? created(proxy.created) : null,
    networkCreatedAt: births ? created(network.created) : null,
  };
}
