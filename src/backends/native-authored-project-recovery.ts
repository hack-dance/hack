import { createHash } from "node:crypto";
import { constants } from "node:fs";
import { link, lstat, open, rename, unlink } from "node:fs/promises";
import { join } from "node:path";
import { isRecord } from "../lib/guards.ts";
import {
  createNativeComposePrivateMutationLock,
  hasCode,
  keys,
  type NativeComposeInterruptedLockSelection,
  type NativeComposeMutationLease,
  parseNativeComposeInterruptedLockSelection,
  readPrivate,
  sameFile,
  synchronizeDirectories,
  writeExclusive,
} from "../lib/native-compose-private-state.ts";
import {
  type NativeAuthoredReceipt,
  parseNativeAuthoredSnapshot,
} from "./native-authored-graph-protocol.ts";
import {
  type NativeAuthoredLiveStopRecovery,
  readNativeAuthoredLiveStopRecovery,
  waitForNativeAuthoredLostFrontendOwner,
} from "./native-authored-live-stop.ts";
import {
  assertNativeAuthoredProcessQuiescent,
  assertNativeAuthoredProcessRuntime,
  parseNativeAuthoredProcessIncarnation,
} from "./native-authored-process-incarnation.ts";
import {
  type NativeAuthoredProjectRunScope,
  type NativeAuthoredProjectRunSelection,
  type NativeAuthoredProjectStartSelection,
  parseNativeAuthoredProjectRunSelection,
  parseNativeAuthoredProjectStartSelection,
  withNativeAuthoredProjectRecoveryStorage,
} from "./native-authored-project-run.ts";
import {
  type NativeAuthoredRecoveryResult,
  type NativeAuthoredRecoverySelection,
  parseNativeAuthoredRecoveryResult,
  parseNativeAuthoredRecoverySelection,
} from "./native-authored-recovery-protocol.ts";
import { NativeAuthoredStopOwnerStillStoppingError } from "./native-authored-stop-errors.ts";
import {
  invokeNativeRuntime,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";

const LIMIT = 64 * 1024;
const HASH = /^[a-f0-9]{64}$/;
const PHASES = [
  "prepared",
  "native-removed",
  "ready-retirement",
  "ready-retired",
  "start-retirement",
  "start-retired",
  "source-retirement",
  "source-retired",
  "admission-retirement",
  "complete",
] as const;
type Phase = (typeof PHASES)[number];
type Identity = NativeAuthoredProjectRunSelection["identity"];
type IntentFields = {
  readonly kind: "native-authored-project-recovery";
  readonly phase: Phase;
  readonly ready: NativeAuthoredProjectRunSelection | null;
  readonly start: NativeAuthoredProjectStartSelection;
  readonly source: Identity;
  readonly admission: NativeComposeInterruptedLockSelection;
  readonly native: NativeAuthoredRecoverySelection;
  readonly lease: NativeComposeInterruptedLockSelection;
  readonly mutation: NativeComposeInterruptedLockSelection;
  readonly lease_releasing: boolean;
  readonly mutation_releasing: boolean;
  readonly next_lease: NativeComposeInterruptedLockSelection | null;
  readonly next_mutation: NativeComposeInterruptedLockSelection | null;
};
type IntentKind =
  | {
      readonly version: 1;
      readonly live_stop?: never;
      readonly live_stop_retiring?: never;
      readonly live_stop_retired?: never;
    }
  | {
      readonly version: 2;
      readonly live_stop: NativeAuthoredLiveStopRecovery;
      readonly live_stop_retiring: boolean;
      readonly live_stop_retired: boolean;
    }
  | {
      readonly version: 3;
      readonly admission_held: boolean;
      readonly admission_releasing: boolean;
    };
type Intent = IntentFields & IntentKind;
function selectedIntentKind(opts: {
  readonly ready: NativeAuthoredProjectRunSelection | null;
  readonly liveStop: NativeAuthoredLiveStopRecovery | null;
  readonly held?: NativeComposeMutationLease;
}): IntentKind {
  if (!opts.ready) {
    return {
      version: 3,
      admission_held: opts.held !== undefined,
      admission_releasing: false,
    };
  }
  if (opts.liveStop) {
    return {
      version: 2,
      live_stop: opts.liveStop,
      live_stop_retiring: false,
      live_stop_retired: false,
    };
  }
  return { version: 1 };
}
type Store = Parameters<
  Parameters<typeof withNativeAuthoredProjectRecoveryStorage>[1]
>[0];
type Saved = { readonly record: Intent; readonly identity: Identity };
function refused(): never {
  throw new Error(
    "Native frontend recovery is retained or changed; run hack ps to inspect the selected attempt. Values omitted. No startup was replayed."
  );
}
function hash(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}
function copyIdentity(value: unknown): Identity {
  if (
    !(isRecord(value) && keys(value, "dev,ino,sha256")) ||
    typeof value.dev !== "number" ||
    !Number.isSafeInteger(value.dev) ||
    value.dev < 0 ||
    typeof value.ino !== "number" ||
    !Number.isSafeInteger(value.ino) ||
    value.ino < 1 ||
    typeof value.sha256 !== "string" ||
    !HASH.test(value.sha256)
  ) {
    return refused();
  }
  return { dev: value.dev, ino: value.ino, sha256: value.sha256 };
}
function freeze<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const item of Object.values(value)) {
      freeze(item);
    }
    Object.freeze(value);
  }
  return value;
}
function intentKeys(version: unknown): string {
  if (version === 3) {
    return "admission,admission_held,admission_releasing,kind,lease,lease_releasing,mutation,mutation_releasing,native,next_lease,next_mutation,phase,ready,source,start,version";
  }
  if (version === 2) {
    return "admission,kind,lease,lease_releasing,live_stop,live_stop_retired,live_stop_retiring,mutation,mutation_releasing,native,next_lease,next_mutation,phase,ready,source,start,version";
  }
  return "admission,kind,lease,lease_releasing,mutation,mutation_releasing,native,next_lease,next_mutation,phase,ready,source,start,version";
}
function parseIntentKind(
  value: Record<string, unknown>,
  admission: NativeComposeInterruptedLockSelection
): IntentKind {
  if (value.version === 2) {
    const stop = value.live_stop;
    if (
      !(isRecord(stop) && keys(stop, "identity,original,settled")) ||
      typeof value.live_stop_retiring !== "boolean" ||
      typeof value.live_stop_retired !== "boolean" ||
      (value.live_stop_retired && !value.live_stop_retiring)
    ) {
      return refused();
    }
    const original = parseNativeAuthoredProcessIncarnation(stop.original);
    if (
      original.boot !== admission.owner.bootId ||
      original.parent !== admission.owner.pid ||
      original.uid !== admission.owner.uid
    ) {
      return refused();
    }
    return {
      version: 2 as const,
      live_stop: {
        identity: copyIdentity(stop.identity),
        original,
        settled: stop.settled === null ? null : copyIdentity(stop.settled),
      },
      live_stop_retiring: value.live_stop_retiring,
      live_stop_retired: value.live_stop_retired,
    };
  }
  if (value.version === 3) {
    if (
      typeof value.admission_held !== "boolean" ||
      typeof value.admission_releasing !== "boolean" ||
      (value.admission_releasing &&
        (!value.admission_held || PHASES.indexOf(value.phase as Phase) < 8))
    ) {
      return refused();
    }
    return {
      version: 3 as const,
      admission_held: value.admission_held,
      admission_releasing: value.admission_releasing,
    };
  }
  return { version: 1 };
}
function parseIntent(value: unknown): Intent {
  if (
    !(isRecord(value) && keys(value, intentKeys(value.version))) ||
    (value.version !== 1 && value.version !== 2 && value.version !== 3) ||
    value.kind !== "native-authored-project-recovery" ||
    typeof value.phase !== "string" ||
    !PHASES.includes(value.phase as Phase) ||
    typeof value.lease_releasing !== "boolean" ||
    typeof value.mutation_releasing !== "boolean"
  ) {
    return refused();
  }
  const ready =
    value.version === 3 && value.ready === null
      ? null
      : parseNativeAuthoredProjectRunSelection(value.ready);
  const start = parseNativeAuthoredProjectStartSelection(value.start);
  const admission = parseNativeComposeInterruptedLockSelection(value.admission);
  const lease = parseNativeComposeInterruptedLockSelection(value.lease);
  const mutation = parseNativeComposeInterruptedLockSelection(value.mutation);
  const nextLease =
    value.next_lease === null
      ? null
      : parseNativeComposeInterruptedLockSelection(value.next_lease);
  const nextMutation =
    value.next_mutation === null
      ? null
      : parseNativeComposeInterruptedLockSelection(value.next_mutation);
  if (
    (value.version === 3 && ready !== null) ||
    (ready &&
      JSON.stringify(start.record.review) !==
        JSON.stringify(ready.record.receipt.review)) ||
    lease.owner.bootId !== admission.owner.bootId ||
    mutation.owner.bootId !== admission.owner.bootId ||
    (nextLease !== null && nextLease.owner.bootId !== admission.owner.bootId) ||
    (nextMutation !== null &&
      nextMutation.owner.bootId !== admission.owner.bootId)
  ) {
    return refused();
  }
  const extra = parseIntentKind(value, admission);
  return freeze({
    ...extra,
    kind: "native-authored-project-recovery",
    phase: value.phase as Phase,
    ready,
    start,
    source: copyIdentity(value.source),
    admission,
    native: parseNativeAuthoredRecoverySelection({
      value: value.native,
      ...(ready
        ? { admitted: ready.record.receipt }
        : { start: start.record.review }),
    }),
    lease,
    mutation,
    lease_releasing: value.lease_releasing,
    mutation_releasing: value.mutation_releasing,
    next_lease: nextLease,
    next_mutation: nextMutation,
  });
}
function rank(record: Intent): number {
  return PHASES.indexOf(record.phase);
}
function phaseAt(index: number): Phase {
  return PHASES[index] ?? refused();
}
async function absent(path: string): Promise<boolean> {
  try {
    await lstat(path);
    return false;
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return true;
    }
    throw error;
  }
}
function intentPath(store: Store) {
  return `${store.ready}.recovery.json`;
}
function pendingPath(store: Store) {
  return `${intentPath(store)}.pending`;
}
async function linkedArchive(
  store: Store,
  archive: string,
  expected: Identity
): Promise<void> {
  const file = await open(
    intentPath(store),
    constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK
  );
  try {
    const before = await file.stat();
    if (
      !before.isFile() ||
      before.uid !== process.getuid?.() ||
      (before.mode & 0o777) !== 0o600 ||
      before.nlink !== 2 ||
      before.size < 1 ||
      before.size > LIMIT ||
      !sameFile(before, expected)
    ) {
      return refused();
    }
    const bytes = Buffer.alloc(before.size + 1);
    const { bytesRead } = await file.read(bytes, 0, bytes.length, 0);
    const after = await file.stat();
    const original = await lstat(intentPath(store));
    const copied = await lstat(archive);
    if (
      bytesRead !== before.size ||
      !sameFile(after, before) ||
      after.size !== before.size ||
      after.mtimeMs !== before.mtimeMs ||
      after.ctimeMs !== before.ctimeMs ||
      !sameFile(original, before) ||
      !sameFile(copied, before) ||
      original.nlink !== 2 ||
      copied.nlink !== 2 ||
      createHash("sha256")
        .update(bytes.subarray(0, bytesRead))
        .digest("hex") !== expected.sha256
    ) {
      return refused();
    }
  } finally {
    await file.close();
  }
}
async function readIntent(store: Store): Promise<Saved | null> {
  if (!(await absent(pendingPath(store)))) {
    return refused();
  }
  let read: Awaited<ReturnType<typeof readPrivate>>;
  try {
    read = await readPrivate(intentPath(store), LIMIT);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return null;
    }
    throw error;
  }
  const value: unknown = JSON.parse(read.text);
  if (
    !(isRecord(value) && keys(value, "record,scope")) ||
    value.scope !== store.scope
  ) {
    return refused();
  }
  return {
    record: parseIntent(value.record),
    identity: {
      dev: read.info.dev,
      ino: read.info.ino,
      sha256: hash(read.text),
    },
  };
}
type PublicationGuard = Pick<
  NativeComposeMutationLease,
  "assertHeld" | "assertActive"
