import { expect, spyOn } from "bun:test";
import { constants } from "node:fs";
import * as fs from "node:fs/promises";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS } from "../src/lib/compose-startup-budget.ts";
import {
  ROUTING_CANARY,
  ROUTING_IDS,
} from "./helpers/retained-routing-adoption.ts";
import {
  createRetainedRoutingCases,
  type RetainedRoutingFixture,
} from "./helpers/retained-routing-cases.ts";

// HACK-2986: a routed adoption takes fewer complete Docker reads. The
// lock-free load, the read before the routing runner, the entry of each
// routing proof and preparation's rechecks no longer read the engine; the
// complete read nearest each effect stays. HACK-2987: preparation's last
// complete read is the store's read of the new generation, and a refusal
// there or at the save rolls the new route claim back. Each case here makes one
// foreign change inside a window where a read was dropped or reused, and holds
// that the read which remains refuses it before the effect it guards. The
// change is to the volume, which only a complete read looks at: a routing
// proof's own observations do not, so each case also holds that the read
// nearest the effect is still complete.
// `tests/models/tla/adoption-routing-reads/COVERAGE.md` maps each case to its
// model control.

/** One case's hang guard: an adoption, one operation and a retry. */
const CASE_BUDGET_MS = 240_000;
const routedCase = createRetainedRoutingCases(CASE_BUDGET_MS);
const CHANGED_BIRTH = "2026-02-02T02:03:04Z";
const operationBounds = {
  deadlineMs: DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS,
} as const;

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
const stateRoot = (h: RetainedRoutingFixture) => dirname(h.receiptPath);
/** Receipt writes staged in the state folder and not yet committed. */
async function stagedReceipts(h: RetainedRoutingFixture) {
  return (await fs.readdir(stateRoot(h))).filter((name) =>
    name.endsWith(".receipt")
  );
}
async function generationFolders(h: RetainedRoutingFixture) {
  try {
    return await fs.readdir(join(stateRoot(h), "generations"));
  } catch (error: unknown) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") {
      return [];
    }
    throw error;
  }
}
const isVolumeRead = (args: readonly string[]) =>
  args[0] === "volume" && args[1] === "inspect";
const format = (args: readonly string[]) =>
  args[args.indexOf("--format") + 1] ?? "";
/** One container's state read. No complete read contains one. */
const isStateRead = (args: readonly string[], id: string) =>
  args[0] === "container" &&
  args[1] === "inspect" &&
  args.at(-1) === id &&
  format(args).includes(".State.Running") &&
  !format(args).includes(".Mounts") &&
  !format(args).includes('"sites"');
const isRouteClaimFile = (path: unknown) =>
  String(path).includes("/compose-routing/");
/** The marker a route claim's completion publishes. */
const isClaimCompletion = (path: unknown) =>
  isRouteClaimFile(path) && String(path).endsWith("/complete.json");

/** Counts route claim files published, and runs `after` beside each one. */
function watchClaimWrites(
  h: RetainedRoutingFixture,
  after?: (path: string) => void
) {
  const written: string[] = [];
  const original = fs.link;
  const spy = spyOn(fs, "link").mockImplementation(async (from, to) => {
    await original(from, to);
    if (isRouteClaimFile(to)) {
      written.push(String(to));
      after?.(String(to));
    }
  });
  return {
    written,
    completions: () => written.filter(isClaimCompletion).length,
    restore: () => {
      if (h.canRestore()) {
        spy.mockRestore();
      }
    },
  };
}
/** Runs `after` beside each receipt commit, with the committed receipt. */
function watchReceiptCommits(
  h: RetainedRoutingFixture,
  after: (saved: Awaited<ReturnType<RetainedRoutingFixture["receipt"]>>) => void
) {
  const original = fs.rename;
  const spy = spyOn(fs, "rename").mockImplementation(async (from, to) => {
    await original(from, to);
    if (String(to) === h.receiptPath) {
      after(await h.receipt());
    }
  });
  return {
    restore: () => {
      if (h.canRestore()) {
        spy.mockRestore();
      }
    },
  };
}
/** The marker a rolled-back route claim attempt publishes. */
const isClaimRollback = (path: unknown) =>
  isRouteClaimFile(path) && String(path).endsWith("/aborted.json");
/**
 * Runs `at` once, when a saved generation's manifest is first opened for
 * reading: the start of the store's read of a new generation, after every
 * recheck of preparation.
 */
