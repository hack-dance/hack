import { createHash } from "node:crypto";
import { lstat, readdir, unlink } from "node:fs/promises";
import { join } from "node:path";
import { isRecord } from "../lib/guards.ts";
import {
  type HeldDirectory,
  hasCode,
  keys,
  readPrivate,
  sameFile,
  synchronizeDirectories,
  writeExclusive,
} from "../lib/native-compose-private-state.ts";
import {
  NATIVE_HOOK_PHASES,
  type NativeHookPhase,
  type NativeHookResult,
} from "../lib/native-host-hook-runner.ts";
import { nativeHostProcessProofIssued } from "./native-authored-host-processes.ts";
import {
  isCapturedNativeAuthoredProcess,
  type NativeAuthoredProcessIncarnation,
  parseNativeAuthoredProcessIncarnation,
} from "./native-authored-process-incarnation.ts";

const LIMIT = 8192;
const issuedPermits = new WeakSet<object>();
const permitVersions = new WeakMap<object, 3 | 5>();
export function nativeHookPermitVersion(
  value: NativeHookFilePin
): 3 | 5 | undefined {
  return permitVersions.get(value);
}
const pinMetadata = new WeakMap<
  object,
  Awaited<ReturnType<typeof readPrivate>>["info"]
>();
export function nativeHookPermitIssued(value: NativeHookFilePin): boolean {
  return issuedPermits.has(value);
}
const SHA = /^[a-f0-9]{64}$/;
const RUN = /^[a-f0-9]{32}$/;
export type NativeHookFilePin = {
  readonly path: string;
  readonly dev: number;
  readonly ino: number;
  readonly sha256: string;
};
type Store = {
  readonly root: HeldDirectory;
  readonly held: readonly HeldDirectory[];
  readonly key: string;
  readonly projectRoot: string;
  readonly branch: string | null;
  readonly check: () => Promise<void>;
};
type Owner = {
  readonly version: 1;
  readonly kind: "native-authored-hook-owner";
  readonly run: string;
  readonly project: string;
  readonly branch: string | null;
  readonly selection: string;
  readonly pid: number;
  readonly uid: number;
};
function refuse(): never {
  throw new Error(
    "Native hook ownership or completion is retained or changed; values omitted. No hook was replayed."
  );
}
function digest(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}
function parseOwner(value: unknown): Owner {
  if (
    !(
      isRecord(value) &&
      keys(value, "branch,kind,pid,project,run,selection,uid,version")
    ) ||
    value.version !== 1 ||
    value.kind !== "native-authored-hook-owner" ||
    typeof value.run !== "string" ||
    !RUN.test(value.run) ||
    typeof value.selection !== "string" ||
    !SHA.test(value.selection) ||
    typeof value.project !== "string" ||
    !(value.branch === null || typeof value.branch === "string") ||
    typeof value.pid !== "number" ||
    !Number.isSafeInteger(value.pid) ||
    value.pid < 1 ||
    typeof value.uid !== "number" ||
    !Number.isSafeInteger(value.uid) ||
    value.uid < 0
  ) {
    return refuse();
  }
  return {
    version: 1,
    kind: "native-authored-hook-owner",
    run: value.run,
    project: value.project,
    branch: value.branch,
    selection: value.selection,
    pid: value.pid,
    uid: value.uid,
  };
}
async function capture(path: string) {
  const current = await readPrivate(path, LIMIT);
  const pin = {
    path,
    dev: current.info.dev,
    ino: current.info.ino,
    sha256: digest(current.text),
  };
  pinMetadata.set(pin, current.info);
  return { pin, text: current.text };
}
async function unchanged(expected: NativeHookFilePin): Promise<void> {
  const current = await readPrivate(expected.path, LIMIT);
  const original = pinMetadata.get(expected);
  if (
    !(original && sameFile(original, current.info)) ||
    original.mtimeMs !== current.info.mtimeMs ||
    original.ctimeMs !== current.info.ctimeMs ||
    digest(current.text) !== expected.sha256
  ) {
    refuse();
  }
}
async function absent(path: string): Promise<void> {
  try {
    await lstat(path);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return;
    }
    throw error;
  }
  refuse();
}
function ownerPath(store: Store): string {
  return join(store.root.path, `${store.key}.hooks.json`);
}

