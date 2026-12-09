import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  expireHostCommandRecords,
  HOST_COMMAND_RETENTION_MS,
  type HostCommandRecord,
  observeHostCommand,
  parseHostCommandRecord,
  parseObservedProcesses,
  parseProcessDuration,
  readHostCommandRecords,
  reconcileHostCommandRecords,
} from "../src/lib/host-command-observation.ts";

const originalHackHome = process.env.HACK_HOME;
const tempHomes: string[] = [];

afterEach(async () => {
  if (originalHackHome === undefined) {
    Reflect.deleteProperty(process.env, "HACK_HOME");
  } else {
    process.env.HACK_HOME = originalHackHome;
  }
  while (tempHomes.length > 0) {
    const dir = tempHomes.pop();
    if (dir) {
      await rm(dir, { recursive: true, force: true });
    }
  }
});

async function withIsolatedHackHome(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "hack-host-obs-"));
  tempHomes.push(dir);
  process.env.HACK_HOME = dir;
  const root = join(dir, "host-commands");
  await mkdir(root, { recursive: true, mode: 0o700 });
  return root;
}

async function writeReceipt(
  root: string,
  entry: HostCommandRecord
): Promise<string> {
  const path = join(root, `${entry.id}.json`);
  await writeFile(path, JSON.stringify(entry), { mode: 0o600 });
  return path;
}

const record: HostCommandRecord = {
  version: 1,
  id: "f7e49a0a-1355-4b60-8aba-b0a0467dc845",
  project: "fixture",
  projectRoot: "/fixture",
  executable: "bun",
  wrapper: { pid: 100, birth: "Tue Sep 8 13:00:00 2026" },
  child: { pid: 101, birth: "Tue Sep 8 13:00:01 2026" },
  ownsProcessGroup: true,
  processGroupId: 101,
  lifetime: "persistent",
  timeoutMs: null,
  startedAt: "2026-09-08T17:00:00.000Z",
  finishedAt: null,
  status: "running",
  exitCode: null,
  cpuTimeMs: null,
  maxRssBytes: null,
};

test("process durations cover macOS fractional CPU and Linux day/hour elapsed fields", () => {
  expect(parseProcessDuration("0:01.25")).toBe(1250);
  expect(parseProcessDuration("2-03:04:05")).toBe(183_845_000);
  expect(parseProcessDuration("bad")).toBeNull();
});

test("process rows contain elapsed, cumulative CPU, RSS and stable identity without argv", () => {
  const rows = parseObservedProcesses(
    "101 100 101 00:02 0:01.25 1024 Tue Sep  8 13:00:01 2026\ninvalid"
  );
  expect(rows).toHaveLength(1);
  expect(rows[0]).toMatchObject({
    pid: 101,
    ppid: 100,
    processGroupId: 101,
    elapsedMs: 2000,
    cpuTimeMs: 1250,
    rssBytes: 1_048_576,
    birth: record.child.birth,
  });
  const observed = observeHostCommand(record, rows);
  expect(observed.status).toBe("orphaned");
  expect(observed.attention).toBe("persistent_wrapper_lost");
  expect(observed.liveCpuTimeMs).toBe(1250);
});

test("PID reuse and unavailable snapshots never establish live ownership", () => {
  const reused = parseObservedProcesses(
    "101 1 101 00:01 0:00.01 128 Tue Sep 8 14:00:01 2026"
  );
  expect(observeHostCommand(record, reused)).toMatchObject({
    status: "interrupted",
    ownership: "unverified",
    liveCpuTimeMs: null,
  });
  expect(observeHostCommand(record, null).status).toBe("unknown");
});

test("completed CPU accounting stays separate from live process snapshots", () => {
  const completed = {
    ...record,
    status: "cancelled" as const,
    finishedAt: "2026-09-08T17:00:03.000Z",
    cpuTimeMs: 25,
    exitCode: 143,
  };
  expect(observeHostCommand(completed, [])).toMatchObject({
    status: "cancelled",
    interruptedAt: null,
    cpuTimeMs: 25,
    liveCpuTimeMs: null,
    elapsedMs: 3000,
    cpuAccounting: "reaped_child",
  });
});

test("stored observation schema strips payload fields and rejects invalid metrics", () => {
  expect(
    parseHostCommandRecord({
      ...record,
      argv: ["secret"],
      env: { TOKEN: "secret" },
    })
  ).toEqual(record);
  expect(
    parseHostCommandRecord({ ...record, status: "interrupted" })
  ).toMatchObject({ status: "interrupted" });
  expect(parseHostCommandRecord({ ...record, cpuTimeMs: -1 })).toBeNull();
  expect(parseHostCommandRecord({ ...record, id: "../../outside" })).toBeNull();
});

