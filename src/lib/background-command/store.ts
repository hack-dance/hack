import { createHash } from "node:crypto";
import { constants } from "node:fs";
import {
  chmod,
  lstat,
  mkdir,
  open,
  readdir,
  rm,
  unlink,
} from "node:fs/promises";
import { resolve } from "node:path";
import { HackCliError } from "../cli-result.ts";
import { isRecord } from "../guards.ts";
import {
  createPrivateFileExclusive,
  readReplaceablePrivateFile,
  replacePrivateFileAtomic,
} from "../private-file.ts";
import { withProjectsRegistryLock } from "../projects-registry-lock.ts";
import {
  appendLine,
  boundedRecordText,
  buildEnvelope,
  type CommandMeta,
  commandsRoot,
  type EventEnvelope,
  endedEvent,
  formatCursor,
  HACK_VERSION,
  isCommandId,
  JOURNAL_FORMAT_VERSION,
  type JournalPaths,
  journalPaths,
  newCommandId,
  newGeneration,
  RESERVE_BYTES,
  readEvents,
  readMeta,
  syncDurably,
} from "./journal.ts";
import {
  assessOwner,
  dropUnscannedOutput,
  needsAtRestScrub,
  type ObserveIdentities,
  recoverLostOwner,
  withJournalLock,
} from "./recovery.ts";

/** Active background commands one caller session may have. */
export const CALLER_ACTIVE_LIMIT = 4;
/** Active background commands per Hack home. */
export const HOME_ACTIVE_LIMIT = 16;
/** How long an expired command's tombstone (and its request key) is kept. */
export const TOMBSTONE_MS = 7 * 24 * 60 * 60 * 1000;
/**
 * Per-Hack-home ceilings on what ended commands keep on disk. Active
 * commands are bounded by admission; without these, many short commands
 * could fill the disk within one retention window. Past either ceiling the
 * oldest ended results expire early (running commands are never touched).
 */
export const RETAINED_RESULTS_LIMIT = 64;
export const RETAINED_BYTES_LIMIT = 256 * 1024 * 1024;
/**
 * Most tombstones a Hack home keeps. Tombstones (and the request keys they
 * carry) are never removed before `TOMBSTONE_MS`; at this count a new start
 * is refused instead, until the oldest age out.
 */
export const TOMBSTONE_LIMIT = 4096;

export type AcceptInput = Omit<
  CommandMeta,
  | "formatVersion"
  | "writerVersion"
  | "commandId"
  | "generation"
  | "acceptedAt"
  | "fingerprint"
> & {
  /** Validated inputs that define "the same request" for a request key. */
  readonly fingerprintInputs: Record<string, unknown>;
};

export type AcceptResult = {
  readonly paths: JournalPaths;
  readonly meta: CommandMeta;
  /** True when a retried request key returned an existing command. */
  readonly reused: boolean;
};

function storeRefusal(): Error {
  return new HackCliError({
    code: "E_PERMISSION",
    message:
      "The background command store is not a private directory; nothing was started.",
  });
}

/** Create `<hack home>/commands` (0700) and refuse a symlink in its place. */
export async function ensureStoreRoot(root = commandsRoot()): Promise<string> {
  await mkdir(root, { recursive: true, mode: 0o700 });
  const stats = await lstat(root);
  if (!stats.isDirectory()) {
    throw storeRefusal();
  }
  if ((stats.mode & 0o077) !== 0) {
    await chmod(root, 0o700);
  }
  const keys = resolve(root, "keys");
  await mkdir(keys, { recursive: true, mode: 0o700 });
  if (!(await lstat(keys)).isDirectory()) {
    throw storeRefusal();
  }
  return root;
}

export function withStoreLock<T>(
  root: string,
  run: () => Promise<T>
): Promise<T> {
  return withProjectsRegistryLock({
    lockPath: resolve(root, "store.lock"),
    run,
    label: "background command store",
  });
}

/** Stable digest of validated inputs; never includes environment values. */
export function fingerprintOf(inputs: Record<string, unknown>): string {
  const canonical = JSON.stringify(inputs, Object.keys(inputs).sort());
  return createHash("sha256").update(canonical).digest("hex");
}

