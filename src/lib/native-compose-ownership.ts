import { DEFAULT_INGRESS_NETWORK } from "../constants.ts";
import { childEnvironment } from "./child-environment.ts";
import { isRecord } from "./guards.ts";
import { nativeComposeDockerDirectory } from "./native-compose-engine-identity.ts";
import {
  NATIVE_COMPOSE_OWNERSHIP_FORMATS,
  type NativeComposeEngineReadPlan,
  nativeComposeCommandEngineReads,
  planNativeComposeEngineRead,
} from "./native-compose-engine-reads.ts";
import {
  type NativeComposeReadTimeout,
  nativeComposeReadTimeout,
  recordNativeComposeReadTimeout,
} from "./native-compose-read-timeout.ts";
import { nativeComposeVolumeCreatedAt } from "./native-compose-retained-storage.ts";
import {
  type NativeComposeWaitClock,
  systemNativeComposeWaitClock,
  waitNativeComposeReady,
} from "./native-compose-wait-ready.ts";
import { beginNativeCpuChild } from "./native-cpu-diagnostics.ts";
import { findExecutableInPath } from "./shell.ts";

const PROJECT = /^[a-z0-9][a-z0-9_-]*$/;
const SERVICE = /^[a-z0-9][a-z0-9._-]{0,62}$/;
const NAME = /^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/;
const GENERATION = /^[a-f0-9]{32}$/;
const ID = /^[a-f0-9]{64}$/;
/** Docker keys a network member whose endpoint has no live sandbox as `ep-<endpoint>`. */
const ENDPOINT_PLACEHOLDER = /^ep-/;
const OUTPUT_LIMIT = 8 * 1024 * 1024;
const STDERR_LIMIT = 16 * 1024;
const ARGUMENT_LIMIT = 16 * 1024;
const DEFAULT_TIMEOUT_MS = 15_000;
// Bound the cost to a slow retry, even on a long start budget.
const FINAL_SCAN_RESERVE_MS = 2000;
/** The most {@link createNativeComposeProbe} accepts for one acquisition. */
const MAX_PROBE_TIMEOUT_MS = 60_000;
const NETWORK_MEMBER_SETTLE_MS = 2000;

type Kind = "container" | "volume" | "network";
type Inventory = {
  readonly id: string;
  readonly name: string;
  readonly project: string;
};
const FORMATS = NATIVE_COMPOSE_OWNERSHIP_FORMATS;

export type NativeComposeContainerObservation = {
  readonly id: string;
  /** Verified Docker container name without its inspect-only leading slash. */
  readonly name: string;
  readonly generationId: string;
  readonly service: string;
  readonly state:
    | "created"
    | "restarting"
    | "running"
    | "removing"
    | "paused"
    | "exited"
    | "dead";
  readonly exitCode: number;
  readonly health: "starting" | "healthy" | "unhealthy" | null;
  readonly oneoff: boolean;
};
export type NativeComposeOwnershipObservation = {
  readonly containers: readonly NativeComposeContainerObservation[];
  readonly volumes: readonly {
    readonly name: string;
    readonly storage: string;
    readonly createdAt: string;
  }[];
  readonly networks: readonly { readonly id: string; readonly name: string }[];
};
export type NativeComposeOwnershipOptions = {
  readonly composeProject: string;
  readonly runtimeIdentity: string;
  /** Stable random owner from the verified instance receipt, never authored input. */
  readonly ownerToken: string;
  /** Owner-generated IDs selected from the verified current and pending receipts. */
  readonly generationIds: readonly string[];
  /** Current/pending workload union, including jobs and declared dependencies. */
  readonly expectedServices: readonly string[];
  /** Exact names and logical storage keys from the immutable generated document. */
  readonly expectedVolumes?: readonly {
    readonly name: string;
    readonly storage: string;
    /** Retained observations must exist; a new cold declaration may be absent. */
    readonly mustExist?: boolean;
    readonly createdAt?: string;
  }[];
  /** Pre-topology version-one callers mean the owned outbound default bridge. */
  readonly expectedNetwork?: string;
  readonly expectedNetworks?: readonly NativeComposeNetworkPolicy[];
  readonly expectedWorkloadNetworks?: readonly NativeComposeWorkloadNetworks[];
  /** Only saved down --recover may remove stopped/never-started owned containers with incomplete owned bridge endpoints. */
  readonly recovery?: "down";
  readonly signal?: AbortSignal;
  readonly timeoutMs?: number;
};

export type NativeComposeNetworkPolicy = {
  readonly name: string;
  readonly driver: "bridge";
  readonly internal: boolean;
};
export type NativeComposeWorkloadNetworks = {
  readonly generationId: string;
  readonly service: string;
  readonly networks: readonly {
    readonly name: string;
    readonly aliases: readonly string[];
    /** Only the separately verified shared ingress is external. */
    readonly externalId?: string;
  }[];
};

function networkPolicies(
  opts: NativeComposeOwnershipOptions
): readonly NativeComposeNetworkPolicy[] {
  return (
    opts.expectedNetworks ??
    (opts.expectedNetwork === undefined
      ? []
      : [{ name: opts.expectedNetwork, driver: "bridge", internal: false }])
  );
}

function workloadNetworks(
  opts: NativeComposeOwnershipOptions
): readonly NativeComposeWorkloadNetworks[] {
  return (
    opts.expectedWorkloadNetworks ??
    opts.generationIds.flatMap((generationId) =>
      opts.expectedServices.map((service) => ({
        generationId,
        service,
        networks:
          opts.expectedNetwork === undefined
            ? []
            : [{ name: opts.expectedNetwork, aliases: [] }],
      }))
    )
  );
}

type FailureCode =
  | "E_NATIVE_COMPOSE_OWNERSHIP"
  | "E_NATIVE_COMPOSE_NETWORK_TRANSITION"
  | "E_NATIVE_COMPOSE_PROBE"
  | "E_NATIVE_COMPOSE_PROBE_TIMEOUT"
  | "E_NATIVE_COMPOSE_PROBE_CANCELLED"
  | "E_NATIVE_COMPOSE_PROBE_BUDGET";
/** Closed owner-issued facts only; no argv, output, exit code or arbitrary error properties. */
export type NativeComposeProbeFailure =
  | "operation"
  | "child"
  | "timeout"
  | "cancel"
  | "budget"
  | "capture"
  | "decode";
const probeFailures = new WeakMap<object, NativeComposeProbeFailure>();

/** The first refused ownership predicate only; never a claim about its external cause. */
export type NativeComposeOwnershipRefusal =
  | "resource-label"
  | "generation"
  | "state"
  | "volume-birth"
  | "bridge-policy"
  | "topology"
  | "endpoint"
  | "cross-scan-drift"
  | "unknown";
const TOPOLOGY_PREDICATES = [
  "network-members-shape",
  "network-member-id",
  "member-container-endpoint",
  "workload-policy",
  "workload-endpoint-keyset",
  "created-endpoint-membership",
  "live-endpoint-membership",
] as const;
export type NativeComposeTopologyPredicate =
  (typeof TOPOLOGY_PREDICATES)[number];
const ownershipRefusals = new WeakMap<
  object,
  Readonly<{
    reason: NativeComposeOwnershipRefusal;
    topologyPredicate: NativeComposeTopologyPredicate | null;
  }>
>();

/** Only captured-reply replay reads this diagnostic; callers cannot mint it from error properties. */
export function nativeComposeOwnershipRefusal(
  error: unknown
): NativeComposeOwnershipRefusal | undefined {
  return typeof error === "object" && error !== null
    ? ownershipRefusals.get(error)?.reason
    : undefined;
}

/** Exact first topology predicate from this owner, without reading untrusted error fields. */
export function nativeComposeTopologyPredicate(
  error: unknown
): NativeComposeTopologyPredicate | undefined {
  return typeof error === "object" && error !== null
    ? (ownershipRefusals.get(error)?.topologyPredicate ?? undefined)
    : undefined;
}

