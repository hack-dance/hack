import { createHash, randomUUID } from "node:crypto";
import { mkdir, open, readFile, rename, rm } from "node:fs/promises";
import { dirname, join } from "node:path";
import { HackCliError } from "./cli-result.ts";
import { HELPER_NONCE_PATTERN } from "./data-backup-cleanup-instruction.ts";
import type { DataBackupDocker } from "./data-backup-docker.ts";
import {
  engineUnreachableError,
  isEngineUnreachable,
} from "./data-backup-volumes.ts";
import { isRecord } from "./guards.ts";

const SHA256_HEX = /^[0-9a-f]{64}$/;

/** Under Hack's home: one record per data command run, keyed by nonce. */
export const DATA_CLEANUP_RECORDS_DIR = "data-cleanup";

/**
 * Which setting selected the engine a data command ran on. A context is
 * recorded by name; a DOCKER_HOST only as the fact that the managed env set
 * it, and from which env selection (the overlay); never its value.
 */
export type DataCleanupEngineSource =
  | { readonly kind: "managed-context"; readonly context: string }
  | { readonly kind: "managed-host"; readonly overlay: string | null }
  | { readonly kind: "caller" };

/**
 * The durable record of one data command run, written (and fsynced) before
 * the run creates its first container and removed once every container of
 * the run is confirmed removed. `hack data cleanup --nonce` reads it to
 * reach the same engine: the same project, instance and env selection, and
 * an engine whose endpoint identity hashes the same. It holds no endpoint
 * value and no managed value.
 */
export type DataCleanupRecord = {
  readonly version: 1;
  readonly nonce: string;
  readonly command: "export" | "import";
  /** Hack's project name and branch, never the resolved Compose project. */
  readonly project: string;
  readonly branch: string | null;
  /** The env selection: an overlay name, `null` for base layers. */
  readonly envName: string | null;
  /** True when the run used the configured default (no selection). */
  readonly envDefault: boolean;
  readonly engine: DataCleanupEngineSource;
  /** sha256 of the resolved engine endpoint identity (never the value). */
  readonly endpointSha256: string;
  /**
   * The daemon's own ID (`docker info --format {{.ID}}`) as the run reached
   * it: the positive proof that cleanup reaches the same engine.
   */
  readonly daemonId: string;
  /**
   * Names of this run's creates whose outcome is not known: a timed-out
   * create that never settled, or a create in flight when the run was
   * killed (each is listed before Docker sees it). While any are listed, an
   * empty listing proves nothing: cleanup resolves a name only by removing
   * a container of that name with the run's nonce.
   */
  readonly unresolvedCreates?: readonly string[];
  readonly createdAt: string;
};

export function dataCleanupRecordPath(opts: {
  readonly hackHome: string;
  readonly nonce: string;
}): string {
  return join(opts.hackHome, DATA_CLEANUP_RECORDS_DIR, `${opts.nonce}.json`);
}

/** The engine source the client's managed env selects. */
export function engineSource(opts: {
  readonly docker: DataBackupDocker;
  readonly envName: string | null;
}): DataCleanupEngineSource {
  const engine = opts.docker.engine;
  if (engine?.host) {
    return { kind: "managed-host", overlay: opts.envName };
  }
  if (engine?.context) {
    return { kind: "managed-context", context: engine.context };
  }
  return { kind: "caller" };
}

/**
 * sha256 of the endpoint the client reaches: the effective DOCKER_HOST
 * value (managed over the caller's), else the effective context (managed,
 * the caller's DOCKER_CONTEXT, or the CLI's current one) with its endpoints
 * as `docker context inspect` reports them. Context reads are local CLI
 * reads, not engine calls. Only the digest leaves this function.
 */
export async function endpointDigest(
  docker: DataBackupDocker
): Promise<string> {
  const host = docker.engine?.host ?? process.env.DOCKER_HOST ?? "";
  let identity: string;
  if (host !== "") {
    identity = `host\n${host}`;
  } else {
    let context = docker.engine?.context ?? process.env.DOCKER_CONTEXT ?? "";
    if (context === "") {
      const shown = await docker.capture(["docker", "context", "show"]);
      context = shown.exitCode === 0 ? shown.stdout.trim() : "";
    }
    const inspected = await docker.capture([
      "docker",
      "context",
      "inspect",
      "--format",
      "{{json .Endpoints}}",
      context === "" ? "default" : context,
    ]);
    identity = `context\n${context}\n${inspected.exitCode}\n${inspected.stdout.trim()}`;
  }
  return createHash("sha256").update(identity).digest("hex");
}

/**
 * Write the record durably (a new 0600 file, fsynced, renamed into place,
 * the directory fsynced) before the run's first container create.
 */