function requestKeyPath(opts: {
  readonly root: string;
  readonly projectRoot: string;
  readonly requestKey: string;
}): string {
  const digest = createHash("sha256")
    .update(`${opts.projectRoot}\0${opts.requestKey}`)
    .digest("hex");
  return resolve(opts.root, "keys", `${digest}.json`);
}

async function readRequestKey(opts: {
  readonly root: string;
  readonly path: string;
}): Promise<{
  readonly commandId: string;
  readonly fingerprint: string;
} | null> {
  const file = await readReplaceablePrivateFile({
    path: opts.path,
    directories: [resolve(opts.root, "keys")],
    refusal: storeRefusal,
    maxBytes: 4096,
  });
  if (!file) {
    return null;
  }
  try {
    const value: unknown = JSON.parse(file.text);
    if (
      isRecord(value) &&
      typeof value.commandId === "string" &&
      isCommandId(value.commandId) &&
      typeof value.fingerprint === "string"
    ) {
      return { commandId: value.commandId, fingerprint: value.fingerprint };
    }
  } catch {
    // Treated as absent below only if the command is gone; see caller.
  }
  return null;
}

export async function listCommandIds(root: string): Promise<string[]> {
  const names = await readdir(root).catch(() => []);
  return names.filter((name) => isCommandId(name)).sort();
}

/**
 * Count active commands: no final record yet. A journal whose supervisor is
 * provably gone is finalized first (outcome `unknown`), so a crashed
 * supervisor cannot hold an admission slot forever.
 */
async function countActive(opts: {
  readonly root: string;
  readonly caller: string;
  readonly now: number;
  readonly observe?: ObserveIdentities;
}): Promise<{ readonly total: number; readonly caller: number }> {
  let total = 0;
  let caller = 0;
  for (const commandId of await listCommandIds(opts.root)) {
    const paths = journalPaths({ root: opts.root, commandId });
    const meta = await readMeta(paths).catch(() => null);
    if (meta && (await holdsAdmission({ ...opts, paths, meta }))) {
      total += 1;
      caller += meta.caller === opts.caller ? 1 : 0;
    }
  }
  return { total, caller };
}

/** Whether one journal counts against the admission limits right now. */
async function holdsAdmission(opts: {
  readonly paths: JournalPaths;
  readonly meta: CommandMeta;
  readonly now: number;
  readonly observe?: ObserveIdentities;
}): Promise<boolean> {
  const { paths, meta } = opts;
  const tombstone = await readTombstone(paths);
  if (tombstone) {
    // Output expiry keeps a value-free admission hold: retention shorter
    // than the timeout window must not free an unconfirmed stop's slot.
    return tombstone.holdUntil !== null && opts.now < tombstone.holdUntil;
  }
  const events = await readEvents(paths);
  const ended = endedEvent(events);
  if (ended) {
    // A stop that could not confirm the process in the container is gone
    // keeps its slot for the command's timeout window, so a start/cancel
    // loop cannot run more than the limits allow.
    return holdsSlot({ meta, ended, now: opts.now });
  }
  const assessment = await assessOwner({
    paths,
    meta,
    events,
    now: opts.now,
    observe: opts.observe,
  });
  if (assessment.kind !== "owner_lost") {
    return true;
  }
  const recovered = endedEvent(
    await recoverLostOwner({
      paths,
      meta,
      observe: opts.observe,
      enforceTimeout: true,
    })
  );
  if (recovered) {
    return holdsSlot({ meta, ended: recovered, now: opts.now });
  }
  // Expired while we looked: the tombstone (and any hold in it) decides.
  const expired = await readTombstone(paths);
  return expired
    ? expired.holdUntil !== null && opts.now < expired.holdUntil
    : true;
}

