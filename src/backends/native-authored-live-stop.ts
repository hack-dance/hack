import { createHash } from "node:crypto";
import { lstat, unlink } from "node:fs/promises";
import { isRecord } from "../lib/guards.ts";
import {
  type HeldDirectory,
  hasCode,
  keys,
  readNativeComposeHostBootId,
  readPrivate,
  sameFile,
  synchronizeDirectories,
  writeExclusive,
} from "../lib/native-compose-private-state.ts";
import {
  type NativeAuthoredReceipt,
  nativeAuthoredReceiptBinding,
} from "./native-authored-graph-protocol.ts";
import {
  requestNativeHookStop,
  serveNativeHookStop,
} from "./native-authored-hook-stop.ts";
import {
  assertNativeAuthoredOriginalGroupAbsent,
  isCapturedNativeAuthoredProcess,
  type NativeAuthoredProcessIncarnation,
  type NativeAuthoredProcessRow,
  parseNativeAuthoredProcessIncarnation,
  readNativeAuthoredProcessCensus,
} from "./native-authored-process-incarnation.ts";
import {
  NativeAuthoredStopOwnerExitedError,
  NativeAuthoredStopUnavailableError,
} from "./native-authored-stop-errors.ts";

const LIMIT = 64 * 1024;
const SHA = /^[a-f0-9]{64}$/;
const RUN = /^[a-f0-9]{32}$/;
type Pin = {
  readonly path: string;
  readonly dev: number;
  readonly ino: number;
  readonly sha256: string;
};
export type NativeAuthoredLiveStop = {
  readonly retire: (cleaned: NativeAuthoredReceipt) => Promise<void>;
  readonly close: (force?: boolean) => Promise<void>;
  /**
   * Proves the original group absent and records it, within `remaining`
   * (HACK-2797: the census takes as long as the host needs, inside that budget).
   */
  readonly settled: (remaining: () => number) => Promise<void>;
};
type Store = {
  readonly scope: string;
  readonly path: string;
  readonly ready: string;
  readonly start: string;
  readonly source: string;
  readonly hookOwner: string;
  readonly hookStop: string;
  readonly blockers: readonly string[];
  readonly held: readonly HeldDirectory[];
  readonly check: () => Promise<void>;
};
type Record = {
  readonly version: 1 | 2;
  readonly original?: NativeAuthoredProcessIncarnation;
  readonly kind: "native-authored-live-stop";
  readonly mode: "no-host";
  readonly scope: string;
  readonly run: string;
  readonly ready: Pin;
  readonly start: Pin;
  readonly source: Pin;
  readonly port: number;
  readonly token: string;
};
function refused(): never {
  throw new Error(
    "Native live stop ownership is retained or unconfirmed; values omitted. No stop was replayed."
  );
}
function digest(text: string) {
  return createHash("sha256").update(text).digest("hex");
}
async function absent(path: string) {
  try {
    await lstat(path);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return;
    }
    throw error;
  }
  refused();
}
async function capture(path: string, limit = LIMIT) {
  const value = await readPrivate(path, limit);
  return {
    ...value,
    pin: {
      path,
      dev: value.info.dev,
      ino: value.info.ino,
      sha256: digest(value.text),
    },
  };
}
type Captured = Awaited<ReturnType<typeof capture>>;
async function unchanged(saved: Captured, limit = LIMIT) {
  const fresh = await readPrivate(saved.pin.path, limit);
  if (
    !sameFile(saved.info, fresh.info) ||
    saved.info.mtimeMs !== fresh.info.mtimeMs ||
    saved.info.ctimeMs !== fresh.info.ctimeMs ||
    saved.text !== fresh.text
  ) {
    refused();
  }
}
function pin(value: unknown, path: string): Pin {
  if (
    !(isRecord(value) && keys(value, "dev,ino,path,sha256")) ||
    value.path !== path ||
    typeof value.dev !== "number" ||
    !Number.isSafeInteger(value.dev) ||
    value.dev < 0 ||
    typeof value.ino !== "number" ||
    !Number.isSafeInteger(value.ino) ||
    value.ino < 1 ||
    typeof value.sha256 !== "string" ||
    value.sha256.length !== 64 ||
    !SHA.test(value.sha256)
  ) {
    return refused();
  }
  return { path, dev: value.dev, ino: value.ino, sha256: value.sha256 };
}
function parse(value: unknown, store: Store, run: string): Record {
  if (
    !(
      isRecord(value) &&
      keys(
        value,
        value.version === 2
          ? "kind,mode,original,port,ready,run,scope,source,start,token,version"
          : "kind,mode,port,ready,run,scope,source,start,token,version"
      )
    ) ||
    (value.version !== 1 && value.version !== 2) ||
    value.kind !== "native-authored-live-stop" ||
    value.mode !== "no-host" ||
    value.scope !== store.scope ||
    value.run !== run ||
    typeof value.port !== "number" ||
    !Number.isInteger(value.port) ||
    value.port < 1 ||
    value.port > 65_535 ||
    typeof value.token !== "string" ||
    value.token.length !== 64 ||
    !SHA.test(value.token)
  ) {
    return refused();
  }
  return {
    version: value.version,
    ...(value.version === 2
      ? { original: parseNativeAuthoredProcessIncarnation(value.original) }
      : {}),
    kind: "native-authored-live-stop",
    mode: "no-host",
    scope: store.scope,
    run,
    ready: pin(value.ready, store.ready),
    start: pin(value.start, store.start),
    source: pin(value.source, store.source),
    port: value.port,
    token: value.token,
  };
}
async function available(store: Store) {
  await store.check();
  for (const path of [...store.blockers, store.hookOwner, store.hookStop]) {
    await absent(path);
  }
  await store.check();
}

