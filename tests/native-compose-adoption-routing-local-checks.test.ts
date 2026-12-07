import { expect, spyOn } from "bun:test";
import * as fs from "node:fs/promises";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS } from "../src/lib/compose-startup-budget.ts";
import * as routeClaims from "../src/lib/native-compose-route-claims.ts";
import { ROUTING_CANARY } from "./helpers/retained-routing-adoption.ts";
import {
  createRetainedRoutingCases,
  type RetainedRoutingFixture,
} from "./helpers/retained-routing-cases.ts";

// HACK-2992: a read of a routed adoption does less local work between its
// Docker calls. It scans the route claim journals once, in the check that the
// claims are still held, where it used to scan them twice. And each check of
// the project's folders names the `.git` folder once, where it used to name it
// twice in a row. No engine read changed. Each case here either pins the
// smaller amount of work or makes one foreign change at the place where a
// check was dropped, and holds that the check which remains refuses it before
// the engine call.

/** One case's hang guard: an adoption, a refused operation and a retry. */
const CASE_BUDGET_MS = 240_000;
const routedCase = createRetainedRoutingCases(CASE_BUDGET_MS);
const operationBounds = {
  deadlineMs: DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS,
} as const;

type Claims = Awaited<
  ReturnType<typeof routeClaims.openNativeComposeRouteClaims>
>;
/** One opened claim store: the methods called on it, in order. */
type Opened = { readonly root: string; readonly calls: string[] };

async function red(h: RetainedRoutingFixture, value: Promise<unknown>) {
  try {
    await value;
  } catch (error: unknown) {
    expect(String(error)).toMatch(/values omitted/i);
    expect(String(error)).not.toContain(ROUTING_CANARY);
    expect(String(error)).not.toContain(h.root);
    return;
  }
  throw new Error("unexpected synthetic success");
}
/** A prepared, stopped and published routed adoption, and its loaded handle. */
async function adopted(h: RetainedRoutingFixture) {
  const store = await h.store({ timeoutMs: 60_000 });
  try {
    const generation = await store.prepare({ binary: h.compiler });
    expect(
      await h.operation(store, generation, "stop", {
        preparation: true,
        ...operationBounds,
      })
    ).toBe(0);
    await store.publish({ generation, binary: h.compiler });
    const active = await store.loadActive();
    if (!active) {
      throw new Error("Synthetic active generation missing; values omitted.");
    }
    return { store, active };
  } catch (error: unknown) {
    await store.close();
    throw error;
  }
}
/**
 * Records every claim store opened from here on and the methods called on
 * each. `opened` runs once the store is open, before its caller uses it.
 */
function watchClaimStores(
  h: RetainedRoutingFixture,
  opened?: (store: Opened) => Promise<void>
) {
  const stores: Opened[] = [];
  const original = routeClaims.openNativeComposeRouteClaims;
  const spy = spyOn(
    routeClaims,
    "openNativeComposeRouteClaims"
  ).mockImplementation(async (opts) => {
    const real = await original(opts);
    const record: Opened = { root: opts.root, calls: [] };
    stores.push(record);
    const watched: Record<string, unknown> = {};
    for (const [name, value] of Object.entries(real)) {
      watched[name] =
        typeof value === "function" && name !== "close"
          ? (...args: unknown[]) => {
              record.calls.push(name);
              return Reflect.apply(value, real, args);
            }
          : value;
    }
    try {
      await opened?.(record);
    } catch (error: unknown) {
      await real.close();
      throw error;
    }
    return watched as Claims;
  });
  return {
    stores,
    /** Stores that only read: a read of the adoption opens one of these. */
    reads: () =>
      stores.filter((store) =>
        store.calls.every((name) => name === "reopen" || name === "assertHeld")
      ),
    restore: () => {
      if (h.canRestore()) {
        spy.mockRestore();
      }
    },
  };
}
/** Every active claim file under one claim store root. */
async function claimFiles(root: string) {
  const names = await fs.readdir(root, { recursive: true });
  return names
    .filter((name) => /(^|\/)claims\/[^/]+\.json$/.test(name))
    .map((name) => join(root, name));
}