/** An end other than `succeeded` whose container process is unconfirmed holds its slot until the timeout window closes. */
export function holdsSlot(opts: {
  readonly meta: CommandMeta;
  readonly ended: { readonly payload: Record<string, unknown> };
  readonly now: number;
}): boolean {
  // A clean exit never holds: on an image where the stop cannot run (no
  // `sh`, `/proc` or `tr`) every end is `not_confirmed`, and holding those
  // would refuse new commands although none is running. What a succeeded
  // command left in the background is the same gap as a foreground exec.
  return (
    opts.ended.payload.containerProcess === "not_confirmed" &&
    opts.ended.payload.outcome !== "succeeded" &&
    opts.now < Date.parse(opts.meta.acceptedAt) + opts.meta.timeoutMs
  );
}

/**
 * Persist an accepted command before anything is launched.
 *
 * Under the store lock: expired journals are pruned; a request key already
 * used for the same project returns that command when the validated inputs
 * match and is a conflict otherwise (a retried start never runs twice); the
 * admission limits are checked; then the journal directory, `meta.json`, the
 * reserved bytes and `command.accepted` (seq 1) are written.
 */
export async function acceptCommand(opts: {
  readonly input: AcceptInput;
  readonly root?: string;
  readonly now?: Date;
  readonly observe?: ObserveIdentities;
}): Promise<AcceptResult> {
  const root = await ensureStoreRoot(opts.root);
  const now = opts.now ?? new Date();
  return await withStoreLock(root, async () => {
    await pruneExpired({ root, now: now.getTime() });
    const { fingerprintInputs, ...input } = opts.input;
    const fingerprint = fingerprintOf(fingerprintInputs);
    const keyPath =
      input.requestKey === null
        ? null
        : requestKeyPath({
            root,
            projectRoot: input.projectRoot,
            requestKey: input.requestKey,
          });
    const existing = keyPath
      ? await findExistingRequest({ root, keyPath, fingerprint, scope: input })
      : null;
    if (existing) {
      return existing;
    }
    const active = await countActive({
      root,
      caller: input.caller,
      now: now.getTime(),
      observe: opts.observe,
    });
    if (active.caller >= CALLER_ACTIVE_LIMIT) {
      throw new HackCliError({
        code: "E_ADMISSION_LIMIT",
        message: `This session already has ${CALLER_ACTIVE_LIMIT} active background commands. Wait for one to end or cancel one, then retry.`,
      });
    }
    if (active.total >= HOME_ACTIVE_LIMIT) {
      throw new HackCliError({
        code: "E_ADMISSION_LIMIT",
        message: `This Hack home already has ${HOME_ACTIVE_LIMIT} active background commands. Wait for one to end or cancel one, then retry.`,
      });
    }
    const meta: CommandMeta = {
      formatVersion: JOURNAL_FORMAT_VERSION,
      writerVersion: HACK_VERSION,
      commandId: newCommandId(),
      generation: newGeneration(),
      acceptedAt: now.toISOString(),
      fingerprint,
      ...input,
    };
    // Checked before the quota sweep and before the journal exists: a
    // refused start neither creates nor expires anything.
    const metaText = boundedRecordText(meta);
    await enforceRetainedQuota({ root, now: now.getTime() });
    const paths = journalPaths({ root, commandId: meta.commandId });
    await mkdir(paths.dir, { mode: 0o700 });
    await createPrivateFileExclusive({ path: paths.meta, text: metaText });
    await reserveFinalRecordSpace(paths.reserve);
    // The journal lock is an flock on this file: created now, so locking
    // later never needs disk space.
    await createPrivateFileExclusive({ path: paths.lock, text: "" });
    // Reserved now so recording a failed final fsync is a rename.
    await createPrivateFileExclusive({
      path: paths.endUnsyncedPending,
      text: "",
    });
    await createPrivateFileExclusive({
      path: paths.outputCutPending,
      text: "",
    });
    const accepted = buildEnvelope({
      meta,
      seq: 1,
      type: "command.accepted",
      payload: {
        operation: meta.operation,
        backend: meta.backend,
        capture: meta.capture,
        timeoutMs: meta.timeoutMs,
        stallAfterMs: meta.stallAfterMs,
        liveOutput: meta.liveOutput,
        stallDetection: meta.stallDetection,
        requestKey: meta.requestKey !== null,
      },
      time: now,
    });
    await appendLine(paths.events, `${JSON.stringify(accepted)}\n`);
    // Acceptance is committed before anything can be spawned.
    await syncDurably({ file: paths.events, directories: [paths.dir, root] });
    if (keyPath) {
      await createPrivateFileExclusive({
        path: keyPath,
        text: JSON.stringify({ commandId: meta.commandId, fingerprint }),
      });
    }
    return { paths, meta, reused: false };
  });
}

