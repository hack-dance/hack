import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { appendFile, mkdir, readdir, rm, stat } from "node:fs/promises";
import { join } from "node:path";
import { isRecord } from "../src/lib/guards.ts";
import { openNativeComposeGenerationStore } from "../src/lib/native-compose-generation.ts";
import { fixture, invoke } from "./helpers/native-compose-command.ts";
import { createStorageEngineFixture } from "./helpers/native-compose-storage-engine.ts";

// HACK-3019: `hack down --remove-data` for a native-format project on the
// Compose backend. The engine is the synthetic storage fixture; the source CLI
// owns every check, receipt and removal. No real Docker runs.
const storageEngine = createStorageEngineFixture();

const COMMAND_BUDGET_MS = 120_000;
const FIXTURE_SETTLE_MS = 30_000;
const WORKFLOW_BUDGET_MS = 4 * COMMAND_BUDGET_MS + FIXTURE_SETTLE_MS;

function command(root: string, args: readonly string[]) {
  return invoke(root, [...args], 30_000, COMMAND_BUDGET_MS, {
    DOCKER_HOST: storageEngine(root).host,
  });
}
const up = (root: string, branch?: string) =>
  command(root, [
    "up",
    ...(branch ? ["--branch", branch] : []),
    "--detach",
    "--json",
  ]);
const removeData = (root: string, extra: readonly string[] = []) =>
  command(root, ["down", "--remove-data", "--yes", "--json", ...extra]);

type Row = Record<string, unknown> & { readonly name: string };

async function volumes(root: string): Promise<Row[]> {
  const path = join(root, "volumes");
  if (!(await Bun.file(path).exists())) {
    return [];
  }
  const rows: unknown = await Bun.file(path).json();
  if (
    !(
      Array.isArray(rows) &&
      rows.every((row) => isRecord(row) && typeof row.name === "string")
    )
  ) {
    throw new Error("Expected synthetic volume rows");
  }
  return rows as Row[];
}

async function savedState(root: string, instance: string | null = null) {
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance,
    mode: "saved",
  });
  try {
    const current = await store.loadCurrent();
    return {
      composeProject: store.identity.composeProject,
      generation: current.generation?.generationId ?? null,
      stopped: current.stopped,
      pending: current.pending,
      retainedStorage: current.retainedStorage,
    };
  } finally {
    await store.close();
  }
}

async function requests(root: string): Promise<string[][]> {
  const path = join(root, "requests");
  if (!(await Bun.file(path).exists())) {
    return [];
  }
  return (await Bun.file(path).text())
    .trim()
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}
const volumeRemovals = async (root: string) =>
  (await requests(root)).filter(
    (args) => args[0] === "volume" && args[1] === "rm"
  );
const composeStops = async (root: string) =>
  (await requests(root)).filter(
    (args) => args[0] === "compose" && args.includes("down")
  );

async function storageFixture(storageKeys: readonly string[] = ["data"]) {
  return await fixture("", false, {
    noHooks: true,
    onDocker: `
if (args[0] === "info" && await Bun.file(root + "/replacement-cli").exists()) {
  console.log(JSON.stringify("replacement-engine")); process.exit(0);
}
`,
    storage: Object.fromEntries(
      storageKeys.map((key) => [
        key,
        { kind: "persistent", scope: "worktree" } as const,
      ])
    ),
  });
}

async function started(storageKeys?: readonly string[]) {
  const root = await storageFixture(storageKeys);
  const result = await up(root);
  expect(result.code, result.stdout + result.stderr).toBe(0);
  const owned = await volumes(root);
  expect(owned).toHaveLength(storageKeys?.length ?? 1);
  return { root, owned };
}

/** A foreign volume whose name starts with the project's volume name. */
async function addSimilarForeignVolume(root: string, owned: Row): Promise<Row> {
  const foreign = {
    ...owned,
    id: `${owned.name}-old`,
    name: `${owned.name}-old`,
    project: "another-project",
    instance: "another-project",
    owner: "f".repeat(64),
    createdAt: "2026-01-02T03:04:05Z",
  };
  await Bun.write(
    join(root, "volumes"),
    JSON.stringify([...(await volumes(root)), foreign])
  );
  return foreign;
}

