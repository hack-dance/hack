import { randomBytes } from "node:crypto";
import { constants } from "node:fs";
import {
  lstat,
  mkdir,
  open,
  readdir,
  realpath,
  rmdir,
  unlink,
} from "node:fs/promises";
import { join } from "node:path";
import { isRecord } from "./guards.ts";
import {
  copyNativeComposeEffectRefusal,
  markNativeComposeStorageBudgetRefusal,
  type NativeComposeEffectRefusal,
  nativeComposeEffectReason,
  nativeComposeEffectRefusal,
  retainNativeComposeEffectRefusal,
} from "./native-compose-effect-diagnostics.ts";
import { nativeComposeDockerDirectory } from "./native-compose-engine-identity.ts";
import {
  assertNativeComposeMaterialAuthority,
  type NativeComposeGenerationStore,
  type NativeComposeMaterialAuthority,
  type NativeComposeMaterialBinding,
} from "./native-compose-generation.ts";
import { createNativeComposeProbe } from "./native-compose-ownership.ts";
import {
  type HeldDirectory,
  holdDirectory,
  observeNativeComposePrivateHostSession,
  privateDirectory,
  readPrivate,
  recheckDirectories,
  sameFile,
  writeExclusive,
} from "./native-compose-private-state.ts";
import {
  captureNativeComposeStorageReadonlyCarrierIntent,
  consumeNativeComposeStorageCarrierCompletion,
  type NativeComposeStorageCarrierCompletion,
  type NativeComposeStorageReadonlyCarrierIntent,
} from "./native-compose-storage-carrier-journal.ts";
import { readNativeComposeStorageCommandExecutable } from "./native-compose-storage-command-executable.ts";
import {
  type NativeComposeStorageCommandObservation,
  readNativeComposeStorageCommandObservation,
  recheckNativeComposeStorageRemovedCommands,
} from "./native-compose-storage-command-reader.ts";
import {
  armNativeComposeStorageCommand,
  createNativeComposeStorageCommandOwner,
  invalidateNativeComposeStorageCommandOwner,
  type NativeComposeStorageArmedCommand,
  type NativeComposeStorageCommandChild,
  type NativeComposeStorageCommandExecutable,
  type NativeComposeStorageCommandKind,
  type NativeComposeStorageCommandOwner,
  nativeComposeStorageCommandFixedInvocationHash,
  nativeComposeStorageCommandHash,
  nativeComposeStorageCommandOwnerConfirmed,
  nativeComposeStorageCommandSourceHash,
  publishNativeComposeStorageCommandChild,
  settleNativeComposeStorageCommand,
} from "./native-compose-storage-command-record.ts";
import {
  NATIVE_STORAGE_DOCKER_DEPENDENCIES,
  nativeComposeStorageDockerHelper,
  nativeComposeStorageDockerImageReference,
  selectNativeComposeStorageDockerDependency,
} from "./native-compose-storage-witness-docker-artifact.ts";
import { nativeComposeStorageIdentityProbe } from "./native-compose-storage-witness-docker-identity.ts";
import {
  assertNativeComposeStorageDockerCarrierVolume,
  inspectNativeComposeStorageDockerVolume,
  observeNativeComposeStorageDockerTarget,
} from "./native-compose-storage-witness-docker-inventory.ts";
import {
  createNativeComposeStorageDockerEmptyLeaf,
  holdNativeComposeStorageDockerIo,
} from "./native-compose-storage-witness-docker-io.ts";
import {
  checkNativeComposeStorageDockerCarrier,
  checkNativeComposeStorageReadonlyCarrierRecovery,
  NATIVE_STORAGE_CARRIER_FORMAT,
  NATIVE_STORAGE_CARRIER_LABEL,
  type NativeComposeStorageDockerCarrier,
  nativeComposeStorageDockerCarrierPolicy,
  nativeComposeStorageDockerCreateArgs,
} from "./native-compose-storage-witness-docker-policy.ts";
import {
  captureNativeComposeStorageXattrCarrier,
  type NativeComposeStorageXattrCarrier,
  type NativeComposeStorageXattrInvocation,
} from "./native-compose-storage-witness-xattr-carrier.ts";
import {
  encodeNativeComposeStorageXattrRequest,
  parseNativeComposeStorageXattrResponse,
  refuseNativeComposeStorageXattr as refuse,
} from "./native-compose-storage-witness-xattr-codec.ts";
import { findExecutableInPath, type RunExitEvent, run } from "./shell.ts";