/** Called only inside the frontend's held admission. Unknown intent is not replay authority. */
export async function loadNativeAuthoredHookOwner(
  store: Store
): Promise<Owner | null> {
  let current: Awaited<ReturnType<typeof readPrivate>>;
  try {
    current = await readPrivate(ownerPath(store), LIMIT);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return null;
    }
    throw error;
  }
  const owner = parseOwner(JSON.parse(current.text));
  if (owner.project !== store.projectRoot || owner.branch !== store.branch) {
    return refuse();
  }
  await store.check();
  return owner;
}

export type NativeAuthoredHookOwner = {
  readonly assertFresh: () => Promise<void>;
  readonly permit: (opts: {
    readonly role: "preflight" | "execution";
    readonly semanticHash: string;
    readonly processes?: NativeHookFilePin;
  }) => Promise<NativeHookFilePin>;
  readonly phase: (opts: {
    readonly phase: NativeHookPhase;
    readonly prepare: () => Promise<() => Promise<NativeHookResult>>;
    readonly assertFresh: () => Promise<void>;
    readonly beforeSpawn: () => void;
  }) => Promise<NativeHookResult>;
  readonly child: (group: number) => Promise<void>;
  readonly publishStop: (endpoint: {
    readonly port: number;
    readonly token: string;
  }) => Promise<void>;
  readonly graphEntered: () => Promise<void>;
  readonly graphRemoved: () => Promise<void>;
  /**
   * Record the graph owner's process group. With its captured incarnation
   * (HACK-2780) the record is version 2, so a later `hack down` can tell the
   * exact owner from a reused PID once this frontend is gone.
   */
  readonly graphChild: (
    group: number,
    original?: NativeAuthoredProcessIncarnation
  ) => Promise<void>;
  readonly graphSettled: () => void;
  /** Only a known nonpending journal and separately proven graph absence may retire. */
  readonly retire: () => Promise<void>;
};

/** The owner is issued under the shared frontend admission, never from a public report.
 * Append-only intent/completion files preserve interrupted windows without normalization.
 * No command text, environment value or arbitrary subprocess error is persisted here.
 */