/** Private original-admission capability. The endpoint only asks its existing
 * foreground owner to stop; saved bytes never grant dead-owner cleanup authority. */
export async function publishNativeAuthoredLiveStop(input: {
  readonly store: Store;
  readonly run: string;
  readonly receipt: NativeAuthoredReceipt;
  readonly assertOwner: () => Promise<void>;
  readonly stop: () => Promise<boolean>;
  readonly original?: NativeAuthoredProcessIncarnation;
  readonly onRefusal?: (stage: "request" | "owner" | "stop") => void;
}): Promise<NativeAuthoredLiveStop> {
  const { run, receipt, assertOwner, stop, onRefusal } = input;
  const capturedOriginal = input.original;
  if (capturedOriginal && !isCapturedNativeAuthoredProcess(capturedOriginal)) {
    return refused();
  }
  const original =
    capturedOriginal === undefined
      ? undefined
      : parseNativeAuthoredProcessIncarnation(capturedOriginal);
  const store = {
    ...input.store,
    blockers: [...input.store.blockers],
    held: [...input.store.held],
  };
  if (
    run.length !== 32 ||
    !RUN.test(run) ||
    receipt.review.provenance.run !== run
  ) {
    return refused();
  }
  await available(store);
  await absent(store.path);
  await absent(`${store.path}.settled`);
  const ready = await capture(store.ready),
    start = await capture(store.start),
    source = await capture(store.source, 1024 * 1024);
  let selected: Captured | undefined;
  let active = false;
  let settlementAttempted = false;
  const assertFresh = async () => {
    if (!(active && selected)) {
      return refused();
    }
    await assertOwner();
    await available(store);
    await unchanged(ready);
    await unchanged(start);
    await unchanged(source, 1024 * 1024);
    await unchanged(selected);
    await assertOwner();
  };
  const endpoint = await serveNativeHookStop({
    run,
    stop,
    assertFresh,
    onRefusal,
  });
  try {
    const value: Record = {
      version: original ? 2 : 1,
      ...(original ? { original } : {}),
      kind: "native-authored-live-stop",
      mode: "no-host",
      scope: store.scope,
      run,
      ready: ready.pin,
      start: start.pin,
      source: source.pin,
      port: endpoint.port,
      token: endpoint.token,
    };
    const text = JSON.stringify(value);
    parse(value, store, run);
    await assertOwner();
    await available(store);
    await unchanged(ready);
    await unchanged(start);
    await unchanged(source, 1024 * 1024);
    const created = await writeExclusive(store.path, text);
    await synchronizeDirectories(store.held);
    selected = await capture(store.path);
    if (!sameFile(created, selected.info) || selected.text !== text) {
      return refused();
    }
    active = true;
    await assertFresh();
    return Object.freeze({
      close: endpoint.close,
      async settled(remaining: () => number) {
        if (!(original && selected)) {
          return;
        }
        if (settlementAttempted || !capturedOriginal) {
          return refused();
        }
        settlementAttempted = true;
        await assertNativeAuthoredOriginalGroupAbsent(
          capturedOriginal,
          remaining
        );
        await assertFresh();
        const text = JSON.stringify({
          version: 1,
          kind: "native-authored-original-settled",
          record: selected.pin,
          original,
        });
        const written = await writeExclusive(`${store.path}.settled`, text);
        await synchronizeDirectories(store.held);
        const proof = await capture(`${store.path}.settled`);
        if (!sameFile(written, proof.info) || proof.text !== text) {
          return refused();
        }
        await assertFresh();
      },
      async retire(cleaned: NativeAuthoredReceipt) {
        if (
          cleaned.phase !== "removed" ||
          Object.values(cleaned.resources).some(
            (resource) => resource.phase !== "removed"
          ) ||
          nativeAuthoredReceiptBinding(cleaned) !==
            nativeAuthoredReceiptBinding(receipt)
        ) {
          return refused();
        }
        // Retire this endpoint first: a failed unlink/sync still leaves the exact
        // start/ready/source attempt blocking another startup. Its original graph
        // must already have settled and authenticated Removed before this call.
        await assertFresh();
        if (original) {
          const proof = await readNativeAuthoredLiveStopRecovery({
            scope: store.scope,
            path: store.path,
            ready: store.ready,
            start: store.start,
            source: store.source,
            run,
          });
          if (!proof.settled) {
            return refused();
          }
          await assertFresh();
          const exact = await capture(`${store.path}.settled`);
          if (
            exact.info.dev !== proof.settled.dev ||
            exact.info.ino !== proof.settled.ino ||
            digest(exact.text) !== proof.settled.sha256
          ) {
            return refused();
          }
          await unlink(`${store.path}.settled`);
        }
        await assertFresh();
        await unlink(store.path);
        await synchronizeDirectories(store.held);
        active = false;
      },
    });
  } catch (error) {
    active = false;
    await endpoint.close(true);
    throw error;
  }
}

