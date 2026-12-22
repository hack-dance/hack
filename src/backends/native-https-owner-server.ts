import {
  lstat,
  mkdtemp,
  readdir,
  realpath,
  rmdir,
  unlink,
} from "node:fs/promises";
import { createServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isRecord } from "../lib/guards.ts";
import { listenPublishedUnixSocket } from "../lib/unix-socket-publish.ts";
import {
  decodeNativeHttpsOwnerFrame,
  encodeNativeHttpsOwnerFrame,
  isNativeHttpsOwnerConfiguration,
  NATIVE_HTTPS_OWNER_FRAME_LIMIT,
  type NativeHttpsLeaseIdentity,
  type NativeHttpsLeaseRequest,
  type NativeHttpsOwnerBinding,
  type NativeHttpsOwnerConfiguration,
  type NativeHttpsOwnerRequest,
  nativeHttpsLeaseIdentity,
  nativeHttpsOwnerRefused,
  parseNativeHttpsOwnerRequest,
  sameNativeHttpsLease,
} from "./native-https-owner-protocol.ts";
import {
  type NativeHttpsFileIdentity,
  nativeHttpsExecutableSha256,
  nativeHttpsOwnerRoot,
  nativeHttpsPrivateDirectory,
  nativeHttpsReadFile,
  nativeHttpsReadRelease,
  nativeHttpsRecordRelease,
  nativeHttpsRecordRetiredOwner,
  nativeHttpsRemoveFile,
  nativeHttpsWriteNew,
} from "./native-https-owner-storage.ts";
import {
  NATIVE_HTTPS_POOL_BOOT_CHECK_MS,
  readNativeHttpsPoolBootEnded,
} from "./native-https-pool-boot.ts";
import {
  type NativeHttpsReleaseStage,
  nativeHttpsReleaseFailureFrame,
  sendNativeHttpsReleaseFailure,
} from "./native-https-release-failure.ts";
import {
  NativeHttpsStartupError,
  recordNativeHttpsStartupFailure,
} from "./native-https-startup-failure.ts";
import { startNativeProjectHttps } from "./native-project-https.ts";
import {
  INSPECT_BUSY_WAIT_MS,
  withNativeProviderBusyWait,
} from "./native-project-inspect.ts";
import {
  invokeNativeRuntime,
  NativeRuntimeRequestError,
} from "./native-runtime-client.ts";

/** `graph inspect`'s refusal for a run that keeps a native-format journal. */
const NATIVE_GRAPH_IS_NATIVE_RUN = "graph_native_run";

type ReleaseProgress = { stage: NativeHttpsReleaseStage };
function markReleaseStage(
  progress: ReleaseProgress | undefined,
  stage: NativeHttpsReleaseStage
): void {
  if (progress) {
    progress.stage = stage;
  }
}
type Frontend = Awaited<ReturnType<typeof startNativeProjectHttps>>;
export interface NativeHttpsOwnerServerDependencies {
  readonly start: (binding: NativeHttpsOwnerBinding) => Promise<Frontend>;
  /**
   * Fresh graph observations for an acquire or a release. They read under the
   * provider lease and wait out a brief holder (see
   * {@link verifyNativeHttpsLeaseGraph}); `signal` is the owner's own shutdown.
   */
  readonly verify: (
    binding: NativeHttpsOwnerBinding,
    lease: NativeHttpsLeaseRequest,
    phase: "acquire" | "release",
    signal?: AbortSignal
  ) => Promise<void>;
  readonly verifyIdle: (
    binding: NativeHttpsOwnerBinding,
    signal?: AbortSignal
  ) => Promise<void>;
  /**
   * Whether the pool boot this owner is bound to has ended
   * (`native-https-pool-boot.ts`). A running owner checks it every
   * `poolBootCheckMs` and, once it has ended, retires with its configuration and
   * lease records kept for the previous-boot archive (HACK-2456). None: no check.
   */
  readonly poolBootEnded?: (
    binding: NativeHttpsOwnerBinding
  ) => Promise<boolean>;
  readonly poolBootCheckMs?: number;
  /**
   * Test seam: runs after the control socket is published and before its first
   * ownership observation. Production passes none.
   */
  readonly afterPublish?: (socketPath: string) => Promise<void>;
  /**
   * Test seam: runs after `endpoint.json` is published and before the owner
   * records that it is running. Production passes none.
   */
  readonly afterEndpoint?: () => Promise<void>;
  /**
   * Test seam: a request arrived before startup settled and now waits for the
   * startup outcome. Production passes none.
   */
  readonly requestAwaitingStartup?: () => Promise<void>;
}