routedCase(
  "a read of a routed adoption scans the route claim journals once",
  async (h) => {
    const { store, active } = await adopted(h);
    const claims = watchClaimStores(h);
    try {
      expect(await h.operation(store, active, "start", operationBounds)).toBe(
        0
      );
      const upReads = claims.reads();
      // `hack up` reads the adoption before each step. Each read opens the
      // store once, and its one scan is the check that the claims are held.
      expect(upReads.length).toBeGreaterThan(10);
      for (const read of upReads) {
        expect(read.calls).toEqual(["assertHeld"]);
      }
      // The operation's own store is the only one that does more.
      expect(claims.stores.length - upReads.length).toBe(1);
      expect(await h.operation(store, active, "stop", operationBounds)).toBe(0);
      const before = claims.stores.length;
      await store.rollback();
      // Rollback releases the claims. Its reads hold them until the release
      // is recorded and reopen the attempt afterwards: one scan either way.
      const rollbackReads = claims
        .reads()
        .filter((read) => claims.stores.indexOf(read) >= before);
      expect(rollbackReads.length).toBeGreaterThan(0);
      for (const read of rollbackReads) {
        expect(read.calls.length).toBe(1);
      }
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      claims.restore();
      await store.close();
    }
  }
);

routedCase(
  "a route claim removed where a read's first scan used to run is refused by the scan that remains",
  async (h) => {
    const { store, active } = await adopted(h);
    const aside = join(h.outer, "claim-set-aside.json");
    let removed: string | undefined;
    // The first store an operation opens belongs to its first read. The claim
    // file of one hostname is moved away once that store is open: before this
    // change the read scanned the journals here, and now it reads the receipt
    // first.
    const claims = watchClaimStores(h, async (opened) => {
      if (removed !== undefined) {
        return;
      }
      const [file] = (await claimFiles(opened.root)).sort();
      if (!file) {
        throw new Error("Synthetic claim file missing.");
      }
      await fs.rename(file, aside);
      removed = file;
    });
    try {
      const receiptBefore = await readFile(h.receiptPath, "utf8");
      const effectsBefore = h.effects.length;
      await red(h, h.operation(store, active, "start", operationBounds));
      expect(removed).toBeDefined();
      // The read's one scan ran after the change and refused it. No other
      // store was opened, so the operation acquired no claim of its own.
      expect(claims.stores.map((opened) => opened.calls)).toEqual([
        ["assertHeld"],
      ]);
      expect(h.effects.length).toBe(effectsBefore);
      expect(await readFile(h.receiptPath, "utf8")).toBe(receiptBefore);
      // The same command runs once the claim file is back.
      if (removed) {
        await fs.rename(aside, removed);
      }
      expect(await h.operation(store, active, "start", operationBounds)).toBe(
        0
      );
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      claims.restore();
      await store.close();
    }
  }
);

routedCase(
  "a checkout folder replaced for the length of one check is refused by the one look at it that remains",
  async (h) => {
    const { store, active } = await adopted(h);
    const marker = join(h.root, ".git");
    const aside = join(h.outer, "git-set-aside");
    const generations = join(dirname(h.receiptPath), "generations");
    const state = { replaced: false, restored: false, looksWhileReplaced: 0 };
    const counts = { marker: 0, generations: 0 };
    const original = fs.lstat;
    const lstats = spyOn(fs, "lstat").mockImplementation((async (
      ...args: Parameters<typeof fs.lstat>
    ) => {
      if (String(args[0]) === generations) {
        counts.generations += 1;
      }
      if (String(args[0]) !== marker) {
        return await original(...args);
      }
      counts.marker += 1;
      const result = await original(...args);
      if (state.replaced && !state.restored) {
        // The original folder is back before any later check, so only this
        // one look can have seen the other folder.
        state.looksWhileReplaced += 1;
        state.restored = true;
        await fs.rmdir(marker);
        await fs.rename(aside, marker);
      }
      return result;
    }) as typeof fs.lstat);
    try {
      const receiptBefore = await readFile(h.receiptPath, "utf8");
      const effectsBefore = h.effects.length;
      // The first Docker read of `hack up` is inside its first read of the
      // adoption. A different folder takes the `.git` name there.
      h.hooks.afterProbe = async () => {
        if (!state.replaced) {
          state.replaced = true;
          await fs.rename(marker, aside);
          await fs.mkdir(marker, { mode: 0o700 });
        }
      };
      await red(h, h.operation(store, active, "start", operationBounds));
      expect(state).toEqual({
        replaced: true,
        restored: true,
        looksWhileReplaced: 1,
      });
      expect(h.effects.length).toBe(effectsBefore);
      expect(await readFile(h.receiptPath, "utf8")).toBe(receiptBefore);
      // The same command runs with the original folder in place.
      Reflect.deleteProperty(h.hooks, "afterProbe");
      counts.marker = 0;
      counts.generations = 0;
      expect(await h.operation(store, active, "start", operationBounds)).toBe(
        0
      );
      // Each check of the project's folders names every held folder once.
      // The adoption's generations folder is named by that check alone, so
      // the two counts agree. Before this change `.git` was named twice.
      expect(counts.generations).toBeGreaterThan(100);
      expect(counts.marker).toBe(counts.generations);
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      if (h.canRestore()) {
        lstats.mockRestore();
      }
      await store.close();
    }
  }
);