/**
 * Whether the stop owner process (`pid`, the recorded original's parent) has
 * exited. A no-host owner whose dispatched stop failed exits on its own, so
 * the requester waits for that while the owner is still present, within the
 * stop's own budget (and `waitMs`, for tests only). HACK-2797: a fixed 15 s
 * wait refused a slow but healthy owner on a loaded host. Observation only:
 * the recovery that follows proves the owner's absence again before any effect.
 */
export async function waitForNativeAuthoredStopOwnerExit(
  pid: number,
  remaining: () => number,
  signal: AbortSignal | undefined,
  waitMs = Number.POSITIVE_INFINITY
): Promise<boolean> {
  if (!Number.isSafeInteger(pid) || pid <= 1 || pid === process.pid) {
    return false;
  }
  const deadline = performance.now() + waitMs;
  while (!signal?.aborted && performance.now() < deadline) {
    try {
      process.kill(pid, 0);
    } catch (error) {
      if (hasCode(error, "ESRCH")) {
        return true;
      }
      return false;
    }
    try {
      remaining();
    } catch {
      return false;
    }
    await Bun.sleep(100);
  }
  return false;
}

/**
 * The recorded owner's current row, matched by PID, birth and UID so a reused
 * PID is never taken for it; null when it is gone. A census that cannot be
 * read is `unknown`.
 */
async function ownerRow(
  original: NativeAuthoredProcessIncarnation,
  timeoutMs: number
): Promise<NativeAuthoredProcessRow | null | "unknown"> {
  try {
    const rows = await readNativeAuthoredProcessCensus(timeoutMs, {
      interest: original,
    });
    return (
      rows.find(
        (row) =>
          row.pid === original.pid &&
          row.birth === original.birth &&
          row.uid === original.uid &&
          row.state !== "zombie"
      ) ?? null
    );
  } catch {
    return "unknown";
  }
}