function verifyCleanGraphObservations(
  receipt: Record<string, unknown>,
  observations: unknown
): void {
  if (
    !(
      ["stopped-data-retained", "removed"].includes(String(receipt.phase)) &&
      isRecord(receipt.resources) &&
      isRecord(observations)
    )
  ) {
    throw nativeHttpsOwnerRefused();
  }
  for (const [key, resource] of Object.entries(receipt.resources)) {
    if (
      !(
        isRecord(resource) &&
        ["container", "network", "volume"].includes(String(resource.kind))
      )
    ) {
      throw nativeHttpsOwnerRefused();
    }
    const observed = observations[key];
    const state =
      resource.kind === "volume" && receipt.phase === "stopped-data-retained"
        ? "present"
        : "absent";
    if (!isRecord(observed) || observed.state !== state) {
      throw nativeHttpsOwnerRefused();
    }
  }
}

/**
 * The acquire and release conditions for a native-format run, read from
 * `graph native inspect`: the pool owner, the review's namespace and id as
 * the lease's namespace and plan id, `ready-observed` to acquire, and to
 * release a `removed` run whose every resource is removed and unobserved.
 */
function verifyNativeGraphSnapshot(opts: {
  readonly value: unknown;
  readonly binding: NativeHttpsOwnerBinding;
  readonly lease: NativeHttpsLeaseRequest;
  readonly phase: "acquire" | "release";
}): void {
  const { value, binding, lease } = opts;
  const receipt = isRecord(value) ? value.receipt : undefined;
  const review = isRecord(receipt) ? receipt.review : undefined;
  const provenance = isRecord(review) ? review.provenance : undefined;
  if (
    !(
      isRecord(value) &&
      isRecord(receipt) &&
      isRecord(review) &&
      isRecord(provenance) &&
      isRecord(receipt.resources) &&
      isRecord(value.observations) &&
      receipt.kind === "native-graph-runtime" &&
      receipt.owner === binding.pool.owner &&
      receipt.boot === binding.pool.bootId &&
      provenance.run === lease.run &&
      provenance.namespace === lease.namespace &&
      review.review_id === lease.planId
    )
  ) {
    throw nativeHttpsOwnerRefused();
  }
  if (opts.phase === "acquire") {
    if (receipt.phase !== "ready-observed") {
      throw nativeHttpsOwnerRefused();
    }
    return;
  }
  if (
    receipt.phase !== "removed" ||
    Object.values(receipt.resources).some(
      (resource) => !isRecord(resource) || resource.phase !== "removed"
    ) ||
    Object.values(value.observations).some((observed) => observed !== null)
  ) {
    throw nativeHttpsOwnerRefused();
  }
}

/**
 * Binds release to fresh native graph and publication observations, not a disconnected client.
 *
 * `graph inspect`, `graph bridges` and `runtime publication-hostnames` read
 * under the provider lease. The shared owner verifies an acquire exactly at a
 * run's ready line, when `hack exec`, `hack run`, `hack down` and the ready
 * owner's own restart tick take the same lease, and a release right after a
 * stop, when a command that waited for the lease takes it. One nonblocking
 * attempt per read turned any such brief holder into a refused acquire (the
 * frontend then stopped the whole run) or an unconfirmed release (HACK-2669,
 * HACK-2708, HACK-2709). Each read now waits out contention like the other
 * inspections inside `up` and `down`: one shared deadline of
 * {@link INSPECT_BUSY_WAIT_MS} for the whole verification. Only
 * `provider_busy` is retried, so nothing past acquisition is replayed; a
 * holder that outlasts the deadline is still refused, named by the last
 * refusal. `signal` (the owner's own shutdown) ends the wait.
 */