export function isNativeComposeTopologyPredicate(
  value: unknown
): value is NativeComposeTopologyPredicate {
  return TOPOLOGY_PREDICATES.some((predicate) => predicate === value);
}

/** Copies, prototypes and caller-created errors cannot acquire an observed probe classification. */
export function nativeComposeProbeFailure(
  error: unknown
): NativeComposeProbeFailure | undefined {
  return typeof error === "object" && error !== null
    ? probeFailures.get(error)
    : undefined;
}

function probeError(
  code: FailureCode,
  failure: NativeComposeProbeFailure
): NativeComposeOwnershipError {
  const error = new NativeComposeOwnershipError(code);
  probeFailures.set(error, failure);
  return error;
}
/** Never retain command arguments, raw inspect output, labels, or daemon diagnostics. */
export class NativeComposeOwnershipError extends Error {
  readonly code: FailureCode;
  constructor(code: FailureCode) {
    super(
      {
        E_NATIVE_COMPOSE_OWNERSHIP:
          "Native Compose resource ownership is missing, conflicting or changed; values omitted.",
        E_NATIVE_COMPOSE_NETWORK_TRANSITION:
          "Native Compose network topology changed. Run hack down for this instance before applying the change; values omitted.",
        E_NATIVE_COMPOSE_PROBE:
          "Native Compose ownership could not be inspected; values omitted.",
        E_NATIVE_COMPOSE_PROBE_TIMEOUT:
          "Native Compose ownership inspection timed out; values omitted.",
        E_NATIVE_COMPOSE_PROBE_CANCELLED:
          "Native Compose ownership inspection was cancelled; values omitted.",
        E_NATIVE_COMPOSE_PROBE_BUDGET:
          "Native Compose ownership inspection exceeded its I/O budget; values omitted.",
      }[code]
    );
    this.name = "NativeComposeOwnershipError";
    this.code = code;
  }
}
function refuse(
  code: FailureCode = "E_NATIVE_COMPOSE_OWNERSHIP",
  reason: NativeComposeOwnershipRefusal = "unknown",
  topologyPredicate: NativeComposeTopologyPredicate | null = null
): never {
  const error = new NativeComposeOwnershipError(code);
  ownershipRefusals.set(error, Object.freeze({ reason, topologyPredicate }));
  throw error;
}
function requireValue(
  value: unknown,
  reason: NativeComposeOwnershipRefusal = "unknown",
  topologyPredicate: NativeComposeTopologyPredicate | null = null
): asserts value {
  if (!value) {
    refuse("E_NATIVE_COMPOSE_OWNERSHIP", reason, topologyPredicate);
  }
}

/** Keep every active physical bridge and its policy until a verified down transition. */
export function mergeNativeComposeNetworkPolicies(opts: {
  readonly proposed: readonly NativeComposeNetworkPolicy[];
  readonly retained: readonly (readonly NativeComposeNetworkPolicy[])[];
  /** Down may inspect every saved name, never discard a conflicting saved policy. */
  readonly retiring?: boolean;
}): readonly NativeComposeNetworkPolicy[] {
  const selected = new Map(
    opts.proposed.map((network) => [network.name, network])
  );
  for (const policies of opts.retained) {
    for (const previous of policies) {
      const next = selected.get(previous.name);
      if (!next && opts.retiring) {
        selected.set(previous.name, previous);
        continue;
      }
      if (
        !(
          next &&
          next.driver === previous.driver &&
          next.internal === previous.internal
        )
      ) {
        return refuse("E_NATIVE_COMPOSE_NETWORK_TRANSITION", "bridge-policy");
      }
    }
  }
  return [...selected.values()].map((network) => ({ ...network }));
}
function hasKeys(
  value: Record<string, unknown>,
  keys: readonly string[]
): boolean {
  return Object.keys(value).sort().join() === [...keys].sort().join();
}
function lines(text: string): Record<string, unknown>[] {
  if (!text.trim()) {
    return [];
  }
  return text
    .trim()
    .split("\n")
    .map((line) => {
      const value: unknown = JSON.parse(line);
      requireValue(isRecord(value));
      return value;
    });
}
function validateVolumes(opts: NativeComposeOwnershipOptions): void {
  const names = new Set<string>();
  for (const volume of opts.expectedVolumes ?? []) {
    requireValue(NAME.test(volume.name) && SERVICE.test(volume.storage));
    requireValue(
      (volume.mustExist === undefined ||
        typeof volume.mustExist === "boolean") &&
        (volume.createdAt === undefined ||
          nativeComposeVolumeCreatedAt(volume.createdAt))
    );
    requireValue(!names.has(volume.name));
    names.add(volume.name);
  }
}
function validateOptions(opts: NativeComposeOwnershipOptions): void {
  requireValue(PROJECT.test(opts.composeProject));
  requireValue(PROJECT.test(opts.runtimeIdentity));
  requireValue(GENERATION.test(opts.ownerToken));
  requireValue(opts.generationIds.every((value) => GENERATION.test(value)));
  requireValue(opts.expectedServices.every((value) => SERVICE.test(value)));
  requireValue(
    new Set(opts.expectedServices).size === opts.expectedServices.length
  );
  validateVolumes(opts);
  requireValue(
    opts.expectedNetwork === undefined || NAME.test(opts.expectedNetwork)
  );
  requireValue(
    opts.expectedNetwork === undefined || opts.expectedNetworks === undefined
  );
  requireValue(
    opts.expectedNetworks === undefined ||
      opts.expectedWorkloadNetworks !== undefined
  );
  requireValue(opts.recovery === undefined || opts.recovery === "down");
  const networks = new Set<string>();
  for (const network of networkPolicies(opts)) {
    requireValue(
      NAME.test(network.name) &&
        network.driver === "bridge" &&
        typeof network.internal === "boolean" &&
        !networks.has(network.name)
    );
    networks.add(network.name);
  }
  const workloads = new Set<string>();
  for (const workload of workloadNetworks(opts)) {
    const key = `${workload.generationId}\0${workload.service}`;
    requireValue(
      opts.generationIds.includes(workload.generationId) &&
        opts.expectedServices.includes(workload.service) &&
        !workloads.has(key)
    );
    workloads.add(key);
    const names = new Set<string>();
    for (const attachment of workload.networks) {
      requireValue(
        NAME.test(attachment.name) &&
          !names.has(attachment.name) &&
          attachment.aliases.every((alias) => SERVICE.test(alias)) &&
          new Set(attachment.aliases).size === attachment.aliases.length
      );
      names.add(attachment.name);
      requireValue(
        attachment.externalId === undefined
          ? networks.has(attachment.name)
          : attachment.name === DEFAULT_INGRESS_NETWORK &&
              ID.test(attachment.externalId) &&
              attachment.aliases.length === 0
      );
    }
  }
}

/**
 * Read-only preflight under the caller's verified instance lease. Select every
 * project-labelled resource and every expected persistent/replica-one name,
 * inspect immutable container/network IDs, and recheck that selected inventory.
 * Missing resources are allowed for fresh startup. This does not atomically lock
 * Docker: the effect owner must use the same engine/context and recheck at its
 * effect boundary. No engine mutation, repair, admission or lifecycle is performed.
 */
/** Read saved status/logs without granting startup, readiness or mutation authority. */
export async function observeSavedNativeComposeOwned(
  input: NativeComposeOwnershipOptions
): Promise<NativeComposeOwnershipObservation> {
  return (await queryNativeComposeOwned(input, "saved", new Set())).observation;
}

export async function assertNativeComposeOwned(
  input: NativeComposeOwnershipOptions
): Promise<NativeComposeOwnershipObservation> {
  return (await queryNativeComposeOwned(input, "strict", new Set()))
    .observation;
}