/**
 * What a recovery found about the original graph owner of a ready run
 * (HACK-2775). `frontend-present`: the owner is still the child of the
 * frontend that recorded it, or nothing could be told, so nothing is awaited
 * and the recovery's own checks decide. `exited`: the exact owner is gone
 * (or belongs to an earlier host boot). `running`: the frontend is gone and
 * the exact owner was still running when the wait ended.
 */
export type NativeAuthoredLostFrontendOwner =
  | "frontend-present"
  | "exited"
  | "running";

/**
 * The recorded graph owner's view of its frontend now (HACK-2775, HACK-2780):
 * `frontend-present` (still the child of the recorded CLI), `lost` (alive and
 * reparented: the CLI is gone), `exited` (the exact owner is gone, or belongs
 * to an earlier host boot), or `unknown` (nothing could be told). Read-only.
 */
export async function nativeAuthoredOwnerFrontendState(
  original: NativeAuthoredProcessIncarnation,
  /** The caller's budget for the census (HACK-2797), in milliseconds. */
  timeoutMs: number
): Promise<"frontend-present" | "lost" | "exited" | "unknown"> {
  try {
    if (original.boot !== (await readNativeComposeHostBootId())) {
      return "exited";
    }
  } catch {
    return "unknown";
  }
  const row = await ownerRow(original, timeoutMs);
  if (row === "unknown") {
    return "unknown";
  }
  if (row === null) {
    return "exited";
  }
  return row.parent === original.parent ? "frontend-present" : "lost";
}

/**
 * Wait, bounded, for the graph owner of a run whose frontend is gone. Since
 * HACK-2775 such an owner stops the run with data retained by itself and then
 * exits; the dead-owner recovery can act only after that. A lost frontend is
 * told the way the owner tells it (`getppid`): the owner was reparented, which
 * also holds while the dead frontend is an unreaped zombie. The owner is
 * matched by boot, PID, birth and UID, never by a bare PID. Observation only:
 * the recovery proves the exact incarnation absent again before any effect.
 *
 * HACK-2797: the wait is bounded by `waitMs`, the caller's own budget, not a
 * fixed time, and each census takes as long as the host needs within it. A
 * census that cannot be read is no answer: before the owner is seen, the wait
 * reads again, at most {@link UNREAD_OWNER_READS} times in all, then decides
 * nothing (`frontend-present`), so a census that keeps refusing never stalls
 * the command.
 */
/** How many unreadable censuses a wait accepts before it has seen the owner. */
const UNREAD_OWNER_READS = 3;
export async function waitForNativeAuthoredLostFrontendOwner(opts: {
  readonly original: NativeAuthoredProcessIncarnation;
  readonly signal?: AbortSignal;
  readonly waitMs: number;
  /** Called once, when the wait starts. */
  readonly onWaiting?: () => void;
}): Promise<NativeAuthoredLostFrontendOwner> {
  if (!Number.isSafeInteger(opts.waitMs) || opts.waitMs < 1) {
    return "frontend-present";
  }
  const deadline = performance.now() + opts.waitMs;
  const left = () => Math.ceil(deadline - performance.now());
  let waiting = false;
  let unread = 0;
  while (true) {
    const state =
      left() < 1
        ? "unknown"
        : await nativeAuthoredOwnerFrontendState(opts.original, left());
    if (state === "exited") {
      return "exited";
    }
    if (
      !waiting &&
      (state === "frontend-present" ||
        (state === "unknown" && ++unread >= UNREAD_OWNER_READS))
    ) {
      return "frontend-present";
    }
    if (!waiting && state === "lost") {
      waiting = true;
      opts.onWaiting?.();
    }
    if (opts.signal?.aborted || left() < 1) {
      return waiting ? "running" : "frontend-present";
    }
    await Bun.sleep(250);
  }
}

/** Returns false only for a missing new-format record, allowing the unchanged
 * hook-owner client. Incomplete/malformed/foreign no-host records never fall back. */