>;
async function publishIntent(opts: {
  readonly store: Store;
  readonly previous: Saved | null;
  readonly record: Intent;
  readonly guard: PublicationGuard;
  readonly other?: PublicationGuard;
}): Promise<Saved> {
  const { store, previous, guard, other } = opts;
  const record = parseIntent(opts.record);
  const text = JSON.stringify({ scope: store.scope, record });
  if (Buffer.byteLength(text) > LIMIT) {
    return refused();
  }
  await guard.assertHeld();
  await other?.assertHeld();
  await store.check();
  if (JSON.stringify(await readIntent(store)) !== JSON.stringify(previous)) {
    return refused();
  }
  const info = await writeExclusive(pendingPath(store), text);
  await guard.assertHeld();
  await other?.assertHeld();
  await store.check();
  const pending = await readPrivate(pendingPath(store), LIMIT);
  if (!sameFile(pending.info, info) || pending.text !== text) {
    return refused();
  }
  if (previous) {
    const old = await readPrivate(intentPath(store), LIMIT);
    if (
      !sameFile(old.info, previous.identity) ||
      hash(old.text) !== previous.identity.sha256
    ) {
      return refused();
    }
    guard.assertActive();
    other?.assertActive();
    await rename(pendingPath(store), intentPath(store));
  } else {
    guard.assertActive();
    other?.assertActive();
    await link(pendingPath(store), intentPath(store));
    await linkedArchive(store, pendingPath(store), {
      dev: info.dev,
      ino: info.ino,
      sha256: hash(text),
    });
    guard.assertActive();
    other?.assertActive();
    await unlink(pendingPath(store));
  }
  await synchronizeDirectories(store.held);
  const saved = await readIntent(store);
  if (!saved || JSON.stringify(saved.record) !== JSON.stringify(record)) {
    return refused();
  }
  return saved;
}
function lock(store: Store, path: string, recoveryPath: string) {
  return createNativeComposePrivateMutationLock({
    lockPath: path,
    recoveryPath,
    parent: store.root,
    check: store.check,
  });
}
async function expectedFile(
  path: string,
  expected: Identity,
  optional: boolean
): Promise<boolean> {
  const read = await readPrivate(path, 1024 * 1024).catch((error: unknown) => {
    if (optional && hasCode(error, "ENOENT")) {
      return undefined;
    }
    throw error;
  });
  if (read === undefined) {
    return false;
  }
  if (!sameFile(read.info, expected) || hash(read.text) !== expected.sha256) {
    return refused();
  }
  return true;
}
async function selectLiveStop(opts: {
  readonly store: Store;
  readonly ready: NativeAuthoredProjectRunSelection;
  readonly admission: NativeComposeInterruptedLockSelection;
  readonly runtime: NativeRuntimeSelection;
  readonly remaining: () => number;
}): Promise<NativeAuthoredLiveStopRecovery | null> {
  const { store, ready, admission, runtime, remaining } = opts;
  if (await absent(store.liveStop)) {
    return null;
  }
  const run = ready.record.receipt.review.provenance.run;
  const selected = await readNativeAuthoredLiveStopRecovery({
    scope: store.scope,
    path: store.liveStop,
    ready: store.ready,
    start: store.start,
    source: store.sourcePath(run),
    run,
  });
  if (
    selected.original.parent !== admission.owner.pid ||
    selected.original.boot !== admission.owner.bootId ||
    selected.original.uid !== admission.owner.uid
  ) {
    return refused();
  }
  await assertNativeAuthoredProcessRuntime(selected.original, runtime.binary);
  await assertNativeAuthoredProcessQuiescent(selected.original, remaining);
  return selected;
}