export async function createNativeAuthoredHookOwner(
  store: Store,
  input: {
    readonly run: string;
    readonly selectionHash: string;
  }
): Promise<NativeAuthoredHookOwner> {
  const run = input.run;
  const selection = input.selectionHash;
  if (!(RUN.test(run) && SHA.test(selection))) {
    return refuse();
  }
  const record: Owner = {
    version: 1,
    kind: "native-authored-hook-owner",
    run,
    project: store.projectRoot,
    branch: store.branch,
    selection,
    pid: process.pid,
    uid: process.getuid?.() ?? refuse(),
  };
  const path = ownerPath(store);
  await store.check();
  await absent(path);
  const written = await writeExclusive(path, JSON.stringify(record));
  await synchronizeDirectories(store.held);
  const captured = await capture(path);
  const observed = pinMetadata.get(captured.pin);
  if (
    !(observed && sameFile(written, observed)) ||
    captured.text !== JSON.stringify(record)
  ) {
    return refuse();
  }
  const owner = captured.pin;
  const pins: NativeHookFilePin[] = [owner];
  const completed = new Set<NativeHookPhase>();
  const succeeded = new Set<NativeHookPhase>();
  let entered = false;
  let removed = false;
  let graphGroup: number | undefined;
  let pending:
    | {
        readonly phase: NativeHookPhase;
        readonly intent: NativeHookFilePin;
        children: number;
      }
    | undefined;
  let active = true;
  const assertFresh = async () => {
    if (!active) {
      return refuse();
    }
    await store.check();
    for (const expected of pins) {
      await unchanged(expected);
    }
    await store.check();
  };
  const append = async (suffix: string, value: unknown) => {
    const target = join(store.root.path, `${run}.hook-${suffix}.json`);
    const text = JSON.stringify(value);
    if (Buffer.byteLength(text) > LIMIT) {
      return refuse();
    }
    await assertFresh();
    await absent(target);
    const info = await writeExclusive(target, text);
    const read = await capture(target);
    const observed = pinMetadata.get(read.pin);
    if (!(observed && sameFile(info, observed)) || read.text !== text) {
      return refuse();
    }
    pins.push(read.pin);
    await synchronizeDirectories(store.held);
    await assertFresh();
    return pins.at(-1) ?? refuse();
  };
  const capability: NativeAuthoredHookOwner = {
    assertFresh,
    async permit(opts) {
      const role = opts.role;
      const semanticHash = opts.semanticHash;
      const processes = opts.processes;
      if (
        !SHA.test(semanticHash) ||
        (role === "execution" && !succeeded.has("up.before")) ||
        pending ||
        (processes !== undefined && !nativeHostProcessProofIssued(processes))
      ) {
        return refuse();
      }
      const permit = await append(`${role}-permit`, {
        version: 1,
        kind: processes
          ? "native-authored-host-lifecycle-permit"
          : "native-authored-finite-hook-permit",
        role,
        run,
        project: record.project,
        branch: record.branch,
        semantic_hash: semanticHash,
        owner,
        pid: record.pid,
        uid: record.uid,
        ...(processes ? { processes } : {}),
      });
      Object.freeze(permit);
      issuedPermits.add(permit);
      permitVersions.set(permit, processes ? 5 : 3);
      return permit;
    },
    async phase(opts) {
      const phase = opts.phase;
      if (
        !NATIVE_HOOK_PHASES.includes(phase) ||
        pending ||
        completed.has(phase)
      ) {
        return refuse();
      }
      if (
        (phase === "up.after" && !(entered && succeeded.has("up.before"))) ||
        (phase === "down.before" &&
          !(entered && succeeded.has("up.after") && !removed)) ||
        (phase === "down.after" && !(removed && succeeded.has("down.before")))
      ) {
        return refuse();
      }
      await assertFresh();
      const execute = await opts.prepare();
      await opts.assertFresh();
      await assertFresh();
      const intent = await append(`${phase}-intent`, {
        version: 1,
        kind: "native-authored-hook-intent",
        run,
        phase,
        selection,
      });
      pending = { phase, intent, children: 0 };
      await opts.assertFresh();
      await assertFresh();
      opts.beforeSpawn();
      const result = await execute();
      await assertFresh();
      if (result.outcome === "complete") {
        await append(`${phase}-complete`, {
          version: 1,
          kind: "native-authored-hook-complete",
          run,
          phase,
          intent,
          result,
          children: pending.children,
        });
        completed.add(phase);
        if (result.exitCode === 0 && !result.timedOut && !result.canceled) {
          succeeded.add(phase);
        }
        pending = undefined;
      }
      return result;
    },
    async publishStop(endpoint) {
      if (
        !(
          entered &&
          succeeded.has("up.after") &&
          Number.isInteger(endpoint.port)
        ) ||
        endpoint.port < 1 ||
        endpoint.port > 65_535 ||
        !SHA.test(endpoint.token)
      ) {
        return refuse();
      }
      await append("stop", {
        version: 1,
        kind: "native-authored-hook-stop",
        run,
        port: endpoint.port,
        token: endpoint.token,
        owner,
      });
    },
    async graphEntered() {
      if (entered || pending || !succeeded.has("up.before")) {
        return refuse();
      }
      await append("graph-entered", {
        version: 1,
        kind: "native-authored-hook-graph",
        run,
        state: "entered",
      });
      entered = true;
    },
    async graphChild(group, original) {
      if (
        !entered ||
        graphGroup !== undefined ||
        !Number.isSafeInteger(group) ||
        group < 1 ||
        (original !== undefined &&
          !(
            isCapturedNativeAuthoredProcess(original) &&
            original.pid === group &&
            original.group === group &&
            original.parent === record.pid
          ))
      ) {
        return refuse();
      }
      await append(
        "graph-child",
        original === undefined
          ? {
              version: 1,
              kind: "native-authored-hook-graph-child",
              run,
              group,
            }
          : {
              version: 2,
              kind: "native-authored-hook-graph-child",
              run,
              group,
              original,
            }
      );
      graphGroup = group;
    },
    graphSettled() {
      if (entered && graphGroup === undefined) {
        return refuse();
      }
      if (graphGroup !== undefined) {
        requireAbsentGroup(graphGroup);
      }
    },
    async graphRemoved() {
      if (!entered || removed) {
        return refuse();
      }
      await append("graph-removed", {
        version: 1,
        kind: "native-authored-hook-graph",
        run,
        state: "removed",
      });
      removed = true;
    },
    async child(group) {
      if (
        !(pending && Number.isSafeInteger(group)) ||
        group < 1 ||
        !Number.isSafeInteger(pending.children + 1)
      ) {
        return refuse();
      }
      const ordinal = pending.children++;
      await append(`${pending.phase}-child-${ordinal}`, {
        version: 1,
        kind: "native-authored-hook-child",
        run,
        phase: pending.phase,
        group,
      });
    },
    async retire() {
      if (pending || (entered && !removed)) {
        return refuse();
      }
      capability.graphSettled();
      await assertFresh();
      await absent(join(store.root.path, `${run}.host-process-owner.json`));
      await unchanged(owner);
      await store.check();
      capability.graphSettled();
      await unlink(path);
      await synchronizeDirectories(store.held);
      active = false;
    },
  };
  return Object.freeze(capability);
}