/**
 * A post-Compose read can straddle Docker's endpoint attachment (`ep-...`).
 * Retry only the owner-issued member-ID refusal in a two-second window, with
 * each acquisition retaining its own probe bound (one final acquisition may
 * finish after the retry window). Every returned observation
 * must pass the original ownership policy; placeholders never grant authority.
 * Persistent or foreign members preserve their original refusal. Other errors
 * (including probe failure, cancellation and foreign labels) are not retried.
 */
export async function waitForNativeComposeNetworkMembers<T>(opts: {
  readonly read: () => Promise<T>;
  readonly deadline?: number;
  readonly signal?: AbortSignal;
  readonly now?: () => number;
  readonly sleep?: (ms: number) => Promise<unknown>;
  /** Reads `deadline`'s epoch-millisecond scale; defaults to `Date.now`. */
  readonly deadlineNow?: () => number;
}): Promise<T> {
  const now = opts.now ?? (() => performance.now());
  const sleep = opts.sleep ?? ((ms) => Bun.sleep(ms));
  const deadlineNow = opts.deadlineNow ?? (() => Date.now());
  let deadline: number | undefined;
  for (;;) {
    try {
      return await opts.read();
    } catch (error: unknown) {
      if (
        nativeComposeTopologyPredicate(error) !== "network-member-id" ||
        opts.signal?.aborted
      ) {
        throw error;
      }
      deadline ??=
        now() +
        Math.min(
          NETWORK_MEMBER_SETTLE_MS,
          opts.deadline === undefined
            ? Number.POSITIVE_INFINITY
            : Math.max(0, opts.deadline - deadlineNow())
        );
      const remaining = deadline - now();
      if (remaining <= 0) {
        throw error;
      }
      await sleep(Math.min(100, remaining));
      if (opts.deadline !== undefined && deadlineNow() >= opts.deadline) {
        throw error;
      }
    }
  }
}

/**
 * How startup readiness treats an exact owned on-failure container that was inspected
 * `running` while its bridge membership was missing or an `ep-` placeholder. `transient`
 * keeps it unready while its restart can still be in flight. `settled` is the check after
 * the readiness deadline: it refuses that shape. Both still admit a container inspected
 * `restarting` exactly as before.
 */
export type NativeComposeStartupMembership = "settled" | "transient";

function startupSelection(
  input: NativeComposeOwnershipOptions,
  restartingServices: readonly string[]
): ReadonlySet<string> {
  const selected = new Set(restartingServices);
  requireValue(
    input.recovery === undefined &&
      selected.size === restartingServices.length &&
      restartingServices.every((name) => input.expectedServices.includes(name))
  );
  return selected;
}

/** Startup readiness only: an exact owned on-failure restart without bridge membership remains unready. Never use this observation as effect authority. */
export async function observeNativeComposeStartupOwned(
  input: NativeComposeOwnershipOptions,
  restartingServices: readonly string[],
  opts: { readonly membership?: NativeComposeStartupMembership } = {}
): Promise<NativeComposeOwnershipObservation | null> {
  const result = await queryNativeComposeOwned(
    input,
    "startup",
    startupSelection(input, restartingServices),
    { transientMembership: (opts.membership ?? "transient") === "transient" }
  );
  return result.restarting ? null : result.observation;
}

/**
 * Startup readiness wait under the caller's readiness deadline. Each observation is a
 * fresh `transient` startup query. If the deadline passes while the last observation
 * depended on a shape that only `transient` membership admits, one `settled` query
 * follows. There are two such shapes: a `running` on-failure member that was missing or
 * placeholdered, and a `running` or `restarting` member whose `ep-` placeholder first
 * appeared in the query's recheck scan (see {@link networkMembers}). The settled query
 * refuses with the unchanged topology predicate when that shape is still present, so a
 * permanently missing member cannot stay unready. The
 * settled query never turns a timeout into readiness; this returns `null` either way.
 * The settled query runs after the deadline, so it is bounded by the probe timeout.
 * In-loop acquisitions use the remaining start budget. A timeout discards
 * the entire acquisition. Two consecutive container inspect stalls may each
 * restart it. Other timeouts can trigger only the first retry.
 * `clock` (tests only) replaces the wall clock that orders observations against the
 * deadline and the backoff between them. Probe timeouts stay real time, bounded by
 * the clock's remaining budget.
 * Never use the observation as effect authority.
 */
export async function waitNativeComposeStartupOwned(opts: {
  readonly ownership: NativeComposeOwnershipOptions;
  readonly restartingServices: readonly string[];
  readonly deadline: number;
  readonly ready: (state: NativeComposeOwnershipObservation) => boolean;
  readonly failed?: (state: NativeComposeOwnershipObservation) => boolean;
  readonly observed?: (state: NativeComposeOwnershipObservation) => void;
  readonly onReadRetry?: (timeout: NativeComposeReadTimeout) => void;
  /** Post-Compose callers may re-acquire a refused member-ID observation; never admits a placeholder. */
  readonly settleNetworkMembers?: boolean;
  readonly clock?: NativeComposeWaitClock;
}): Promise<NativeComposeOwnershipObservation | null> {
  const clock = opts.clock ?? systemNativeComposeWaitClock;
  const selected = startupSelection(opts.ownership, opts.restartingServices);
  const signal = opts.ownership.signal;
  // Storage proof exclusions can add fractional milliseconds. Docker probes
  // take whole milliseconds and must stay within the original start deadline.
  const deadline = Math.floor(opts.deadline);
  let attempt: NativeComposeReadTimeout["attempt"] = 0;
  const readiness = (): ReadinessReadContext => ({
    deadline,
    clock,
    attempt,
  });
  const acquire = (reserveTimeoutRetry?: RetryReserve) => {
    const remaining = deadline - clock.now();
    if (remaining <= 0) {
      throw probeError("E_NATIVE_COMPOSE_PROBE_TIMEOUT", "timeout");
    }
    return queryNativeComposeOwned(
      {
        ...opts.ownership,
        timeoutMs: Math.min(
          opts.ownership.timeoutMs ?? MAX_PROBE_TIMEOUT_MS,
          remaining
        ),
      },
      "startup",
      selected,
      {
        transientMembership: true,
        reserveTimeoutRetry,
        readiness: readiness(),
      }
    );
  };
  const read = async () => {
    // The retry budget belongs to the whole wait. Only a consecutive
    // container inspect stall in the first retry can trigger a final scan.
    let reserve: RetryReserve | undefined = attempt === 0 ? "all" : undefined;
    for (;;) {
      try {
        return await acquire(reserve);
      } catch (error: unknown) {
        const timeout = nativeComposeReadTimeout(error);
        const retry = nextReadRetry(reserve, timeout);
        if (
          !retry ||
          nativeComposeProbeFailure(error) !== "timeout" ||
          signal?.aborted ||
          clock.now() >= deadline
        ) {
          throw error;
        }
        attempt = retry.attempt;
        reserve = retry.reserve;
        if (timeout) {
          opts.onReadRetry?.(timeout);
        }
      }
    }
  };
  let transient = false;
  const state = await waitNativeComposeReady({
    deadline,
    signal,
    clock,
    observe: async () => {
      const result = opts.settleNetworkMembers
        ? await waitForNativeComposeNetworkMembers({
            read,
            deadline,
            signal,
            ...(opts.clock
              ? { now: clock.now, sleep: clock.sleep, deadlineNow: clock.now }
              : {}),
          })
        : await read();
      checkInterruption(signal);
      transient = result.restarting && result.transient;
      if (result.restarting) {
        return null;
      }
      opts.observed?.(result.observation);
      return clock.now() < deadline ? result.observation : null;
    },
    ready: opts.ready,
    failed: opts.failed,
  });
  if (state !== null || !transient || signal?.aborted) {
    return state;
  }
  await queryNativeComposeOwned(opts.ownership, "startup", selected, {
    transientMembership: false,
    readiness: readiness(),
  });
  return null;
}