const ID = /^[a-f0-9]{64}$/;
const PROCESS =
  /^(\d+)\s+(\d+)\s+(\S+)\s+((?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)\s+(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\s+\d{1,2}\s+\d{2}:\d{2}:\d{2}\s+\d{4})\s+([^\n\r]+)$/;
const TICKS = /^[1-9][0-9]*$/;
const BOOT = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/;
const CAPTURE_LIMIT = 4096;
/**
 * Post-exit settlement budget of a recorded command (group absence, boot and
 * executable identity, capture sync and settlement publication). It and the
 * identity reads must outlast an ordinary multi-second host stall: a stalled
 * owner resumes with its timer already due, so a sub-second or three-second
 * bound refused healthy commands after their daemon effect and left durable
 * uncertainty (HACK-1281). It stays finite and grants nothing.
 */
const SETTLEMENT_BUDGET_MS = 15_000;
/**
 * Floor of every cleanup step of one carrier: cleanup reads after the helper
 * exits and helper removal. Cleanup runs even after the carrier's own deadline
 * has passed (it is never clipped to it), so this floor keeps a just-expired
 * carrier able to remove its helper.
 */
export const NATIVE_STORAGE_CLEANUP_FLOOR_MS = 10_000;
/**
 * Ceiling of one Docker read probe (`createNativeComposeProbe` accepts at most
 * 60 s) and of every cleanup step, so a hung engine can stall neither a read
 * nor cleanup beyond it.
 */
export const NATIVE_STORAGE_PROBE_CEILING_MS = 60_000;
/**
 * Timeout of one Docker probe or command inside a storage carrier, from the
 * carrier's remaining `HACK_NATIVE_STORAGE_TIMEOUT_MS` budget (HACK-1369).
 * Earlier fixed 15 s/10 s caps refused a healthy but slow helper start on
 * loaded hosts as `probe-timeout` while most of the 90 s budget remained.
 * - `command` (volume create, helper create/start): the remaining budget, so a
 *   timeout still fires exactly at the carrier's end.
 * - `read` (reads and target observation): the remaining budget, at most
 *   {@link NATIVE_STORAGE_PROBE_CEILING_MS}.
 * - `cleanup` (post-exit reads and helper removal): its own bound, the remaining
 *   budget clamped to [{@link NATIVE_STORAGE_CLEANUP_FLOOR_MS},
 *   {@link NATIVE_STORAGE_PROBE_CEILING_MS}], never clipped to the deadline.
 * Every value is finite. A non-cleanup value at or below zero is refused by the
 * probe or command before it spawns; it grants nothing and relaxes no check.
 */
export function nativeComposeStorageProbeTimeoutMs(opts: {
  readonly kind: "read" | "command" | "cleanup";
  readonly deadline: number;
  readonly now?: number;
}): number {
  const remaining = opts.deadline - (opts.now ?? Date.now());
  if (opts.kind === "cleanup") {
    return Math.min(
      NATIVE_STORAGE_PROBE_CEILING_MS,
      Math.max(NATIVE_STORAGE_CLEANUP_FLOOR_MS, remaining)
    );
  }
  return opts.kind === "read"
    ? Math.min(NATIVE_STORAGE_PROBE_CEILING_MS, remaining)
    : remaining;
}
// A late/unconfirmed publication cannot release its original held directory FDs.
const unsettledCommandFiles = new Set<readonly HeldDirectory[]>();
type Selection = { readonly name: string; readonly storage: string };
type Context = {
  readonly authority: NativeComposeMaterialAuthority;
  readonly store: NativeComposeGenerationStore;
  readonly engineId: string;
  readonly signal: AbortSignal;
  readonly deadline: number;
  /** Original records for readonly verify only; root/seed retain legacy unknown recovery. */
  readonly originalCommandRecords?: true;
};
type Files = {
  readonly held: readonly HeldDirectory[];
  readonly path: string;
  readonly program: string;
  readonly input: string;
  readonly programInfo: Awaited<ReturnType<typeof writeExclusive>>;
  readonly inputInfo: Awaited<ReturnType<typeof writeExclusive>>;
  readonly requestText: string;
  readonly captures: {
    readonly path: string;
    readonly info: Awaited<ReturnType<typeof writeExclusive>>;
  }[];
};
function same(left: unknown, right: unknown): boolean {
  return JSON.stringify(left) === JSON.stringify(right);
}
/**
 * The same fixed refusal for a mismatch that no carrier deadline can produce,
 * tagged with its observed reason. Untagged, such a refusal has no observed
 * cause, so one caught after its carrier deadline would be reported as
 * `storage-budget`. It grants nothing and changes no check, deadline or retention.
 */
function refuseObserved(
  stage: NativeComposeEffectRefusal["stage"],
  reason: "private-state" | "helper-policy-stability"
): never {
  try {
    return refuse();
  } catch (error) {
    retainNativeComposeEffectRefusal(error, { stage, reason });
    throw error;
  }
}
/**
 * Refuse unless the saved material binding is unchanged across a carrier step.
 * A change is saved private state, so it reports `private-state` at `stage`,
 * like a binding read that itself refuses.
 */
export function assertNativeComposeStorageBindingUnchanged(opts: {
  readonly stage: NativeComposeEffectRefusal["stage"];
  readonly before: NativeComposeMaterialBinding;
  readonly after: NativeComposeMaterialBinding;
}): void {
  if (!same(opts.before, opts.after)) {
    refuseObserved(opts.stage, "private-state");
  }
}
/**
 * Refuse unless a re-inspected helper carrier keeps the creation time and fixed
 * policy captured after its creation. A change reports `helper-policy-stability`
 * at `storage-helper-policy`, the stage of every other carrier policy refusal.
 * Callers check the carrier's state separately.
 */
export function assertNativeComposeStorageCarrierStable(
  observed: NativeComposeStorageDockerCarrier,
  known: { readonly createdAt: string; readonly policy: string }
): void {
  if (
    !(
      observed.createdAt === known.createdAt &&
      nativeComposeStorageDockerCarrierPolicy(observed) === known.policy
    )
  ) {
    refuseObserved("storage-helper-policy", "helper-policy-stability");
  }
}
/**
 * Refuse unless a stopped helper carrier, inspected again, still shows the
 * exact stopped state first observed. A change is the same instability as a
 * changed creation time or policy, so it reports `helper-policy-stability` at
 * `storage-helper-policy`; untagged, such a refusal caught after the carrier
 * deadline would read `storage-budget`.
 */
export function assertNativeComposeStorageCarrierStateUnchanged(
  observed: NativeComposeStorageDockerCarrier,
  stopped: NativeComposeStorageDockerCarrier
): void {
  if (!same(observed.state, stopped.state)) {
    refuseObserved("storage-helper-policy", "helper-policy-stability");
  }
}
function lifetime(context: Context): void {
  if (context.signal.aborted) {
    // Same refusal; only its effect reason names the cancellation. A plain
    // refusal here reached every carrier boundary, including the helper
    // start's pre-spawn check, as `unclassified` (HACK-1365).
    refuseCommand("probe-cancel");
  }
  if (Date.now() >= context.deadline) {
    // Same refusal; only its effect reason names the exhausted storage budget.
    const error = new Error(
      "Native storage xattr proof refused; values omitted."
    );
    markNativeComposeStorageBudgetRefusal(error);
    throw error;
  }
}
async function current(
  context: Context,
  selection?: Selection,
  effect = false
): Promise<NativeComposeMaterialBinding> {
  const saved = await context.store.loadCurrent();
  const generation =
    (await context.store.loadPending()) ?? saved.generation ?? refuse();
  if (selection) {
    const document = await context.store.readGenerationDocument(generation);
    const selected =
      isRecord(document.volumes) &&
      Object.hasOwn(document.volumes, selection.storage)
        ? document.volumes[selection.storage]
        : null;
    const declared = isRecord(selected) && selected.name === selection.name;
    const retained =
      saved.storageWitnesses?.some(
        (entry) =>
          entry.name === selection.name && entry.storage === selection.storage
      ) ?? false;
    if (!(declared || (!effect && retained))) {
      return refuse();
    }
  }
  return await assertNativeComposeMaterialAuthority({
    authority: context.authority,
    generation,
    phase: effect ? "storage-create" : "inspect",
  });
}
function engine(
  probe: ReturnType<typeof createNativeComposeProbe>,
  context: Context
): Promise<void> {
  return probe(["info", "--format", "{{json .ID}}"]).then((text) => {
    if (JSON.parse(text) !== context.engineId) {
      refuse();
    }
  });
}
async function image(
  probe: ReturnType<typeof createNativeComposeProbe>,
  dependency = NATIVE_STORAGE_DOCKER_DEPENDENCIES["linux/arm64"] ?? refuse()
): Promise<void> {
  const value: unknown = JSON.parse(
    await probe([
      "image",
      "inspect",
      "--format",
      '{"id":{{json .Id}},"os":{{json .Os}},"arch":{{json .Architecture}},"volumes":{{json (index .Config "Volumes")}}}',
      nativeComposeStorageDockerImageReference(dependency.artifact),
    ])
  );
  if (
    !(
      isRecord(value) &&
      typeof value.id === "string" &&
      dependency.imageIds.includes(value.id) &&
      value.os === "linux" &&
      value.arch === dependency.artifact.platform.slice(6) &&
      value.volumes === null
    )
  ) {
    return refuse();
  }
}
export { image as assertNativeComposeStorageDockerImage };
async function invocationFiles(
  context: Context,
  input: NativeComposeStorageXattrInvocation
): Promise<Files> {
  const held: HeldDirectory[] = [];
  try {
    const owner = await holdDirectory(
      join(
        context.store.identity.checkoutRoot,
        ".hack",
        ".internal",
        "native-compose",
        context.store.identity.instanceId
      ),
      true
    );
    held.push(owner);
    const root = await privateDirectory(join(owner.path, "storage-carriers"));
    held.push(root);
    await owner.file.sync();
    const path = join(root.path, input.invocationId);
    await mkdir(path, { mode: 0o700 });
    await root.file.sync();
    const directory = await holdDirectory(path, true);
    held.push(directory);
    const program = join(path, "helper.mjs"),
      request = join(path, "request.json");
    const programInfo = await writeExclusive(
      program,
      nativeComposeStorageDockerHelper()
    );
    const requestText = encodeNativeComposeStorageXattrRequest(input.request);
    const inputInfo = await writeExclusive(request, requestText);
    // read-only guest code, private owned parent. This leaf is not executable on the host.
    const file = await open(program, constants.O_RDONLY | constants.O_NOFOLLOW);
    try {
      await file.chmod(0o444);
      await file.sync();
    } finally {
      await file.close();
    }
    await directory.file.sync();
    await recheckDirectories(held);
    return {
      held,
      path,
      program,
      input: request,
      programInfo,
      inputInfo,
      requestText,
      captures: [],
    };
  } catch {
    await Promise.allSettled(held.map((directory) => directory.file.close()));
    return refuse();
  }
}
async function retireInvocationFiles(
  files: Files,
  check?: () => Promise<void>,
  beforeRemove?: () => void
): Promise<void> {
  await checkFiles(files);
  const owned = [
    { path: files.program, info: files.programInfo },
    { path: files.input, info: files.inputInfo },
    ...files.captures,
  ];
  const names = owned
    .map((file) => file.path.slice(files.path.length + 1))
    .sort();
  if (!same((await readdir(files.path)).sort(), names)) {
    return refuse();
  }
  if (check) {
    await check();
  }
  for (const file of owned) {
    await recheckDirectories(files.held);
    const named = await lstat(file.path);
    if (
      !(
        named.isFile() &&
        named.nlink === 1 &&
        named.uid === process.getuid?.() &&
        sameFile(named, file.info)
      )
    ) {
      return refuse();
    }
    beforeRemove?.();
    await unlink(file.path);
  }
  await files.held.at(-1)?.file.sync();
  // The known helper and every owned host group are absent before this retirement.
  await rmdir(files.path);
  await files.held.at(-2)?.file.sync();
}
async function checkFiles(files: Files): Promise<void> {
  await recheckDirectories(files.held);
  for (const [path, original, text] of [
    [files.program, files.programInfo, nativeComposeStorageDockerHelper()],
    [files.input, files.inputInfo, files.requestText],
  ] as const) {
    const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW);
    try {
      const before = await file.stat();
      if (
        !(
          before.isFile() &&
          before.nlink === 1 &&
          before.uid === process.getuid?.() &&
          sameFile(before, original) &&
          before.size === Buffer.byteLength(text) &&
          (before.mode & 0o777) === (path === files.program ? 0o444 : 0o600)
        )
      ) {
        return refuse();
      }
      const bytes = await file.readFile();
      const after = await file.stat(),
        named = await lstat(path);
      if (
        !(
          sameFile(after, before) &&
          sameFile(named, before) &&
          bytes.toString("utf8") === text &&
          after.mtimeMs === before.mtimeMs &&
          after.ctimeMs === before.ctimeMs
        )
      ) {
        return refuse();
      }
    } finally {
      await file.close();
    }
  }
}

/** Reopen only the original private helper/request. Captures are deliberately
 * neither consumed as settlement evidence nor removed by recovery observation. */