function knownCompletion(
  value: unknown,
  intent: NativeHookFilePin,
  run: string,
  phase: NativeHookPhase
): number {
  if (
    !(
      isRecord(value) &&
      keys(value, "children,intent,kind,phase,result,run,version")
    ) ||
    value.version !== 1 ||
    value.kind !== "native-authored-hook-complete" ||
    value.run !== run ||
    value.phase !== phase ||
    JSON.stringify(value.intent) !== JSON.stringify(intent) ||
    !isRecord(value.result) ||
    !keys(value.result, "canceled,exitCode,outcome,timedOut") ||
    value.result.outcome !== "complete" ||
    typeof value.children !== "number" ||
    !Number.isSafeInteger(value.children) ||
    value.children < 0 ||
    typeof value.result.exitCode !== "number" ||
    !Number.isInteger(value.result.exitCode) ||
    typeof value.result.canceled !== "boolean" ||
    typeof value.result.timedOut !== "boolean"
  ) {
    return refuse();
  }
  return value.children;
}
function knownChild(
  value: unknown,
  run: string,
  phase: NativeHookPhase
): number {
  if (
    !(isRecord(value) && keys(value, "group,kind,phase,run,version")) ||
    value.version !== 1 ||
    value.kind !== "native-authored-hook-child" ||
    value.run !== run ||
    value.phase !== phase ||
    typeof value.group !== "number" ||
    !Number.isSafeInteger(value.group) ||
    value.group < 1
  ) {
    refuse();
  }
  requireAbsentGroup(value.group);
  return value.group;
}
function requireAbsentGroup(group: number): void {
  try {
    process.kill(-group, 0);
  } catch (error) {
    if (hasCode(error, "ESRCH")) {
      return;
    }
    throw error;
  }
  refuse();
}
async function recoverGraphChild(
  store: Store,
  run: string,
  groups: number[]
): Promise<NativeHookFilePin[]> {
  const entered = await optionalCapture(
    join(store.root.path, `${run}.hook-graph-entered.json`)
  );
  const path = join(store.root.path, `${run}.hook-graph-child.json`);
  if (!entered) {
    await absent(path);
    return [];
  }
  const value: unknown = JSON.parse(entered.text);
  if (
    !(isRecord(value) && keys(value, "kind,run,state,version")) ||
    value.version !== 1 ||
    value.kind !== "native-authored-hook-graph" ||
    value.run !== run ||
    value.state !== "entered"
  ) {
    return refuse();
  }
  const child = await capture(path);
  const { group } = parseGraphChild(JSON.parse(child.text), run);
  requireAbsentGroup(group);
  groups.push(group);
  return [entered.pin, child.pin];
}