type RetryReserve = "all" | "container inspect";

function nextReadRetry(
  reserve: RetryReserve | undefined,
  timeout: NativeComposeReadTimeout | undefined
): { attempt: 1 | 2; reserve: RetryReserve | undefined } | undefined {
  if (reserve === "all") {
    return {
      attempt: 1,
      reserve: timeout?.read === "container inspect" ? timeout.read : undefined,
    };
  }
  if (reserve === "container inspect" && timeout?.read === reserve) {
    return { attempt: 2, reserve: undefined };
  }
  return undefined;
}

type ReadinessReadContext = {
  readonly deadline: number;
  readonly clock: NativeComposeWaitClock;
  readonly attempt: NativeComposeReadTimeout["attempt"];
};

async function queryNativeComposeOwned(
  input: NativeComposeOwnershipOptions,
  mode: "saved" | "startup" | "strict",
  restartingServices: ReadonlySet<string>,
  {
    transientMembership,
    reserveTimeoutRetry,
    readiness,
  }: {
    /** Admit the `running` restart-race shapes; see {@link NativeComposeStartupMembership}. */
    readonly transientMembership: boolean;
    readonly reserveTimeoutRetry?: RetryReserve;
    readonly readiness?: ReadinessReadContext;
  } = { transientMembership: false }
): Promise<{
  readonly observation: NativeComposeOwnershipObservation;
  readonly restarting: boolean;
  /** An admitted container depended on a shape that a `settled` query refuses. */
  readonly transient: boolean;
}> {
  try {
    requireValue(mode === "strict" || input.recovery === undefined);
    validateOptions(input);
    const opts: NativeComposeOwnershipOptions = {
      ...input,
      generationIds: [...input.generationIds],
      expectedServices: [...input.expectedServices],
      ...(input.expectedVolumes
        ? {
            expectedVolumes: input.expectedVolumes.map((volume) => ({
              ...volume,
            })),
          }
        : {}),
      ...(input.expectedNetworks
        ? {
            expectedNetworks: input.expectedNetworks.map((network) => ({
              ...network,
            })),
          }
        : {}),
      ...(input.expectedWorkloadNetworks
        ? {
            expectedWorkloadNetworks: input.expectedWorkloadNetworks.map(
              (workload) => ({
                ...workload,
                networks: workload.networks.map((network) => ({
                  ...network,
                  aliases: [...network.aliases],
                })),
              })
            ),
          }
        : {}),
    };
    const probe = createNativeComposeProbe({
      ...opts,
      reserveTimeoutRetry,
      readiness,
    });
    const expected = {
      container: new Set(
        opts.expectedServices.map(
          (service) => `${opts.composeProject}-${service}-1`
        )
      ),
      volume: new Set(
        (opts.expectedVolumes ?? []).map((volume) => volume.name)
      ),
      network: new Set(networkPolicies(opts).map((network) => network.name)),
    };
    const inventory = async (kind: Kind): Promise<Inventory[]> => {
      const output = await probe([
        kind,
        "ls",
        ...(kind === "container" ? ["--all"] : []),
        ...(kind === "volume" ? [] : ["--no-trunc"]),
        "--format",
        FORMATS[kind].list,
      ]);
      const selected: Inventory[] = [];
      const ids = new Set<string>();
      for (const row of lines(output)) {
        requireValue(hasKeys(row, ["id", "name", "project"]));
        requireValue(
          typeof row.id === "string" && typeof row.name === "string"
        );
        requireValue(typeof row.project === "string");
        requireValue(kind === "volume" ? row.id === row.name : ID.test(row.id));
        requireValue(!ids.has(row.id));
        ids.add(row.id);
        if (
          row.project === opts.composeProject ||
          expected[kind].has(row.name)
        ) {
          requireValue(NAME.test(row.name));
          selected.push({ id: row.id, name: row.name, project: row.project });
        }
      }
      return selected.sort((left, right) => left.id.localeCompare(right.id));
    };
    const observations: MutableObservation = {
      containers: [],
      volumes: [],
      networks: [],
      endpoints: new Map(),
      members: new Map(),
      placeholders: new Map(),
    };
    const selected = new Map<Kind, Inventory[]>();
    for (const kind of ["container", "volume", "network"] as const) {
      const resources = await inventory(kind);
      selected.set(kind, resources);
      await collectInspections({
        kind,
        resources,
        selection: opts,
        probe,
        observations,
        scan: "first",
        mode,
        restartingServices,
        transientMembership,
      });
    }
    const first = validateTopology({
      opts,
      observations,
      mode,
      restartingServices,
      transientMembership,
    });
    for (const volume of opts.expectedVolumes ?? []) {
      if (volume.mustExist || volume.createdAt !== undefined) {
        requireValue(
          observations.volumes.some(
            (current) =>
              current.name === volume.name &&
              current.storage === volume.storage &&
              (volume.createdAt === undefined ||
                current.createdAt === volume.createdAt)
          ),
          "volume-birth"
        );
      }
    }
    // Attachments and volume incarnations can change without changing inventory names.
    // Recheck policy IDs, aliases, membership and volume birth; Docker is not atomically locked.
    const rechecked: MutableObservation = {
      containers: [],
      volumes: [],
      networks: [],
      endpoints: new Map(),
      members: new Map(),
      placeholders: new Map(),
    };
    for (const kind of ["container", "volume", "network"] as const) {
      await collectInspections({
        kind,
        resources: selected.get(kind) ?? [],
        selection: opts,
        probe,
        observations: rechecked,
        scan: "recheck",
        first: observations,
        mode,
        restartingServices,
        transientMembership,
      });
    }
    const second = validateTopology({
      opts,
      observations: rechecked,
      mode,
      restartingServices,
      transientMembership,
    });
    const restarting = new Set([...first.restarting, ...second.restarting]);
    for (const id of restarting) {
      const first = observations.containers.find((value) => value.id === id);
      const second = rechecked.containers.find((value) => value.id === id);
      requireValue(
        first !== undefined &&
          second !== undefined &&
          first.name === second.name &&
          first.generationId === second.generationId &&
          first.service === second.service &&
          first.oneoff === second.oneoff,
        "cross-scan-drift"
      );
    }
    requireValue(
      JSON.stringify(topologySnapshot(observations, restarting)) ===
        JSON.stringify(topologySnapshot(rechecked, restarting)),
      "cross-scan-drift"
    );
    requireValue(
      JSON.stringify(volumeSnapshot(observations)) ===
        JSON.stringify(volumeSnapshot(rechecked)),
      "cross-scan-drift"
    );
    for (const kind of ["container", "volume", "network"] as const) {
      requireValue(
        JSON.stringify(await inventory(kind)) ===
          JSON.stringify(selected.get(kind)),
        "cross-scan-drift"
      );
    }
    return {
      observation: {
        containers: rechecked.containers,
        volumes: rechecked.volumes,
        networks: rechecked.networks,
      },
      restarting: restarting.size > 0,
      transient:
        first.transient ||
        second.transient ||
        [...rechecked.placeholders.values()].some((ids) => ids.size > 0),
    };
  } catch (error: unknown) {
    if (error instanceof NativeComposeOwnershipError) {
      throw error;
    }
    refuse("E_NATIVE_COMPOSE_PROBE");
  }
}