/**
 * The command an earlier start with this request key created, when its
 * validated inputs match. Different inputs are a conflict; an expired result
 * is reported, and the command is never run again.
 */
async function findExistingRequest(opts: {
  readonly scope: Pick<
    CommandMeta,
    "projectRoot" | "instanceId" | "requestKey"
  >;
  readonly root: string;
  readonly keyPath: string;
  readonly fingerprint: string;
}): Promise<AcceptResult | null> {
  const existing = await readRequestKey({
    root: opts.root,
    path: opts.keyPath,
  });
  if (!existing) {
    return null;
  }
  if (existing.fingerprint !== opts.fingerprint) {
    throw new HackCliError({
      code: "E_REQUEST_CONFLICT",
      message:
        "This requestKey was already used for a different command in this project. Use a new requestKey for a new command.",
    });
  }
  const paths = journalPaths({
    root: opts.root,
    commandId: existing.commandId,
  });
  const meta = await readMeta(paths);
  if (!meta || (await lstat(paths.expired).catch(() => null))) {
    throw new HackCliError({
      code: "E_RESULT_EXPIRED",
      message:
        "This requestKey belongs to a command whose result has expired. It is not run again; use a new requestKey.",
    });
  }
  if (
    meta.commandId !== existing.commandId ||
    meta.fingerprint !== existing.fingerprint ||
    meta.projectRoot !== opts.scope.projectRoot ||
    meta.instanceId !== opts.scope.instanceId ||
    meta.requestKey !== opts.scope.requestKey
  ) {
    throw new HackCliError({
      code: "E_PERMISSION",
      message:
        "The background command record does not match this request. Nothing was started.",
    });
  }
  return { paths, meta, reused: true };
}

/** Read-only request-key lookup (no store lock: it never writes). */
export async function lookupRequest(opts: {
  readonly instanceId: string;
  readonly projectRoot: string;
  readonly requestKey: string;
  readonly fingerprintInputs: Record<string, unknown>;
  readonly root?: string;
}): Promise<AcceptResult | null> {
  const root = opts.root ?? commandsRoot();
  // Every background-command operation sweeps, including a start answered
  // from an existing key (it never reaches acceptCommand's sweep).
  await pruneStore(root);
  if (!(await lstat(resolve(root, "keys")).catch(() => null))?.isDirectory()) {
    return null;
  }
  const found = await findExistingRequest({
    scope: opts,
    root,
    keyPath: requestKeyPath({
      root,
      projectRoot: opts.projectRoot,
      requestKey: opts.requestKey,
    }),
    fingerprint: fingerprintOf(opts.fingerprintInputs),
  });
  // Retention applies here too: a result past its time is not handed back.
  if (
    found &&
    (await expireIfDue({
      paths: found.paths,
      meta: found.meta,
      now: Date.now(),
    }))
  ) {
    throw new HackCliError({
      code: "E_RESULT_EXPIRED",
      message:
        "This requestKey belongs to a command whose result has expired. It is not run again; use a new requestKey.",
    });
  }
  return found;
}

/** Preallocate bytes that are released only to write `command.ended`. */
async function reserveFinalRecordSpace(path: string): Promise<void> {
  const handle = await open(
    path,
    constants.O_WRONLY |
      constants.O_CREAT |
      constants.O_EXCL |
      constants.O_NOFOLLOW,
    0o600
  );
  try {
    await handle.write(Buffer.alloc(RESERVE_BYTES));
    await handle.sync();
  } finally {
    await handle.close();
  }
}