/** Version 1 names the group; version 2 (HACK-2780) also the exact owner. */
function parseGraphChild(
  value: unknown,
  run: string
): {
  readonly group: number;
  readonly original: NativeAuthoredProcessIncarnation | null;
} {
  if (
    !(
      isRecord(value) &&
      keys(
        value,
        value.version === 2
          ? "group,kind,original,run,version"
          : "group,kind,run,version"
      )
    ) ||
    (value.version !== 1 && value.version !== 2) ||
    value.kind !== "native-authored-hook-graph-child" ||
    value.run !== run ||
    typeof value.group !== "number" ||
    !Number.isSafeInteger(value.group) ||
    value.group < 1
  ) {
    return refuse();
  }
  if (value.version === 1) {
    return { group: value.group, original: null };
  }
  const original = parseNativeAuthoredProcessIncarnation(value.original);
  if (original.pid !== value.group || original.group !== value.group) {
    return refuse();
  }
  return { group: value.group, original };
}

async function optionalCapture(
  path: string
): Promise<Awaited<ReturnType<typeof capture>> | undefined> {
  try {
    return await capture(path);
  } catch (error) {
    if (hasCode(error, "ENOENT")) {
      return undefined;
    }
    throw error;
  }
}
async function recoverPhase(
  store: Store,
  owner: Owner,
  phase: NativeHookPhase,
  groups: number[]
): Promise<NativeHookFilePin[]> {
  const { run } = owner;
  const prefix = `${run}.hook-${phase}-child-`;
  const countChildren = async () =>
    (await readdir(store.root.path)).filter((name) => name.startsWith(prefix))
      .length;
  const intent = await optionalCapture(
    join(store.root.path, `${run}.hook-${phase}-intent.json`)
  );
  const completePath = join(
    store.root.path,
    `${run}.hook-${phase}-complete.json`
  );
  if (!intent) {
    await absent(completePath);
    if ((await countChildren()) !== 0) {
      return refuse();
    }
    return [];
  }
  const value: unknown = JSON.parse(intent.text);
  if (
    !(isRecord(value) && keys(value, "kind,phase,run,selection,version")) ||
    value.version !== 1 ||
    value.kind !== "native-authored-hook-intent" ||
    value.phase !== phase ||
    value.run !== run ||
    value.selection !== owner.selection
  ) {
    return refuse();
  }
  const complete = await capture(completePath);
  const count = knownCompletion(
    JSON.parse(complete.text),
    intent.pin,
    run,
    phase
  );
  const pins = [intent.pin, complete.pin];
  for (let ordinal = 0; ordinal < count; ordinal++) {
    const child = await capture(
      join(store.root.path, `${prefix}${ordinal}.json`)
    );
    groups.push(knownChild(JSON.parse(child.text), run, phase));
    pins.push(child.pin);
  }
  if ((await countChildren()) !== count) {
    return refuse();
  }
  return pins;
}
/** Called only after existing recovery authenticates exact native Removed.
 * Unknown host completion remains blocking evidence even when native resources are gone.
 * This never executes a hook or obtains environment values.
 */
export async function retireNativeAuthoredRecoveredHooks(
  store: Store,
  run: string,
  /** Caller has already proved retained host processes stopped. Observe only;
   * the normal retirement still requires their owner file to be retired first. */
  checkOnly = false
): Promise<void> {
  const saved = await optionalCapture(ownerPath(store));
  if (!saved) {
    return;
  }
  if (!checkOnly) {
    await absent(join(store.root.path, `${run}.host-process-owner.json`));
  }
  const owner = parseOwner(JSON.parse(saved.text));
  if (
    owner.run !== run ||
    owner.project !== store.projectRoot ||
    owner.branch !== store.branch
  ) {
    return refuse();
  }
  const groups: number[] = [];
  const pins = [saved.pin, ...(await recoverGraphChild(store, run, groups))];
  for (const phase of NATIVE_HOOK_PHASES) {
    pins.push(...(await recoverPhase(store, owner, phase, groups)));
  }
  await store.check();
  for (const current of pins) {
    await unchanged(current);
  }
  await unchanged(saved.pin);
  for (const group of groups) {
    requireAbsentGroup(group);
  }
  if (checkOnly) {
    return;
  }
  await unlink(ownerPath(store));
  await synchronizeDirectories(store.held);
}