async function savedInvocationFiles(opts: {
  readonly context: Context;
  readonly intent: NativeComposeStorageReadonlyCarrierIntent;
  readonly requestText: string;
}): Promise<Files> {
  const held: HeldDirectory[] = [];
  try {
    const owner = await holdDirectory(
      join(
        opts.context.store.identity.checkoutRoot,
        ".hack",
        ".internal",
        "native-compose",
        opts.context.store.identity.instanceId
      ),
      true
    );
    held.push(owner);
    const root = await holdDirectory(
      join(owner.path, "storage-carriers"),
      true
    );
    held.push(root);
    const directory = await holdDirectory(
      join(root.path, opts.intent.invocationId),
      true
    );
    held.push(directory);
    const program = join(directory.path, "helper.mjs");
    const input = join(directory.path, "request.json");
    const original = await readPrivate(input, 4096);
    if (original.text !== opts.requestText) {
      return refuse();
    }
    const files: Files = {
      held,
      path: directory.path,
      program,
      input,
      programInfo: await lstat(program),
      inputInfo: original.info,
      requestText: opts.requestText,
      captures: [],
    };
    await checkFiles(files);
    return files;
  } catch {
    await Promise.allSettled(held.map((directory) => directory.file.close()));
    return refuse();
  }
}

/** Saved readonly verification observation only. No helper start/exec/removal,
 * kernel invocation, file retirement, journal completion or volume effect occurs.
 * A stopped guest helper does not establish original host-command settlement. */
async function assertRemovedCarrier(
  read: ReturnType<typeof createNativeComposeProbe>,
  invocationId: string,
  id: string
): Promise<void> {
  const text = await read([
    "container",
    "ls",
    "-a",
    "--no-trunc",
    "--format",
    "{{json .ID}}",
  ]);
  const rows: unknown[] =
    text.trim() === ""
      ? []
      : text
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line));
  if (
    rows.some((row) => typeof row !== "string" || !ID.test(row)) ||
    new Set(rows).size !== rows.length ||
    rows.includes(id)
  ) {
    return refuse();
  }
  const selected = await read([
    "container",
    "ls",
    "-a",
    "--no-trunc",
    "--filter",
    `label=${NATIVE_STORAGE_CARRIER_LABEL}=${invocationId}`,
    "--format",
    "{{json .ID}}",
  ]);
  if (selected.trim() !== "") {
    return refuse();
  }
}
async function savedCarrierRecovery(opts: {
  readonly context: Context;
  readonly intent: NativeComposeStorageReadonlyCarrierIntent;
  readonly request: NativeComposeStorageXattrInvocation["request"];
  readonly assertUnchanged: () => Promise<void>;
  readonly completeRemoved?: (check: () => Promise<void>) => Promise<void>;
}): Promise<{
  readonly helperState: "created" | "exited" | "absent";
  readonly commands: NativeComposeStorageCommandObservation | null;
}> {
  const context = Object.freeze({ ...opts.context });
  const intent = captureNativeComposeStorageReadonlyCarrierIntent(opts.intent);
  const request = structuredClone(opts.request);
  const assertUnchanged = opts.assertUnchanged;
  const completeRemoved = opts.completeRemoved;
  if (
    intent.operation !== "verify" ||
    intent.readonly !== true ||
    request.operation !== "verify" ||
    !(context.signal instanceof AbortSignal) ||
    !Number.isSafeInteger(context.deadline) ||
    typeof assertUnchanged !== "function"
  ) {
    return refuse();
  }
  const docker = findExecutableInPath("docker") ?? refuse();
  const selectors = [
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CERT_PATH",
  ].map((key) => [key, process.env[key]] as const);
  const tool = () => {
    lifetime(context);
    if (
      findExecutableInPath("docker") !== docker ||
      selectors.some(([key, value]) => process.env[key] !== value)
    ) {
      refuse();
    }
  };
  const binding = async () => {
    await assertUnchanged();
    tool();
    const state = await context.store.loadCurrent();
    const generation =
      (await context.store.loadPending()) ?? state.generation ?? refuse();
    return await assertNativeComposeMaterialAuthority({
      authority: context.authority,
      generation,
      phase: completeRemoved
        ? "storage-recovery-finish"
        : "storage-recovery-observe",
    });
  };
  const before = await binding();
  if (
    intent.engineId !== context.engineId ||
    intent.ownerToken !== before.identity.ownerToken ||
    intent.runtimeIdentity !== before.identity.composeProject ||
    intent.scope.generationId !== before.generationId ||
    intent.scope.currentGenerationId !== before.currentGenerationId ||
    intent.scope.pendingGenerationId !== before.pendingGenerationId ||
    intent.scope.pendingToken !== before.pendingToken
  ) {
    return refuse();
  }
  const files = await savedInvocationFiles({
    context,
    intent,
    requestText: encodeNativeComposeStorageXattrRequest(request),
  });
  try {
    const guard = async () => {
      tool();
      await checkFiles(files);
      if (!same(before, await binding())) {
        return refuse();
      }
      tool();
    };
    const read: ReturnType<typeof createNativeComposeProbe> = async (args) => {
      await guard();
      const result = await createNativeComposeProbe({
        signal: context.signal,
        timeoutMs: nativeComposeStorageProbeTimeoutMs({
          kind: "read",
          deadline: context.deadline,
        }),
      })(args);
      await guard();
      return result;
    };
    const dependency = selectNativeComposeStorageDockerDependency({
      engineId: context.engineId,
      daemon: JSON.parse(
        await read([
          "info",
          "--format",
          '{"id":{{json .ID}},"os":{{json .OSType}},"arch":{{json .Architecture}}}',
        ])
      ),
    });
    if (!same(dependency.artifact, intent.artifact)) {
      return refuse();
    }
    await image(read, dependency);
    const invocation = async () => {
      await engine(read, context);
      const text = await read([
        "container",
        "ls",
        "-a",
        "--no-trunc",
        "--filter",
        `label=${NATIVE_STORAGE_CARRIER_LABEL}=${intent.invocationId}`,
        "--format",
        "{{json .ID}}",
      ]);
      const rows: unknown[] =
        text.trim() === ""
          ? []
          : text
              .trim()
              .split("\n")
              .map((line) => JSON.parse(line));
      if (!same(rows, [intent.created.id])) {
        return refuse();
      }
    };
    const helper = async () => {
      await engine(read, context);
      const carrier = checkNativeComposeStorageReadonlyCarrierRecovery({
        value: JSON.parse(
          await read([
            "container",
            "inspect",
            "--format",
            NATIVE_STORAGE_CARRIER_FORMAT,
            intent.created.id,
          ])
        ),
        input: {
          ...intent,
          request,
          target: {
            engineId: intent.engineId,
            runtimeIdentity: intent.runtimeIdentity,
            ownerToken: intent.ownerToken,
            name: intent.volume.name,
            storage: intent.volume.storage,
            volume: intent.volume,
            mountpoint: `/var/lib/docker/volumes/${intent.volume.name}/_data`,
            driver: "local",
            options: {},
            holders: [],
          },
        },
        program: files.program,
        imageIds: dependency.imageIds,
        created: intent.created,
      });
      return carrier;
    };
    const target = async () => {
      const selected = await observeNativeComposeStorageDockerTarget({
        probe: read,
        current: before,
        selection: intent.volume,
        engineId: context.engineId,
        stopped: true,
        carrier: { ...intent.created, invocationId: intent.invocationId },
      });
      if (
        !same(selected.volume, intent.volume) ||
        selected.holders.length !== 0
      ) {
        return refuse();
      }
      return selected;
    };
    const records = async (
      state: "created" | "exited" | "absent",
      helperExitCode: number
    ) => {
      const directory = files.held.at(-1) ?? refuse();
      const input: NativeComposeStorageXattrInvocation = {
        recordCreated: async () => refuse(),
        invocationId: intent.invocationId,
        artifact: intent.artifact,
        target: {
          engineId: intent.engineId,
          runtimeIdentity: intent.runtimeIdentity,
          ownerToken: intent.ownerToken,
          name: intent.volume.name,
          storage: intent.volume.storage,
          volume: intent.volume,
          mountpoint: `/var/lib/docker/volumes/${intent.volume.name}/_data`,
          driver: "local",
          options: {},
          holders: [],
        },
        readonly: true,
        uid: intent.uid,
        gid: intent.gid,
        request,
        scope: intent.scope,
      };
      const executable = await commandExecutable(docker),
        wrapper = await commandExecutable("/bin/sh");
      return await readNativeComposeStorageCommandObservation({
        directory,
        binding: {
          invocationId: intent.invocationId,
          engineId: context.engineId,
          sourceHash: nativeComposeStorageCommandSourceHash(before),
          fixedInvocationHash:
            nativeComposeStorageCommandFixedInvocationHash(input),
          helperHash: nativeComposeStorageCommandHash(
            nativeComposeStorageDockerHelper()
          ),
          requestHash: nativeComposeStorageCommandHash(files.requestText),
          directory: { dev: directory.info.dev, ino: directory.info.ino },
        },
        executable,
        wrapper,
        createArgumentsHash: nativeComposeStorageCommandHash(
          JSON.stringify([
            docker,
            ...nativeComposeStorageDockerCreateArgs({
              input,
              program: files.program,
            }),
          ])
        ),
        removeArgumentsHash: nativeComposeStorageCommandHash(
          JSON.stringify([docker, "rm", intent.created.id])
        ),
        startArgumentsHash: nativeComposeStorageCommandHash(
          JSON.stringify([docker, "start", "-ai", intent.created.id])
        ),
        created: intent.created,
        helperState: state,
        helperExitCode,
        request,
        hostSession: observeNativeComposePrivateHostSession,
        check: async () => {
          await guard();
          if (
            !(
              same(executable, await commandExecutable(docker)) &&
              same(wrapper, await commandExecutable("/bin/sh"))
            )
          ) {
            return refuse();
          }
          tool();
        },
      });
    };
    if (completeRemoved) {
      const original = await records("absent", 0);
      const checkRemoved = async () => {
        await engine(read, context);
        await assertRemovedCarrier(
          read,
          intent.invocationId,
          intent.created.id
        );
        const first = await target();
        await recheckNativeComposeStorageRemovedCommands(original);
        const second = await target();
        await assertRemovedCarrier(
          read,
          intent.invocationId,
          intent.created.id
        );
        await engine(read, context);
        if (!same(first, second)) {
          return refuse();
        }
        await recheckNativeComposeStorageRemovedCommands(original);
        await guard();
      };
      await checkRemoved();
      await completeRemoved(checkRemoved);
      return Object.freeze({ helperState: "absent" as const, commands: null });
    }
    await invocation();
    const first = await helper();
    const firstTarget = await target();
    const second = await helper();
    const secondTarget = await target();
    await invocation();
    if (
      !same(first.state, second.state) ||
      nativeComposeStorageDockerCarrierPolicy(first) !==
        nativeComposeStorageDockerCarrierPolicy(second) ||
      !same(firstTarget, secondTarget)
    ) {
      return refuse();
    }
    await engine(read, context);
    await guard();
    const state = second.state.Status;
    if (state !== "created" && state !== "exited") {
      return refuse();
    }
    // Legacy/incomplete records remain an explicit unknown observation.
    let commands: NativeComposeStorageCommandObservation | null = null;
    try {
      commands = await records(state, Number(second.state.ExitCode));
    } catch {
      commands = null;
    }
    await guard();
    return Object.freeze({ helperState: state, commands });
  } catch {
    return refuse();
  } finally {
    await Promise.all(files.held.map((directory) => directory.file.close()));
  }
}
/** Observation only: a retained helper never gains mutation authority. */
export async function observeNativeComposeStorageDockerCarrierRecovery(
  opts: Parameters<typeof savedCarrierRecovery>[0]
) {
  if (opts.completeRemoved !== undefined) {
    return refuse();
  }
  const result = await savedCarrierRecovery(opts);
  if (result.helperState === "absent") {
    return refuse();
  }
  return { helperState: result.helperState, commands: result.commands };
}
/** Reconcile only independently absent readonly work with a complete successful
 * original prefix. The owning witness supplies the exact intent CAS. No engine mutation. */