type MutableObservation = {
  containers: NativeComposeContainerObservation[];
  volumes: { name: string; storage: string; createdAt: string }[];
  networks: { id: string; name: string }[];
  endpoints: Map<string, Record<string, unknown>>;
  members: Map<string, readonly string[]>;
  /** Per network, container IDs whose `ep-` placeholder this scan admitted; never member identities. */
  placeholders: Map<string, ReadonlySet<string>>;
};
function volumeSnapshot(observations: MutableObservation) {
  return [...observations.volumes].sort((left, right) =>
    left.name.localeCompare(right.name)
  );
}
async function collectInspections(input: {
  readonly kind: Kind;
  readonly resources: readonly Inventory[];
  readonly selection: NativeComposeOwnershipOptions;
  readonly probe: (args: readonly string[]) => Promise<string>;
  readonly observations: MutableObservation;
  /** Placeholder admission differs by scan; see {@link networkMembers}. */
  readonly scan: "first" | "recheck";
  /** The same query's first-scan observations; the recheck scan only. */
  readonly first?: MutableObservation;
  readonly mode: "saved" | "startup" | "strict";
  readonly restartingServices: ReadonlySet<string>;
  readonly transientMembership: boolean;
}): Promise<void> {
  const { kind, resources, selection: opts, probe, observations } = input;
  const { containers, volumes, networks } = observations;
  for (const batch of batches(resources)) {
    const output = await probe([
      kind,
      "inspect",
      "--format",
      FORMATS[kind].inspect,
      ...batch.map((resource) => resource.id),
    ]);
    const rows = lines(output);
    requireValue(rows.length === batch.length);
    const remaining = new Map(batch.map((resource) => [resource.id, resource]));
    for (const row of rows) {
      requireValue(typeof row.id === "string");
      const resource = remaining.get(row.id);
      requireValue(resource !== undefined);
      remaining.delete(row.id);
      requireValue(
        row.name ===
          (kind === "container" ? `/${resource.name}` : resource.name),
        "resource-label"
      );
      requireValue(
        row.project === opts.composeProject && row.project === resource.project,
        "resource-label"
      );
      requireValue(
        row.version === "1" &&
          row.instance === opts.runtimeIdentity &&
          row.owner === opts.ownerToken,
        "resource-label"
      );
      if (kind === "container") {
        containers.push(containerObservation(row, opts));
        requireValue(isRecord(row.networks), "endpoint");
        observations.endpoints.set(resource.id, row.networks);
      } else if (kind === "volume") {
        requireValue(
          hasKeys(row, [
            "id",
            "name",
            "project",
            "version",
            "instance",
            "owner",
            "storage",
            "createdAt",
          ])
        );
        requireValue(
          typeof row.storage === "string" && SERVICE.test(row.storage),
          "resource-label"
        );
        const expectedVolume = opts.expectedVolumes?.find(
          (volume) => volume.name === resource.name
        );
        requireValue(
          expectedVolume !== undefined &&
            expectedVolume.storage === row.storage,
          "resource-label"
        );
        requireValue(
          nativeComposeVolumeCreatedAt(row.createdAt),
          "volume-birth"
        );
        requireValue(
          expectedVolume.createdAt === undefined ||
            expectedVolume.createdAt === row.createdAt,
          "volume-birth"
        );
        volumes.push({
          name: resource.name,
          storage: row.storage,
          createdAt: row.createdAt,
        });
      } else {
        requireValue(
          hasKeys(row, [
            "id",
            "name",
            "project",
            "version",
            "instance",
            "owner",
            "driver",
            "internal",
            "containers",
          ])
        );
        const expected = networkPolicies(opts).find(
          (network) => network.name === resource.name
        );
        requireValue(
          expected !== undefined &&
            row.driver === expected.driver &&
            row.internal === expected.internal,
          "bridge-policy"
        );
        requireValue(
          isRecord(row.containers),
          "topology",
          "network-members-shape"
        );
        const { members, placeholders } = networkMembers({
          members: row.containers,
          network: resource.name,
          observations,
          startup: input.mode === "startup",
          scan: input.scan,
          first: input.first,
          transientMembership: input.transientMembership,
          restartingServices: input.restartingServices,
        });
        observations.members.set(resource.name, members);
        observations.placeholders.set(resource.name, placeholders);
        networks.push({ id: resource.id, name: resource.name });
      }
    }
  }
}

/**
 * Member keys are immutable container IDs. While a container's endpoint exists without
 * its sandbox, Docker keys it `ep-<endpoint>` instead; that placeholder is never a
 * member identity.
 *
 * Docker on-failure restart semantics (the reason any placeholder or missing member is
 * tolerated): when a container whose policy allows another attempt exits non-zero, the
 * daemon increments its restart count, releases its network endpoints as part of exit
 * cleanup, and waits a backoff (100 ms, doubling per quick failure) before starting the
 * same container ID again. During that backoff the bridge lists no key for it at all.
 * The restart then recreates the endpoint before the sandbox joins, so for a moment the
 * bridge keys it `ep-<endpoint>`; after the join the key is the container ID again.
 * Each query reads containers, then volumes, then networks, and Docker does not lock
 * these reads together, so the container read and the bridge read can straddle any of
 * those transitions.
 *
 * Only a startup read admits a placeholder, and only for one selected on-failure,
 * non-oneoff container with that exact name, an endpoint on this network, and no
 * container-ID membership. The first scan admits a container inspected `restarting`, or
 * `running` while membership is `transient` (inspected before it exited). The recheck
 * admits one only while membership is `transient`, for a container inspected `running`
 * or `restarting` that the first scan saw by the same ID and name without a placeholder:
 * it was a member or absent there, then exited and began restarting between the scans.
 * A placeholder that persists from the first scan into the recheck, and every
 * created/exited, oneoff, unselected, foreign or malformed key, refuses with the
 * unchanged `network-member-id` predicate. Admission keeps the container unready, never
 * ready. Key and name values are compared only, never retained or disclosed.
 */
function networkMembers(opts: {
  readonly members: Record<string, unknown>;
  readonly network: string;
  readonly observations: MutableObservation;
  readonly startup: boolean;
  readonly scan: "first" | "recheck";
  readonly first: MutableObservation | undefined;
  readonly transientMembership: boolean;
  readonly restartingServices: ReadonlySet<string>;
}): {
  readonly members: readonly string[];
  readonly placeholders: ReadonlySet<string>;
} {
  const members = Object.keys(opts.members).filter((key) => ID.test(key));
  const claimed = new Set<string>();
  for (const [key, member] of Object.entries(opts.members)) {
    if (ID.test(key)) {
      continue;
    }
    requireValue(
      opts.startup &&
        (opts.scan === "first" || opts.transientMembership) &&
        ENDPOINT_PLACEHOLDER.test(key) &&
        isRecord(member) &&
        typeof member.Name === "string",
      "topology",
      "network-member-id"
    );
    const owners = opts.observations.containers.filter(
      (container) => container.name === member.Name
    );
    const owner = owners[0];
    requireValue(
      owners.length === 1 &&
        owner !== undefined &&
        (owner.state === "restarting" ||
          (owner.state === "running" && opts.transientMembership)) &&
        !owner.oneoff &&
        opts.restartingServices.has(owner.service) &&
        !members.includes(owner.id) &&
        !claimed.has(owner.id) &&
        Object.hasOwn(
          opts.observations.endpoints.get(owner.id) ?? {},
          opts.network
        ) &&
        (opts.scan === "first" ||
          restartedBetweenScans({
            first: opts.first,
            owner,
            network: opts.network,
          })),
      "topology",
      "network-member-id"
    );
    claimed.add(owner.id);
  }
  return { members: members.sort(), placeholders: claimed };
}

/** The first scan saw this exact container, live, as an ID member or absent, never as a placeholder. */
function restartedBetweenScans(opts: {
  readonly first: MutableObservation | undefined;
  readonly owner: NativeComposeContainerObservation;
  readonly network: string;
}): boolean {
  const { first, owner, network } = opts;
  const previous = first?.containers.find(
    (container) => container.id === owner.id
  );
  return (
    first !== undefined &&
    previous !== undefined &&
    previous.name === owner.name &&
    previous.service === owner.service &&
    !previous.oneoff &&
    (previous.state === "running" || previous.state === "restarting") &&
    first.members.has(network) &&
    first.placeholders.get(network)?.has(owner.id) !== true
  );
}