export function cursorBeforeFirst(meta: CommandMeta): string {
  return formatCursor({
    commandId: meta.commandId,
    generation: meta.generation,
    seq: 0,
  });
}

/** Latest time the result can still be read: deadline plus retention. */
export function expiresAt(meta: CommandMeta): string {
  return new Date(
    Date.parse(meta.acceptedAt) + meta.timeoutMs + meta.retentionMs
  ).toISOString();
}

/**
 * A running journal whose supervisor is gone, for a command that had values
 * to redact: take it over, which drops the output nobody scanned (see
 * `recoverLostOwner`). Never signals anything. Without values to redact
 * there is nothing unsafe at rest and nothing is done here.
 */
async function scrubOrphanedOutput(opts: {
  readonly paths: JournalPaths;
  readonly meta: CommandMeta;
  readonly events: readonly EventEnvelope[];
  readonly now: number;
}): Promise<void> {
  if (!needsAtRestScrub(opts.meta)) {
    return;
  }
  const assessment = await assessOwner({ ...opts });
  if (assessment.kind === "owner_lost") {
    await recoverLostOwner({ paths: opts.paths, meta: opts.meta });
  }
}

/**
 * Retention. Only ended commands expire: their output and events are removed
 * `retentionMs` after the end (never more than 24 hours) and an `expired.json`
 * tombstone is left so a later read reports "expired" rather than "not
 * found". Tombstones and their request keys are removed after 7 days.
 * For commands with values to redact, the sweep also takes over a running
 * journal whose supervisor is gone and cuts bytes appended after an end
 * (never signalling anything). A failure there is skipped for that journal:
 * one bad journal must not refuse every start.
 */
export async function pruneExpired(opts: {
  readonly root: string;
  readonly now: number;
}): Promise<void> {
  for (const commandId of await listCommandIds(opts.root)) {
    const paths = journalPaths({ root: opts.root, commandId });
    const tombstone = await readTombstone(paths);
    if (tombstone) {
      // Retried on every sweep: an unlink that failed earlier (or a crash
      // right after the tombstone) must not leave output behind.
      await removeJournalPayload(paths);
      const expiredAt = tombstone.expiredAt;
      if (expiredAt !== null && opts.now - expiredAt > TOMBSTONE_MS) {
        await removeRequestKey({ root: opts.root, paths });
        await rm(paths.dir, { recursive: true, force: true });
      }
      continue;
    }
    const meta = await readMeta(paths).catch(() => null);
    if (!meta) {
      continue;
    }
    const events = await readEvents(paths);
    const ended = endedEvent(events);
    if (!ended) {
      await scrubOrphanedOutput({ paths, meta, events, now: opts.now }).catch(
        () => undefined
      );
      continue;
    }
    if (opts.now - Date.parse(ended.time) < meta.retentionMs) {
      if (needsAtRestScrub(meta)) {
        // After the end nothing scans output: bytes a descendant appended
        // later were never readable and are not kept. Intentionally no
        // event: an ended journal takes no more records.
        await withJournalLock(paths, async () => {
          await dropUnscannedOutput({ paths, events: await readEvents(paths) });
        }).catch(() => undefined);
      }
      continue;
    }
    await expireJournal({ paths, meta, ended, now: opts.now });
  }
}

/**
 * Keep what ended commands store under the per-home ceilings, leaving room
 * for the command being started: the oldest ended results expire early
 * (tombstone, then payload removal, as at their retention time). A
 * tombstone and its request key are kept for the full `TOMBSTONE_MS`; at
 * `TOMBSTONE_LIMIT` tombstones the start is refused (E_ADMISSION_LIMIT)
 * rather than forgetting a key early. Runs under the store lock, before a
 * new command is accepted. Running commands are never touched.
 */