/** What a phase of a lost frontend's hook journal shows (HACK-2780). */
export type NativeAuthoredHookPhaseState = "none" | "unknown" | "ok" | "failed";
export type NativeAuthoredLostHookJournal = {
  /** The frontend that owned the hooks: its PID and UID, and hook selection. */
  readonly owner: {
    readonly pid: number;
    readonly uid: number;
    readonly selection: string;
  };
  /** The graph owner's group, and its exact incarnation from a version 2 record. */
  readonly graph: {
    readonly group: number;
    readonly original: NativeAuthoredProcessIncarnation | null;
  } | null;
  readonly graphRemoved: boolean;
  readonly phases: Readonly<
    Record<NativeHookPhase, NativeAuthoredHookPhaseState>
  >;
};

async function phaseState(
  store: Store,
  owner: Owner,
  phase: NativeHookPhase
): Promise<NativeAuthoredHookPhaseState> {
  const intent = await optionalCapture(
    join(store.root.path, `${owner.run}.hook-${phase}-intent.json`)
  );
  const complete = await optionalCapture(
    join(store.root.path, `${owner.run}.hook-${phase}-complete.json`)
  );
  if (!intent) {
    if (complete) {
      return refuse();
    }
    return "none";
  }
  const value: unknown = JSON.parse(intent.text);
  if (
    !(isRecord(value) && keys(value, "kind,phase,run,selection,version")) ||
    value.version !== 1 ||
    value.kind !== "native-authored-hook-intent" ||
    value.phase !== phase ||
    value.run !== owner.run ||
    value.selection !== owner.selection
  ) {
    return refuse();
  }
  if (!complete) {
    return "unknown";
  }
  const done: unknown = JSON.parse(complete.text);
  knownCompletion(done, intent.pin, owner.run, phase);
  const result = (done as { readonly result: NativeHookResult }).result;
  return result.exitCode === 0 && !result.timedOut && !result.canceled
    ? "ok"
    : "failed";
}

/**
 * Read-only view of a hook journal whose frontend may be gone (HACK-2780).
 * It grants nothing: a `hack down` that takes over the stop still proves the
 * frontend lost and holds the recovery locks before it writes anything.
 */
export async function readNativeAuthoredLostHookJournal(
  store: Store,
  run: string
): Promise<NativeAuthoredLostHookJournal | null> {
  const saved = await optionalCapture(ownerPath(store));
  if (!saved) {
    return null;
  }
  const owner = parseOwner(JSON.parse(saved.text));
  if (
    owner.run !== run ||
    owner.project !== store.projectRoot ||
    owner.branch !== store.branch
  ) {
    return refuse();
  }
  const entered = await optionalCapture(
    join(store.root.path, `${run}.hook-graph-entered.json`)
  );
  const child = entered
    ? await optionalCapture(
        join(store.root.path, `${run}.hook-graph-child.json`)
      )
    : undefined;
  const phases = {} as Record<NativeHookPhase, NativeAuthoredHookPhaseState>;
  for (const phase of NATIVE_HOOK_PHASES) {
    phases[phase] = await phaseState(store, owner, phase);
  }
  await unchanged(saved.pin);
  return {
    owner: { pid: owner.pid, uid: owner.uid, selection: owner.selection },
    graph: child ? parseGraphChild(JSON.parse(child.text), run) : null,
    graphRemoved:
      (await optionalCapture(
        join(store.root.path, `${run}.hook-graph-removed.json`)
      )) !== undefined,
    phases,
  };
}

export type NativeAuthoredSuccessorHooks = {
  readonly state: () => NativeAuthoredLostHookJournal;
  /** Run one down phase in the journal's own formats, at most once. */
  readonly phase: (opts: {
    readonly phase: "down.before" | "down.after";
    readonly prepare: (
      child: (group: number) => Promise<void>
    ) => Promise<() => Promise<NativeHookResult>>;
    readonly assertFresh: () => Promise<void>;
  }) => Promise<NativeHookResult>;
  readonly graphRemoved: () => Promise<void>;
};