export async function writeDataCleanupRecord(opts: {
  readonly hackHome: string;
  readonly record: DataCleanupRecord;
}): Promise<void> {
  const dir = join(opts.hackHome, DATA_CLEANUP_RECORDS_DIR);
  const firstCreated = await mkdir(dir, { recursive: true, mode: 0o700 });
  // A directory created here is durable only once its entry in its parent
  // is: otherwise a power loss after the first container create could lose
  // the whole records directory, and with it the way to clean up.
  for (const parent of parentsOfCreatedDirectories({ dir, firstCreated })) {
    await syncDirectory(parent);
  }
  const path = dataCleanupRecordPath({
    hackHome: opts.hackHome,
    nonce: opts.record.nonce,
  });
  // A unique name: a run killed between open and rename leaves its temp
  // file behind, which must not block later writes of the same record.
  const temp = `${path}.${randomUUID()}.tmp`;
  const handle = await open(temp, "wx", 0o600);
  try {
    try {
      await handle.writeFile(`${JSON.stringify(opts.record, null, 2)}\n`);
      await handle.sync();
    } finally {
      await handle.close();
    }
    await rename(temp, path);
  } catch (error: unknown) {
    // Only the file this invocation created. Preserve the previous record
    // and the original write error even if cleanup itself fails.
    await rm(temp, { force: true }).catch(() => undefined);
    throw error;
  }
  await syncDirectory(dir);
}

/**
 * The directories to fsync so `dir`'s entry is durable: when `mkdir -p dir`
 * created `firstCreated` (the shallowest new directory, as `mkdir` returns
 * it) and everything below it, the parent of each new directory, deepest
 * first; when it created nothing, still `dir`'s parent, because the run
 * that created `dir` may not have flushed that entry (or died first).
 */
export function parentsOfCreatedDirectories(opts: {
  readonly dir: string;
  readonly firstCreated: string | undefined;
}): readonly string[] {
  if (opts.firstCreated === undefined) {
    // Another run may have created it and not flushed its entry yet.
    return [dirname(opts.dir)];
  }
  const parents: string[] = [];
  let current = opts.dir;
  while (true) {
    const parent = dirname(current);
    parents.push(parent);
    if (current === opts.firstCreated || parent === current) {
      return parents;
    }
    current = parent;
  }
}

async function syncDirectory(path: string): Promise<void> {
  const handle = await open(path, "r");
  try {
    await handle.sync();
  } finally {
    await handle.close();
  }
}

/** Remove the record once nothing of the run can be left behind. */
export async function removeDataCleanupRecord(opts: {
  readonly hackHome: string;
  readonly nonce: string;
}): Promise<void> {
  await rm(dataCleanupRecordPath(opts), { force: true });
}

/**
 * The ID of the daemon the client reaches (`docker info --format {{.ID}}`),
 * bounded: an engine it cannot reach, or an empty ID, an error or a
 * timeout, is not an ID.
 */
export async function readDaemonId(opts: {
  readonly docker: DataBackupDocker;
  readonly timeoutMs: number;
}): Promise<
  | { readonly kind: "read"; readonly id: string }
  | { readonly kind: "unreachable" | "unreadable" }
> {
  const info = await opts.docker
    .capture(["docker", "info", "--format", "{{.ID}}"], {
      timeoutMs: opts.timeoutMs,
    })
    .catch(() => null);
  if (info === null) {
    return { kind: "unreadable" };
  }
  if (info.exitCode !== 0) {
    return isEngineUnreachable(info)
      ? { kind: "unreachable" }
      : { kind: "unreadable" };
  }
  const id = info.stdout.trim();
  return id === "" || id.includes("\n")
    ? { kind: "unreadable" }
    : { kind: "read", id };
}

/** The refusal for a cleanup whose record cannot vouch for the engine. */
export function cleanupRecordError(opts: {
  readonly nonce: string;
  readonly why: string;
}): HackCliError {
  return new HackCliError({
    code: "E_DATA_CLEANUP_RECORD",
    message: `hack data cleanup cannot use the cleanup record for nonce ${opts.nonce}: ${opts.why}. Nothing was listed or removed, and no engine was contacted.`,
    detail: { nonce: opts.nonce },
  });
}

/** Read and validate a record; refuses when it is missing or unreadable. */
export async function readDataCleanupRecord(opts: {
  readonly hackHome: string;
  readonly nonce: string;
}): Promise<DataCleanupRecord> {
  const path = dataCleanupRecordPath(opts);
  const text = await readFile(path, "utf8").catch(() => null);
  if (text === null) {
    throw cleanupRecordError({
      nonce: opts.nonce,
      why: `there is no record under $HACK_HOME/${DATA_CLEANUP_RECORDS_DIR}/ (a data command writes one before it creates any container, and removes it once they are all removed)`,
    });
  }
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    value = undefined;
  }
  if (
    isRecord(value) &&
    value.daemonId === undefined &&
    isDataCleanupRecord({ ...value, daemonId: "-" }) &&
    value.nonce === opts.nonce
  ) {
    throw cleanupRecordError({
      nonce: opts.nonce,
      why: "the record holds no Docker engine ID (an older Hack wrote it), so it cannot prove which engine the run used",
    });
  }
  if (!isDataCleanupRecord(value) || value.nonce !== opts.nonce) {
    throw cleanupRecordError({
      nonce: opts.nonce,
      why: "the record is unreadable or malformed",
    });
  }
  return value;
}