export async function verifyNativeHttpsLeaseGraph(
  binding: NativeHttpsOwnerBinding,
  lease: NativeHttpsLeaseRequest,
  phase: "acquire" | "release",
  invoke: typeof invokeNativeRuntime = invokeNativeRuntime,
  opts: {
    readonly signal?: AbortSignal;
    readonly busyWaitMs?: number;
    /**
     * HACK-2966: verify the release of a native-format run whose pool boot
     * has ended, for a lease of an owner that is already retired. The pool
     * must be running a *different* boot than the lease's; the run's own
     * journal must be of the lease's boot and `removed`, with nothing of it
     * observed in the current boot, no bridge slot and no hostname claim.
     * Only a native-format run qualifies: a Compose-format receipt refuses.
     */
    readonly endedBoot?: true;
  } = {}
): Promise<void> {
  const deadline =
    performance.now() + (opts.busyWaitMs ?? INSPECT_BUSY_WAIT_MS);
  const call = (args: readonly string[]) =>
    withNativeProviderBusyWait({
      deadline,
      signal: opts.signal,
      request: () =>
        invoke({
          runtime: binding.runtime,
          cwd: binding.runtime.home,
          args,
          timeoutMs: 30_000,
          signal: opts.signal,
        }),
    });
  if (binding.pool.kind === "direct") {
    const result = await call([
      "direct-vmm",
      "https",
      "verify",
      phase,
      binding.pool.owner,
      binding.pool.bootId,
      lease.namespace,
      lease.attempt,
      lease.run,
      lease.planId,
      "--json",
    ]);
    if (!isRecord(result) || result.verified !== true) {
      throw nativeHttpsOwnerRefused();
    }
    return;
  }
  const checkStatus = async () => {
    const status = await call(["runtime", "status", "--json"]);
    if (
      !isRecord(status) ||
      status.phase !== "running" ||
      status.process_alive !== true ||
      typeof status.guest_boot_id !== "string" ||
      // The pool runs one boot at a time: another boot means the lease's ended.
      (status.guest_boot_id === binding.pool.bootId) ===
        (opts.endedBoot === true)
    ) {
      throw nativeHttpsOwnerRefused();
    }
  };
  // HACK-2908: a native-format run keeps its own journal, which `graph inspect`
  // does not read; it answers `graph_native_run` for one. Run ids are unique
  // across the two journals, so that run is verified through the native-format
  // inspection, under the same conditions. A Compose-format run is verified
  // exactly as before.
  const inspectNative = async () => {
    const value = await call([
      "graph",
      "native",
      "inspect",
      "--run-id",
      lease.run,
      "--json",
    ]);
    verifyNativeGraphSnapshot({ value, binding, lease, phase });
  };
  const inspect = async () => {
    let value: unknown;
    try {
      value = await call(["graph", "inspect", "--run-id", lease.run, "--json"]);
    } catch (refusal) {
      // Only the runtime's own "this is a native-format run" answer selects
      // the other inspection; every other refusal stands and is never retried.
      if (
        !(
          refusal instanceof NativeRuntimeRequestError &&
          refusal.nativeCode === NATIVE_GRAPH_IS_NATIVE_RUN
        )
      ) {
        throw refusal;
      }
      await inspectNative();
      return;
    }
    if (
      opts.endedBoot === true ||
      !isRecord(value) ||
      value.journal_incomplete !== false ||
      !isRecord(value.receipt) ||
      value.receipt.run !== lease.run ||
      value.receipt.owner !== binding.pool.owner ||
      value.receipt.namespace !== lease.namespace ||
      value.receipt.plan_id !== lease.planId
    ) {
      throw nativeHttpsOwnerRefused();
    }
    if (phase === "acquire") {
      if (value.receipt.phase !== "ready-observed") {
        throw nativeHttpsOwnerRefused();
      }
    } else {
      verifyCleanGraphObservations(value.receipt, value.observations);
    }
  };
  await Promise.all([checkStatus(), inspect()]);
  if (phase === "release") {
    const [bridges, claims] = await Promise.all([
      call(["graph", "bridges", "--run-id", lease.run, "--json"]),
      call(["runtime", "publication-hostnames", "--json"]),
    ]);
    if (
      !isRecord(bridges) ||
      bridges.run !== lease.run ||
      !isRecord(bridges.slots) ||
      Object.keys(bridges.slots).length !== 0 ||
      !isRecord(claims) ||
      claims.scope !== "durable-ownership-only" ||
      !Array.isArray(claims.claims) ||
      claims.claims.some(
        (entry) =>
          !isRecord(entry) ||
          typeof entry.run !== "string" ||
          entry.run === lease.run
      )
    ) {
      throw nativeHttpsOwnerRefused();
    }
    await inspect();
  }
}

/**
 * Check the owner's pool boot every `poolBootCheckMs` while it runs and retire it
 * once the boot has ended (HACK-2456). Checks are serialized with requests, so a
 * release in progress finishes first; a failed check proves nothing.
 */