export async function reconcileNativeComposeStorageDockerCarrierRecovery(
  opts: Parameters<typeof savedCarrierRecovery>[0] & {
    readonly completeRemoved: (check: () => Promise<void>) => Promise<void>;
  }
): Promise<void> {
  const result = await savedCarrierRecovery(opts);
  if (result.helperState !== "absent") {
    return refuse();
  }
}
/**
 * Post-exit group-absence budget of an unrecorded command (an identity read or
 * a legacy root/seed command). A recorded command shares its settlement budget
 * instead. Fixed and finite; exhaustion refuses as `probe-budget`.
 */
const UNRECORDED_GROUP_BUDGET_MS = 3000;
/**
 * Waits until the exited command's process group is proven absent: only `ESRCH`
 * proves it. `EPERM` means the group still has a member this process cannot
 * signal. macOS can answer it just after the last member exited (seen once in
 * 400 exits on a loaded host), so it is not absence: the wait continues to the
 * same deadline (HACK-1463). Refusing it at once refused healthy commands as
 * `unclassified` on a loaded host. Every deadline here is monotonic
 * (`performance.now`), like the handshake and settlement budgets: a wall-clock
 * step cannot shorten or extend the wait.
 */
async function groupAbsent(
  pid: number,
  monotonicDeadline?: number
): Promise<void> {
  if (!(Number.isInteger(pid) && pid > 1)) {
    return refuse();
  }
  const deadline =
    monotonicDeadline ?? performance.now() + UNRECORDED_GROUP_BUDGET_MS;
  while (true) {
    try {
      process.kill(-pid, 0);
    } catch (error: unknown) {
      if (isRecord(error) && error.code === "ESRCH") {
        return;
      }
      if (!(isRecord(error) && error.code === "EPERM")) {
        return refuse();
      }
    }
    if (performance.now() >= deadline) {
      return refuseCommand("probe-budget");
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
}
/** Every identity check runs per call; only an unchanged stat identity skips the
 * content read for the rest of this command. */
const commandExecutable = readNativeComposeStorageCommandExecutable;
async function boundedHostFile(path: string): Promise<string> {
  const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const buffer = Buffer.alloc(4097);
    const result = await file.read(buffer, 0, buffer.length, 0);
    if (result.bytesRead === 0 || result.bytesRead > 4096) {
      return refuse();
    }
    return new TextDecoder("utf-8", { fatal: true }).decode(
      buffer.subarray(0, result.bytesRead)
    );
  } finally {
    await file.close();
  }
}
async function commandProcess(opts: {
  readonly pid: number;
  readonly read: (args: readonly string[]) => Promise<string>;
}): Promise<{
  readonly uid: number;
  readonly group: number;
  readonly state: string;
  readonly birth: string;
  readonly executable: string;
}> {
  if (!Number.isSafeInteger(opts.pid) || opts.pid <= 1) {
    return refuse();
  }
  const output = (
    await opts.read([
      "/bin/ps",
      "-p",
      String(opts.pid),
      "-o",
      "uid=,pgid=,state=,lstart=,comm=",
    ])
  ).trim();
  const match = PROCESS.exec(output);
  if (!match) {
    return refuse();
  }
  let birth = match[4]?.replace(/\s+/g, " ") ?? refuse();
  let executable = match[5] ?? refuse();
  if (process.platform === "linux") {
    const stat = await boundedHostFile(`/proc/${opts.pid}/stat`);
    const close = stat.lastIndexOf(")");
    const ticks = stat.slice(close + 2).split(" ")[19];
    if (close <= 0 || !ticks || !TICKS.test(ticks)) {
      return refuse();
    }
    birth = `${birth}|${ticks}`;
    executable = await realpath(`/proc/${opts.pid}/exe`);
  }
  return {
    uid: Number(match[1]),
    group: Number(match[2]),
    state: match[3] ?? refuse(),
    birth,
    executable,
  };
}
async function commandBoot(
  read: (args: readonly string[]) => Promise<string>
): Promise<string> {
  let value: string;
  if (process.platform === "darwin") {
    value = (await read(["/usr/sbin/sysctl", "-n", "kern.bootsessionuuid"]))
      .trim()
      .toLowerCase();
  } else if (process.platform === "linux") {
    value = (await boundedHostFile("/proc/sys/kernel/random/boot_id")).trim();
  } else {
    return refuse();
  }
  if (
    value.length !== 36 ||
    !BOOT.test(value) ||
    value === "00000000-0000-0000-0000-000000000000"
  ) {
    return refuse();
  }
  return value;
}
/** No callback can reject before the shared owner awaits exit. A rejected owner or
 * unproven group retains the journal; daemon effects are never inferred from exit. */
type StorageCommandRefusal = Exclude<
  NativeComposeEffectRefusal["reason"],
  "unclassified"
>;
const storageCommandRefusals = new WeakMap<object, StorageCommandRefusal>();
/** The same fixed refusal, keeping only its closed command cause (a timed-out or
 * cancelled child, an exhausted publication/settlement budget, or the classified
 * cause of a rewrapped admission rejection) for the effect diagnostic. A replaced
 * `source` refusal keeps its issued owner boundary (for example a helper policy
 * refusal observed during admission), so a later carrier boundary cannot relabel
 * it. It grants nothing and changes no check, deadline or retention. */
function refuseCommand(
  reason: StorageCommandRefusal | undefined,
  source?: unknown
): never {
  const error = new Error(
    "Native storage xattr proof refused; values omitted."
  );
  if (reason) {
    storageCommandRefusals.set(error, reason);
  }
  copyNativeComposeEffectRefusal(source, error);
  throw error;
}
function storageCommandRefusal(
  error: unknown
): StorageCommandRefusal | undefined {
  return typeof error === "object" && error !== null
    ? storageCommandRefusals.get(error)
    : undefined;
}
/**
 * Closed cause of a rejection that a recorded command rewraps as its own fixed
 * refusal: its own command cause, else the trusted effect classification of the
 * original (for example a cancelled or timed-out admission probe, or an
 * exhausted storage budget). Without it a known cause reached the effect
 * boundary as `unclassified` (HACK-1365). Never reads the message or cause.
 */
function commandCause(error: unknown): StorageCommandRefusal | undefined {
  const own = storageCommandRefusal(error);
  if (own) {
    return own;
  }
  const reason = nativeComposeEffectReason(error);
  return reason === "unclassified" ? undefined : reason;
}
function exitRefusal(
  exit: RunExitEvent | null
): StorageCommandRefusal | undefined {
  if (exit?.timedOut) {
    return "probe-timeout";
  }
  return exit?.cancelled ? "probe-cancel" : undefined;
}
/** Effect reason for a carrier boundary: a classified command cause first. */
export function nativeComposeStorageCarrierReason(
  error: unknown
): NativeComposeEffectRefusal["reason"] {
  return storageCommandRefusal(error) ?? nativeComposeEffectReason(error);
}
/**
 * Reasons an expired carrier deadline itself can produce: every probe and
 * command inside a carrier is clipped to the remaining budget (a timeout or
 * budget refusal), its lifetime check marks `storage-budget`, and a refusal
 * with no observed cause stays `unclassified`. Any other reason, such as a
 * helper policy refusal, was observed independently of the deadline.
 */
const deadlineReasons: ReadonlySet<NativeComposeEffectRefusal["reason"]> =
  new Set(["probe-timeout", "probe-budget", "storage-budget", "unclassified"]);
/**
 * Effect reason at a carrier boundary of one storage carrier. A refusal that
 * already carries its own observed reason (an issued boundary such as a helper
 * policy refusal, or a classified command cause) keeps it even when it is caught
 * after the deadline, so an operator is not sent to raise the storage budget for
 * a policy failure. Only a deadline-shaped refusal (timeout, budget, lifetime
 * mark or no observed cause) whose carrier deadline, the named
 * `HACK_NATIVE_STORAGE_TIMEOUT_MS` storage budget, has expired and whose carrier
 * was not cancelled names that budget. Diagnostics only: no check, deadline or
 * retention changes.
 */
export function nativeComposeStorageCarrierBudgetReason(opts: {
  readonly error: unknown;
  readonly signal: AbortSignal;
  readonly deadline: number;
  readonly now?: () => number;
}): NativeComposeEffectRefusal["reason"] {
  const now = opts.now ?? Date.now;
  const issued = nativeComposeEffectRefusal(opts.error)?.reason;
  const observed =
    issued && issued !== "unclassified"
      ? issued
      : nativeComposeStorageCarrierReason(opts.error);
  if (
    deadlineReasons.has(observed) &&
    !opts.signal.aborted &&
    now() >= opts.deadline
  ) {
    return "storage-budget";
  }
  return observed;
}

export async function runNativeComposeStorageDockerCommand(supplied: {
  readonly context: Pick<Context, "signal" | "deadline">;
  readonly files: Pick<
    Files,
    "held" | "path" | "input" | "inputInfo" | "requestText" | "captures"
  >;
  readonly args: readonly string[];
  readonly beforeSpawn: () => void;
  readonly assertAdmitted: () => Promise<void>;
  readonly timeoutMs: number;
  readonly cleanup?: boolean;
  readonly originalCommand?: {
    readonly owner: NativeComposeStorageCommandOwner;
    readonly kind: NativeComposeStorageCommandKind;
    readonly carrier: {
      readonly id: string;
      readonly createdAt: string;
    } | null;
  };
}): Promise<{ readonly exitCode: number; readonly stdout: string }> {
  const opts = {
    ...supplied,
    context: { ...supplied.context },
    args: [...supplied.args],
    originalCommand: supplied.originalCommand
      ? { ...supplied.originalCommand }
      : undefined,
  };
  const capture = randomBytes(16).toString("hex");
  const stdout = join(opts.files.path, `${capture}.stdout`),
    stderr = join(opts.files.path, `${capture}.stderr`);
  const out = await createNativeComposeStorageDockerEmptyLeaf(stdout),
    err = await createNativeComposeStorageDockerEmptyLeaf(stderr);
  opts.files.captures.push(
    { path: stdout, info: out },
    { path: stderr, info: err }
  );
  await opts.files.held.at(-1)?.file.sync();
  const io = await holdNativeComposeStorageDockerIo({
    directories: opts.files.held,
    input: {
      path: opts.files.input,
      info: opts.files.inputInfo,
      text: opts.files.requestText,
    },
    stdout: { path: stdout, info: out },
    stderr: { path: stderr, info: err },
    limit: CAPTURE_LIMIT,
  });
  let admitted = false,
    settled = false,
    pid = 0,
    exit: RunExitEvent | null = null;
  let armed: NativeComposeStorageArmedCommand | null = null;
  let publicationRefused = false;
  let publicationCause: StorageCommandRefusal | undefined;
  // The first refusal that stopped publication; only its issued boundary is kept.
  let publicationSource: unknown;
  const cancellation = new AbortController();
  // Every path that stops publication records it here, and every later refusal
  // of this command is the same fixed refusal with the first cause and issued
  // boundary, so no single path can drop the observed reason.
  const stopPublication = (
    error: unknown,
    cause = commandCause(error)
  ): void => {
    publicationRefused = true;
    publicationCause ??= cause;
    publicationSource ??= error;
    if (opts.originalCommand) {
      invalidateNativeComposeStorageCommandOwner(opts.originalCommand.owner);
    }
    cancellation.abort();
  };
  const refusePublication = (): never =>
    refuseCommand(publicationCause, publicationSource);
  try {
    await opts.assertAdmitted();
    const timeoutMs = opts.cleanup
      ? opts.timeoutMs
      : Math.min(opts.timeoutMs, opts.context.deadline - Date.now());
    if (!(timeoutMs > 0)) {
      return refuseCommand("probe-budget");
    }
    const deadline = Date.now() + timeoutMs;
    let boundaryDeadline = performance.now() + timeoutMs;
    let recordingSettlement = false;
    const record = opts.originalCommand;
    const guard = () => {
      if (performance.now() >= boundaryDeadline) {
        return refuseCommand("probe-budget");
      }
      if (publicationRefused) {
        return refusePublication();
      }
      if (
        !(recordingSettlement || opts.cleanup) &&
        opts.context.signal.aborted
      ) {
        return refuseCommand("probe-cancel");
      }
    };
    const bounded = async <T>(work: Promise<T>): Promise<T> => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      // An exhausted budget refuses below before the race observes the work;
      // its own rejection must not escape as an unhandled process error.
      work.catch(() => undefined);
      try {
        guard();
        const result = await Promise.race([
          work,
          new Promise<never>((_, reject) => {
            timer = setTimeout(
              () => {
                stopPublication(undefined, "probe-budget");
                reject(
                  new Error(
                    "Original command publication unavailable; values omitted."
                  )
                );
              },
              Math.max(0, boundaryDeadline - performance.now())
            );
          }),
        ]);
        guard();
        return result;
      } catch (error) {
        stopPublication(error);
        return refusePublication();
      } finally {
        if (timer !== undefined) {
          clearTimeout(timer);
        }
      }
    };
    const read = async (args: readonly string[]) => {
      guard();
      const result = await runNativeComposeStorageDockerCommand({
        context: {
          signal: recordingSettlement
            ? new AbortController().signal
            : cancellation.signal,
          deadline:
            Date.now() + Math.max(0, boundaryDeadline - performance.now()),
        },
        files: opts.files,
        args,
        beforeSpawn: guard,
        assertAdmitted: () => {
          guard();
          return Promise.resolve();
        },
        // Shares the enclosing handshake or settlement budget; no tighter bound.
        timeoutMs: boundaryDeadline - performance.now(),
      });
      if (result.exitCode !== 0) {
        return refuse();
      }
      guard();
      return result.stdout;
    };
    let wrapper: NativeComposeStorageCommandExecutable | null = null;
    let executable: NativeComposeStorageCommandExecutable | null = null;
    let boot = "";
    if (record) {
      executable = await bounded(commandExecutable(opts.args[0] ?? refuse()));
      wrapper = await bounded(commandExecutable("/bin/sh"));
      boot = await bounded(commandBoot(read));
      const host = await bounded(commandProcess({ pid: process.pid, read }));
      if (host.uid !== process.getuid?.()) {
        return refuse();
      }
      armed = await bounded(
        armNativeComposeStorageCommand({
          owner: record.owner,
          kind: record.kind,
          host: { boot, pid: process.pid, uid: host.uid, birth: host.birth },
          executable,
          argumentsHash: nativeComposeStorageCommandHash(
            JSON.stringify(opts.args)
          ),
          deadline,
          carrier: record.carrier,
          stdout: {
            dev: out.dev,
            ino: out.ino,
            name: stdout.slice(opts.files.path.length + 1),
          },
          stderr: {
            dev: err.dev,
            ino: err.ino,
            name: stderr.slice(opts.files.path.length + 1),
          },
        })
      );
      await opts.assertAdmitted();
      guard();
    }
    // Fixed FSIZE quota bounds both inherited capture files, including daemon
    // stderr. Acceptance remains 4096 bytes; no child reopens a named file.
    let signal = opts.cleanup ? undefined : opts.context.signal;
    if (record) {
      signal = AbortSignal.any([
        cancellation.signal,
        ...(opts.cleanup ? [] : [opts.context.signal]),
      ]);
    }
    const code = await run(
      [
        "/bin/sh",
        "-c",
        record
          ? 'ulimit -f 8; kill -STOP "$$"; exec "$@"'
          : 'ulimit -f 8; exec "$@"',
        "storage-witness-command",
        ...opts.args,
      ],
      {
        cwd: nativeComposeDockerDirectory.getStore(),
        privateIo: io.descriptors,
        timeoutMs: record ? boundaryDeadline - performance.now() : timeoutMs,
        signal,
        beforeSpawn: () => {
          io.assertFresh();
          opts.beforeSpawn();
          admitted = true;
        },
        onSpawn: async (event) => {
          pid = event.ownsProcessGroup
            ? (event.processGroupId ?? event.pid)
            : 0;
          if (!(record && armed && wrapper && executable)) {
            return;
          }
          try {
            let observed = await bounded(commandProcess({ pid, read }));
            while (!observed.state.startsWith("T")) {
              await bounded(new Promise((resolve) => setTimeout(resolve, 2)));
              observed = await bounded(commandProcess({ pid, read }));
            }
            if (
              observed.group !== pid ||
              observed.uid !== process.getuid?.() ||
              (await realpath(observed.executable)) !== wrapper.path
            ) {
              return refuse();
            }
            const identity: NativeComposeStorageCommandChild = {
              pid,
              group: pid,
              birth: observed.birth,
              wrapper,
            };
            await bounded(
              publishNativeComposeStorageCommandChild(armed, identity)
            );
            await bounded(opts.assertAdmitted());
            const final = await bounded(commandProcess({ pid, read }));
            if (
              !same(final, observed) ||
              (await bounded(commandBoot(read))) !== boot ||
              !same(await bounded(commandExecutable(wrapper.path)), wrapper) ||
              !same(
                await bounded(commandExecutable(opts.args[0] ?? refuse())),
                executable
              )
            ) {
              return refuse();
            }
            io.assertFresh();
            guard();
            if (!event.resumeSuspended?.()) {
              return refuse();
            }
          } catch (error) {
            stopPublication(error);
          }
        },
        onExit: (event) => {
          exit = event;
          return Promise.resolve();
        },
      }
    );
    boundaryDeadline = performance.now() + SETTLEMENT_BUDGET_MS;
    recordingSettlement = true;
    await groupAbsent(pid, record ? boundaryDeadline : undefined);
    settled = true;
    if (record) {
      if (publicationRefused) {
        return refusePublication();
      }
      if (!(armed && exit)) {
        return refuse();
      }
      if (
        (await bounded(commandBoot(read))) !== boot ||
        !executable ||
        !same(
          await bounded(commandExecutable(opts.args[0] ?? refuse())),
          executable
        )
      ) {
        return refuse();
      }
      await bounded(io.sync());
      const captures = io.read();
      const event = exit as RunExitEvent;
      await bounded(
        settleNativeComposeStorageCommand(armed, {
          exitCode: event.exitCode,
          timedOut: event.timedOut,
          cancelled: event.cancelled,
          groupAbsent: true,
          captureMode: "held-files-quiescent",
          stdoutHash: nativeComposeStorageCommandHash(captures.stdout),
          stderrHash: nativeComposeStorageCommandHash(captures.stderr),
        })
      );
    }
    if (
      !(
        exit &&
        !(exit as RunExitEvent).timedOut &&
        !(exit as RunExitEvent).cancelled
      )
    ) {
      return refuseCommand(exitRefusal(exit));
    }
    return { exitCode: code, stdout: io.read().stdout };
  } catch (error) {
    if (opts.originalCommand) {
      invalidateNativeComposeStorageCommandOwner(opts.originalCommand.owner);
      return refuseCommand(commandCause(error), error);
    }
    throw error;
  } finally {
    const publicationKnown =
      !opts.originalCommand ||
      nativeComposeStorageCommandOwnerConfirmed(opts.originalCommand.owner);
    if ((!admitted || settled) && publicationKnown) {
      await io.close();
    } else {
      io.retainUnsettled();
      unsettledCommandFiles.add(opts.files.held);
    }
  }
}
function matchesScope(
  input: NativeComposeStorageXattrInvocation,
  binding: NativeComposeMaterialBinding
): boolean {
  return (
    input.scope.generationId === binding.generationId &&
    input.scope.currentGenerationId === binding.currentGenerationId &&
    input.scope.pendingGenerationId === binding.pendingGenerationId &&
    input.scope.pendingToken === binding.pendingToken &&
    input.target.runtimeIdentity === binding.identity.composeProject &&
    input.target.ownerToken === binding.identity.ownerToken
  );
}

