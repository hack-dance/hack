import { afterEach, expect, setDefaultTimeout, test } from "bun:test";
import { readdir } from "node:fs/promises";
import { join } from "node:path";
import {
  abandonNativeComposeUnusedSeed,
  type NativeComposeSeedTarget,
  prepareNativeComposeCommandStorage,
  seedNativeComposeCommandStorage,
} from "../src/lib/native-compose-command-storage.ts";
import type {
  NativeComposeGeneration,
  NativeComposeGenerationStore,
} from "../src/lib/native-compose-generation.ts";
import {
  closeSeedFixtures,
  createdAt,
  engine,
  fixture,
  names,
  publish,
  storages,
} from "./helpers/native-compose-storage-fake-engine.ts";

/**
 * HACK-2905 seed and abandon on a fake engine. The fake carrier runs the real
 * xattr helper decision code against an in-memory root per volume, so every
 * enrollment, marker seed and re-proof follows the production protocol; only
 * Docker itself is replaced. Store cases do durable private-file work, so the
 * budget is a hang guard, not a speed assertion (see the xattr owner test).
 */
setDefaultTimeout(600_000);
afterEach(closeSeedFixtures);

async function seed(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly fake: ReturnType<typeof engine>;
  readonly generation?: NativeComposeGeneration;
  readonly fill?: (target: NativeComposeSeedTarget) => Promise<void>;
}) {
  const { store, fake } = opts;
  return await store.withMutation(async (mutation) => {
    const generation = opts.generation ?? (await publish(mutation));
    const outcome = await seedNativeComposeCommandStorage({
      store,
      mutation,
      generation,
      signal: new AbortController().signal,
      assertFresh: async () => {},
      ports: fake.commandPorts,
      empty: async (target) => {
        fake.calls.push(`empty:${target.storage}`);
        fake.contents.set(target.name, []);
      },
      fill:
        opts.fill ??
        (async (target) => {
          fake.calls.push(`fill:${target.storage}`);
          fake.contents.get(target.name)?.push("copied");
        }),
    });
    return { generation, outcome };
  });
}

async function abandon(
  store: NativeComposeGenerationStore,
  fake: ReturnType<typeof engine>
) {
  const removed: unknown[] = [];
  await store.withMutation(
    async (mutation) =>
      await abandonNativeComposeUnusedSeed({
        store,
        mutation,
        signal: new AbortController().signal,
        assertFresh: async () => {},
        remove: async (input) => {
          removed.push(input.targets);
          for (const target of input.targets) {
            fake.volumes.delete(target.name);
          }
        },
      })
  );
  return removed;
}

async function slots(store: NativeComposeGenerationStore) {
  return await readdir(
    join(
      store.identity.checkoutRoot,
      ".hack",
      ".internal",
      "native-compose",
      store.identity.instanceId,
      "storage-witnesses"
    )
  ).catch(() => []);
}

test("seed enrolls each target before its fill and commits current and stopped without a workload", async () => {
  const store = await fixture();
  const fake = engine(store);
  const seen: unknown[] = [];
  const { generation, outcome } = await seed({
    store,
    fake,
    fill: async (target) => {
      const current = await store.loadCurrent();
      // Never current while filling: the seed is pending, and this target is
      // already enrolled with its marker.
      seen.push({
        target: target.storage,
        resume: target.resume,
        current: current.generation,
        pending: current.pending?.operation,
        enrolled: current.storageWitnesses?.find(
          (entry) => entry.name === target.name
        )?.state,
        marked: fake.attributes.get(target.name)?.size,
      });
      fake.calls.push(`fill:${target.storage}`);
    },
  });
  expect(outcome).toBe("complete");
  expect(seen).toEqual(
    storages.map((storage) => ({
      target: storage,
      resume: false,
      current: null,
      pending: "seed",
      enrolled: "enrolled",
      marked: 1,
    }))
  );
  // Each fill follows its own enrollment; the full re-proof follows all fills.
  const order = fake.calls.filter((call) => !call.startsWith("root"));
  expect(order.indexOf("provision:cache")).toBeLessThan(
    order.indexOf("fill:cache")
  );
  expect(order.indexOf("fill:cache")).toBeLessThan(
    order.indexOf("provision:data")
  );
  expect(order.lastIndexOf("verify:cache")).toBeGreaterThan(
    order.indexOf("fill:data")
  );
  expect(order.lastIndexOf("verify:data")).toBeGreaterThan(
    order.indexOf("fill:data")
  );
  const saved = await store.loadCurrent();
  expect(saved.generation?.generationId).toBe(generation.generationId);
  expect(saved.stopped).toBe(true);
  expect(saved.pending).toBeNull();
  expect(saved.storageWitnesses?.map((entry) => entry.state)).toEqual([
    "enrolled",
    "enrolled",
  ]);
  expect(saved.retainedStorage?.map((volume) => volume.storage).sort()).toEqual(
    [...storages]
  );
  // The committed seed is an ordinary stopped native generation: the next
  // `up` admission re-proves it and selects no new volume.
  await store.withMutation(async (mutation) => {
    const storage = await prepareNativeComposeCommandStorage({
      store,
      mutation,
      operation: "up",
      selected: names(store),
      signal: new AbortController().signal,
      ports: fake.commandPorts,
    });
    expect(storage).not.toBeNull();
  });
});