function watchPoolBoot(opts: {
  readonly binding: NativeHttpsOwnerBinding;
  readonly dependencies: NativeHttpsOwnerServerDependencies;
  readonly serialize: (operation: () => Promise<void>) => Promise<void>;
  readonly running: () => boolean;
  readonly retire: () => Promise<void>;
}): ReturnType<typeof setInterval> | undefined {
  const ended = opts.dependencies.poolBootEnded;
  if (!ended) {
    return;
  }
  return setInterval(() => {
    void opts
      .serialize(async () => {
        if (opts.running() && (await ended(opts.binding))) {
          await opts.retire();
        }
      })
      .catch(() => undefined);
  }, opts.dependencies.poolBootCheckMs ?? NATIVE_HTTPS_POOL_BOOT_CHECK_MS);
}

/** Tests supply a fake child pair while retaining the real lease process/socket boundary. */
export async function serveNativeHttpsOwner(opts: {
  readonly configurationPath: string;
  readonly dependencies: NativeHttpsOwnerServerDependencies;
  readonly startupGraceMs?: number;
}): Promise<void> {
  const configurationFile = await nativeHttpsReadFile(opts.configurationPath);
  const parsed: unknown = JSON.parse(configurationFile.bytes.toString("utf8"));
  if (!isNativeHttpsOwnerConfiguration(parsed)) {
    throw nativeHttpsOwnerRefused();
  }
  const configuration: NativeHttpsOwnerConfiguration = parsed;
  const { binding, ownerGeneration } = configuration;
  const root = nativeHttpsOwnerRoot(binding.runtime.home);
  if (opts.configurationPath !== join(root, "configuration.json")) {
    throw nativeHttpsOwnerRefused();
  }
  await nativeHttpsPrivateDirectory(root);
  const rootIdentity = await lstat(root);
  const leaseRoot = join(root, "leases");
  await nativeHttpsPrivateDirectory(leaseRoot);
  const leaseRootIdentity = await lstat(leaseRoot);
  if ((await readdir(leaseRoot)).length !== 0) {
    throw nativeHttpsOwnerRefused();
  }
  const directory = await mkdtemp(
    join(await realpath(tmpdir()), "hk-https-leases-")
  );
  await nativeHttpsPrivateDirectory(directory);
  const directoryIdentity = await lstat(directory);
  const socketPath = join(directory, "control.sock");
  const leases = new Map<
    string,
    {
      identity: NativeHttpsLeaseIdentity;
      file: NativeHttpsFileIdentity;
      socket: Socket | null;
    }
  >();
  const clients = new Set<Socket>();
  let state: "starting" | "running" | "closing" | "closed" | "failed" =
    "starting";
  let queue = Promise.resolve();
  // The owner's own shutdown (SIGTERM or SIGINT): ends any lease wait in progress.
  const stopping = new AbortController();
  let endpointIdentity: NativeHttpsFileIdentity | undefined;
  let socketIdentity: { dev: number; ino: number } | undefined;
  let frontend: Frontend | undefined;
  let frontendFailed = false;
  // Clients find the control socket only through endpoint.json, but that file
  // is visible before startup records "running". A request in that window waits
  // here for the startup outcome instead of being refused as not running.
  let settleStartup: () => void = () => undefined;
  const startupSettled = new Promise<void>((resolve) => {
    settleStartup = resolve;
  });
  let finish: () => void = () => undefined;
  let fail: (error: Error) => void = () => undefined;
  const completed = new Promise<void>((resolve, reject) => {
    finish = resolve;
    fail = reject;
  });
  // Attach immediately: startup may fail before the final await is reached.
  void completed.catch(() => undefined);
  const serialize = (operation: () => Promise<void>) => {
    const result = queue.then(operation);
    queue = result.catch(() => undefined);
    return result;
  };
  const checkPaths = async () => {
    await nativeHttpsPrivateDirectory(root);
    await nativeHttpsPrivateDirectory(directory);
    const currentRoot = await lstat(root);
    const currentDirectory = await lstat(directory);
    const currentLeases = await lstat(leaseRoot);
    const currentSocket = await lstat(socketPath);
    if (
      currentRoot.dev !== rootIdentity.dev ||
      currentRoot.ino !== rootIdentity.ino ||
      currentDirectory.dev !== directoryIdentity.dev ||
      currentDirectory.ino !== directoryIdentity.ino ||
      currentLeases.dev !== leaseRootIdentity.dev ||
      currentLeases.ino !== leaseRootIdentity.ino ||
      !currentLeases.isDirectory() ||
      !socketIdentity ||
      !currentSocket.isSocket() ||
      currentSocket.dev !== socketIdentity.dev ||
      currentSocket.ino !== socketIdentity.ino
    ) {
      throw nativeHttpsOwnerRefused();
    }
  };
  const closeServer = async () => {
    // Always close the listener: the runtime's close-time unlink reaches only the
    // retired staging name (listenPublishedUnixSocket). retireSocketPath then
    // removes the endpoint only while it is this listener's inode; a replacement
    // is kept and the failure retained.
    for (const client of clients) {
      client.destroy();
    }
    await new Promise<void>((resolve, reject) =>
      server.close((error) => (error ? reject(error) : resolve()))
    );
    await retireSocketPath();
  };
  const retireSocketPath = async () => {
    let current: Awaited<ReturnType<typeof lstat>>;
    try {
      current = await lstat(socketPath);
    } catch (error) {
      if (isRecord(error) && error.code === "ENOENT") {
        return;
      }
      throw nativeHttpsOwnerRefused();
    }
    if (
      !(socketIdentity && current.isSocket()) ||
      current.dev !== socketIdentity.dev ||
      current.ino !== socketIdentity.ino
    ) {
      throw nativeHttpsOwnerRefused();
    }
    await unlink(socketPath);
  };
  const failOwner = async () => {
    if (state === "failed" || state === "closed") {
      return;
    }
    state = "failed";
    for (const client of clients) {
      client.destroy();
    }
    // Retain configuration and lease evidence on every failure; never recreate.
    const results = await Promise.allSettled([
      frontend?.close(),
      socketIdentity ? closeServer() : Promise.resolve(),
    ]);
    if (results.every((result) => result.status === "fulfilled")) {
      try {
        const current = await lstat(directory);
        if (
          current.dev === directoryIdentity.dev &&
          current.ino === directoryIdentity.ino
        ) {
          await rmdir(directory);
        }
      } catch {
        // A nonempty or replaced temporary directory remains recovery evidence.
      }
    }
    fail(nativeHttpsOwnerRefused());
  };
  const retire = async (released?: {
    socket: Socket;
    identity: NativeHttpsLeaseIdentity;
    file?: NativeHttpsFileIdentity;
    progress: ReleaseProgress;
  }) => {
    markReleaseStage(released?.progress, "owner-validation");
    await checkPaths();
    markReleaseStage(released?.progress, "idle-verification");
    await opts.dependencies.verifyIdle(binding, stopping.signal);
    state = "closing";
    markReleaseStage(released?.progress, "frontend-close");
    await frontend?.close();
    markReleaseStage(released?.progress, "owner-retirement");
    await checkPaths();
    if (released) {
      released.progress.stage = "release-publication";
      await nativeHttpsRecordRelease({
        version: 1,
        identity: released.identity,
        binding,
        finalOwner: true,
      });
      if (released.file) {
        await nativeHttpsRemoveFile(
          join(leaseRoot, `${released.identity.leaseId}.json`),
          released.file
        );
      }
      leases.delete(released.identity.leaseId);
    }
    markReleaseStage(released?.progress, "owner-retirement");
    if (leases.size !== 0 || (await readdir(leaseRoot)).length !== 0) {
      throw nativeHttpsOwnerRefused();
    }
    await nativeHttpsRecordRetiredOwner(configuration);
    // Stop admission before retiring the registry. Keep the releasing socket long
    // enough to acknowledge only after the owned child pair and records retire.
    const closedServer = new Promise<void>((resolve, reject) =>
      server.close((error) => (error ? reject(error) : resolve()))
    );
    void closedServer.catch(() => undefined);
    if (endpointIdentity) {
      await nativeHttpsRemoveFile(
        join(root, "endpoint.json"),
        endpointIdentity
      );
    }
    await nativeHttpsRemoveFile(
      opts.configurationPath,
      configurationFile.identity
    );
    await rmdir(leaseRoot);
    await rmdir(root);
    if (released) {
      await new Promise<void>((resolve, reject) =>
        released.socket.write(
          encodeNativeHttpsOwnerFrame({
            version: 1,
            ok: true,
            released: released.identity.leaseId,
          }),
          (error) => (error ? reject(error) : resolve())
        )
      );
      released.socket.end();
      released.socket.destroySoon();
    }
    for (const client of clients) {
      if (client !== released?.socket) {
        client.destroy();
      }
    }
    await closedServer;
    await retireSocketPath();
    await rmdir(directory);
    state = "closed";
    finish();
  };
  const acquireLease = async (
    socket: Socket,
    request: Extract<NativeHttpsOwnerRequest, { operation: "acquire" }>
  ) => {
    if (
      request.ownerGeneration !== ownerGeneration ||
      [...leases.values()].some(
        (entry) =>
          entry.identity.run === request.lease.run || entry.socket === socket
      )
    ) {
      throw nativeHttpsOwnerRefused();
    }
    const identity = nativeHttpsLeaseIdentity(configuration, request.lease);
    try {
      await nativeHttpsReadRelease(binding.runtime.home, identity);
      throw nativeHttpsOwnerRefused();
    } catch (error) {
      if (!isRecord(error) || error.code !== "ENOENT") {
        throw error;
      }
    }
    await opts.dependencies.verify(
      binding,
      request.lease,
      "acquire",
      stopping.signal
    );
    if (frontendFailed) {
      throw nativeHttpsOwnerRefused();
    }
    const file = await nativeHttpsWriteNew(
      join(leaseRoot, `${identity.leaseId}.json`),
      identity
    );
    leases.set(identity.leaseId, {
      identity,
      file,
      socket: socket.destroyed ? null : socket,
    });
    if (frontendFailed) {
      throw nativeHttpsOwnerRefused();
    }
    socket.write(
      encodeNativeHttpsOwnerFrame({ version: 1, ok: true, identity })
    );
    return;
  };
  const releaseUnadmittedLease = async (
    socket: Socket,
    identity: NativeHttpsLeaseIdentity,
    progress: ReleaseProgress
  ) => {
    progress.stage = "lease-validation";
    if (
      !sameNativeHttpsLease(
        nativeHttpsLeaseIdentity(configuration, identity),
        identity
      )
    ) {
      throw nativeHttpsOwnerRefused();
    }
    progress.stage = "graph-verification";
    await opts.dependencies.verify(
      binding,
      identity,
      "release",
      stopping.signal
    );
    progress.stage = "lease-validation";
    try {
      await lstat(join(leaseRoot, `${identity.leaseId}.json`));
      throw nativeHttpsOwnerRefused();
    } catch (error) {
      if (!isRecord(error) || error.code !== "ENOENT") {
        throw error;
      }
    }
    if (leases.size === 0) {
      await retire({ socket, identity, progress });
      return;
    }
    progress.stage = "release-publication";
    // A persisted acquire intent may never have been delivered. Only this
    // generation's live serialized owner can certify it was never admitted.
    try {
      await nativeHttpsReadRelease(binding.runtime.home, identity);
    } catch (error) {
      if (!isRecord(error) || error.code !== "ENOENT") {
        throw error;
      }
      await nativeHttpsRecordRelease({
        version: 1,
        identity,
        binding,
        finalOwner: false,
      });
    }
    socket.end(
      encodeNativeHttpsOwnerFrame({
        version: 1,
        ok: true,
        released: identity.leaseId,
      })
    );
    return;
  };
  const handle = async (
    socket: Socket,
    request: NativeHttpsOwnerRequest,
    progress: ReleaseProgress
  ) => {
    if (state === "starting") {
      await opts.dependencies.requestAwaitingStartup?.();
      await startupSettled;
    }
    if (state !== "running" || frontendFailed) {
      throw nativeHttpsOwnerRefused();
    }
    await checkPaths();
    if (request.operation === "acquire") {
      return acquireLease(socket, request);
    }
    progress.stage = "lease-validation";
    const entry = leases.get(request.identity.leaseId);
    if (!entry) {
      return releaseUnadmittedLease(socket, request.identity, progress);
    }
    if (!sameNativeHttpsLease(entry.identity, request.identity)) {
      throw nativeHttpsOwnerRefused();
    }
    progress.stage = "graph-verification";
    await opts.dependencies.verify(
      binding,
      entry.identity,
      "release",
      stopping.signal
    );
    if (leases.size === 1) {
      await retire({
        socket,
        identity: entry.identity,
        file: entry.file,
        progress,
      });
      return;
    }
    progress.stage = "release-publication";
    await nativeHttpsRecordRelease({
      version: 1,
      identity: entry.identity,
      binding,
      finalOwner: false,
    });
    await nativeHttpsRemoveFile(
      join(leaseRoot, `${entry.identity.leaseId}.json`),
      entry.file
    );
    leases.delete(entry.identity.leaseId);
    // Reply before closing sockets; a lost reply remains an uncertain client result.
    await new Promise<void>((resolve, reject) =>
      socket.write(
        encodeNativeHttpsOwnerFrame({
          version: 1,
          ok: true,
          released: entry.identity.leaseId,
        }),
        (error) => (error ? reject(error) : resolve())
      )
    );
    if (entry.socket && entry.socket !== socket) {
      entry.socket.end();
    }
    socket.end();
  };
  const server = createServer((socket) => {
    clients.add(socket);
    let bytes = Buffer.alloc(0);
    let busy = false;
    socket.setTimeout(2000, () => socket.destroy());
    socket.on("error", () => undefined);
    socket.on("close", () => {
      clients.delete(socket);
      for (const entry of leases.values()) {
        if (entry.socket === socket) {
          entry.socket = null;
        }
      }
    });
    socket.on("data", (chunk: Buffer) => {
      if (
        busy ||
        bytes.length + chunk.length > NATIVE_HTTPS_OWNER_FRAME_LIMIT
      ) {
        socket.destroy();
        return;
      }
      bytes = Buffer.concat([bytes, chunk]);
      if (!bytes.includes(10)) {
        return;
      }
      let request: NativeHttpsOwnerRequest;
      try {
        request = parseNativeHttpsOwnerRequest(
          decodeNativeHttpsOwnerFrame(bytes)
        );
      } catch {
        socket.destroy();
        return;
      }
      bytes = Buffer.alloc(0);
      busy = true;
      socket.setTimeout(0);
      const progress: ReleaseProgress = { stage: "owner-validation" };
      void serialize(() => handle(socket, request, progress))
        .catch(async (error: unknown) => {
          if (request.operation === "release") {
            try {
              await sendNativeHttpsReleaseFailure(
                socket,
                nativeHttpsReleaseFailureFrame({
                  identity: request.identity,
                  stage: progress.stage,
                  error,
                })
              );
            } catch {
              // Diagnostic delivery never grants authority or prevents the existing refusal.
            }
          }
          socket.destroy();
          // If retirement began, never accept another lease in a half-closed state.
          if (state === "closing") {
            void serialize(failOwner);
          }
        })
        .finally(() => {
          busy = false;
        });
    });
  });
  const onSignal = () => {
    // A request waiting out provider-lease contention stops waiting at once,
    // so failOwner (serialized behind it) is not held for the wait.
    stopping.abort();
    void serialize(failOwner);
  };
  let startupTimer: ReturnType<typeof setTimeout> | undefined;
  let poolBootTimer: ReturnType<typeof setInterval> | undefined;
  let startupStage: ConstructorParameters<typeof NativeHttpsStartupError>[0] =
    "frontend-start";
  try {
    frontend = await opts.dependencies.start(binding);
    const exited = () => {
      frontendFailed = true;
      if (state === "running") {
        void serialize(failOwner);
      }
    };
    void frontend.exited.then(exited, exited);
    // Keep the published inode at once: failure cleanup then closes this listener
    // and retires only this inode, and every later observation compares against it.
    // The helper set its mode before publication, so the path is never chmodded.
    startupStage = "control-publication";
    socketIdentity = await listenPublishedUnixSocket(server, socketPath);
    startupStage = "control-verification";
    await opts.dependencies.afterPublish?.(socketPath);
    const published = await lstat(socketPath);
    if (
      !published.isSocket() ||
      published.dev !== socketIdentity.dev ||
      published.ino !== socketIdentity.ino ||
      published.uid !== process.getuid?.() ||
      (published.mode & 0o777) !== 0o600
    ) {
      throw nativeHttpsOwnerRefused();
    }
    if (frontendFailed) {
      throw nativeHttpsOwnerRefused();
    }
    startupStage = "endpoint-publication";
    endpointIdentity = await nativeHttpsWriteNew(join(root, "endpoint.json"), {
      version: 1,
      ownerGeneration,
      socket: socketPath,
      ...socketIdentity,
    });
    await opts.dependencies.afterEndpoint?.();
    if (frontendFailed) {
      throw nativeHttpsOwnerRefused();
    }
    state = "running";
    settleStartup();
    poolBootTimer = watchPoolBoot({
      binding,
      dependencies: opts.dependencies,
      serialize,
      running: () => state === "running",
      retire: failOwner,
    });
    process.on("SIGTERM", onSignal);
    process.on("SIGINT", onSignal);
    startupTimer = setTimeout(() => {
      void serialize(async () => {
        if (state === "running" && leases.size === 0) {
          await retire();
        }
      }).catch(() => {
        // Claims can precede their frontend lease. Unproven idle is retained.
        if (state === "closing") {
          void serialize(failOwner);
        }
      });
    }, opts.startupGraceMs ?? 30_000);
    await completed;
  } catch (error) {
    if (state === "starting") {
      try {
        const currentRoot = await lstat(root);
        if (
          currentRoot.dev === rootIdentity.dev &&
          currentRoot.ino === rootIdentity.ino
        ) {
          await recordNativeHttpsStartupFailure({
            configuration,
            configurationIdentity: configurationFile.identity,
            error: new NativeHttpsStartupError(startupStage, error),
          });
        }
      } catch {
        // Diagnostics never overwrite foreign state or change cleanup authority.
      }
    }
    await failOwner();
    throw nativeHttpsOwnerRefused();
  } finally {
    // A request queued during a failed startup is refused only after failOwner.
    settleStartup();
    if (startupTimer) {
      clearTimeout(startupTimer);
    }
    clearInterval(poolBootTimer);
    process.off("SIGTERM", onSignal);
    process.off("SIGINT", onSignal);
  }
}