test("readHostCommandRecords marks stale running receipts interrupted with interruptedAt, freezes elapsedMs, and expires them after retention (HACK-3248)", async () => {
  const root = await withIsolatedHackHome();
  const startedMs = Date.parse("2026-11-01T12:00:00.000Z");
  const detectedMs = Date.parse("2026-11-01T13:05:00.000Z");
  const stale: HostCommandRecord = {
    ...record,
    id: "11111111-1111-4111-8111-111111111111",
    startedAt: new Date(startedMs).toISOString(),
    finishedAt: null,
    status: "running",
  };
  const path = await writeReceipt(root, stale);

  // PID reuse with a different birth time and different start window proves the original process is gone.
  const reusedSnapshot = parseObservedProcesses(
    "100 1 100 00:05 0:00.02 256 Sun Nov 1 13:04:55 2026\n101 1 101 00:01 0:00.01 128 Sun Nov 1 13:04:59 2026"
  );
  const read = await readHostCommandRecords({
    snapshot: reusedSnapshot,
    now: detectedMs,
  });
  expect(read).toHaveLength(1);
  expect(read[0]?.status).toBe("interrupted");
  expect(read[0]?.finishedAt).toBeNull();
  expect(read[0]?.interruptedAt).toBe(new Date(detectedMs).toISOString());

  // Persisted on disk so future reads (even without a snapshot) know it was interrupted
  // and keep elapsedMs frozen at interruptedAt rather than growing forever.
  const persisted = parseHostCommandRecord(await Bun.file(path).json());
  expect(persisted?.status).toBe("interrupted");
  expect(persisted?.interruptedAt).toBe(new Date(detectedMs).toISOString());
  expect(observeHostCommand(read[0] as HostCommandRecord, null)).toMatchObject({
    status: "interrupted",
    attention: "completion_unknown",
    cpuAccounting: "live_tree_snapshot",
    elapsedMs: detectedMs - startedMs,
  });

  // Kept within the retention window from interruptedAt.
  await expireHostCommandRecords({
    now: detectedMs + HOST_COMMAND_RETENTION_MS - 60_000,
    snapshot: [],
  });
  expect(await readdir(root)).toEqual([`${stale.id}.json`]);

  // Removed once past the retention window from interruptedAt.
  await expireHostCommandRecords({
    now: detectedMs + HOST_COMMAND_RETENTION_MS + 60_000,
    snapshot: [],
  });
  expect(await readdir(root)).toEqual([]);
});

test("expireHostCommandRecords preserves a newly interrupted long-running receipt for the retention window while expiring old finished/interrupted receipts and keeping live/orphaned ones (HACK-3248)", async () => {
  const root = await withIsolatedHackHome();
  const now = Date.parse("2026-12-09T18:00:00.000Z");
  const oldStartedAt = new Date(
    now - HOST_COMMAND_RETENTION_MS - 3_600_000
  ).toISOString();

  const longRunningJustDead: HostCommandRecord = {
    ...record,
    id: "22222222-2222-4222-8222-222222222222",
    wrapper: { pid: 200, birth: "Tue Sep 8 13:00:00 2026" },
    child: { pid: 201, birth: "Tue Sep 8 13:00:01 2026" },
    startedAt: oldStartedAt,
    status: "running",
  };
  const liveOld: HostCommandRecord = {
    ...record,
    id: "33333333-3333-4333-8333-333333333333",
    wrapper: { pid: 300, birth: "Tue Sep 8 13:00:00 2026" },
    child: { pid: 301, birth: "Tue Sep 8 13:00:01 2026" },
    startedAt: oldStartedAt,
    status: "running",
  };
  const orphanedOld: HostCommandRecord = {
    ...record,
    id: "44444444-4444-4444-8444-444444444444",
    wrapper: { pid: 400, birth: "Tue Sep 8 13:00:00 2026" },
    child: { pid: 401, birth: "Tue Sep 8 13:00:01 2026" },
    startedAt: oldStartedAt,
    status: "running",
  };
  const finishedOld: HostCommandRecord = {
    ...record,
    id: "55555555-5555-4555-8555-555555555555",
    startedAt: oldStartedAt,
    finishedAt: oldStartedAt,
    status: "exited",
    exitCode: 0,
  };
  const previouslyInterruptedOld: HostCommandRecord = {
    ...record,
    id: "55555555-5555-4555-8555-555555555556",
    startedAt: oldStartedAt,
    finishedAt: null,
    interruptedAt: oldStartedAt,
    status: "interrupted",
  };

  await Promise.all([
    writeReceipt(root, longRunningJustDead),
    writeReceipt(root, liveOld),
    writeReceipt(root, orphanedOld),
    writeReceipt(root, finishedOld),
    writeReceipt(root, previouslyInterruptedOld),
  ]);

  const snapshot = parseObservedProcesses(
    [
      "300 1 300 10-00:00:00 0:05.00 1024 Tue Sep  8 13:00:00 2026",
      "301 300 301 10-00:00:00 0:02.00 2048 Tue Sep  8 13:00:01 2026",
      "401 1 401 10-00:00:00 0:03.00 2048 Tue Sep  8 13:00:01 2026",
    ].join("\n")
  );

  await expireHostCommandRecords({ now, snapshot });

  // Old finished + old interrupted are expired; newly interrupted long-running receipt
  // is marked interrupted and retained for the full retention window alongside live/orphaned.
  expect((await readdir(root)).sort()).toEqual([
    `${longRunningJustDead.id}.json`,
    `${liveOld.id}.json`,
    `${orphanedOld.id}.json`,
  ]);
  const marked = parseHostCommandRecord(
    await Bun.file(join(root, `${longRunningJustDead.id}.json`)).json()
  );
  expect(marked?.status).toBe("interrupted");
  expect(marked?.interruptedAt).toBe(new Date(now).toISOString());

  // Unavailable snapshot must never mark or delete running receipts.
  await expireHostCommandRecords({ now, snapshot: null });
  expect((await readdir(root)).sort()).toEqual([
    `${longRunningJustDead.id}.json`,
    `${liveOld.id}.json`,
    `${orphanedOld.id}.json`,
  ]);

  // After the retention window passes from interruptedAt, the interrupted receipt expires too.
  await expireHostCommandRecords({
    now: now + HOST_COMMAND_RETENTION_MS + 60_000,
    snapshot,
  });
  expect((await readdir(root)).sort()).toEqual([
    `${liveOld.id}.json`,
    `${orphanedOld.id}.json`,
  ]);
});