test("a seed whose fill was cut off stays pending, blocks every other operation, and resumes by emptying and refilling", async () => {
  const store = await fixture();
  const fake = engine(store);
  let cut = true;
  let generation: NativeComposeGeneration | undefined;
  await expect(
    store.withMutation(async (mutation) => {
      generation = await publish(mutation);
      return await seedNativeComposeCommandStorage({
        store,
        mutation,
        generation,
        signal: new AbortController().signal,
        assertFresh: async () => {},
        ports: fake.commandPorts,
        empty: async () => {},
        fill: async (target) => {
          fake.contents.get(target.name)?.push("partial");
          if (target.storage === "data" && cut) {
            throw new Error("private copy interrupted");
          }
        },
      });
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
  const pending = await store.loadCurrent();
  expect(pending.generation).toBeNull();
  expect(pending.pending?.operation).toBe("seed");
  expect(pending.storageWitnessesPending).toBe(false);
  if (!generation) {
    throw new Error("Expected a published generation");
  }
  const published = generation;
  // No workload, stop or ordinary recovery may take over a pending seed.
  for (const operation of ["up", "run", "down"] as const) {
    await expect(
      store.withMutation(
        async (mutation) =>
          await mutation.runEffect({
            generation: published,
            operation,
            ...(operation === "down" ? { recoverPending: true } : {}),
            assertFresh: async () => {},
            assertOwned: async () => {},
            effect: async () => ({ value: 0, outcome: "complete" }),
          })
      )
    ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
  }
  await expect(
    store.withMutation(
      async (mutation) =>
        await prepareNativeComposeCommandStorage({
          store,
          mutation,
          operation: "up",
          selected: names(store),
          signal: new AbortController().signal,
          ports: fake.commandPorts,
        })
    )
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
  // Abandon is refused only after commit; here the seed resumes instead.
  cut = false;
  fake.calls.length = 0;
  const resumed = await seed({ store, fake, generation: published });
  expect(resumed.outcome).toBe("complete");
  expect(
    fake.calls.filter((call) => /^(empty|fill|provision)/.test(call))
  ).toEqual(["empty:cache", "fill:cache", "empty:data", "fill:data"]);
  for (const { name } of names(store)) {
    expect(fake.contents.get(name)).toEqual(["copied"]);
  }
  const saved = await store.loadCurrent();
  expect(saved.generation?.generationId).toBe(published.generationId);
  expect(saved.stopped).toBe(true);
});

test("an enrollment with an unknown outcome refuses to resume; abandon removes only this seed's targets and a fresh seed then succeeds", async () => {
  const store = await fixture();
  const fake = engine(store);
  fake.state.failProvision = "data";
  let generation: NativeComposeGeneration | undefined;
  await expect(
    store.withMutation(async (mutation) => {
      generation = await publish(mutation);
      return await seedNativeComposeCommandStorage({
        store,
        mutation,
        generation,
        signal: new AbortController().signal,
        assertFresh: async () => {},
        ports: fake.commandPorts,
        empty: async () => {},
        fill: async () => {},
      });
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
  const state = await store.loadCurrent();
  const [cacheName, dataName] = names(store);
  expect(
    Object.fromEntries(
      (state.storageWitnesses ?? []).map((entry) => [entry.name, entry.state])
    )
  ).toEqual({
    [cacheName?.name ?? ""]: "enrolled",
    [dataName?.name ?? ""]: "expected",
  });
  if (!generation) {
    throw new Error("Expected a published generation");
  }
  await expect(seed({ store, fake, generation })).rejects.toMatchObject({
    code: "E_RECOVERY_REQUIRED",
  });
  // An unrelated volume, and an original, are never offered to removal.
  fake.volumes.set("original_data", {
    name: "original_data",
    storage: "data",
    createdAt,
  });
  const removed = await abandon(store, fake);
  const [cache, data] = names(store);
  expect(removed).toHaveLength(1);
  expect(removed[0]).toEqual(
    expect.arrayContaining([
      { name: cache?.name, storage: "cache", createdAt },
      { name: data?.name, storage: "data", createdAt: null },
    ])
  );
  expect(removed[0]).toHaveLength(2);
  expect([...fake.volumes.keys()]).toEqual(["original_data"]);
  const fresh = await store.loadCurrent();
  expect(fresh.generation).toBeNull();
  expect(fresh.pending).toBeNull();
  expect(fresh.storageWitnesses).toBeNull();
  expect(await slots(store)).toEqual([]);
  // The fixed target names are reusable: no stale slot refuses re-enrollment.
  fake.state.failProvision = null;
  const again = await seed({ store, fake });
  expect(again.outcome).toBe("complete");
  expect(await slots(store)).toHaveLength(2);
});

test("abandon refuses a committed seed and an instance with no pending seed", async () => {
  const store = await fixture();
  const fake = engine(store);
  await expect(abandon(store, fake)).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_UNCERTAIN",
  });
  await seed({ store, fake });
  const before = [...fake.volumes.keys()];
  await expect(abandon(store, fake)).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_UNCERTAIN",
  });
  expect([...fake.volumes.keys()]).toEqual(before);
});

test("abandon refuses a pending seed armed by a different pending token", async () => {
  const store = await fixture();
  const fake = engine(store);
  fake.state.failProvision = "cache";
  await expect(seed({ store, fake })).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_UNCERTAIN",
  });
  const receiptPath = join(
    store.identity.checkoutRoot,
    ".hack",
    ".internal",
    "native-compose",
    store.identity.instanceId,
    "receipt.json"
  );
  const receipt = JSON.parse(await Bun.file(receiptPath).text()) as {
    storageWitnesses: { pendingToken: string }[];
  };
  const [first] = receipt.storageWitnesses;
  if (first) {
    first.pendingToken = "f".repeat(32);
  }
  await Bun.write(receiptPath, JSON.stringify(receipt));
  const removed: unknown[] = [];
  await expect(
    store.withMutation(
      async (mutation) =>
        await abandonNativeComposeUnusedSeed({
          store,
          mutation,
          signal: new AbortController().signal,
          assertFresh: async () => {},
          remove: async (input) => {
            removed.push(input);
          },
        })
    )
  ).rejects.toBeDefined();
  expect(removed).toEqual([]);
});

test("seed refuses an existing target name, a project container, and an instance that already has a generation", async () => {
  const exists = await fixture();
  const taken = engine(exists);
  const [cache] = names(exists);
  if (!cache) {
    throw new Error("Expected a storage name");
  }
  taken.volumes.set(cache.name, { ...cache, createdAt });
  await expect(seed({ store: exists, fake: taken })).rejects.toMatchObject({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
  });
  expect(taken.calls).toEqual([]);
  expect((await exists.loadCurrent()).pending).toBeNull();

  const busy = await fixture();
  const running = engine(busy);
  running.state.workloads = ["c".repeat(64)];
  await expect(seed({ store: busy, fake: running })).rejects.toBeDefined();
  expect(running.calls).toEqual([]);
  expect((await busy.loadCurrent()).pending).toBeNull();

  const seeded = await fixture();
  const fake = engine(seeded);
  await seed({ store: seeded, fake });
  await expect(seed({ store: seeded, fake })).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_UNCERTAIN",
  });
});