/** Production entrypoint: exact compiled candidate and pinned native tools only. */
async function runPinnedNativeHttpsOwner(opts: {
  readonly configurationPath: string;
}): Promise<void> {
  const { bytes } = await nativeHttpsReadFile(opts.configurationPath);
  const value: unknown = JSON.parse(bytes.toString("utf8"));
  if (
    !(
      Bun.main.startsWith("/$bunfs/") && isNativeHttpsOwnerConfiguration(value)
    ) ||
    value.binding.frontend.binary !== process.execPath
  ) {
    throw nativeHttpsOwnerRefused();
  }
  const { binding } = value;
  for (const [path, hash] of [
    [binding.frontend.binary, binding.frontend.sha256],
    [binding.runtime.binary, binding.runtimeSha256],
    [binding.caddyBinary, binding.caddySha256],
  ] as const) {
    // The owner verifies what it executes from the file itself, never a cache.
    if ((await nativeHttpsExecutableSha256(path, { fresh: true })) !== hash) {
      throw nativeHttpsOwnerRefused();
    }
  }
  await serveNativeHttpsOwner({
    configurationPath: opts.configurationPath,
    dependencies: {
      start: (selected) =>
        startNativeProjectHttps({
          ...selected,
          direct: selected.pool.kind === "direct",
        }),
      verify: (selected, lease, phase, signal) =>
        verifyNativeHttpsLeaseGraph(
          selected,
          lease,
          phase,
          invokeNativeRuntime,
          { signal }
        ),
      ...(binding.pool.kind === "direct"
        ? {}
        : { poolBootEnded: readNativeHttpsPoolBootEnded }),
      verifyIdle: (selected, signal) =>
        verifyNativeHttpsOwnerIdle(selected, invokeNativeRuntime, { signal }),
    },
  });
}