/** The base instance's private witness slot for volume `name`. */
async function witnessSlot(root: string, name: string): Promise<string> {
  const base = join(root, ".hack", ".internal", "native-compose");
  const instances = (await readdir(base)).filter((entry) =>
    /^[0-9a-f]{64}$/.test(entry)
  );
  expect(instances).toHaveLength(1);
  return join(
    base,
    instances[0] ?? "",
    "storage-witnesses",
    createHash("sha256").update(name).digest("hex")
  );
}
const exists = (path: string) =>
  stat(path).then(
    () => true,
    () => false
  );

test(
  "a running project stops, then only its owned volume is removed; a similar foreign volume is kept and the next up starts empty",
  async () => {
    const { root, owned } = await started();
    const [volume] = owned;
    if (!volume) {
      throw new Error("Expected the owned volume");
    }
    const before = await savedState(root);
    expect(before.stopped).toBe(false);
    // Docker refuses to remove a volume a running container uses; the stop
    // comes first, and the foreign volume only exists from here on.
    const foreign = await addSimilarForeignVolume(root, volume);
    const result = await removeData(root);
    expect(result.code, result.stdout + result.stderr).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual({
      ok: true,
      data: {
        status: "stopped",
        composeProject: before.composeProject,
        dataRetained: false,
        removedVolumes: [volume.name],
        absentVolumes: [],
      },
    });
    expect(await composeStops(root)).toHaveLength(1);
    expect(await volumeRemovals(root)).toEqual([["volume", "rm", volume.name]]);
    expect(await volumes(root)).toEqual([foreign]);
    expect(await Bun.file(join(root, "engine")).exists()).toBe(false);
    // A fresh instance: no generation and no retained facts.
    expect(await savedState(root)).toMatchObject({
      generation: null,
      stopped: true,
      pending: null,
      retainedStorage: null,
    });
    // The receipt no longer requires the removed volume: up creates a new one.
    const again = await up(root);
    expect(again.code, again.stdout + again.stderr).toBe(0);
    const recreated = (await volumes(root)).filter(
      (row) => row.name === volume.name
    );
    expect(recreated).toHaveLength(1);
    expect(recreated[0]?.createdAt).not.toBe(volume.createdAt);
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a first start with conflicting daemon replies identifies the client and socket before creating a volume",
  async () => {
    const root = await storageFixture();
    storageEngine(root).setIdentity(() => "replacement-engine");
    const refused = await up(root);
    expect(refused.code).toBe(1);
    const { error } = JSON.parse(refused.stdout);
    expect(error.detail.reason).toBe("compose_engine_changed");
    expect(error.message).toContain(
      "Docker CLI and socket report different daemons"
    );
    expect(refused.stdout + refused.stderr).not.toContain("replacement-engine");
    expect(await volumes(root)).toEqual([]);
    expect(await requests(root)).toEqual([
      ["info", "--format", "{{json .ID}}"],
    ]);
  },
  COMMAND_BUDGET_MS
);

test(
  "a stopped project's volume is removed after the stop is confirmed again; a repeat has nothing to remove",
  async () => {
    const { root, owned } = await started();
    const stopped = await command(root, ["down", "--json"]);
    expect(stopped.code, stopped.stdout + stopped.stderr).toBe(0);
    expect(JSON.parse(stopped.stdout).data.dataRetained).toBe(true);
    const before = await savedState(root);
    storageEngine(root).setIdentity(() => "replacement-engine");
    const switched = join(root, "replacement-cli");
    // First the socket disagrees with the CLI. Then both report the new
    // daemon. Neither observation permits removing the original volume.
    for (const both of [false, true]) {
      if (both) {
        await Bun.write(switched, "");
      }
      const reads = storageEngine(root).reads();
      const refused = await removeData(root);
      expect(refused.code).toBe(1);
      expect(JSON.parse(refused.stdout).error.detail.reason).toBe(
        "compose_engine_changed"
      );
      expect(refused.stdout + refused.stderr).not.toContain(
        "replacement-engine"
      );
      expect(storageEngine(root).reads()).toBe(reads + 1);
      expect(await savedState(root)).toEqual(before);
      expect(await volumes(root)).toEqual(owned);
      expect(await volumeRemovals(root)).toHaveLength(0);
      expect(await composeStops(root)).toHaveLength(1);
    }
    await rm(switched);
    storageEngine(root).setIdentity(() => "fixture-engine");
    const result = await removeData(root);
    expect(result.code, result.stdout + result.stderr).toBe(0);
    expect(JSON.parse(result.stdout).data).toMatchObject({
      status: "stopped",
      dataRetained: false,
      removedVolumes: owned.map((row) => row.name),
    });
    expect(await volumes(root)).toEqual([]);
    const repeat = await removeData(root);
    expect(repeat.code, repeat.stdout + repeat.stderr).toBe(0);
    expect(JSON.parse(repeat.stdout).data).toMatchObject({
      status: "not_started",
      removedVolumes: [],
    });
    expect(await volumeRemovals(root)).toHaveLength(1);
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a never-started project reports nothing to remove and makes no engine change",
  async () => {
    const root = await storageFixture();
    const result = await removeData(root);
    expect(result.code, result.stdout + result.stderr).toBe(0);
    expect(JSON.parse(result.stdout)).toMatchObject({
      ok: true,
      data: {
        status: "not_started",
        composeProject: null,
        dataRetained: false,
        removedVolumes: [],
      },
    });
    expect(await composeStops(root)).toHaveLength(0);
    expect(await volumeRemovals(root)).toHaveLength(0);
    const text = await command(root, ["down", "--remove-data", "--yes"]);
    expect(text.code, text.stdout + text.stderr).toBe(0);
    expect(text.stderr).toContain("has not been started here");
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a branch instance removes only its own volume; the base instance keeps its data",
  async () => {
    const { root, owned } = await started();
    const [base] = owned;
    if (!base) {
      throw new Error("Expected the base volume");
    }
    // One synthetic engine document at a time: stop the base first.
    expect((await command(root, ["down", "--json"])).code).toBe(0);
    const branch = await up(root, "feature");
    expect(branch.code, branch.stdout + branch.stderr).toBe(0);
    const branchVolumes = (await volumes(root)).filter(
      (row) => row.name !== base.name
    );
    expect(branchVolumes).toHaveLength(1);
    const result = await removeData(root, ["--branch", "feature"]);
    expect(result.code, result.stdout + result.stderr).toBe(0);
    expect(JSON.parse(result.stdout).data).toMatchObject({
      status: "stopped",
      composeProject: (await savedState(root, "feature")).composeProject,
      removedVolumes: branchVolumes.map((row) => row.name),
    });
    expect(await volumes(root)).toEqual([base]);
    expect(await savedState(root)).toMatchObject({
      stopped: true,
      retainedStorage: [
        { name: base.name, storage: "data", createdAt: base.createdAt },
      ],
    });
    // The base restarts on its retained volume.
    const again = await up(root);
    expect(again.code, again.stdout + again.stderr).toBe(0);
    expect(await volumes(root)).toEqual([base]);
  },
  WORKFLOW_BUDGET_MS
);

test(
  "without --yes: --json refuses and a non-interactive run cannot ask; nothing is stopped or removed",
  async () => {
    const { root, owned } = await started();
    const json = await command(root, ["down", "--remove-data", "--json"]);
    expect(json.code).toBe(1);
    expect(JSON.parse(json.stdout)).toMatchObject({
      ok: false,
      error: {
        code: "E_INTERACTIVE_REQUIRED",
        message: expect.stringContaining("--remove-data --yes"),
      },
    });
    const text = await command(root, ["down", "--remove-data"]);
    expect(text.code).toBe(1);
    expect(text.stderr).toContain("--remove-data --yes");
    expect(await composeStops(root)).toHaveLength(0);
    expect(await volumes(root)).toEqual(owned);
    expect((await savedState(root)).stopped).toBe(false);
    const recover = await command(root, [
      "down",
      "--recover",
      "--remove-data",
      "--yes",
      "--json",
    ]);
    expect(recover.code).toBe(1);
    expect(recover.stdout + recover.stderr).toContain(
      "--recover keeps the project's data"
    );
    const yesAlone = await command(root, ["down", "--yes", "--json"]);
    expect(yesAlone.code).toBe(1);
    expect(yesAlone.stdout + yesAlone.stderr).toContain(
      "--yes is not supported"
    );
    expect(await composeStops(root)).toHaveLength(0);
  },
  WORKFLOW_BUDGET_MS
);

test(
  "an unconfirmed stop removes nothing and says why",
  async () => {
    const { root, owned } = await started();
    await Bun.write(join(root, "fault-compose-down"), "");
    const result = await removeData(root);
    expect(result.code).toBe(1);
    const envelope = JSON.parse(result.stdout);
    expect(envelope.ok).toBe(false);
    expect(envelope.error.message).toContain(
      "--remove-data removed nothing: data is removed only after a confirmed stop."
    );
    expect(await volumeRemovals(root)).toHaveLength(0);
    expect(await volumes(root)).toEqual(owned);
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a volume still referenced by a container refuses before any removal; the stopped project keeps its data",
  async () => {
    const { root, owned } = await started();
    await Bun.write(join(root, "fault-volume-holder"), "");
    const result = await removeData(root);
    expect(result.code).toBe(1);
    const envelope = JSON.parse(result.stdout);
    expect(envelope).toMatchObject({
      ok: false,
      error: { code: "E_COMPOSE_FAILED" },
    });
    expect(envelope.error.message).toContain("removed no data");
    expect(await volumeRemovals(root)).toHaveLength(0);
    expect(await volumes(root)).toEqual(owned);
    expect(await savedState(root)).toMatchObject({
      stopped: true,
      pending: null,
      retainedStorage: owned.map(({ name, storage, createdAt }) => ({
        name,
        storage,
        createdAt,
      })),
    });
    // The project restarts on its kept data.
    const again = await up(root);
    expect(again.code, again.stdout + again.stderr).toBe(0);
    expect(await volumes(root)).toEqual(owned);
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a removal that fails part-way names what it removed and what it kept; a retry finishes",
  async () => {
    const { root, owned } = await started(["cache", "data"]);
    await Bun.write(join(root, "fault-volume-rm-after"), "1");
    const result = await removeData(root);
    expect(result.code).toBe(1);
    const envelope = JSON.parse(result.stdout);
    expect(envelope.error.message).toContain("removed 1 data volume");
    expect(envelope.error.message).toContain("1 data volume kept");
    const removed = (await volumeRemovals(root)).slice(0, 1).map((r) => r[2]);
    const kept = owned
      .map((row) => row.name)
      .filter((n) => !removed.includes(n));
    expect(envelope.error.detail).toEqual({
      removedVolumes: removed,
      keptVolumes: kept,
      uncertainVolumes: [],
    });
    expect((await volumes(root)).map((row) => row.name)).toEqual(kept);
    expect(
      (await savedState(root)).retainedStorage?.map((row) => row.name)
    ).toEqual(kept);
    await Bun.write(join(root, "fault-volume-rm-after"), "1");
    const retry = await removeData(root);
    expect(retry.code, retry.stdout + retry.stderr).toBe(0);
    expect(JSON.parse(retry.stdout).data.removedVolumes).toEqual(kept);
    expect(await volumes(root)).toEqual([]);
    expect(await savedState(root)).toMatchObject({
      generation: null,
      retainedStorage: null,
    });
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a removal whose response is lost is read back: the volume is gone, so it counts as removed",
  async () => {
    const { root, owned } = await started();
    await Bun.write(join(root, "fault-volume-rm-lost"), "");
    const result = await removeData(root);
    expect(result.code, result.stdout + result.stderr).toBe(0);
    expect(JSON.parse(result.stdout).data).toMatchObject({
      status: "stopped",
      removedVolumes: owned.map((row) => row.name),
      absentVolumes: [],
    });
    expect(await volumes(root)).toEqual([]);
    expect(await savedState(root)).toMatchObject({
      generation: null,
      retainedStorage: null,
    });
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a volume removed before its record was dropped (a crash) is forgotten on retry; plain down still refuses it",
  async () => {
    const { root, owned } = await started(["cache", "data"]);
    const stopped = await command(root, ["down", "--json"]);
    expect(stopped.code, stopped.stdout + stopped.stderr).toBe(0);
    const [gone, other] = owned;
    if (!(gone && other)) {
      throw new Error("Expected two owned volumes");
    }
    // As if a removal ran and the command died before saving the receipt.
    await Bun.write(join(root, "volumes"), JSON.stringify([other]));
    // The ordinary stop requires every retained volume.
    const plain = await command(root, ["down", "--json"]);
    expect(plain.code).not.toBe(0);
    const result = await removeData(root);
    expect(result.code, result.stdout + result.stderr).toBe(0);
    expect(JSON.parse(result.stdout).data).toMatchObject({
      status: "stopped",
      removedVolumes: [other.name],
      absentVolumes: [gone.name],
    });
    expect(await volumeRemovals(root)).toEqual([["volume", "rm", other.name]]);
    expect(await volumes(root)).toEqual([]);
    expect(await savedState(root)).toMatchObject({
      generation: null,
      retainedStorage: null,
    });
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a removal that cannot be read back is reported as uncertain, not kept; a retry forgets the gone volume",
  async () => {
    const { root, owned } = await started();
    const names = owned.map((row) => row.name);
    await Bun.write(join(root, "fault-volume-rm-unread"), "");
    const result = await removeData(root);
    expect(result.code).toBe(1);
    const envelope = JSON.parse(result.stdout);
    expect(envelope.error.code).toBe("E_COMPOSE_FAILED");
    expect(envelope.error.message).toContain("is unknown");
    expect(envelope.error.detail).toEqual({
      removedVolumes: [],
      keptVolumes: [],
      uncertainVolumes: names,
    });
    expect(await volumes(root)).toEqual([]);
    // The engine answers again; the retry drops the record and finishes.
    await rm(join(root, "fault-volume-rm-unread"));
    await rm(join(root, "fault-volume-ls-broken"));
    const retry = await removeData(root);
    expect(retry.code, retry.stdout + retry.stderr).toBe(0);
    expect(JSON.parse(retry.stdout).data).toMatchObject({
      status: "stopped",
      removedVolumes: [],
      absentVolumes: names,
    });
    expect(await savedState(root)).toMatchObject({
      generation: null,
      retainedStorage: null,
    });
  },
  WORKFLOW_BUDGET_MS
);

for (const reply of ["success", "lost"]) {
  test(
    `a daemon change after a ${reply} volume removal reply cannot retire the original witness`,
    async () => {
      const root = await fixture("", false, {
        noHooks: true,
        storage: { data: { kind: "persistent", scope: "worktree" } },
        onDocker: `
if (args[0] === "volume" && (args[1] === "rm" ||
    (args[1] === "ls" && await Bun.file(root + "/retry").exists()))) {
  await Bun.write(root + "/switch", "");
}
`,
      });
      const start = await up(root);
      expect(start.code, start.stdout + start.stderr).toBe(0);
      const [volume] = await volumes(root);
      if (!volume) {
        throw new Error("Missing volume before simulated removal");
      }
      const slot = await witnessSlot(root, volume.name);
      const before = await savedState(root);
      const marker = join(root, "switch");
      let switched = 0;
      // B answers exactly once, then A returns. Another read must not mask
      // the observation of B adjacent to the successful or lost response.
      storageEngine(root).setIdentity(() =>
        existsSync(marker) && switched++ === 0
          ? "replacement-engine"
          : "fixture-engine"
      );
      if (reply === "lost") {
        await Bun.write(join(root, "fault-volume-rm-lost"), "");
      }
      const removal = await removeData(root);
      expect(removal.code, removal.stdout).toBe(1);
      expect(JSON.parse(removal.stdout).error.detail).toEqual({
        removedVolumes: [],
        keptVolumes: [],
        uncertainVolumes: [volume.name],
      });
      expect(removal.stdout).not.toContain("removed no data");
      expect(switched).toBe(1);
      expect(await volumes(root)).toEqual([]);
      expect(await exists(slot)).toBe(true);
      expect((await savedState(root)).retainedStorage).toEqual(
        before.retainedStorage
      );

      // A different daemon supplying the empty retry inventory cannot
      // acknowledge that removal either.
      await rm(marker);
      switched = 0;
      await Bun.write(join(root, "retry"), "");
      const retry = await removeData(root);
      expect(retry.code, retry.stdout).toBe(1);
      expect(JSON.parse(retry.stdout).error.detail.reason).toBe(
        "compose_engine_changed"
      );
      expect(switched).toBe(1);
      expect(await exists(slot)).toBe(true);
      expect((await savedState(root)).retainedStorage).toEqual(
        before.retainedStorage
      );
      storageEngine(root).setIdentity(() => "fixture-engine");
      const restored = await removeData(root);
      expect(restored.code, restored.stdout).toBe(0);
      expect(JSON.parse(restored.stdout).data.absentVolumes).toEqual([
        volume.name,
      ]);
      expect(await volumeRemovals(root)).toHaveLength(1);
      expect(await exists(slot)).toBe(false);
    },
    WORKFLOW_BUDGET_MS
  );
}

test(
  "a receipt save that fails after a removal keeps the enrolled witness slot; a retry forgets the gone volume and the next up starts",
  async () => {
    const { root, owned } = await started();
    const [volume] = owned;
    if (!volume) {
      throw new Error("Expected the owned volume");
    }
    const stopped = await command(root, ["down", "--json"]);
    expect(stopped.code, stopped.stdout + stopped.stderr).toBe(0);
    const slot = await witnessSlot(root, volume.name);
    expect(await exists(slot)).toBe(true);
    // The volume goes, then the store's private ignore file changes, so the
    // store's own check before the receipt save refuses. The file is put
    // back before the mutation lock is released.
    const ignore = join(
      root,
      ".hack",
      ".internal",
      "native-compose",
      ".gitignore"
    );
    const original = await Bun.file(ignore).text();
    const store = await openNativeComposeGenerationStore({
      projectRoot: root,
      instance: null,
      mode: "saved",
    });
    try {
      await store.withMutation(async (mutation) => {
        const failed = await mutation
          .removeRetainedData({
            verify: async () => undefined,
            remove: async () => {
              await Bun.write(join(root, "volumes"), "[]");
              await appendFile(ignore, "changed\n");
            },
          })
          .then(
            () => false,
            () => true
          );
        await Bun.write(ignore, original);
        expect(failed).toBe(true);
      });
    } finally {
      await store.close();
    }
    // The receipt still records the volume and its v3 witness, so the slot
    // must stay: a recorded witness with no slot never settles, and the
    // retry could neither forget nor remove the volume.
    expect((await savedState(root)).retainedStorage).toHaveLength(1);
    expect(await exists(slot)).toBe(true);
    const retry = await removeData(root);
    expect(retry.code, retry.stdout + retry.stderr).toBe(0);
    expect(JSON.parse(retry.stdout).data).toMatchObject({
      status: "stopped",
      removedVolumes: [],
      absentVolumes: [volume.name],
    });
    expect(await exists(slot)).toBe(false);
    expect(await savedState(root)).toMatchObject({
      generation: null,
      retainedStorage: null,
    });
    const again = await up(root);
    expect(again.code, again.stdout + again.stderr).toBe(0);
  },
  WORKFLOW_BUDGET_MS
);

test(
  "a witness slot left after its record was saved away (a crash) is retired by the retry, so the next up can create it again",
  async () => {
    const { root, owned } = await started(["cache", "data"]);
    await Bun.write(join(root, "fault-volume-rm-after"), "1");
    const partial = await removeData(root);
    expect(partial.code).toBe(1);
    const removed = (await volumeRemovals(root))[0]?.[2];
    const kept = owned.find((row) => row.name !== removed);
    if (!(removed && kept)) {
      throw new Error("Expected one removed and one kept volume");
    }
    expect(await volumes(root)).toEqual([kept]);
    const slot = await witnessSlot(root, removed);
    expect(await exists(slot)).toBe(false);
    // As if the run died after saving the receipt without the removed volume
    // and before retiring its slot.
    await mkdir(slot, { mode: 0o700 });
    await rm(join(root, "fault-volume-rm-after"));
    const retry = await removeData(root);
    expect(retry.code, retry.stdout + retry.stderr).toBe(0);
    expect(JSON.parse(retry.stdout).data).toMatchObject({
      status: "stopped",
      removedVolumes: [kept.name],
      absentVolumes: [],
    });
    expect(await exists(slot)).toBe(false);
    expect(await exists(await witnessSlot(root, kept.name))).toBe(false);
    // A slot left behind would refuse this seed's exclusive slot creation.
    const again = await up(root);
    expect(again.code, again.stdout + again.stderr).toBe(0);
    expect(await volumes(root)).toHaveLength(2);
  },
  WORKFLOW_BUDGET_MS
);
