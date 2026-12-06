import { afterEach, expect, setDefaultTimeout, test } from "bun:test";
import { prepareNativeComposeCommandStorage } from "../src/lib/native-compose-command-storage.ts";
import {
  closeSeedFixtures,
  engine,
  fixture,
  names,
  publish,
  storages,
} from "./helpers/native-compose-storage-fake-engine.ts";

/** Store cases do durable private-file work; the budget is a hang guard. */
setDefaultTimeout(600_000);
afterEach(closeSeedFixtures);

test("one ordinary up enrolls two new volumes and retains both births", async () => {
  // Regression: the second enrollment used to merge only its own birth, so the
  // first volume's retained birth read as changed and the start refused.
  const store = await fixture();
  const fake = engine(store);
  await store.withMutation(async (mutation) => {
    const storage = await prepareNativeComposeCommandStorage({
      store,
      mutation,
      operation: "up",
      selected: names(store),
      signal: new AbortController().signal,
      ports: fake.commandPorts,
    });
    const generation = await publish(mutation);
    const document = await store.readGenerationDocument(generation);
    const result = await mutation.runEffect({
      generation,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      storageWitnesses: storage?.effectWitnesses,
      effect: async () => {
        await storage?.enroll(generation, document);
        return { value: 0, outcome: "complete" };
      },
    });
    expect(result.outcome).toBe("complete");
  });
  const saved = await store.loadCurrent();
  expect(saved.storageWitnesses?.map((entry) => entry.state)).toEqual([
    "enrolled",
    "enrolled",
  ]);
  expect(saved.retainedStorage?.map((volume) => volume.storage).sort()).toEqual(
    [...storages]
  );
});