/**
 * The last release retires the owner only with no durable hostname claim left.
 * The claims are read under the provider lease, so the read waits out a brief
 * holder like {@link verifyNativeHttpsLeaseGraph}.
 */
export async function verifyNativeHttpsOwnerIdle(
  binding: NativeHttpsOwnerBinding,
  invoke: typeof invokeNativeRuntime = invokeNativeRuntime,
  opts: { readonly signal?: AbortSignal; readonly busyWaitMs?: number } = {}
): Promise<void> {
  const claims = await withNativeProviderBusyWait({
    deadline: performance.now() + (opts.busyWaitMs ?? INSPECT_BUSY_WAIT_MS),
    signal: opts.signal,
    request: () =>
      invoke({
        runtime: binding.runtime,
        cwd: binding.runtime.home,
        args:
          binding.pool.kind === "direct"
            ? [
                "direct-vmm",
                "https",
                "claims",
                binding.pool.owner,
                binding.pool.bootId,
                "--json",
              ]
            : ["runtime", "publication-hostnames", "--json"],
        timeoutMs: 30_000,
        signal: opts.signal,
      }),
  });
  if (
    !isRecord(claims) ||
    claims.scope !== "durable-ownership-only" ||
    !Array.isArray(claims.claims) ||
    claims.claims.length !== 0
  ) {
    throw nativeHttpsOwnerRefused();
  }
}

export async function runNativeHttpsOwner(opts: {
  readonly configurationPath: string;
}): Promise<number> {
  try {
    await runPinnedNativeHttpsOwner(opts);
    return 0;
  } catch {
    process.stderr.write(
      "Shared native HTTPS owner failed; retained ownership requires inspection.\n"
    );
    return 1;
  }
}