function atFirstManifestRead(h: RetainedRoutingFixture, at: () => void) {
  const original = fs.open;
  let seen = false;
  const spy = spyOn(fs, "open").mockImplementation((async (
    ...args: Parameters<typeof fs.open>
  ) => {
    const [path, flags] = args;
    if (
      !seen &&
      typeof flags === "number" &&
      (flags & (constants.O_WRONLY | constants.O_RDWR)) === 0 &&
      String(path).includes("/generations/") &&
      String(path).endsWith("/manifest.json")
    ) {
      seen = true;
      at();
    }
    return await original(...args);
  }) as typeof fs.open);
  return {
    seen: () => seen,
    restore: () => {
      if (h.canRestore()) {
        spy.mockRestore();
      }
    },
  };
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

routedCase(
  "an engine change made before the lock-free load is refused by the first locked read, with nothing written or run",
  async (h) => {
    const { store } = await adopted(h);
    const original = h.model.volumeBirth;
    const claims = watchClaimWrites(h);
    try {
      const receiptBefore = await readFile(h.receiptPath, "utf8");
      const effectsBefore = h.effects.length;
      h.model.volumeBirth = CHANGED_BIRTH;
      // The load checks the saved files, the receipt and the route claims. It
      // takes no Docker read, so it cannot see the change.
      const readsBefore = h.commands.length;
      const active = await store.loadActive();
      if (!active) {
        throw new Error("Synthetic active generation missing; values omitted.");
      }
      expect(h.commands.length).toBe(readsBefore);
      // `hack up`: the first read under the lock is complete and refuses
      // before the route claim is acquired or the pending operation is saved.
      await red(h, h.operation(store, active, "start", operationBounds));
      // `ps`, `logs`, `exec`, `open`: the lease's first read refuses before
      // the command runs.
      let ran = false;
      await red(
        h,
        store.withLease({
          generation: active,
          run: () => {
            ran = true;
            return Promise.resolve(0);
          },
        })
      );
      expect(ran).toBe(false);
      expect(h.commands.length).toBeGreaterThan(readsBefore);
      expect(await readFile(h.receiptPath, "utf8")).toBe(receiptBefore);
      expect(await stagedReceipts(h)).toEqual([]);
      expect(claims.written).toEqual([]);
      expect(h.effects.length).toBe(effectsBefore);
      // The same command runs once the change is gone.
      h.model.volumeBirth = original;
      expect(await h.operation(store, active, "start", operationBounds)).toBe(
        0
      );
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      h.model.volumeBirth = original;
      claims.restore();
      await store.close();
    }
  }
);

routedCase(
  "a change made beside the pending save is refused by the runner's complete read before the engine call",
  async (h) => {
    const { store, active } = await adopted(h);
    let changed = false;
    let volumeReads = 0;
    let volumeReadsAtChange = 0;
    const commits = watchReceiptCommits(h, (saved) => {
      // The commit that records the pending operation. The read that follows
      // it takes no Docker read; the runner's read does.
      if (
        !changed &&
        saved.pendingOperation !== null &&
        saved.routingOperation?.disposition === "prospective"
      ) {
        changed = true;
        volumeReadsAtChange = volumeReads;
        h.model.volumeBirth = CHANGED_BIRTH;
      }
    });
    try {
      const effectsBefore = h.effects.length;
      h.hooks.afterProbe = (args) => {
        if (isVolumeRead(args)) {
          volumeReads += 1;
        }
        return Promise.resolve();
      };
      await red(h, h.operation(store, active, "start", operationBounds));
      expect(changed).toBe(true);
      // One complete read ran after the change and refused it.
      expect(volumeReads - volumeReadsAtChange).toBe(2);
      // No container was started.
      expect(h.effects.length).toBe(effectsBefore);
      const saved = await h.receipt();
      expect(saved.pendingOperation).not.toBeNull();
      expect(saved.routingOperation?.disposition).toBe("prospective");
      expect(await stagedReceipts(h)).toEqual([]);
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      commits.restore();
      await store.close();
    }
  }
);

routedCase(
  "a change made after the read that follows the engine effect is refused before the route claim is completed",
  async (h) => {
    const { store, active } = await adopted(h);
    const claims = watchClaimWrites(h);
    let started = false;
    let changed = false;
    let volumeReadsAfterEffect = 0;
    let volumeReadsAfterChange = 0;
    try {
      h.hooks.afterEffect = () => {
        started = true;
        return Promise.resolve();
      };
      h.hooks.afterProbe = (args) => {
        if (!started) {
          return Promise.resolve();
        }
        if (isVolumeRead(args)) {
          volumeReadsAfterEffect += 1;
          volumeReadsAfterChange += changed ? 1 : 0;
        }
        // The state read after the complete read that follows the engine
        // effect: the first routing proof enters with that complete read.
        if (
          !changed &&
          volumeReadsAfterEffect === 2 &&
          isStateRead(args, ROUTING_IDS.web)
        ) {
          changed = true;
          h.model.volumeBirth = CHANGED_BIRTH;
        }
        return Promise.resolve();
      };
      await red(h, h.operation(store, active, "start", operationBounds));
      expect(changed).toBe(true);
      // The proof's complete exit read, the one nearest the claim's
      // completion, refused it.
      expect(volumeReadsAfterChange).toBe(2);
      expect(claims.completions()).toBe(0);
      const saved = await h.receipt();
      expect(saved.pendingOperation).not.toBeNull();
      expect(saved.routingOperation?.disposition).toBe("settled");
      expect(await stagedReceipts(h)).toEqual([]);
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      Reflect.deleteProperty(h.hooks, "afterEffect");
      claims.restore();
      await store.close();
    }
  }
);

routedCase(
  "a change made beside the route claim's completion is refused before the receipt commit",
  async (h) => {
    const { store, active } = await adopted(h);
    let changed = false;
    let volumeReadsAfterChange = 0;
    const claims = watchClaimWrites(h, (path) => {
      // The second routing proof enters with the first proof's exit read.
      if (!changed && isClaimCompletion(path)) {
        changed = true;
        h.model.volumeBirth = CHANGED_BIRTH;
      }
    });
    try {
      h.hooks.afterProbe = (args) => {
        if (changed && isVolumeRead(args)) {
          volumeReadsAfterChange += 1;
        }
        return Promise.resolve();
      };
      await red(h, h.operation(store, active, "start", operationBounds));
      expect(changed).toBe(true);
      expect(claims.completions()).toBe(1);
      // The entered proof's complete exit read, the one nearest the receipt
      // commit, refused it.
      expect(volumeReadsAfterChange).toBe(2);
      // The receipt still holds the operation, and the staged write is gone.
      const saved = await h.receipt();
      expect(saved.pendingOperation).not.toBeNull();
      expect(await stagedReceipts(h)).toEqual([]);
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      claims.restore();
      await store.close();
    }
  }
);

routedCase(
  "a change made beside publication's switching commit is refused before any original moves",
  async (h) => {
    const store = await h.store({ timeoutMs: 60_000 });
    const original = h.model.volumeBirth;
    let changed = false;
    let volumeReadsAfterChange = 0;
    try {
      const generation = await store.prepare({ binary: h.compiler });
      expect(
        await h.operation(store, generation, "stop", {
          preparation: true,
          ...operationBounds,
        })
      ).toBe(0);
      h.hooks.afterProbe = async (args) => {
        if (changed && isVolumeRead(args)) {
          volumeReadsAfterChange += 1;
        }
        // The stop read after the "switching" commit. Publication's first stop
        // proof enters with the complete read taken before that commit.
        if (
          !changed &&
          isStateRead(args, ROUTING_IDS.web) &&
          (await h.receipt()).publication?.phase === "switching"
        ) {
          changed = true;
          h.model.volumeBirth = CHANGED_BIRTH;
        }
      };
      await red(h, store.publish({ generation, binary: h.compiler }));
      expect(changed).toBe(true);
      // The proof's complete exit read, the one nearest the file swap,
      // refused it.
      expect(volumeReadsAfterChange).toBe(2);
      const saved = await h.receipt();
      expect(saved.publication?.phase).toBe("switching");
      expect(saved.publication?.native).toBeNull();
      expect(
        await Bun.file(join(h.root, ".hack/hack.config.json")).exists()
      ).toBe(true);
      expect(
        await Bun.file(join(h.root, ".hack/hack.project.json")).exists()
      ).toBe(false);
      expect(await stagedReceipts(h)).toEqual([]);
      // Repair has no earlier read to enter with: it takes its own and
      // completes once the change is gone.
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      await store.repairPublication({ action: "complete", binary: h.compiler });
      expect((await h.receipt()).publication?.phase).toBe("active");
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      await store.close();
    }
  }
);

routedCase(
  "a change made after preparation's baseline read is refused before the generation folder or a route claim exists",
  async (h) => {
    const store = await h.store();
    const original = h.model.volumeBirth;
    const claims = watchClaimWrites(h);
    let volumeReads = 0;
    try {
      h.hooks.afterProbe = (args) => {
        if (isVolumeRead(args)) {
          volumeReads += 1;
          // Right after the baseline's last read of this fact. The two
          // rechecks that follow read the sources only.
          if (volumeReads === 2) {
            h.model.volumeBirth = CHANGED_BIRTH;
          }
        }
        return Promise.resolve();
      };
      await red(h, store.prepare({ binary: h.compiler }));
      // The baseline, then the complete read before the first write.
      expect(volumeReads).toBe(4);
      expect(await generationFolders(h)).toEqual([]);
      expect(claims.written).toEqual([]);
      expect(await stagedReceipts(h)).toEqual([]);
      // The same preparation succeeds once the change is gone.
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      const generation = await store.prepare({ binary: h.compiler });
      expect(generation.report.adoption_generation_version).toBe(14);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      claims.restore();
      await store.close();
    }
  }
);

routedCase(
  "a change made after the generation folder exists is refused with the route claim rolled back",
  async (h) => {
    const store = await h.store();
    const original = h.model.volumeBirth;
    const claims = watchClaimWrites(h);
    let volumeReads = 0;
    try {
      const receiptBefore = await readFile(h.receiptPath, "utf8");
      h.hooks.afterProbe = (args) => {
        if (isVolumeRead(args)) {
          volumeReads += 1;
          // Right after the read before the generation folder took its last
          // look at this fact. The two rechecks after the manifest read the
          // sources only; the store's complete read of the new generation
          // follows.
          if (volumeReads === 4) {
            h.model.volumeBirth = CHANGED_BIRTH;
          }
        }
        return Promise.resolve();
      };
      await red(h, store.prepare({ binary: h.compiler }));
      // The baseline, the read before the first write, the store's read of
      // the new generation.
      expect(volumeReads).toBe(6);
      expect(claims.written.filter(isClaimRollback)).toHaveLength(1);
      expect(await readFile(h.receiptPath, "utf8")).toBe(receiptBefore);
      expect(await stagedReceipts(h)).toEqual([]);
      // The route claim was rolled back: the same preparation succeeds once
      // the change is gone.
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      const generation = await store.prepare({ binary: h.compiler });
      expect(generation.report.adoption_generation_version).toBe(14);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      claims.restore();
      await store.close();
    }
  }
);

// HACK-2987. Before it, this change was refused with the new route claim
// held and no receipt naming it, and every later preparation in the project
// stopped on that claim.
routedCase(
  "a change made between preparation's last recheck and the store's read is refused with the route claim rolled back",
  async (h) => {
    const store = await h.store();
    const original = h.model.volumeBirth;
    const claims = watchClaimWrites(h);
    let volumeReadsAfterChange = 0;
    const manifest = atFirstManifestRead(h, () => {
      h.model.volumeBirth = CHANGED_BIRTH;
    });
    try {
      const receiptBefore = await readFile(h.receiptPath, "utf8");
      h.hooks.afterProbe = (args) => {
        if (manifest.seen() && isVolumeRead(args)) {
          volumeReadsAfterChange += 1;
        }
        return Promise.resolve();
      };
      await red(h, store.prepare({ binary: h.compiler }));
      expect(manifest.seen()).toBe(true);
      // The store's complete read ran after the change and refused it.
      expect(volumeReadsAfterChange).toBe(2);
      // The claim was acquired, then rolled back by the attempt that held it.
      expect(claims.written.length).toBeGreaterThan(1);
      expect(claims.written.filter(isClaimRollback)).toHaveLength(1);
      expect(await readFile(h.receiptPath, "utf8")).toBe(receiptBefore);
      expect(await stagedReceipts(h)).toEqual([]);
      // The same preparation succeeds once the change is gone, on a store
      // opened afterwards and on the one that was refused.
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      const second = await h.store();
      try {
        const generation = await second.prepare({ binary: h.compiler });
        expect(generation.report.adoption_generation_version).toBe(14);
      } finally {
        await second.close();
      }
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      manifest.restore();
      claims.restore();
      await store.close();
    }
  }
);

routedCase(
  "a refusal after the prepared receipt is committed keeps the route claim the receipt names",
  async (h) => {
    const store = await h.store();
    const claims = watchClaimWrites(h);
    let replaced = false;
    // Right after the commit, the receipt is replaced by a copy with the same
    // content: the save's read of what it published refuses.
    const original = fs.rename;
    const spy = spyOn(fs, "rename").mockImplementation(async (from, to) => {
      await original(from, to);
      if (!replaced && String(to) === h.receiptPath) {
        replaced = true;
        const copy = `${h.receiptPath}.copy`;
        await fs.copyFile(h.receiptPath, copy);
        await original(copy, h.receiptPath);
      }
    });
    try {
      await red(h, store.prepare({ binary: h.compiler }));
      expect(replaced).toBe(true);
      const saved = await h.receipt();
      expect(saved.prepared).not.toBeNull();
      expect(saved.routingHandoff).toBe("held");
      expect(claims.written.filter(isClaimRollback)).toEqual([]);
      expect(await stagedReceipts(h)).toEqual([]);
      // The receipt names the generation and its claim is still held: a store
      // opened afterwards loads it.
      const second = await h.store();
      try {
        const prepared = await second.loadPrepared();
        expect(prepared?.report.adoption_generation_version).toBe(14);
      } finally {
        await second.close();
      }
    } finally {
      if (h.canRestore()) {
        spy.mockRestore();
      }
      claims.restore();
      await store.close();
    }
  }
);