async function stopBindings(
  store: Store,
  record: Intent,
  remaining: () => number
): Promise<void> {
  if (record.version === 2) {
    await assertNativeAuthoredProcessQuiescent(
      record.live_stop.original,
      remaining
    );
    if (record.live_stop_retired) {
      if (
        !(
          (await absent(store.liveStop)) &&
          (await absent(`${store.liveStop}.settled`))
        )
      ) {
        return refused();
      }
    } else {
      await expectedFile(
        store.liveStop,
        record.live_stop.identity,
        record.live_stop_retiring
      );
      if (record.live_stop.settled) {
        await expectedFile(
          `${store.liveStop}.settled`,
          record.live_stop.settled,
          record.live_stop_retiring
        );
      } else if (!(await absent(`${store.liveStop}.settled`))) {
        return refused();
      }
    }
  } else if (!(await absent(store.liveStop))) {
    return refused();
  }
}
async function bindings(
  store: Store,
  record: Intent,
  remaining: () => number,
  held?: NativeComposeMutationLease
): Promise<void> {
  await stopBindings(store, record, remaining);
  if (record.version === 3) {
    if (!(await absent(`${store.liveStop}.settled`))) {
      return refused();
    }
    await store.assertPreReadyHosts(record.native.run);
  }
  const phase = rank(record);
  for (const [path, expected, retirement] of [
    [store.ready, record.ready?.identity ?? null, 2],
    [store.start, record.start.identity, 4],
    [store.sourcePath(record.native.run), record.source, 6],
  ] as const) {
    if (phase > retirement || expected === null) {
      if (!(await absent(path))) {
        return refused();
      }
    } else {
      await expectedFile(path, expected, phase === retirement);
    }
  }
  await admissionBinding(store, record, held);
}