function containerObservation(
  row: Record<string, unknown>,
  opts: NativeComposeOwnershipOptions
): NativeComposeContainerObservation {
  requireValue(
    hasKeys(row, [
      "id",
      "name",
      "project",
      "version",
      "instance",
      "owner",
      "generation",
      "service",
      "oneoff",
      "state",
      "exitCode",
      "health",
      "networks",
    ])
  );
  requireValue(
    typeof row.generation === "string" &&
      opts.generationIds.includes(row.generation),
    "generation"
  );
  requireValue(
    typeof row.service === "string" &&
      opts.expectedServices.includes(row.service),
    "resource-label"
  );
  requireValue(
    row.oneoff === "True" ||
      row.oneoff === "False" ||
      row.oneoff === "true" ||
      row.oneoff === "false",
    "resource-label"
  );
  requireValue(
    row.state === "created" ||
      row.state === "restarting" ||
      row.state === "running" ||
      row.state === "removing" ||
      row.state === "paused" ||
      row.state === "exited" ||
      row.state === "dead",
    "state"
  );
  requireValue(
    typeof row.exitCode === "number" &&
      Number.isSafeInteger(row.exitCode) &&
      row.exitCode >= 0,
    "state"
  );
  requireValue(
    row.health === null ||
      row.health === "starting" ||
      row.health === "healthy" ||
      row.health === "unhealthy",
    "state"
  );
  requireValue(typeof row.id === "string" && ID.test(row.id));
  requireValue(typeof row.name === "string");
  return {
    id: row.id,
    name: row.name.startsWith("/") ? row.name.slice(1) : row.name,
    generationId: row.generation,
    service: row.service,
    state: row.state,
    exitCode: row.exitCode,
    health: row.health,
    oneoff: row.oneoff === "True" || row.oneoff === "true",
  };
}

function endpointAliases(value: unknown): readonly string[] {
  requireValue(
    Array.isArray(value) &&
      value.every((alias) => typeof alias === "string" && NAME.test(alias)) &&
      new Set(value).size === value.length,
    "endpoint"
  );
  return [...new Set(value as string[])].sort();
}

function validateEndpointIdentity(opts: {
  readonly endpoint: Record<string, unknown>;
  readonly id: string | undefined;
  readonly expectedAliases: readonly string[];
  readonly absentOwnedRecovery: boolean;
  readonly unrealizedCreatedEndpoint: boolean;
}): void {
  const {
    endpoint,
    id,
    expectedAliases,
    absentOwnedRecovery,
    unrealizedCreatedEndpoint,
  } = opts;
  if (unrealizedCreatedEndpoint) {
    requireValue(
      id !== undefined &&
        (endpoint.NetworkID === undefined || endpoint.NetworkID === ""),
      "endpoint"
    );
    if (
      endpoint.Aliases === undefined ||
      endpoint.Aliases === null ||
      (Array.isArray(endpoint.Aliases) && endpoint.Aliases.length === 0)
    ) {
      return;
    }
  } else if (absentOwnedRecovery) {
    requireValue(
      endpoint.NetworkID === undefined || endpoint.NetworkID === "",
      "endpoint"
    );
    if (endpoint.Aliases === undefined || endpoint.Aliases === null) {
      return;
    }
  } else {
    requireValue(id !== undefined && endpoint.NetworkID === id, "endpoint");
  }
  requireValue(
    JSON.stringify(endpointAliases(endpoint.Aliases)) ===
      JSON.stringify(expectedAliases),
    "endpoint"
  );
}

function isUnrealizedCreatedEndpoint(opts: {
  readonly eligible: boolean;
  readonly state: NativeComposeContainerObservation["state"];
  readonly externalId: string | undefined;
  readonly id: string | undefined;
  readonly endpoint: Record<string, unknown>;
}): boolean {
  return (
    opts.eligible &&
    opts.state === "created" &&
    opts.externalId === undefined &&
    opts.id !== undefined &&
    (opts.endpoint.NetworkID === undefined || opts.endpoint.NetworkID === "")
  );
}

/** Compose may stage a replacement under its verified predecessor's short ID. */
function endpointContainerName(opts: {
  readonly container: NativeComposeContainerObservation;
  readonly containers: readonly NativeComposeContainerObservation[];
  readonly unrealizedCreatedEndpoint: boolean;
  readonly composeProject: string;
}): string {
  const { container } = opts;
  if (!opts.unrealizedCreatedEndpoint || container.oneoff) {
    return container.name;
  }
  const canonical = `${opts.composeProject}-${container.service}-1`;
  const predecessors = opts.containers.filter(
    (previous) =>
      previous.id !== container.id &&
      !previous.oneoff &&
      previous.service === container.service &&
      previous.generationId !== container.generationId &&
      previous.name === canonical &&
      container.name === `${previous.id.slice(0, 12)}_${canonical}`
  );
  return predecessors.length === 1 ? canonical : container.name;
}

/**
 * A live container must be a container-ID member of each owned bridge it is attached
 * to. Startup admits (keeps unready) one that is not, only on the single owned outbound
 * default bridge, only for a selected on-failure, non-oneoff container, and only while
 * its restart can explain the gap: inspected `restarting` (the backoff), or inspected
 * `running` while membership is `transient`. A `running` container can be read just
 * before it exits; Docker then releases its endpoint for the restart backoff before the
 * bridge read (no key) or recreates it before the sandbox joins (an `ep-` key; see
 * {@link networkMembers}). The caller's readiness deadline bounds `transient`: the
 * `settled` check after it refuses a `running` container still missing here.
 */
function requireLiveMember(opts: {
  readonly selection: NativeComposeOwnershipOptions;
  readonly observations: MutableObservation;
  readonly container: NativeComposeContainerObservation;
  readonly attachment: NativeComposeWorkloadNetworks["networks"][number];
  readonly policy: NativeComposeWorkloadNetworks;
  readonly networkId: string | undefined;
  readonly endpoint: Record<string, unknown>;
  readonly mode: "saved" | "startup" | "strict";
  readonly restartingServices: ReadonlySet<string>;
  readonly transientMembership: boolean;
}): boolean {
  const {
    selection,
    observations,
    container,
    attachment,
    policy,
    networkId,
    endpoint,
    mode,
    restartingServices,
    transientMembership,
  } = opts;
  if (
    attachment.externalId !== undefined ||
    !["running", "paused", "restarting"].includes(container.state) ||
    observations.members.get(attachment.name)?.includes(container.id)
  ) {
    return false;
  }
  requireValue(
    mode === "startup" &&
      (container.state === "restarting" ||
        (container.state === "running" && transientMembership)) &&
      !container.oneoff &&
      restartingServices.has(container.service) &&
      policy.networks.length === 1 &&
      attachment.name === `${selection.runtimeIdentity}_default` &&
      networkPolicies(selection).length === 1 &&
      networkPolicies(selection)[0]?.internal === false &&
      networkId !== undefined &&
      endpoint.NetworkID === networkId,
    "topology",
    "live-endpoint-membership"
  );
  return true;
}