export async function enforceRetainedQuota(opts: {
  readonly root: string;
  readonly now: number;
  readonly limits?: {
    readonly results: number;
    readonly bytes: number;
    readonly tombstones: number;
  };
}): Promise<void> {
  const limits = opts.limits ?? {
    results: RETAINED_RESULTS_LIMIT,
    bytes: RETAINED_BYTES_LIMIT,
    tombstones: TOMBSTONE_LIMIT,
  };
  const { retained, tombstones } = await surveyStore(opts.root);
  // Checked before anything expires: a refused start changes nothing. The
  // results expired below add at most RETAINED_RESULTS_LIMIT more.
  if (tombstones.length >= limits.tombstones) {
    throw new HackCliError({
      code: "E_ADMISSION_LIMIT",
      message: `This Hack home remembers ${limits.tombstones} expired background commands (each request key is kept for seven days). Retry once older ones age out.`,
    });
  }
  retained.sort((a, b) => a.endedAt - b.endedAt);
  let count = retained.length;
  let bytes = retained.reduce((sum, item) => sum + item.bytes, 0);
  for (const item of retained) {
    if (count < limits.results && bytes <= limits.bytes) {
      break;
    }
    await withJournalLock(item.paths, async () => {
      if (!(await lstat(item.paths.expired).catch(() => null))) {
        await expireJournal({ ...item, now: opts.now });
      }
    });
    count -= 1;
    bytes -= item.bytes;
  }
}

type TombstoneEntry = {
  readonly paths: JournalPaths;
  readonly expiredAt: number;
  readonly holdUntil?: number | null;
};

type RetainedResult = {
  readonly paths: JournalPaths;
  readonly meta: CommandMeta;
  readonly ended: { readonly payload: Record<string, unknown> };
  readonly endedAt: number;
  readonly bytes: number;
};

async function surveyStore(root: string): Promise<{
  retained: RetainedResult[];
  tombstones: TombstoneEntry[];
}> {
  const retained: RetainedResult[] = [];
  const tombstones: TombstoneEntry[] = [];
  for (const commandId of await listCommandIds(root)) {
    const paths = journalPaths({ root, commandId });
    const tombstone = await readTombstone(paths);
    if (tombstone) {
      tombstones.push({
        paths,
        expiredAt: tombstone.expiredAt ?? 0,
        holdUntil: tombstone.holdUntil,
      });
      continue;
    }
    const meta = await readMeta(paths).catch(() => null);
    const ended = meta ? endedEvent(await readEvents(paths)) : null;
    if (!(meta && ended)) {
      continue;
    }
    let bytes = 0;
    for (const path of [paths.events, paths.stdout, paths.stderr]) {
      bytes += (await lstat(path).catch(() => null))?.size ?? 0;
    }
    retained.push({
      paths,
      meta,
      ended,
      endedAt: Date.parse(ended.time),
      bytes,
    });
  }
  return { retained, tombstones };
}

/**
 * Enforce retention on access: an ended command whose retention has elapsed
 * is expired now, under its journal lock, whether or not another command
 * was started since. True when the journal is (now) expired.
 */
export async function expireIfDue(opts: {
  readonly paths: JournalPaths;
  readonly meta: CommandMeta;
  readonly now: number;
}): Promise<boolean> {
  const ended = endedEvent(await readEvents(opts.paths));
  if (!ended || opts.now - Date.parse(ended.time) < opts.meta.retentionMs) {
    return false;
  }
  await withJournalLock(opts.paths, async () => {
    if (!(await lstat(opts.paths.expired).catch(() => null))) {
      await expireJournal({ ...opts, ended });
    }
  });
  return true;
}

/** Best-effort retention sweep for callers other than a start. */
export async function pruneStore(root = commandsRoot()): Promise<void> {
  try {
    if (!(await lstat(root).catch(() => null))?.isDirectory()) {
      return;
    }
    // Never wait behind a start: retention is enforced per journal on access.
    await withProjectsRegistryLock({
      lockPath: resolve(root, "store.lock"),
      run: () => pruneExpired({ root, now: Date.now() }),
      waitForLock: false,
      label: "background command store",
    });
  } catch {
    // Retention is also enforced on access; a busy store never fails a read.
  }
}