async function admissionBinding(
  store: Store,
  record: Intent,
  held?: NativeComposeMutationLease
): Promise<void> {
  const phase = rank(record);
  if (held) {
    await held.assertHeld();
    if (
      record.version !== 3 ||
      !record.admission_held ||
      JSON.stringify(held.selection) !== JSON.stringify(record.admission)
    ) {
      return refused();
    }
  } else if (phase < 8) {
    const selected = await lock(
      store,
      store.admission,
      `${store.admission}.verification`
    ).selectInterruptedLock();
    if (JSON.stringify(selected) !== JSON.stringify(record.admission)) {
      return refused();
    }
  } else if (phase >= 8) {
    const missing = await absent(store.admission);
    if (phase === 9 && !missing) {
      return refused();
    }
    if (
      missing &&
      record.version === 3 &&
      record.admission_held &&
      !record.admission_releasing
    ) {
      return refused();
    }
  }
}

type Retirement = {
  readonly record: () => Intent;
  readonly commit: (record: Intent) => Promise<void>;
  readonly check: () => Promise<void>;
  readonly active: () => undefined;
  readonly inspect: () => Promise<NativeAuthoredReceipt>;
};
async function retireFiles(
  store: Store,
  retirement: Retirement
): Promise<void> {
  const selected = retirement.record();
  for (const [path, expected, phase] of [
    [store.ready, selected.ready?.identity ?? null, 2],
    [store.start, selected.start.identity, 4],
    [store.sourcePath(selected.native.run), selected.source, 6],
  ] as const) {
    if (rank(retirement.record()) < phase) {
      await retirement.commit({
        ...retirement.record(),
        phase: phaseAt(phase),
      });
    }
    if (rank(retirement.record()) !== phase) {
      continue;
    }
    await retirement.inspect();
    await retirement.check();
    if (expected !== null && (await expectedFile(path, expected, true))) {
      retirement.active();
      await unlink(path);
      await synchronizeDirectories(store.held);
    }
    if (!(await absent(path))) {
      return refused();
    }
    await retirement.commit({
      ...retirement.record(),
      phase: phaseAt(phase + 1),
    });
  }
}
async function retireLiveStop(
  store: Store,
  retirement: Retirement,
  remaining: () => number
): Promise<void> {
  const current = retirement.record();
  if (current.version !== 2) {
    return;
  }
  if (!current.live_stop_retiring) {
    await retirement.commit({ ...current, live_stop_retiring: true });
  }
  const pending = retirement.record();
  if (pending.version !== 2) {
    return refused();
  }
  if (pending.live_stop_retired) {
    return;
  }
  await retirement.inspect();
  for (const [path, identity] of [
    [`${store.liveStop}.settled`, pending.live_stop.settled],
    [store.liveStop, pending.live_stop.identity],
  ] as const) {
    await retirement.check();
    await bindings(store, retirement.record(), remaining);
    if (identity && (await expectedFile(path, identity, true))) {
      retirement.active();
      await unlink(path);
      await synchronizeDirectories(store.held);
    }
  }
  await retirement.check();
  await bindings(store, retirement.record(), remaining);
  await retirement.commit({ ...pending, live_stop_retired: true });
}
async function retireAdmission(
  store: Store,
  retirement: Retirement,
  lease: NativeComposeMutationLease,
  held?: NativeComposeMutationLease
): Promise<void> {
  if (rank(retirement.record()) < 8) {
    await retirement.commit({
      ...retirement.record(),
      phase: "admission-retirement",
    });
  }
  if (rank(retirement.record()) !== 8) {
    return;
  }
  await retirement.inspect();
  await retirement.check();
  if (held) {
    const selected = retirement.record();
    if (
      selected.version !== 3 ||
      !selected.admission_held ||
      JSON.stringify(selected.admission) !== JSON.stringify(held.selection)
    ) {
      return refused();
    }
    await held.assertHeld();
    await retirement.commit({ ...selected, admission_releasing: true });
    return;
  }
  if (!(await absent(store.admission))) {
    const selected = retirement.record();
    if (
      selected.version === 3 &&
      selected.admission_held &&
      !selected.admission_releasing
    ) {
      // A crashed fresh holder is now an interrupted selection. Prove that
      // exact dead owner before recording permission to retire its admission.
      const interrupted = await lock(
        store,
        store.admission,
        `${store.admission}.verification`
      ).selectInterruptedLock();
      if (JSON.stringify(interrupted) !== JSON.stringify(selected.admission)) {
        return refused();
      }
      await retirement.commit({ ...selected, admission_releasing: true });
    }
    await lock(
      store,
      store.admission,
      store.recovery
    ).retireSelectedUnderRecoveryLease({
      selected: retirement.record().admission,
      lease,
      allowOwnerAbsent: true,
    });
  }
  await retirement.check();
  if (!(await absent(store.admission))) {
    return refused();
  }
  await retirement.commit({ ...retirement.record(), phase: "complete" });
}