function validateTopology(input: {
  readonly opts: NativeComposeOwnershipOptions;
  readonly observations: MutableObservation;
  readonly mode: "saved" | "startup" | "strict";
  readonly restartingServices: ReadonlySet<string>;
  readonly transientMembership: boolean;
}): {
  /** Containers admitted without container-ID membership; they keep startup unready. */
  readonly restarting: ReadonlySet<string>;
  /** Some admitted container was inspected `running`, which only `transient` membership admits. */
  readonly transient: boolean;
} {
  const { opts, observations, mode, restartingServices } = input;
  const restarting = new Set<string>();
  let transient = false;
  const policies = workloadNetworks(opts);
  const owned = new Map(
    observations.networks.map((network) => [network.name, network.id])
  );
  const containers = new Set(
    observations.containers.map((container) => container.id)
  );
  for (const [name, members] of observations.members) {
    requireValue(
      members.every(
        (id) =>
          containers.has(id) &&
          Object.hasOwn(observations.endpoints.get(id) ?? {}, name)
      ),
      "topology",
      "member-container-endpoint"
    );
  }
  for (const container of observations.containers) {
    const policy = policies.find(
      (workload) =>
        workload.generationId === container.generationId &&
        workload.service === container.service
    );
    requireValue(policy !== undefined, "topology", "workload-policy");
    const endpoints = observations.endpoints.get(container.id);
    requireValue(
      endpoints !== undefined &&
        hasKeys(
          endpoints,
          policy.networks.map((network) => network.name)
        ),
      "topology",
      "workload-endpoint-keyset"
    );
    for (const attachment of policy.networks) {
      const endpoint = endpoints[attachment.name];
      requireValue(isRecord(endpoint), "endpoint");
      const id = attachment.externalId ?? owned.get(attachment.name);
      const absentOwnedRecovery =
        opts.recovery === "down" &&
        attachment.externalId === undefined &&
        id === undefined &&
        ["created", "exited", "dead", "removing"].includes(container.state);
      const unrealizedCreatedEndpoint = isUnrealizedCreatedEndpoint({
        eligible: opts.recovery === "down" || mode === "saved",
        state: container.state,
        externalId: attachment.externalId,
        id,
        endpoint,
      });
      if (unrealizedCreatedEndpoint) {
        requireValue(
          !observations.members.get(attachment.name)?.includes(container.id),
          "topology",
          "created-endpoint-membership"
        );
      }
      const expected = container.oneoff
        ? [container.name]
        : [
            ...new Set([
              endpointContainerName({
                container,
                containers: observations.containers,
                unrealizedCreatedEndpoint,
                composeProject: opts.composeProject,
              }),
              container.service,
              ...attachment.aliases,
            ]),
          ].sort();
      validateEndpointIdentity({
        endpoint,
        id,
        expectedAliases: expected,
        absentOwnedRecovery,
        unrealizedCreatedEndpoint,
      });
      if (
        requireLiveMember({
          selection: opts,
          observations,
          container,
          attachment,
          policy,
          networkId: id,
          endpoint,
          mode,
          restartingServices,
          transientMembership: input.transientMembership,
        })
      ) {
        restarting.add(container.id);
        transient ||= container.state === "running";
      }
    }
  }
  return { restarting, transient };
}

function topologySnapshot(
  observations: MutableObservation,
  restarting: ReadonlySet<string> = new Set()
) {
  return {
    endpoints: [...observations.endpoints]
      .map(([id, endpoints]) => [
        id,
        Object.entries(endpoints)
          .map(([name, endpoint]) => {
            requireValue(isRecord(endpoint), "endpoint");
            return [
              name,
              endpoint.NetworkID,
              endpoint.Aliases == null
                ? null
                : endpointAliases(endpoint.Aliases),
            ];
          })
          .sort(([left], [right]) => String(left).localeCompare(String(right))),
      ])
      .sort(([left], [right]) => String(left).localeCompare(String(right))),
    members: [...observations.members]
      .map(([name, members]) => [
        name,
        members.filter((id) => !restarting.has(id)),
      ])
      .sort(([left], [right]) => String(left).localeCompare(String(right))),
  };
}

/** Bound command argv, rather than the number of resources in the project. */
function batches(resources: readonly Inventory[]): Inventory[][] {
  const result: Inventory[][] = [];
  let batch: Inventory[] = [];
  let bytes = 0;
  for (const resource of resources) {
    const length = Buffer.byteLength(resource.id) + 1;
    requireValue(length <= ARGUMENT_LIMIT);
    if (bytes + length > ARGUMENT_LIMIT) {
      result.push(batch);
      batch = [];
      bytes = 0;
    }
    batch.push(resource);
    bytes += length;
  }
  if (batch.length > 0) {
    result.push(batch);
  }
  return result;
}

/**
 * Aggregate bound of one ownership query inside a native `down`, from the stop's
 * budget (`HACK_COMPOSE_STARTUP_TIMEOUT_MS`). A fixed 15 s bound refused a healthy
 * but slow engine as `probe-timeout` while most of that budget remained
 * (HACK-1459). A shorter budget never shortens the query below the 15 s default,
 * and a hung engine is still refused within the probe's 60 s ceiling.
 */
export function nativeComposeStopOwnershipTimeoutMs(
  stopBudgetMs: number
): number {
  return Math.min(
    MAX_PROBE_TIMEOUT_MS,
    Math.max(DEFAULT_TIMEOUT_MS, stopBudgetMs)
  );
}

/** The most stop time {@link nativeComposeStopChildReserveMs} keeps for the child. */
const MAX_STOP_CHILD_RESERVE_MS = 5000;

/** The shortest budget accepted, which has no stop time to set aside. */
const MIN_STOP_BUDGET_MS = 1000;

/**
 * Stop time kept for `compose down` itself: a fifth of the stop's budget above its
 * 1 s minimum, at most 5 s. An engine that answers the last ownership check just
 * before the deadline would otherwise start a child that is killed partway, with an
 * incomplete stop. A short budget keeps nearly all of its time for that check.
 */
export function nativeComposeStopChildReserveMs(stopBudgetMs: number): number {
  return Math.min(
    MAX_STOP_CHILD_RESERVE_MS,
    Math.floor(Math.max(0, stopBudgetMs - MIN_STOP_BUDGET_MS) / 5)
  );
}

/**
 * Bound of the ownership query just before `compose down` starts: the smaller of
 * the probe timeout and the time admitted before the stop deadline, less the
 * child's reserve. With no time left it is the probe's 1 ms minimum, which refuses
 * as `probe-timeout` before any child runs.
 */
export function nativeComposePreSpawnOwnershipTimeoutMs(opts: {
  readonly stopBudgetMs: number;
  readonly admittedMs: number;
}): number {
  return Math.max(
    1,
    Math.min(
      nativeComposeStopOwnershipTimeoutMs(opts.stopBudgetMs),
      Math.floor(opts.admittedMs)
    )
  );
}

/**
 * One bounded aggregate Docker acquisition; callers supply only fixed read commands.
 * Lifecycle polling must issue a fresh owner for each capture, rather than reuse
 * an acquisition whose aggregate deadline or output allowance has expired.
 */