/**
 * The writer a `hack down` uses after it took over the stop of a lost
 * frontend (HACK-2780). Called only under the recovery and mutation locks,
 * after the frontend's admission was proven interrupted. It appends to the
 * same journal with the same records the frontend writes (intent, captured
 * child groups, known completion), bound to the frontend's owner record and
 * hook selection, so recovery retires them like the frontend's own. A phase
 * runs at most once: `down.before` only after a successful `up.after` and
 * before native removal, `down.after` only after a successful `down.before`
 * and native removal. An uncertain outcome stays unknown, as in the frontend.
 */
export async function openNativeAuthoredSuccessorHooks(
  store: Store,
  run: string
): Promise<NativeAuthoredSuccessorHooks> {
  const saved = await optionalCapture(ownerPath(store));
  if (!saved) {
    return refuse();
  }
  const owner = parseOwner(JSON.parse(saved.text));
  let current = await readNativeAuthoredLostHookJournal(store, run);
  if (!current || current.owner.selection !== owner.selection) {
    return refuse();
  }
  const pins: NativeHookFilePin[] = [saved.pin];
  const check = async () => {
    await store.check();
    for (const pin of pins) {
      await unchanged(pin);
    }
    await store.check();
  };
  const append = async (suffix: string, value: unknown) => {
    const target = join(store.root.path, `${run}.hook-${suffix}.json`);
    const text = JSON.stringify(value);
    if (Buffer.byteLength(text) > LIMIT) {
      return refuse();
    }
    await check();
    await absent(target);
    const info = await writeExclusive(target, text);
    const read = await capture(target);
    const observed = pinMetadata.get(read.pin);
    if (!(observed && sameFile(info, observed)) || read.text !== text) {
      return refuse();
    }
    pins.push(read.pin);
    await synchronizeDirectories(store.held);
    await check();
    return read.pin;
  };
  const refresh = async () => {
    const fresh = await readNativeAuthoredLostHookJournal(store, run);
    if (!fresh || fresh.owner.selection !== owner.selection) {
      return refuse();
    }
    current = fresh;
    return fresh;
  };
  const writer: NativeAuthoredSuccessorHooks = {
    state: () => current ?? refuse(),
    async phase(opts) {
      const state = await refresh();
      const phase = opts.phase;
      if (
        phase === "down.before"
          ? !(
              state.phases["up.after"] === "ok" &&
              state.phases["down.before"] === "none" &&
              !state.graphRemoved
            )
          : !(
              state.phases["down.before"] === "ok" &&
              state.phases["down.after"] === "none" &&
              state.graphRemoved
            )
      ) {
        return refuse();
      }
      let children = 0;
      let intent: NativeHookFilePin | undefined;
      const execute = await opts.prepare(async (group: number) => {
        if (!(intent && Number.isSafeInteger(group)) || group < 1) {
          return refuse();
        }
        const ordinal = children++;
        await append(`${phase}-child-${ordinal}`, {
          version: 1,
          kind: "native-authored-hook-child",
          run,
          phase,
          group,
        });
      });
      await opts.assertFresh();
      intent = await append(`${phase}-intent`, {
        version: 1,
        kind: "native-authored-hook-intent",
        run,
        phase,
        selection: owner.selection,
      });
      await opts.assertFresh();
      const result = await execute();
      await check();
      if (result.outcome === "complete") {
        await append(`${phase}-complete`, {
          version: 1,
          kind: "native-authored-hook-complete",
          run,
          phase,
          intent,
          result,
          children,
        });
      }
      await refresh();
      return result;
    },
    async graphRemoved() {
      const state = await refresh();
      if (state.graphRemoved) {
        return;
      }
      await append("graph-removed", {
        version: 1,
        kind: "native-authored-hook-graph",
        run,
        state: "removed",
      });
      await refresh();
    },
  };
  return Object.freeze(writer);
}