/** Explicit stored-generation cleanup only. No compilation, value acquisition,
 * serve, allocation or automatic startup takeover exists in this owner. */
type RecoveryOptions = {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly runtime: NativeRuntimeSelection;
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
  /** Exact public native-request seam for isolated owner tests. */
  readonly request?: typeof invokeNativeRuntime;
  /**
   * Announces the bounded wait for a graph owner that is stopping its run by
   * itself because its frontend was lost (HACK-2775). Advisory only.
   */
  readonly onOwnerStopping?: () => void;
  /** Test seam for that wait; the CLI always uses the real one. */
  readonly awaitLostFrontendOwner?: typeof waitForNativeAuthoredLostFrontendOwner;
};

/**
 * Before a recovery of a ready run takes any lock or starts its own budget
 * (HACK-2775): when the frontend that recorded its graph owner is gone, that
 * owner stops the run with data retained by itself and then exits. Wait,
 * bounded, for that exit, so the recovery that follows finds a dead owner
 * instead of refusing a live one. Read-only; every selection is made again
 * under the recovery's locks, and a record that cannot be read here (none
 * saved, a recovery already in progress, a hook project) is left to them.
 */
async function awaitLostFrontendOwner(opts: RecoveryOptions): Promise<void> {
  const original = await withNativeAuthoredProjectRecoveryStorage(
    opts.scope,
    async (store) => {
      try {
        if (
          (await readIntent(store)) ||
          (await absent(store.ready)) ||
          (await absent(store.liveStop))
        ) {
          return;
        }
        const ready = await store.readReady();
        const run = ready.record.receipt.review.provenance.run;
        return (
          await readNativeAuthoredLiveStopRecovery({
            scope: store.scope,
            path: store.liveStop,
            ready: store.ready,
            start: store.start,
            source: store.sourcePath(run),
            run,
          })
        ).original;
      } catch {
        return;
      }
    }
  );
  if (!original) {
    return;
  }
  const found = await (
    opts.awaitLostFrontendOwner ?? waitForNativeAuthoredLostFrontendOwner
  )({
    original,
    signal: opts.signal,
    // HACK-2797: as long as the recovery's own budget, which starts after it.
    waitMs: opts.timeoutMs,
    onWaiting: opts.onOwnerStopping,
  });
  if (found === "running") {
    // An interrupted wait ends here too; the caller reports the interruption.
    throw new NativeAuthoredStopOwnerStillStoppingError();
  }
}
async function selectInitialIntent(opts: {
  readonly store: Store;
  readonly held?: NativeComposeMutationLease;
  readonly runtime: NativeRuntimeSelection;
  readonly remaining: () => number;
  readonly request: typeof invokeNativeRuntime;
  readonly signal?: AbortSignal;
  readonly lease: NativeComposeMutationLease;
  readonly mutationLease: NativeComposeMutationLease;
}): Promise<Intent> {
  const {
    store,
    held,
    runtime,
    remaining,
    request,
    signal,
    lease,
    mutationLease,
  } = opts;
  const ready = (await absent(store.ready)) ? null : await store.readReady();
  const start = await store.readStart();
  if (held && ready) {
    return refused();
  }
  const run = start.record.review.provenance.run;
  const source = await store.readSource(run);
  const admission =
    held?.selection ??
    (await lock(
      store,
      store.admission,
      `${store.admission}.verification`
    ).selectInterruptedLock());
  const liveStop = ready
    ? await selectLiveStop({
        store,
        ready,
        admission,
        runtime,
        remaining,
      })
    : null;
  if (!ready) {
    if (
      !(
        (await absent(store.liveStop)) &&
        (await absent(`${store.liveStop}.settled`))
      )
    ) {
      return refused();
    }
    await store.assertPreReadyHosts(run);
  }
  const native = parseNativeAuthoredRecoverySelection({
    value: await request({
      runtime,
      cwd: store.projectRoot,
      args: [
        "graph",
        "native",
        "recovery-selection",
        "--run-id",
        run,
        "--json",
      ],
      timeoutMs: remaining(),
      signal,
      boundNativeAuthoredRecoveryDrain: "selection",
    }),
    ...(ready
      ? { admitted: ready.record.receipt }
      : { start: start.record.review }),
  });
  remaining();
  return {
    ...selectedIntentKind({ ready, liveStop, held }),
    kind: "native-authored-project-recovery",
    phase: "prepared",
    ready,
    start,
    source,
    admission,
    native,
    lease: lease.selection,
    mutation: mutationLease.selection,
    lease_releasing: false,
    mutation_releasing: false,
    next_lease: null,
    next_mutation: null,
  };
}