export function createNativeComposeProbe(
  opts: Pick<NativeComposeOwnershipOptions, "signal" | "timeoutMs"> & {
    /** Leave time to reacquire the proof if a readiness child stalls. */
    readonly reserveTimeoutRetry?: RetryReserve;
    readonly readiness?: ReadinessReadContext;
    /**
     * Private Compose interpolation values (the `HACK_ENV_*` references of a
     * value-free env override) added to the child environment only. Never
     * logged, returned or serialized.
     */
    readonly privateInterpolationEnv?: Readonly<Record<string, string>>;
    /** A Docker identity read needs only the caller's transport environment. */
    readonly transport?: Readonly<Record<string, string>>;
  }
): (args: readonly string[]) => Promise<string> {
  const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  if (
    !(
      Number.isSafeInteger(timeoutMs) &&
      timeoutMs >= 1 &&
      timeoutMs <= MAX_PROBE_TIMEOUT_MS
    )
  ) {
    throw probeError("E_NATIVE_COMPOSE_OWNERSHIP", "operation");
  }
  const deadline = Date.now() + timeoutMs;
  let remainingOutput = OUTPUT_LIMIT;
  checkInterruption(opts.signal);
  let binary: string | null;
  try {
    binary = findExecutableInPath("docker");
  } catch {
    throw probeError("E_NATIVE_COMPOSE_PROBE", "operation");
  }
  if (!binary) {
    throw probeError("E_NATIVE_COMPOSE_PROBE", "operation");
  }
  const cwd = nativeComposeDockerDirectory.getStore();
  const environment = { ...process.env, ...opts.privateInterpolationEnv };
  // Preserve the first scan's read budget. After a container inspect stalls,
  // reserve time for a final full scan only on another container inspect.
  // Other reads and the final scan can use the entire remaining budget.
  const requestTimeoutMs = (args: readonly string[], remainingTime: number) => {
    if (opts.reserveTimeoutRetry === "all") {
      return Math.min(DEFAULT_TIMEOUT_MS, Math.ceil(remainingTime / 2));
    }
    if (
      opts.reserveTimeoutRetry === "container inspect" &&
      args[0] === "container" &&
      args[1] === "inspect"
    ) {
      // Most of the remaining window belongs to the retry. A read that
      // would only finish inside the reserve needs a fresh proof instead.
      return (
        remainingTime -
        Math.min(FINAL_SCAN_RESERVE_MS, Math.floor(remainingTime / 3))
      );
    }
    return remainingTime;
  };
  const timedOut = (
    args: readonly string[],
    started: number
  ): NativeComposeOwnershipError => {
    const timeout = probeError("E_NATIVE_COMPOSE_PROBE_TIMEOUT", "timeout");
    try {
      if (opts.readiness) {
        recordNativeComposeReadTimeout({
          error: timeout,
          args,
          durationMs: Date.now() - started,
          remainingMs: opts.readiness.deadline - opts.readiness.clock.now(),
          attempt: opts.readiness.attempt,
        });
      }
    } catch {
      // Optional diagnostics never replace the probe timeout.
    }
    return timeout;
  };
  const env = childEnvironment(opts.transport ?? environment);
  const cli = async (args: readonly string[]): Promise<string> => {
    checkInterruption(opts.signal);
    const started = Date.now();
    const remainingTime = deadline - started;
    if (remainingTime <= 0) {
      throw probeError("E_NATIVE_COMPOSE_PROBE_TIMEOUT", "timeout");
    }
    const childTimeoutMs = requestTimeoutMs(args, remainingTime);
    let child: Bun.Subprocess<"ignore", "pipe", "pipe">;
    const ownsProcessGroup = process.platform !== "win32";
    try {
      child = Bun.spawn([binary, ...args], {
        cwd,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        detached: ownsProcessGroup,
        env,
      });
    } catch {
      throw probeError("E_NATIVE_COMPOSE_PROBE", "operation");
    }
    const io = new AbortController();
    const observeCpu = beginNativeCpuChild(child, "docker");
    let settled = false;
    let stopped = false;
    const stop = () => {
      if (!(settled || stopped)) {
        stopped = true;
        killProbe({ child, ownsProcessGroup });
      }
      io.abort();
    };
    let timeout: NativeComposeOwnershipError | undefined;
    const timer = setTimeout(() => {
      timeout = timedOut(args, started);
      stop();
    }, childTimeoutMs);
    opts.signal?.addEventListener("abort", stop, { once: true });
    if (opts.signal?.aborted) {
      stop();
    }
    const output = readBounded(child.stdout, remainingOutput, io.signal);
    const diagnostics = readBounded(child.stderr, STDERR_LIMIT, io.signal);
    try {
      const [bytes, , exitCode] = await Promise.all([
        output,
        diagnostics,
        child.exited,
      ]);
      // Exited child and closed streams release the owned group: do not signal
      // its former ID, which may be recycled by an unrelated process group.
      settled = true;
      checkInterruption(opts.signal, timeout);
      if (exitCode !== 0) {
        throw probeError("E_NATIVE_COMPOSE_PROBE", "child");
      }
      remainingOutput -= bytes.byteLength;
      try {
        return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
      } catch {
        throw probeError("E_NATIVE_COMPOSE_PROBE", "decode");
      }
    } catch (error: unknown) {
      checkInterruption(opts.signal, timeout);
      if (nativeComposeProbeFailure(error)) {
        throw error;
      }
      throw probeError("E_NATIVE_COMPOSE_PROBE", "capture");
    } finally {
      clearTimeout(timer);
      opts.signal?.removeEventListener("abort", stop);
      stop();
      const completion = await Promise.allSettled([
        output,
        diagnostics,
        child.exited,
      ]);
      observeCpu(probeExitCode(completion[2]));
    }
  };
  // The same read on the engine socket this command already trusts, under the
  // same deadline, cancellation, per-request timeout and output budget as the
  // child it replaces. Undefined keeps the CLI: no trusted socket for this
  // selection, or nothing left of the deadline (the CLI path then refuses).
  const direct = async (
    args: readonly string[],
    plan: NativeComposeEngineReadPlan
  ): Promise<string | undefined> => {
    checkInterruption(opts.signal);
    const started = Date.now();
    const remainingTime = deadline - started;
    if (remainingTime <= 0) {
      return;
    }
    const io = new AbortController();
    const stop = () => io.abort();
    const expires = started + requestTimeoutMs(args, remainingTime);
    let timeout: NativeComposeOwnershipError | undefined;
    const timer = setTimeout(() => {
      timeout = timedOut(args, started);
      stop();
    }, expires - started);
    opts.signal?.addEventListener("abort", stop, { once: true });
    try {
      const text = await nativeComposeCommandEngineReads({
        plan,
        cli,
        environment: env,
        signal: io.signal,
        timeoutMs: remainingTime,
      });
      checkInterruption(opts.signal, timeout);
      if (text === undefined) {
        return;
      }
      const size = Buffer.byteLength(text);
      if (size > remainingOutput) {
        throw probeError("E_NATIVE_COMPOSE_PROBE_BUDGET", "budget");
      }
      remainingOutput -= size;
      return text;
    } catch (error: unknown) {
      // The transport's own deadline can end the request just before the timer.
      checkInterruption(
        opts.signal,
        timeout ?? (Date.now() >= expires ? timedOut(args, started) : undefined)
      );
      if (nativeComposeProbeFailure(error)) {
        throw error;
      }
      throw probeError("E_NATIVE_COMPOSE_PROBE", "child");
    } finally {
      clearTimeout(timer);
      opts.signal?.removeEventListener("abort", stop);
    }
  };
  return async (args) => {
    const plan = planNativeComposeEngineRead(args);
    return (plan && (await direct(args, plan))) ?? (await cli(args));
  };
}

function probeExitCode(
  result: PromiseSettledResult<number>
): number | undefined {
  return result.status === "fulfilled" ? result.value : undefined;
}

function checkInterruption(
  signal: AbortSignal | undefined,
  timeout?: NativeComposeOwnershipError
): void {
  if (signal?.aborted) {
    throw probeError("E_NATIVE_COMPOSE_PROBE_CANCELLED", "cancel");
  }
  if (timeout) {
    throw timeout;
  }
}

function killProbe(opts: {
  readonly child: Bun.Subprocess<"ignore", "pipe", "pipe">;
  readonly ownsProcessGroup: boolean;
}): void {
  if (opts.ownsProcessGroup) {
    try {
      process.kill(-opts.child.pid, "SIGKILL");
    } catch {
      // The owned group may already have exited.
    }
  }
  if (opts.child.exitCode === null) {
    try {
      opts.child.kill("SIGKILL");
    } catch {
      // Exit may race cancellation.
    }
  }
}

async function readBounded(
  stream: ReadableStream<Uint8Array>,
  limit: number,
  signal: AbortSignal
): Promise<Uint8Array> {
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  const cancel = () => {
    void reader.cancel().catch(() => undefined);
  };
  signal.addEventListener("abort", cancel, { once: true });
  if (signal.aborted) {
    cancel();
  }
  try {
    while (true) {
      const chunk = await reader.read();
      if (chunk.done) {
        break;
      }
      size += chunk.value.byteLength;
      if (size > limit) {
        throw probeError("E_NATIVE_COMPOSE_PROBE_BUDGET", "budget");
      }
      chunks.push(chunk.value);
    }
  } finally {
    signal.removeEventListener("abort", cancel);
    void reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
  return Buffer.concat(chunks, size);
}