/** Docker transport for ordinary native Compose command admission. It requires a
 * linux/arm64 or linux/amd64 daemon holding the exact cataloged cached helper
 * image; other daemons and uncached images refuse rather than pull or emulate.
 * PostgreSQL data roots and crash durability remain unqualified. No module
 * initialization executes Docker or the helper. */
export async function createNativeComposeDockerStorageXattrCarrier(
  opts: Context
): Promise<NativeComposeStorageXattrCarrier> {
  const context: Context = Object.freeze({ ...opts });
  const carrierReason = (error: unknown) =>
    nativeComposeStorageCarrierBudgetReason({
      error,
      signal: context.signal,
      deadline: context.deadline,
    });
  const docker = findExecutableInPath("docker") ?? refuse();
  const selectors = [
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CERT_PATH",
  ].map((key) => [key, process.env[key]] as const);
  const tool = () => {
    if (
      findExecutableInPath("docker") !== docker ||
      selectors.some(([key, value]) => process.env[key] !== value)
    ) {
      refuse();
    }
  };
  const probe = (cleanup = false) => {
    tool();
    if (!cleanup) {
      lifetime(context);
    }
    const signal = cleanup ? undefined : context.signal;
    const timeoutMs = nativeComposeStorageProbeTimeoutMs({
      kind: cleanup ? "cleanup" : "read",
      deadline: context.deadline,
    });
    return nativeComposeStorageIdentityProbe({
      probe: createNativeComposeProbe({ signal, timeoutMs }),
      signal,
      timeoutMs,
    });
  };
  let dependency: ReturnType<typeof selectNativeComposeStorageDockerDependency>;
  // Resolve the declared dependency before Expected, volume creation or any helper
  // footprint. This first platform remains explicit; emulation is not a fallback.
  try {
    const prerequisite = probe();
    const daemon: unknown = JSON.parse(
      await prerequisite([
        "info",
        "--format",
        '{"id":{{json .ID}},"os":{{json .OSType}},"arch":{{json .Architecture}}}',
      ])
    );
    dependency = selectNativeComposeStorageDockerDependency({
      daemon,
      engineId: context.engineId,
    });
    await image(prerequisite, dependency);
    nativeComposeStorageDockerHelper();
    lifetime(context);
  } catch (error) {
    const normalized = new Error(
      "Native storage witnesses require a matching pinned Linux helper dependency already cached for this daemon; no image is pulled or emulated automatically."
    );
    copyNativeComposeEffectRefusal(error, normalized);
    retainNativeComposeEffectRefusal(normalized, {
      stage: "storage-dependency",
      reason: carrierReason(error),
    });
    throw normalized;
  }
  const selectedArtifact = dependency.artifact;
  const observe = async (selection: Selection) => {
    const stage: NativeComposeEffectRefusal["stage"] = "storage-target";
    try {
      const before = await current(context, selection);
      const target = await observeNativeComposeStorageDockerTarget({
        probe: probe(),
        current: before,
        selection,
        engineId: context.engineId,
        stopped: false,
      });
      const after = await current(context, selection);
      assertNativeComposeStorageBindingUnchanged({ stage, before, after });
      lifetime(context);
      return { binding: after, target };
    } catch (error) {
      retainNativeComposeEffectRefusal(error, {
        stage,
        reason: carrierReason(error),
      });
      throw error;
    }
  };
  const inspect = async (selection: Selection) =>
    (await observe(selection)).target;
  // The closing target observation of the latest deferred-finish verify
  // invocation, after which that invocation performed no effect. Every port
  // entry consumes it, so it can answer only the next port call.
  let closing: {
    readonly invocationId: string;
    readonly name: string;
    readonly storage: string;
    readonly binding: NativeComposeMaterialBinding;
    readonly target: unknown;
  } | null = null;
  /** An exact repeat (same query, same rechecked material binding, no effect
   * since: the caller attests reads only) answers with that closing observation. */
  const inspectPort = async (
    selection: Selection,
    options?: { readonly afterInvocation?: string }
  ) => {
    const closed = closing;
    closing = null;
    if (
      closed &&
      options?.afterInvocation === closed.invocationId &&
      selection.name === closed.name &&
      selection.storage === closed.storage
    ) {
      try {
        tool();
        const binding = await current(context, selection);
        if (same(binding, closed.binding)) {
          lifetime(context);
          return closed.target;
        }
      } catch (error) {
        retainNativeComposeEffectRefusal(error, {
          stage: "storage-target",
          reason: carrierReason(error),
        });
        throw error;
      }
    }
    return await inspect(selection);
  };
  const provision = async (
    selection: Selection & {
      readonly engineId: string;
      readonly runtimeIdentity: string;
      readonly ownerToken: string;
    }
  ) => {
    closing = null;
    const stage: NativeComposeEffectRefusal["stage"] = "storage-provision";
    try {
      const before = await current(context, selection, true);
      if (
        !(
          selection.engineId === context.engineId &&
          selection.runtimeIdentity === before.identity.composeProject &&
          selection.ownerToken === before.identity.ownerToken
        )
      ) {
        return refuse();
      }
      const absent = await observeNativeComposeStorageDockerTarget({
        probe: probe(),
        current: before,
        selection,
        engineId: context.engineId,
        stopped: true,
      });
      if (absent.volume !== null) {
        return refuse();
      }
      await image(probe(), dependency);
      const nonce = randomBytes(16).toString("hex");
      const directory = await holdDirectory(
        join(
          context.store.identity.checkoutRoot,
          ".hack",
          ".internal",
          "native-compose",
          context.store.identity.instanceId
        ),
        true
      );
      const held: HeldDirectory[] = [directory];
      let files: Files | null = null;
      try {
        const root = await privateDirectory(
          join(directory.path, "storage-provisions")
        );
        held.push(root);
        const path = join(root.path, nonce);
        await mkdir(path, { mode: 0o700 });
        await root.file.sync();
        const leaf = await holdDirectory(path, true);
        held.push(leaf);
        const request = join(path, "request.json"),
          program = join(path, "intent.json");
        const inputInfo =
          await createNativeComposeStorageDockerEmptyLeaf(request);
        const programInfo = await writeExclusive(
          program,
          JSON.stringify({ ...selection, nonce })
        );
        await leaf.file.sync();
        files = {
          held,
          path,
          input: request,
          program,
          programInfo,
          inputInfo,
          requestText: "",
          captures: [],
        };
        // The target observation opens with this same engine-ID fence; nothing
        // runs between, so a separate identical read here would be a duplicate.
        const read = probe();
        const finalAbsent = await observeNativeComposeStorageDockerTarget({
          probe: read,
          current: before,
          selection,
          engineId: context.engineId,
          stopped: true,
        });
        if (finalAbsent.volume !== null) {
          return refuse();
        }
        tool();
        await recheckDirectories(held);
        const latest = await current(context, selection, true);
        assertNativeComposeStorageBindingUnchanged({
          stage,
          before,
          after: latest,
        });
        const result = await runNativeComposeStorageDockerCommand({
          context,
          files,
          args: [
            docker,
            "volume",
            "create",
            "--driver",
            "local",
            "--label",
            `com.docker.compose.project=${selection.runtimeIdentity}`,
            "--label",
            `com.docker.compose.volume=${selection.storage}`,
            "--label",
            "io.hack.native-config.version=1",
            "--label",
            `io.hack.native-config.instance=${selection.runtimeIdentity}`,
            "--label",
            `io.hack.native-config.owner=${selection.ownerToken}`,
            "--label",
            `io.hack.native-config.storage=${selection.storage}`,
            "--label",
            `io.hack.native-config.storage-provision=${nonce}`,
            selection.name,
          ],
          timeoutMs: nativeComposeStorageProbeTimeoutMs({
            kind: "command",
            deadline: context.deadline,
          }),
          beforeSpawn: () => {
            tool();
            lifetime(context);
          },
          assertAdmitted: async () => {
            await engine(probe(), context);
            tool();
            assertNativeComposeStorageBindingUnchanged({
              stage,
              before,
              after: await current(context, selection, true),
            });
          },
        });
        if (
          !(result.exitCode === 0 && result.stdout.trim() === selection.name)
        ) {
          return refuse();
        }
        const created = await inspectNativeComposeStorageDockerVolume({
          probe: probe(),
          current: latest,
          selection,
        });
        if (created.provision !== nonce) {
          return refuse();
        }
        const after = await current(context, selection, true);
        assertNativeComposeStorageBindingUnchanged({ stage, before, after });
      } finally {
        await Promise.allSettled(held.map((entry) => entry.file.close()));
      }
    } catch (error) {
      retainNativeComposeEffectRefusal(error, {
        stage,
        reason: carrierReason(error),
      });
      throw error;
    }
  };
  // Original inputs alone can retire their evidence after journal completion.
  // Reader statuses cannot mint or reacquire this closure.
  const finalizers = new WeakMap<
    NativeComposeStorageXattrInvocation,
    (completion: NativeComposeStorageCarrierCompletion) => Promise<void>
  >();
  const invoke = async (input: NativeComposeStorageXattrInvocation) => {
    closing = null;
    let stage: NativeComposeEffectRefusal["stage"] = "storage-target";
    try {
      const before = await current(context, input.target, !input.readonly);
      if (
        !(matchesScope(input, before) && same(input.artifact, selectedArtifact))
      ) {
        return refuse();
      }
      const target = await inspect(input.target);
      if (!same(target, input.target)) {
        return refuse();
      }
      const files = await invocationFiles(context, input);
      let commandOwner: NativeComposeStorageCommandOwner | undefined;
      let known: {
        readonly id: string;
        readonly createdAt: string;
        readonly policy: string;
      } | null = null;
      let completed = false;
      let deferred = false;
      try {
        if (
          context.originalCommandRecords === true &&
          input.readonly &&
          input.request.operation === "verify"
        ) {
          const directory = files.held.at(-1) ?? refuse();
          const recordPath = join(directory.path, "commands.json");
          const recordIndex = files.captures.length;
          commandOwner = await createNativeComposeStorageCommandOwner({
            directory,
            binding: {
              invocationId: input.invocationId,
              engineId: context.engineId,
              materialHash: nativeComposeStorageCommandHash(
                JSON.stringify(before)
              ),
              helperHash: nativeComposeStorageCommandHash(
                nativeComposeStorageDockerHelper()
              ),
              requestHash: nativeComposeStorageCommandHash(files.requestText),
              invocationHash: nativeComposeStorageCommandHash(
                JSON.stringify({ ...input, recordCreated: undefined })
              ),
              sourceHash: nativeComposeStorageCommandSourceHash(before),
              fixedInvocationHash:
                nativeComposeStorageCommandFixedInvocationHash(input),
              directory: { dev: directory.info.dev, ino: directory.info.ino },
            },
            check: async () => {
              tool();
              await checkFiles(files);
              assertNativeComposeStorageBindingUnchanged({
                stage,
                before,
                after: await current(context, input.target, !input.readonly),
              });
            },
            published: (info) => {
              files.captures[recordIndex] = { path: recordPath, info };
            },
          });
        }
        const read = probe();
        await engine(read, context);
        await image(read, dependency);
        await checkFiles(files);
        tool();
        const admitted = await current(context, input.target, !input.readonly);
        assertNativeComposeStorageBindingUnchanged({
          stage,
          before,
          after: admitted,
        });
        stage = "storage-helper-create";
        const created = await runNativeComposeStorageDockerCommand({
          context,
          files,
          originalCommand: commandOwner
            ? { owner: commandOwner, kind: "create", carrier: null }
            : undefined,
          args: [
            docker,
            ...nativeComposeStorageDockerCreateArgs({
              input,
              program: files.program,
            }),
          ],
          timeoutMs: nativeComposeStorageProbeTimeoutMs({
            kind: "command",
            deadline: context.deadline,
          }),
          beforeSpawn: () => {
            tool();
            lifetime(context);
          },
          assertAdmitted: async () => {
            await engine(probe(), context);
            tool();
            assertNativeComposeStorageBindingUnchanged({
              stage,
              before,
              after: await current(context, input.target, !input.readonly),
            });
          },
        });
        const id = created.stdout.trim();
        if (!(created.exitCode === 0 && ID.test(id))) {
          return refuse();
        }
        /** `engineFenced` only when the caller's immediately preceding step, with no
         * await between, ended with the identical engine-ID fence. */
        const inspectCarrier = async (
          cleanup = false,
          engineFenced = false
        ): Promise<NativeComposeStorageDockerCarrier> => {
          try {
            const observed = probe(cleanup);
            if (!engineFenced) {
              await engine(observed, context);
            }
            const value: unknown = JSON.parse(
              await observed([
                "container",
                "inspect",
                "--format",
                NATIVE_STORAGE_CARRIER_FORMAT,
                id,
              ])
            );
            return checkNativeComposeStorageDockerCarrier({
              value,
              input,
              program: files.program,
              imageIds: dependency.imageIds,
            });
          } catch (error) {
            retainNativeComposeEffectRefusal(error, {
              stage: "storage-helper-policy",
              reason: carrierReason(error),
            });
            throw error;
          }
        };
        stage = "storage-helper-policy";
        const carrier = await inspectCarrier();
        known = {
          id,
          createdAt: carrier.createdAt,
          policy: nativeComposeStorageDockerCarrierPolicy(carrier),
        };
        const owned = known;
        if (
          !(
            carrier.state.Running === false &&
            carrier.state.Pid === 0 &&
            carrier.state.Status === "created"
          )
        ) {
          return refuse();
        }
        stage = "storage-journal";
        await input.recordCreated({ id, createdAt: known.createdAt });
        stage = "storage-helper-policy";
        await checkFiles(files);
        await image(probe(), dependency);
        await assertNativeComposeStorageDockerCarrierVolume({
          probe: probe(),
          current: before,
          target: input.target,
        });
        const holders = await observeNativeComposeStorageDockerTarget({
          probe: probe(),
          current: before,
          selection: input.target,
          engineId: context.engineId,
          stopped: !input.readonly,
          carrier: { ...known, invocationId: input.invocationId },
        });
        if (!same(holders, input.target)) {
          return refuse();
        }
        // The holder observation just closed with the same engine-ID fence.
        const ready = await inspectCarrier(false, true);
        assertNativeComposeStorageCarrierStable(ready, known);
        if (
          !(
            ready.state.Running === false &&
            ready.state.Pid === 0 &&
            ready.state.Status === "created"
          )
        ) {
          return refuse();
        }
        tool();
        const final = await current(context, input.target, !input.readonly);
        assertNativeComposeStorageBindingUnchanged({
          stage,
          before,
          after: final,
        });
        stage = "storage-helper-start";
        const result = await runNativeComposeStorageDockerCommand({
          context,
          files,
          originalCommand: commandOwner
            ? {
                owner: commandOwner,
                kind: "start",
                carrier: { id, createdAt: owned.createdAt },
              }
            : undefined,
          args: [docker, "start", "-ai", id],
          timeoutMs: nativeComposeStorageProbeTimeoutMs({
            kind: "command",
            deadline: context.deadline,
          }),
          beforeSpawn: () => {
            tool();
            lifetime(context);
          },
          assertAdmitted: async () => {
            const selected = await observeNativeComposeStorageDockerTarget({
              probe: probe(),
              current: before,
              selection: input.target,
              engineId: context.engineId,
              stopped: !input.readonly,
              carrier: { ...owned, invocationId: input.invocationId },
            });
            if (!same(selected, input.target)) {
              refuse();
            }
            await checkFiles(files);
            const ready = await inspectCarrier();
            assertNativeComposeStorageCarrierStable(ready, owned);
            if (
              !(
                ready.state.Running === false &&
                ready.state.Pid === 0 &&
                ready.state.Status === "created"
              )
            ) {
              refuse();
            }
            await engine(probe(), context);
            tool();
            assertNativeComposeStorageBindingUnchanged({
              stage,
              before,
              after: await current(context, input.target, !input.readonly),
            });
          },
        });
        stage = "storage-helper-response";
        if (result.exitCode !== 0 && result.exitCode !== 1) {
          return refuse();
        }
        const response = parseNativeComposeStorageXattrResponse(result.stdout);
        if ((response.outcome === "refused") !== (result.exitCode === 1)) {
          return refuse();
        }
        stage = "storage-helper-policy";
        const stopped = await inspectCarrier(true);
        assertNativeComposeStorageCarrierStable(stopped, known);
        if (
          !(
            stopped.state.Running === false &&
            stopped.state.Pid === 0 &&
            stopped.state.Status === "exited" &&
            stopped.state.ExitCode === result.exitCode &&
            stopped.state.Paused === false &&
            stopped.state.Restarting === false &&
            stopped.state.OOMKilled === false &&
            stopped.state.Dead === false &&
            stopped.state.Error === ""
          )
        ) {
          return refuse();
        }
        const repeated = await inspectCarrier(true);
        assertNativeComposeStorageCarrierStable(repeated, known);
        assertNativeComposeStorageCarrierStateUnchanged(repeated, stopped);
        stage = "storage-helper-cleanup";
        await checkFiles(files);
        tool();
        const cleanupAuthority = await current(context, input.target);
        assertNativeComposeStorageBindingUnchanged({
          stage,
          before,
          after: cleanupAuthority,
        });
        const removed = await runNativeComposeStorageDockerCommand({
          context,
          files,
          originalCommand: commandOwner
            ? {
                owner: commandOwner,
                kind: "remove",
                carrier: { id, createdAt: owned.createdAt },
              }
            : undefined,
          cleanup: true,
          args: [docker, "rm", id],
          timeoutMs: nativeComposeStorageProbeTimeoutMs({
            kind: "cleanup",
            deadline: context.deadline,
          }),
          beforeSpawn: tool,
          assertAdmitted: async () => {
            const finalCarrier = await inspectCarrier(true);
            assertNativeComposeStorageCarrierStable(finalCarrier, owned);
            assertNativeComposeStorageCarrierStateUnchanged(
              finalCarrier,
              stopped
            );
            await engine(probe(true), context);
            tool();
            assertNativeComposeStorageBindingUnchanged({
              stage,
              before,
              after: await current(context, input.target),
            });
          },
        });
        if (
          removed.exitCode !== 0 ||
          (commandOwner && removed.stdout.trim() !== id)
        ) {
          return refuse();
        }
        const absent = probe(true);
        await engine(absent, context);
        const inventory = (
          await absent([
            "container",
            "ls",
            "-a",
            "--no-trunc",
            "--format",
            "{{json .ID}}",
          ])
        )
          .trim()
          .split("\n")
          .filter(Boolean)
          .map((line) => JSON.parse(line) as unknown);
        if (
          inventory.some(
            (value) => typeof value !== "string" || !ID.test(value)
          ) ||
          inventory.includes(id) ||
          new Set(inventory).size !== inventory.length
        ) {
          return refuse();
        }
        const selected = (
          await absent([
            "container",
            "ls",
            "-a",
            "--no-trunc",
            "--filter",
            `label=${NATIVE_STORAGE_CARRIER_LABEL}=${input.invocationId}`,
            "--format",
            "{{json .ID}}",
          ])
        ).trim();
        if (selected !== "") {
          return refuse();
        }
        const closed = await observe(input.target);
        const after = closed.target;
        if (!same(after, input.target)) {
          return refuse();
        }
        if (commandOwner) {
          const owner = commandOwner;
          deferred = true;
          finalizers.set(input, async (completion) => {
            const checkCompletion =
              consumeNativeComposeStorageCarrierCompletion({
                completion,
                invocationId: input.invocationId,
              });
            const check = async () => {
              await checkCompletion();
              tool();
              // The live owner veto guards this invocation's saved command
              // record. Every command settled before this finalizer was set, so
              // no deadline can invalidate the owner now: a vetoed owner reports
              // `private-state` at the carrier's own cleanup stage. Untagged, it
              // would read `storage-budget` once caught past the deadline.
              if (!nativeComposeStorageCommandOwnerConfirmed(owner)) {
                return refuseObserved(
                  "storage-helper-cleanup",
                  "private-state"
                );
              }
              // Deferred retirement is the carrier's own cleanup: a binding
              // changed since the invocation began reports `private-state`.
              assertNativeComposeStorageBindingUnchanged({
                stage: "storage-helper-cleanup",
                before,
                after: await current(context, input.target),
              });
            };
            try {
              await check();
              await engine(probe(), context);
              const target = await inspect(input.target);
              if (!same(target, input.target)) {
                return refuse();
              }
              // Original removal and all original command groups were already
              // confirmed. Recheck complete current absence before file retirement.
              await assertRemovedCarrier(probe(), input.invocationId, id);
              await check();
              await retireInvocationFiles(files, check, tool);
            } finally {
              await Promise.allSettled(
                files.held.map((entry) => entry.file.close())
              );
            }
          });
        } else {
          await retireInvocationFiles(files);
        }
        completed = true;
        if (deferred) {
          // No effect follows this closing observation before return: retirement
          // waits for the journal completion and finish().
          closing = {
            invocationId: input.invocationId,
            name: input.target.name,
            storage: input.target.storage,
            binding: closed.binding,
            target: after,
          };
        }
        return {
          artifact: selectedArtifact,
          carrierId: id,
          carrierCreatedAt: known.createdAt,
          containersAfterCleanup: [],
          engineId: context.engineId,
          invocationId: input.invocationId,
          readonly: input.readonly,
          uid: input.uid,
          gid: input.gid,
          scope: input.scope,
          outcome: "complete",
          exitCode: result.exitCode,
          response: result.stdout,
          target: after,
          stopped: { id, running: false, pid: 0, exitCode: result.exitCode },
        };
      } finally {
        // Failure never starts a competing stop/remove after unknown child disposition.
        // The original prospective/created journal and private input remain authoritative.
        if (
          unsettledCommandFiles.has(files.held) ||
          (commandOwner &&
            !nativeComposeStorageCommandOwnerConfirmed(commandOwner))
        ) {
          unsettledCommandFiles.add(files.held);
        } else if (!deferred) {
          await Promise.allSettled(
            files.held.map((entry) => entry.file.close())
          );
        }
        if (!completed && known) {
          // Exact retained ID/birth are already in the existing private finite journal.
        }
      }
    } catch (error) {
      retainNativeComposeEffectRefusal(error, {
        stage,
        reason: carrierReason(error),
      });
      throw error;
    }
  };
  return captureNativeComposeStorageXattrCarrier({
    artifact: selectedArtifact,
    ports: {
      inspect: inspectPort,
      provision,
      invoke,
      finish:
        context.originalCommandRecords === true
          ? async ({ input, completion }) => {
              closing = null;
              const finish = finalizers.get(input) ?? refuse();
              finalizers.delete(input);
              await finish(completion);
            }
          : undefined,
    },
    signal: context.signal,
    deadline: context.deadline,
  });
}