export async function recoverNativeAuthoredProject(
  opts: RecoveryOptions
): Promise<NativeAuthoredRecoveryResult> {
  if (opts.signal?.aborted) {
    return refused();
  }
  await awaitLostFrontendOwner(opts);
  return await recoverUsing(opts);
}
async function recoverUsing(
  opts: RecoveryOptions,
  held?: NativeComposeMutationLease
): Promise<NativeAuthoredRecoveryResult> {
  const runtime = { ...opts.runtime };
  const timeoutMs = opts.timeoutMs;
  const signal = opts.signal;
  const request = opts.request ?? invokeNativeRuntime;
  if (
    !Number.isSafeInteger(timeoutMs) ||
    timeoutMs < 1 ||
    timeoutMs > 300_000 ||
    signal?.aborted ||
    runtime.home !== opts.scope.nativeHome
  ) {
    return refused();
  }
  const deadline = performance.now() + timeoutMs;
  const remaining = () => {
    const value = Math.floor(deadline - performance.now());
    if (value < 1 || signal?.aborted) {
      return refused();
    }
    return value;
  };
  return await withNativeAuthoredProjectRecoveryStorage(
    opts.scope,
    async (store) => {
      let saved = await readIntent(store);
      if (
        !(saved || held) &&
        (await absent(store.ready)) &&
        (await absent(store.admission))
      ) {
        // A fresh recovery admission uses the established verification guard;
        // the ordinary guard is the recovery lock we are about to hold.
        const admission = lock(
          store,
          store.admission,
          `${store.admission}.verification`
        );
        await admission.withFreshRecoveryLock(
          {
            release: async (lease) => {
              const current = await readIntent(store);
              if (
                current &&
                (current.record.version !== 3 ||
                  !current.record.admission_held ||
                  !current.record.admission_releasing ||
                  JSON.stringify(current.record.admission) !==
                    JSON.stringify(lease.selection))
              ) {
                // Keep the exact lease if its durable release is unconfirmed.
                return refused();
              }
            },
          },
          async (lease) =>
            await recoverUsing({ ...opts, timeoutMs: remaining() }, lease)
        );
        // The release marker permits absence only after the actual held lease
        // has gone. Resume the same intent to commit completion under its locks.
        return await recoverUsing({ ...opts, timeoutMs: remaining() });
      }
      if (saved?.record.version === 1 && !(await absent(store.liveStop))) {
        return refused();
      }
      const record = () => saved?.record ?? refused();
      const update = async (
        value: Intent,
        guard: PublicationGuard,
        other?: PublicationGuard
      ) => {
        saved = await publishIntent({
          store,
          previous: saved,
          record: value,
          guard,
          other,
        });
      };
      const recovery = lock(
        store,
        store.recovery,
        `${store.recovery}.recovery`
      );
      const primaryRun = async (lease: NativeComposeMutationLease) => {
        const check = async () => {
          await lease.assertHeld();
          await store.check();
          const current = await readIntent(store);
          if (JSON.stringify(current) !== JSON.stringify(saved)) {
            return refused();
          }
        };
        const commit = (value: Intent, mutation?: NativeComposeMutationLease) =>
          update(value, lease, mutation);
        const mutation = lock(
          store,
          store.mutation,
          `${store.mutation}.recovery`
        );
        const mutationRun = async (
          mutationLease: NativeComposeMutationLease
        ): Promise<NativeAuthoredRecoveryResult> => {
          const both = async () => {
            remaining();
            await check();
            await mutationLease.assertHeld();
            await held?.assertHeld();
            if (saved?.record.version === 2) {
              await assertNativeAuthoredProcessRuntime(
                saved.record.live_stop.original,
                runtime.binary
              );
              await assertNativeAuthoredProcessQuiescent(
                saved.record.live_stop.original,
                remaining
              );
              remaining();
              await check();
              await mutationLease.assertHeld();
            }
          };
          {
            if (saved) {
              await commit(
                {
                  ...saved.record,
                  lease: lease.selection,
                  mutation: mutationLease.selection,
                  lease_releasing: false,
                  mutation_releasing: false,
                  next_lease: null,
                  next_mutation: null,
                },
                mutationLease
              );
            } else {
              await commit(
                await selectInitialIntent({
                  store,
                  held,
                  runtime,
                  remaining,
                  request,
                  signal,
                  lease,
                  mutationLease,
                }),
                mutationLease
              );
            }
            if (!saved) {
              return refused();
            }
            await both();
            await bindings(store, saved.record, remaining, held);
            await both();
            const selected = saved.record.native;
            // Known only when this attempt ran the runtime cleanup (HACK-2715).
            let sameBoot: boolean | null = null;
            if (saved.record.phase === "prepared") {
              ({ same_boot: sameBoot } = parseNativeAuthoredRecoveryResult({
                expected: selected,
                value: await request({
                  runtime,
                  cwd: store.projectRoot,
                  args: [
                    "graph",
                    "native",
                    "recover-live-owner",
                    "--run-id",
                    selected.run,
                    "--expect-receipt",
                    selected.receipt_sha256,
                    "--expect-owner",
                    selected.owner_sha256,
                    "--json",
                  ],
                  timeoutMs: remaining(),
                  signal,
                  boundNativeAuthoredRecoveryDrain: "cleanup",
                }),
              }));
              await both();
              await bindings(store, saved.record, remaining, held);
              await both();
              await commit(
                { ...saved.record, phase: "native-removed" },
                mutationLease
              );
            }
            const inspect = async () => {
              const snapshot = parseNativeAuthoredSnapshot({
                value: await request({
                  runtime,
                  cwd: store.projectRoot,
                  args: [
                    "graph",
                    "native",
                    "inspect",
                    "--run-id",
                    selected.run,
                    "--json",
                  ],
                  timeoutMs: remaining(),
                  signal,
                  boundNativeAuthoredReadDrain: true,
                }),
                expectedReview: selected.receipt.review,
                admitted: selected.receipt,
              });
              if (
                snapshot.receipt.phase !== "removed" ||
                Object.values(snapshot.observations).some(
                  (item) => item !== null
                )
              ) {
                return refused();
              }
              await both();
              await bindings(store, record(), remaining, held);
              await both();
              return snapshot.receipt;
            };
            await inspect();
            const retirement: Retirement = {
              record,
              commit: (value) => commit(value, mutationLease),
              check: both,
              active: () => {
                remaining();
                lease.assertActive();
                mutationLease.assertActive();
                return undefined;
              },
              inspect,
            };
            await store.retireHooks(selected.run);
            await retireLiveStop(store, retirement, remaining);
            await retireFiles(store, retirement);
            await retireAdmission(store, retirement, lease, held);
            const removed = await inspect();
            await bindings(store, saved.record, remaining, held);
            await both();
            return {
              version: 1,
              kind: "native-graph-live-owner-recovered",
              run: selected.run,
              same_boot: sameBoot,
              publication_retired: true,
              receipt: removed,
            };
          }
        };
        const releaseMutation = async (
          mutationLease: NativeComposeMutationLease
        ) => {
          if (saved) {
            await commit(
              {
                ...record(),
                mutation: mutationLease.selection,
                next_mutation: null,
                mutation_releasing: true,
              },
              mutationLease
            );
          }
        };
        if (!saved) {
          return await mutation.withFreshRecoveryLock(
            { release: releaseMutation },
            mutationRun
          );
        }
        return await mutation.withPreparedRecoveryLock(
          {
            expected: record().mutation,
            successor: record().next_mutation ?? undefined,
            allowOwnerAbsent: record().mutation_releasing,
            reserve: (reservation) =>
              update(
                {
                  ...record(),
                  mutation: reservation.previous,
                  next_mutation: reservation.next,
                  mutation_releasing: reservation.previousAbsent,
                },
                reservation,
                lease
              ),
            release: releaseMutation,
          },
          mutationRun
        );
      };
      const releasePrimary = async (lease: NativeComposeMutationLease) => {
        if (saved) {
          await update(
            {
              ...record(),
              lease: lease.selection,
              next_lease: null,
              lease_releasing: true,
            },
            lease
          );
        }
      };
      if (!saved) {
        return await recovery.withFreshRecoveryLock(
          { release: releasePrimary },
          primaryRun
        );
      }
      return await recovery.withPreparedRecoveryLock(
        {
          expected: record().lease,
          successor: record().next_lease ?? undefined,
          allowOwnerAbsent: record().lease_releasing,
          reserve: (reservation) =>
            update(
              {
                ...record(),
                lease: reservation.previous,
                next_lease: reservation.next,
                lease_releasing: reservation.previousAbsent,
              },
              reservation
            ),
          release: releasePrimary,
        },
        async (lease) => {
          await update(
            {
              ...record(),
              lease: lease.selection,
              next_lease: null,
              lease_releasing: false,
            },
            lease
          );
          return await primaryRun(lease);
        }
      );
    }
  );
}