export async function requestNativeAuthoredLiveStop(input: {
  readonly store: Store;
  readonly run: string;
  readonly remaining: () => number;
  readonly signal?: AbortSignal;
  readonly onStopping?: () => Promise<void>;
}): Promise<boolean> {
  const { run, remaining, signal } = input;
  const store = {
    ...input.store,
    blockers: [...input.store.blockers],
    held: [...input.store.held],
  };
  if (run.length !== 32 || !RUN.test(run)) {
    return refused();
  }
  let current: Captured;
  try {
    current = await capture(store.path);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return false;
    }
    throw error;
  }
  const value = parse(JSON.parse(current.text), store, run);
  const ready = await capture(store.ready),
    start = await capture(store.start),
    source = await capture(store.source, 1024 * 1024);
  for (const [expected, selected] of [
    [value.ready, ready],
    [value.start, start],
    [value.source, source],
  ] as const) {
    if (JSON.stringify(expected) !== JSON.stringify(selected.pin)) {
      return refused();
    }
  }
  remaining();
  await available(store);
  await unchanged(ready);
  await unchanged(start);
  await unchanged(source, 1024 * 1024);
  await unchanged(current);
  await available(store);
  remaining();
  if (input.onStopping) {
    await input.onStopping();
    await available(store);
    await unchanged(ready);
    await unchanged(start);
    await unchanged(source, 1024 * 1024);
    await unchanged(current);
    await available(store);
  }
  try {
    await requestNativeHookStop({
      run,
      port: value.port,
      token: value.token,
      timeoutMs: remaining(),
      signal,
    });
  } catch (error) {
    // HACK-2715 review round 2: a dispatched stop whose cleanup could not remove
    // the run (its pool stopped under it) ends with the owner exiting. Wait,
    // bounded, for the recorded owner process to go, so the caller can run the
    // dead-owner recovery in the same command instead of reporting "unconfirmed".
    if (
      error instanceof NativeAuthoredStopUnavailableError ||
      signal?.aborted ||
      value.original === undefined ||
      !(await waitForNativeAuthoredStopOwnerExit(
        value.original.parent,
        remaining,
        signal
      ))
    ) {
      throw error;
    }
    throw new NativeAuthoredStopOwnerExitedError();
  }
  remaining();
  await available(store);
  for (const path of [store.path, store.ready, store.start, store.source]) {
    await absent(path);
  }
  await store.check();
  return true;
}

export type NativeAuthoredLiveStopRecovery = {
  readonly identity: {
    readonly dev: number;
    readonly ino: number;
    readonly sha256: string;
  };
  readonly original: NativeAuthoredProcessIncarnation;
  readonly settled: {
    readonly dev: number;
    readonly ino: number;
    readonly sha256: string;
  } | null;
};
/** Read-only selection. Neither this record nor its settlement observation is a
 * recovery permit; the existing recovered mutation owner must recheck census,
 * graph, source and file identities around every effect and retirement. */
export async function readNativeAuthoredLiveStopRecovery(opts: {
  readonly scope: string;
  readonly path: string;
  readonly ready: string;
  readonly start: string;
  readonly source: string;
  readonly run: string;
}): Promise<NativeAuthoredLiveStopRecovery> {
  const current = await capture(opts.path);
  const value = parse(
    JSON.parse(current.text),
    {
      ...opts,
      hookOwner: "",
      hookStop: "",
      blockers: [],
      held: [],
      check: async () => undefined,
    },
    opts.run
  );
  if (value.version !== 2 || !value.original) {
    return refused();
  }
  for (const [expected, path, limit] of [
    [value.ready, opts.ready, LIMIT],
    [value.start, opts.start, LIMIT],
    [value.source, opts.source, 1024 * 1024],
  ] as const) {
    const selected = await capture(path, limit);
    if (JSON.stringify(expected) !== JSON.stringify(selected.pin)) {
      return refused();
    }
  }
  let settled: NativeAuthoredLiveStopRecovery["settled"] = null;
  try {
    const proof = await capture(`${opts.path}.settled`);
    if (
      proof.text !==
      JSON.stringify({
        version: 1,
        kind: "native-authored-original-settled",
        record: current.pin,
        original: value.original,
      })
    ) {
      return refused();
    }
    settled = {
      dev: proof.info.dev,
      ino: proof.info.ino,
      sha256: digest(proof.text),
    };
  } catch (error) {
    if (!hasCode(error, "ENOENT")) {
      throw error;
    }
  }
  await unchanged(current);
  return {
    identity: {
      dev: current.info.dev,
      ino: current.info.ino,
      sha256: digest(current.text),
    },
    original: value.original,
    settled,
  };
}