test("reconcileHostCommandRecords treats a cross-timezone lstart difference with matching elapsed start window as live (HACK-3248)", async () => {
  const root = await withIsolatedHackHome();
  const startedMs = Date.parse("2026-12-09T18:00:00.000Z");
  const now = Date.parse("2026-12-09T18:05:00.000Z");

  // Receipt written under America/New_York (EST = UTC-5)
  const crossTzLive: HostCommandRecord = {
    ...record,
    id: "99999999-9999-4999-8999-999999999999",
    wrapper: { pid: 900, birth: "Wed Dec 9 13:00:00 2026" },
    child: { pid: 901, birth: "Wed Dec 9 13:00:01 2026" },
    startedAt: new Date(startedMs).toISOString(),
    status: "running",
  };
  const path = await writeReceipt(root, crossTzLive);

  // Snapshot taken under UTC: lstart differs by 5 hours, but elapsed is 05:00 -> start = 18:00:00Z.
  const utcSnapshot = parseObservedProcesses(
    [
      "900 1 900 05:00 0:00.50 1024 Wed Dec  9 18:00:00 2026",
      "901 900 901 04:59 0:00.20 2048 Wed Dec  9 18:00:01 2026",
    ].join("\n")
  );
  const reconciled = await readHostCommandRecords({
    snapshot: utcSnapshot,
    now,
  });
  expect(reconciled).toHaveLength(1);
  expect(reconciled[0]?.status).toBe("running");
  expect(parseHostCommandRecord(await Bun.file(path).json())?.status).toBe(
    "running"
  );
});

test("reconcileHostCommandRecords does not clobber a receipt that finished concurrently and handles null birth safely (HACK-3248)", async () => {
  const root = await withIsolatedHackHome();
  const concurrent: HostCommandRecord = {
    ...record,
    id: "66666666-6666-4666-8666-666666666666",
    status: "running",
  };
  const nullBirthAlivePid: HostCommandRecord = {
    ...record,
    id: "77777777-7777-4777-8777-777777777777",
    wrapper: { pid: 700, birth: null },
    child: { pid: 701, birth: null },
    status: "running",
  };
  const nullBirthGonePid: HostCommandRecord = {
    ...record,
    id: "88888888-8888-4888-8888-888888888888",
    wrapper: { pid: 800, birth: null },
    child: { pid: 801, birth: null },
    status: "running",
  };

  // On disk, `concurrent` already transitioned to `exited` after the initial scan.
  const exitedOnDisk: HostCommandRecord = {
    ...concurrent,
    status: "exited",
    finishedAt: "2026-09-08T17:00:05.000Z",
    exitCode: 0,
  };
  const concurrentPath = await writeReceipt(root, exitedOnDisk);
  await writeReceipt(root, nullBirthAlivePid);
  await writeReceipt(root, nullBirthGonePid);

  const snapshot = parseObservedProcesses(
    "701 1 701 00:10 0:00.05 512 Tue Sep 8 15:00:00 2026"
  );
  const reconciled = await reconcileHostCommandRecords({
    records: [concurrent, nullBirthAlivePid, nullBirthGonePid],
    snapshot,
  });

  const byId = new Map(reconciled.map((item) => [item.id, item]));
  expect(byId.get(concurrent.id)?.status).toBe("exited");
  expect(
    parseHostCommandRecord(await Bun.file(concurrentPath).json())?.status
  ).toBe("exited");
  // PID 701 still exists in snapshot and birth was unknown -> stay running.
  expect(byId.get(nullBirthAlivePid.id)?.status).toBe("running");
  // Neither PID 800 nor 801 exists in snapshot -> confirmed gone -> interrupted.
  expect(byId.get(nullBirthGonePid.id)?.status).toBe("interrupted");
});