/** Read-only no-op selection after a completed recovery. Retained ownership,
 * incomplete release, and changed or malformed history still select recovery. */
export async function nativeAuthoredCompletedRecoveryIsEmpty(
  scope: NativeAuthoredProjectRunScope
): Promise<boolean> {
  return await withNativeAuthoredProjectRecoveryStorage(
    scope,
    async (store) => {
      const saved = await readIntent(store);
      if (!saved) {
        return false;
      }
      if (
        saved.record.phase !== "complete" ||
        !saved.record.lease_releasing ||
        !saved.record.mutation_releasing ||
        saved.record.next_lease !== null ||
        saved.record.next_mutation !== null
      ) {
        return false;
      }
      await store.check();
      const key = hash(JSON.stringify(scope.branch));
      for (const path of [
        store.ready,
        store.start,
        store.admission,
        store.recovery,
        `${store.recovery}.recovery`,
        store.mutation,
        store.mutationRecovery,
        `${store.mutation}.recovery`,
        store.liveStop,
        join(store.root.path, `${key}.hooks.json`),
        store.sourcePath(saved.record.native.run),
      ]) {
        if (!(await absent(path))) {
          return false;
        }
      }
      const current = await readIntent(store);
      await store.check();
      return JSON.stringify(current) === JSON.stringify(saved);
    }
  );
}