function isDataCleanupRecord(value: unknown): value is DataCleanupRecord {
  if (!isRecord(value) || value.version !== 1) {
    return false;
  }
  const engine = value.engine;
  const engineOk =
    isRecord(engine) &&
    ((engine.kind === "managed-context" &&
      typeof engine.context === "string") ||
      (engine.kind === "managed-host" &&
        (engine.overlay === null || typeof engine.overlay === "string")) ||
      engine.kind === "caller");
  return (
    typeof value.nonce === "string" &&
    HELPER_NONCE_PATTERN.test(value.nonce) &&
    (value.command === "export" || value.command === "import") &&
    typeof value.project === "string" &&
    (value.branch === null || typeof value.branch === "string") &&
    (value.envName === null || typeof value.envName === "string") &&
    typeof value.envDefault === "boolean" &&
    engineOk &&
    typeof value.daemonId === "string" &&
    value.daemonId !== "" &&
    (value.unresolvedCreates === undefined ||
      (Array.isArray(value.unresolvedCreates) &&
        value.unresolvedCreates.every((name) => typeof name === "string"))) &&
    typeof value.endpointSha256 === "string" &&
    SHA256_HEX.test(value.endpointSha256) &&
    typeof value.createdAt === "string"
  );
}

/**
 * Run `work` under a cleanup record for `helpers.nonce`: written durably
 * before `work` (which creates the run's containers), and removed afterwards
 * only when the run is settled (every container confirmed removed, no
 * create unknown). Otherwise it stays for `hack data cleanup --nonce`.
 */
export async function withDataCleanupRecord<T>(
  opts: {
    readonly hackHome: string;
    readonly command: "export" | "import";
    readonly project: string;
    readonly branch: string | null;
    /** As the model resolved it; `undefined` is the configured default. */
    readonly envSelection: string | null | undefined;
    readonly docker: DataBackupDocker;
    readonly helpers: {
      readonly nonce: string;
      readonly settled: boolean;
      /** Creates the record must name: unknown or still in flight. */
      readonly outstanding: readonly string[];
      readonly recordCreatesWith: (
        persist: (names: readonly string[]) => Promise<void>
      ) => void;
    };
    readonly now: Date;
    /** Bound for reading the daemon's ID. */
    readonly commandMs: number;
  },
  work: () => Promise<T>
): Promise<T> {
  const envName = opts.envSelection ?? null;
  // Before any create: the run must know which daemon it reaches.
  const daemonId = await readDaemonId({
    docker: opts.docker,
    timeoutMs: opts.commandMs,
  });
  if (daemonId.kind !== "read") {
    throw daemonId.kind === "unreachable"
      ? engineUnreachableError("docker info")
      : new HackCliError({
          code: "E_DOCKER_UNAVAILABLE",
          message:
            "Hack could not read the selected Docker engine's ID (docker info), so it cannot record which engine this run uses; nothing was created. Check `docker info`, then retry.",
          detail: { reason: "daemon_id_unreadable" },
        });
  }
  const record: DataCleanupRecord = {
    version: 1,
    nonce: opts.helpers.nonce,
    command: opts.command,
    project: opts.project,
    branch: opts.branch,
    envName,
    envDefault: opts.envSelection === undefined,
    engine: engineSource({ docker: opts.docker, envName }),
    endpointSha256: await endpointDigest(opts.docker),
    daemonId: daemonId.id,
    createdAt: opts.now.toISOString(),
  };
  await writeDataCleanupRecord({ hackHome: opts.hackHome, record });
  // Each create is named in the record before Docker sees it and dropped
  // once its outcome is known, so a run killed mid-create leaves a record
  // that cleanup cannot settle on an empty listing.
  const withCreates = (names: readonly string[]): DataCleanupRecord =>
    names.length === 0 ? record : { ...record, unresolvedCreates: [...names] };
  opts.helpers.recordCreatesWith((names) =>
    writeDataCleanupRecord({
      hackHome: opts.hackHome,
      record: withCreates(names),
    })
  );
  let failed = false;
  try {
    return await work();
  } catch (error: unknown) {
    failed = true;
    throw error;
  } finally {
    try {
      if (opts.helpers.settled) {
        await removeDataCleanupRecord({
          hackHome: opts.hackHome,
          nonce: opts.helpers.nonce,
        });
      } else if (opts.helpers.outstanding.length > 0) {
        // Cleanup must not trust an empty listing for these creates. The
        // rename replaces the record atomically: it is never absent.
        await writeDataCleanupRecord({
          hackHome: opts.hackHome,
          record: withCreates(opts.helpers.outstanding),
        });
      }
    } catch (recordError: unknown) {
      // The run's own failure is the one to report; a record that could not
      // be settled after it stays as it was, which is only more cautious.
      if (!failed) {
        // biome-ignore lint/correctness/noUnsafeFinally: a successful run whose record cannot be settled must fail.
        throw recordError;
      }
    }
  }
}