/**
 * Write the tombstone, then remove the payload. An end that still holds its
 * admission slot (see `holdsSlot`) leaves its deadline in the tombstone, so
 * the hold outlives the events it was read from.
 */
async function expireJournal(opts: {
  readonly paths: JournalPaths;
  readonly meta: CommandMeta;
  readonly ended: { readonly payload: Record<string, unknown> };
  readonly now: number;
}): Promise<void> {
  const holdUntil = holdsSlot(opts)
    ? new Date(
        Date.parse(opts.meta.acceptedAt) + opts.meta.timeoutMs
      ).toISOString()
    : null;
  await replacePrivateFileAtomic({
    path: opts.paths.expired,
    directories: [opts.paths.dir],
    // Store directories hold only their own files; stage beside them.
    staging: "sibling",
    refusal: storeRefusal,
    text: JSON.stringify({
      expiredAt: new Date(opts.now).toISOString(),
      ...(holdUntil ? { holdUntil } : {}),
    }),
  });
  await removeJournalPayload(opts.paths);
}

type Tombstone = {
  readonly expiredAt: number | null;
  readonly holdUntil: number | null;
};

async function readTombstone(paths: JournalPaths): Promise<Tombstone | null> {
  const file = await readReplaceablePrivateFile({
    path: paths.expired,
    directories: [paths.dir],
    refusal: storeRefusal,
    maxBytes: 4096,
  }).catch(() => null);
  return file ? parseTombstone(file.text) : null;
}

/**
 * Remove everything but the value-free tombstone. Idempotent: every sweep
 * runs it again for an expired journal until nothing is left to remove.
 * The tombstone's meta keeps scope and request-key identity only: argv and
 * workdir can hold sensitive literals and must not outlive retention.
 */
async function removeJournalPayload(paths: JournalPaths): Promise<void> {
  const meta = await readMeta(paths).catch(() => null);
  if (meta && (meta.argv.length > 0 || meta.workdir !== null)) {
    await replacePrivateFileAtomic({
      path: paths.meta,
      directories: [paths.dir],
      // Store directories hold only their own files; stage beside them.
      staging: "sibling",
      refusal: storeRefusal,
      text: JSON.stringify({ ...meta, argv: [], workdir: null }),
    }).catch(() => undefined);
  }
  for (const path of [
    paths.events,
    paths.stdout,
    paths.stderr,
    paths.launch,
    paths.reserve,
    paths.cancel,
    paths.owner,
    paths.child,
    paths.spawning,
    paths.stopping,
    paths.exitConfirmed,
    paths.endUnsynced,
    paths.endUnsyncedPending,
    paths.outputCut,
    paths.outputCutPending,
  ]) {
    await unlink(path).catch(() => undefined);
  }
}

function parseTombstone(text: string): Tombstone {
  let value: unknown = null;
  try {
    value = JSON.parse(text);
  } catch {
    value = null;
  }
  const time = (field: string): number | null => {
    const raw = isRecord(value) ? value[field] : undefined;
    const parsed = typeof raw === "string" ? Date.parse(raw) : Number.NaN;
    return Number.isFinite(parsed) ? parsed : null;
  };
  return { expiredAt: time("expiredAt"), holdUntil: time("holdUntil") };
}

async function removeRequestKey(opts: {
  readonly root: string;
  readonly paths: JournalPaths;
}): Promise<void> {
  const meta = await readMeta(opts.paths).catch(() => null);
  if (!meta?.requestKey) {
    return;
  }
  // Unlink only through real directories: neither the store root nor its
  // `keys` directory may be a symlink, so the removal cannot leave the store.
  const keysDir = resolve(opts.root, "keys");
  for (const dir of [opts.root, keysDir]) {
    const stats = await lstat(dir).catch(() => null);
    if (!stats?.isDirectory()) {
      return;
    }
  }
  const path = requestKeyPath({
    root: opts.root,
    projectRoot: meta.projectRoot,
    requestKey: meta.requestKey,
  });
  const entry = await lstat(path).catch(() => null);
  if (entry?.isFile()) {
    await unlink(path).catch(() => undefined);
  }
}