/** Startup may archive an authenticated completed frontend intent under its
 * fresh admission. Incomplete recovery never becomes automatic takeover. */
export async function archiveCompletedNativeAuthoredRecovery(opts: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly admission: NativeComposeMutationLease;
}): Promise<void> {
  const admission = opts.admission;
  await withNativeAuthoredProjectRecoveryStorage(opts.scope, async (store) => {
    const saved = await readIntent(store);
    if (!saved) {
      return;
    }
    if (
      saved.record.phase !== "complete" ||
      !saved.record.lease_releasing ||
      !saved.record.mutation_releasing ||
      saved.record.next_lease !== null ||
      saved.record.next_mutation !== null
    ) {
      return refused();
    }
    const mutation = lock(store, store.mutation, `${store.mutation}.recovery`);
    await mutation.withLock(async (lease) => {
      await admission.assertHeld();
      await lease.assertHeld();
      await store.check();
      if (
        !(
          (await absent(store.recovery)) &&
          (await absent(store.ready)) &&
          (await absent(store.start)) &&
          (await absent(store.sourcePath(saved.record.native.run)))
        )
      ) {
        return refused();
      }
      const current = await readIntent(store);
      if (JSON.stringify(current) !== JSON.stringify(saved)) {
        return refused();
      }
      const info = await lstat(store.admission);
      if (!sameFile(info, admission.directory)) {
        return refused();
      }
      const archive = join(
        store.root.path,
        `${saved.record.native.run}.frontend-recovered.json`
      );
      admission.assertActive();
      lease.assertActive();
      await link(intentPath(store), archive);
      // Only this exact archive transition admits nlink=2. Ordinary private
      // readers remain single-link and refuse an interrupted archive publication.
      await admission.assertHeld();
      await lease.assertHeld();
      await store.check();
      await linkedArchive(store, archive, saved.identity);
      admission.assertActive();
      lease.assertActive();
      await unlink(intentPath(store));
      await synchronizeDirectories(store.held);
      const completed = await readPrivate(archive, LIMIT);
      if (
        !sameFile(completed.info, saved.identity) ||
        hash(completed.text) !== saved.identity.sha256 ||
        !(await absent(intentPath(store)))
      ) {
        return refused();
      }
    });
  });
}
