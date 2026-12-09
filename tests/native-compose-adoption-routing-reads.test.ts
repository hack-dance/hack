import { expect, spyOn } from "bun:test";
import * as fs from "node:fs/promises";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS } from "../src/lib/compose-startup-budget.ts";
import { isRecord } from "../src/lib/guards.ts";
import {
  ROUTING_CANARY,
  ROUTING_IDS,
} from "./helpers/retained-routing-adoption.ts";
import {
  createRetainedRoutingCases,
  type RetainedRoutingFixture,
} from "./helpers/retained-routing-cases.ts";

// HACK-2981: fewer Docker reads in a routed adoption. Rollback's stop proof no
// longer runs once by itself before the "releasing" save that already carries
// it, and each later stop proof enters with the exit observation of the one
// before it. The ingress reads are folded. These cases hold the proofs those
// reads carried, and pin the read count of each command. They live in their
// own file so `native-compose-adoption-routing-generation.test.ts` stays
// inside CI's per-file budget.

/** One case's hang guard: preparation, a publication and a rollback. */
const CASE_BUDGET_MS = 180_000;
/** The read-count case runs six commands, each under the product's own bounds. */
const COUNT_CASE_BUDGET_MS = 540_000;
const routedCase = createRetainedRoutingCases(CASE_BUDGET_MS);

async function prepare(h: RetainedRoutingFixture) {
  const store = await h.store();
  try {
    return { store, generation: await store.prepare({ binary: h.compiler }) };
  } catch (error: unknown) {
    await store.close();
    throw error;
  }
}
async function red(h: RetainedRoutingFixture, value: Promise<unknown>) {
  try {
    await value;
    throw new Error("unexpected synthetic success");
  } catch (error: unknown) {
    expect(String(error)).toMatch(/values omitted/i);
    expect(String(error)).not.toContain(ROUTING_CANARY);
    expect(String(error)).not.toContain(h.root);
  }
}
/** Every synthetic binding fact except the running state. Compared, never reported. */
function bindingFacts(h: RetainedRoutingFixture) {
  const { running: _running, ...facts } = h.model;
  return JSON.stringify(facts);
}
const stateRoot = (h: RetainedRoutingFixture) => dirname(h.receiptPath);
/** Receipt writes staged in the state folder and not yet committed. */
async function stagedReceipts(h: RetainedRoutingFixture) {
  return (await fs.readdir(stateRoot(h))).filter((name) =>
    name.endsWith(".receipt")
  );
}
async function savedManifest(h: RetainedRoutingFixture) {
  const generations = join(stateRoot(h), "generations");
  const [id, ...others] = await fs.readdir(generations);
  if (!id || others.length) {
    throw new Error("Synthetic generation is not unique; values omitted.");
  }
  return await readFile(join(generations, id, "manifest.json"), "utf8");
}
/** A full owner proof reads the volume twice; nothing else reads it. */
const fullProofs = (volumeReads: number) => volumeReads / 2;
const isVolumeRead = (args: readonly string[]) =>
  args[0] === "volume" && args[1] === "inspect";
const format = (args: readonly string[]) =>
  args[args.indexOf("--format") + 1] ?? "";
/** The stop read of one container: its state, and neither a binding nor a routing row. */
const isStateRead = (args: readonly string[], id: string) =>
  args[0] === "container" &&
  args[1] === "inspect" &&
  args.at(-1) === id &&
  format(args).includes(".State.Running") &&
  !format(args).includes(".Mounts") &&
  !format(args).includes('"sites"');
const isClaimFile = (path: unknown) =>
  String(path).includes("/compose-routing/") &&
  String(path).includes("/claims/");
async function originalsRestored(h: RetainedRoutingFixture) {
  return (
    (await h.receipt()).publication?.phase === "rolling-back" &&
    !(await Bun.file(join(h.root, ".hack/hack.project.json")).exists()) &&
    (await Bun.file(join(h.root, ".hack/hack.config.json")).exists())
  );
}
async function expectRollbackUncommitted(
  h: RetainedRoutingFixture,
  handoff: "held" | "releasing"
) {
  const saved = await h.receipt();
  expect(saved.publication?.phase).toBe("rolling-back");
  expect(saved.routingHandoff).toBe(handoff);
  expect(await stagedReceipts(h)).toEqual([]);
  expect(h.effects).toEqual([]);
  expect(h.model.sqlRow).toBe(ROUTING_CANARY);
}

// Also the HACK-2986 case for the proof's entry: the proof the save carries
// enters with the complete read taken before this change.
routedCase(
  "a change made before rollback's releasing save is refused with nothing committed",
  async (h) => {
    const { store, generation } = await prepare(h);
    try {
      await store.publish({ generation, binary: h.compiler });
      let changed = false;
      h.hooks.afterProbe = async (args) => {
        // The last read before the save: the stop read after the originals are
        // back. The change lands when that read has returned, so only the proof
        // the save carries can see it.
        if (
          !changed &&
          isStateRead(args, ROUTING_IDS.web) &&
          (await originalsRestored(h)) &&
          (await stagedReceipts(h)).length === 0
        ) {
          changed = true;
          h.model.running = true;
        }
      };
      await red(h, store.rollback());
      expect(changed).toBe(true);
      await expectRollbackUncommitted(h, "held");
      // Nothing was left behind: the same rollback completes once the change is gone.
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.running = false;
      await store.repairPublication({ action: "rollback" });
      expect((await h.receipt()).publication?.phase).toBe("rolled-back");
      expect(await stagedReceipts(h)).toEqual([]);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      await store.close();
    }
  }
);

// HACK-2986: the same window with a change only a complete read looks at. The
// proof's own observations pass; its complete exit read, the one nearest the
// "releasing" save, refuses.
routedCase(
  "a volume change made after rollback's read of the restored files is refused by the proof's complete exit read",
  async (h) => {
    const { store, generation } = await prepare(h);
    const original = h.model.volumeBirth;
    try {
      await store.publish({ generation, binary: h.compiler });
      let changed = false;
      let volumeReadsAfterChange = 0;
      h.hooks.afterProbe = async (args) => {
        if (changed && isVolumeRead(args)) {
          volumeReadsAfterChange += 1;
        }
        if (
          !changed &&
          isStateRead(args, ROUTING_IDS.web) &&
          (await originalsRestored(h)) &&
          (await stagedReceipts(h)).length === 0
        ) {
          changed = true;
          h.model.volumeBirth = "2026-02-02T02:03:04Z";
        }
      };
      await red(h, store.rollback());
      expect(changed).toBe(true);
      expect(fullProofs(volumeReadsAfterChange)).toBe(1);
      await expectRollbackUncommitted(h, "held");
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      await store.repairPublication({ action: "rollback" });
      expect((await h.receipt()).publication?.phase).toBe("rolled-back");
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      await store.close();
    }
  }
);

// HACK-2986 keeps this read. Only the private "rolling-back" commit lies
// between rollback's first read and it, but it is the read nearest the file
// restore (model control `x1-candidate`).
routedCase(
  "a change made beside rollback's rolling-back commit is refused before any original is restored",
  async (h) => {
    const { store, generation } = await prepare(h);
    const original = h.model.volumeBirth;
    let changed = false;
    let volumeReadsAfterChange = 0;
    const realRename = fs.rename;
    const rename = spyOn(fs, "rename").mockImplementation(async (from, to) => {
      await realRename(from, to);
      if (
        !changed &&
        String(to) === h.receiptPath &&
        (await h.receipt()).publication?.phase === "rolling-back"
      ) {
        changed = true;
        h.model.volumeBirth = "2026-02-02T02:03:04Z";
      }
    });
    try {
      await store.publish({ generation, binary: h.compiler });
      h.hooks.afterProbe = (args) => {
        if (changed && isVolumeRead(args)) {
          volumeReadsAfterChange += 1;
        }
        return Promise.resolve();
      };
      await red(h, store.rollback());
      expect(changed).toBe(true);
      expect(fullProofs(volumeReadsAfterChange)).toBe(1);
      // The published candidate is still in place and no original is back.
      expect(
        await Bun.file(join(h.root, ".hack/hack.project.json")).exists()
      ).toBe(true);
      expect(
        await Bun.file(join(h.root, ".hack/hack.config.json")).exists()
      ).toBe(false);
      await expectRollbackUncommitted(h, "held");
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      await store.repairPublication({ action: "rollback" });
      expect((await h.receipt()).publication?.phase).toBe("rolled-back");
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.volumeBirth = original;
      if (h.canRestore()) {
        rename.mockRestore();
      }
      await store.close();
    }
  }
);

routedCase(
  "rollback's releasing save discards its staged receipt when the proof it carries refuses",
  async (h) => {
    const { store, generation } = await prepare(h);
    try {
      await store.publish({ generation, binary: h.compiler });
      let staged = false;
      let handoffWhenStaged: string | undefined;
      h.hooks.afterProbe = async () => {
        // The first read with a receipt write staged: the save's own proof.
        if (
          !staged &&
          (await stagedReceipts(h)).length === 1 &&
          (await originalsRestored(h))
        ) {
          staged = true;
          handoffWhenStaged = (await h.receipt()).routingHandoff;
          h.model.running = true;
        }
      };
      await red(h, store.rollback());
      expect(staged).toBe(true);
      expect(handoffWhenStaged).toBe("held");
      await expectRollbackUncommitted(h, "held");
      Reflect.deleteProperty(h.hooks, "afterProbe");
      h.model.running = false;
      await store.repairPublication({ action: "rollback" });
      expect((await h.receipt()).publication?.phase).toBe("rolled-back");
      expect((await h.receipt()).routingHandoff).toBe("releasing");
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      await store.close();
    }
  }
);

routedCase(
  "rollback's later stop proofs enter with the previous exit observation across Hack's own receipt commit and claim release",
  async (h) => {
    const { store, generation } = await prepare(h);
    let restoreUnlink: (() => void) | undefined;
    try {
      await store.publish({ generation, binary: h.compiler });
      const manifest = await savedManifest(h);
      const facts = bindingFacts(h);
      const volumeReads = { held: 0, releasing: 0 };
      const handoffAtRelease: string[] = [];
      const originalUnlink = fs.unlink;
      const unlinkSpy = spyOn(fs, "unlink").mockImplementation(async (path) => {
        if (isClaimFile(path)) {
          handoffAtRelease.push((await h.receipt()).routingHandoff ?? "none");
        }
        await originalUnlink(path);
      });
      restoreUnlink = () => unlinkSpy.mockRestore();
      h.hooks.afterProbe = async (args) => {
        const saved = await h.receipt();
        if (isVolumeRead(args) && saved.publication?.phase === "rolling-back") {
          volumeReads[
            saved.routingHandoff === "releasing" ? "releasing" : "held"
          ] += 1;
        }
      };
      await store.rollback();
      // Before the "releasing" commit: rollback's two own reads, then one stop
      // proof that enters with the second of them and runs only its full exit
      // (HACK-2986). No separate proof precedes it.
      expect(fullProofs(volumeReads.held)).toBe(3);
      // After it: the claim release proof and the final save's proof. Each ran
      // only its full exit, so each entered with the observation before it, and
      // neither refused Hack's own receipt commit or claim release.
      expect(fullProofs(volumeReads.releasing)).toBe(2);
      expect(handoffAtRelease.length).toBeGreaterThan(0);
      expect(new Set(handoffAtRelease)).toEqual(new Set(["releasing"]));
      expect((await h.receipt()).publication?.phase).toBe("rolled-back");
      // What a handed-over observation carries is unchanged by that work.
      expect(await savedManifest(h)).toBe(manifest);
      expect(bindingFacts(h)).toBe(facts);
      expect(h.effects).toEqual([]);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      if (h.canRestore()) {
        restoreUnlink?.();
      }
      await store.close();
    }
  }
);

routedCase(
  "a change beside rollback's receipt commit is refused by the entered proof before any claim is released",
  async (h) => {
    const { store, generation } = await prepare(h);
    let restoreUnlink: (() => void) | undefined;
    try {
      await store.publish({ generation, binary: h.compiler });
      let changed = false;
      let released = 0;
      const originalUnlink = fs.unlink;
      const unlinkSpy = spyOn(fs, "unlink").mockImplementation(async (path) => {
        if (isClaimFile(path)) {
          released += 1;
        }
        await originalUnlink(path);
      });
      restoreUnlink = () => unlinkSpy.mockRestore();
      h.hooks.afterProbe = async () => {
        const saved = await h.receipt();
        // The first read after the commit belongs to the proof that entered
        // with the earlier observation. Only a full proof reads the volume.
        if (
          !changed &&
          saved.publication?.phase === "rolling-back" &&
          saved.routingHandoff === "releasing"
        ) {
          changed = true;
          h.model.volumeBirth = "2026-02-02T02:03:04Z";
        }
      };
      await red(h, store.rollback());
      expect(changed).toBe(true);
      expect(released).toBe(0);
      await expectRollbackUncommitted(h, "releasing");
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      if (h.canRestore()) {
        restoreUnlink?.();
      }
      await store.close();
    }
  }
);

routedCase(
  "a change beside rollback's claim release is refused by the entered proof before the final commit",
  async (h) => {
    const { store, generation } = await prepare(h);
    let restoreUnlink: (() => void) | undefined;
    try {
      await store.publish({ generation, binary: h.compiler });
      let changed = false;
      const originalUnlink = fs.unlink;
      const unlinkSpy = spyOn(fs, "unlink").mockImplementation(async (path) => {
        await originalUnlink(path);
        if (!changed && isClaimFile(path)) {
          changed = true;
          h.model.volumeBirth = "2026-02-02T02:03:04Z";
        }
      });
      restoreUnlink = () => unlinkSpy.mockRestore();
      await red(h, store.rollback());
      expect(changed).toBe(true);
      await expectRollbackUncommitted(h, "releasing");
    } finally {
      if (h.canRestore()) {
        restoreUnlink?.();
      }
      await store.close();
    }
  }
);

routedCase(
  "publication's stop proofs enter with observed inputs across Hack's own hold, install and staged receipt",
  async (h) => {
    const { store, generation } = await prepare(h);
    try {
      const manifest = await savedManifest(h);
      const facts = bindingFacts(h);
      const volumeReads = { beforeInstall: 0, afterInstall: 0, staged: 0 };
      h.hooks.afterProbe = async (args) => {
        const publication = (await h.receipt()).publication;
        if (!(isVolumeRead(args) && publication?.phase === "switching")) {
          return;
        }
        volumeReads[
          publication.native === null ? "beforeInstall" : "afterInstall"
        ] += 1;
        if ((await stagedReceipts(h)).length === 1) {
          volumeReads.staged += 1;
        }
      };
      await store.publish({ generation, binary: h.compiler });
      // Before the install: one stop proof that enters with the complete read
      // `publish` took before its "switching" commit and runs only its full
      // exit (HACK-2986). After it: the entry read, then one stop proof that
      // enters with it and runs only its full exit.
      expect(fullProofs(volumeReads.beforeInstall)).toBe(1);
      expect(fullProofs(volumeReads.afterInstall)).toBe(2);
      // The exit beside the "active" commit ran with the receipt write staged.
      expect(fullProofs(volumeReads.staged)).toBe(1);
      expect((await h.receipt()).publication?.phase).toBe("active");
      expect(await stagedReceipts(h)).toEqual([]);
      expect(await savedManifest(h)).toBe(manifest);
      expect(bindingFacts(h)).toBe(facts);
      expect(h.effects).toEqual([]);
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      await store.close();
    }
  }
);

routedCase(
  "the routing observation refuses a proxy or ingress change seen only by its second or its closing folded read",
  async (h) => {
    const original = {
      proxyBirth: h.model.proxyBirth,
      ingressBirth: h.model.ingressBirth,
      proxyIp: h.model.proxyIp,
    };
    const changes = {
      proxyBirth: "2026-03-01T01:02:03Z",
      ingressBirth: "2026-03-02T01:02:03Z",
      proxyIp: "172.28.0.9",
    };
    /** The proxy inspect that ends one folded ingress read. */
    const endsFoldedRead = (args: readonly string[]) =>
      args[0] === "container" &&
      args[1] === "inspect" &&
      args.at(-1) === ROUTING_IDS.proxy &&
      format(args).includes('"project"') &&
      format(args).includes('"created"');
    try {
      for (const field of ["proxyBirth", "ingressBirth", "proxyIp"] as const) {
        // Reads 1 and 2 open the first observation; read 3 closes it.
        for (const changedRead of [2, 3]) {
          let reads = 0;
          h.hooks.afterProbe = async (args) => {
            if (!endsFoldedRead(args)) {
              return;
            }
            reads += 1;
            // Changed for exactly one read, then back: no other read sees it.
            h.model[field] =
              reads === changedRead - 1 ? changes[field] : original[field];
          };
          const store = await h.store();
          try {
            await red(h, store.prepare({ binary: h.compiler }));
          } finally {
            await store.close();
          }
          // Refused at that read: no later folded read ran, and the fact is back.
          expect(reads).toBe(changedRead);
          expect(h.model[field]).toBe(original[field]);
        }
      }
      Reflect.deleteProperty(h.hooks, "afterProbe");
      // The same fixture, unchanged, is accepted.
      const { store } = await prepare(h);
      await store.close();
    } finally {
      Reflect.deleteProperty(h.hooks, "afterProbe");
      Object.assign(h.model, original);
    }
  }
);

routedCase(
  "the saved routing proof keeps the shape and order earlier generations were saved with",
  async (h) => {
    // Distinct births, so a swapped pair cannot pass.
    h.model.proxyBirth = "2026-01-03T01:02:03Z";
    h.model.ingressBirth = "2026-01-04T01:02:03Z";
    const { store, generation } = await prepare(h);
    try {
      expect(generation.report.adoption_generation_version).toBe(14);
      const manifest: unknown = JSON.parse(await savedManifest(h));
      if (!(isRecord(manifest) && isRecord(manifest.binding))) {
        throw new Error("Synthetic manifest is malformed; values omitted.");
      }
      expect(manifest.adoption_generation_version).toBe(14);
      expect(manifest.binding.binding_version).toBe(14);
      // The proof is compared as JSON text with what a later command observes.
      // A generation saved before the reads were folded holds exactly this text
      // for these Docker facts, so it still equals a fresh observation.
      expect(JSON.stringify(manifest.binding.routing)).toBe(
        JSON.stringify({
          routing_version: 14,
          ingress: {
            engineId: h.model.engine,
            networkId: ROUTING_IDS.ingress,
            proxyId: ROUTING_IDS.proxy,
            proxyIp: h.model.proxyIp,
          },
          proxyCreatedAt: "2026-01-03T01:02:03Z",
          networkCreatedAt: "2026-01-04T01:02:03Z",
          originals: [
            {
              id: ROUTING_IDS.db,
              service: "db",
              createdAt: "2026-01-01T01:02:03Z",
              labels: {},
            },
            {
              id: ROUTING_IDS.web,
              service: "web",
              createdAt: "2026-01-01T01:02:03Z",
              labels: {
                caddy: "original.hack.local,original.hack.gy",
                "caddy.reverse_proxy": "{{upstreams 3000}}",
                "caddy.tls": "internal",
              },
            },
          ],
        })
      );
      expect((await h.receipt()).adoption_receipt_version).toBe(14);
    } finally {
      await store.close();
    }
  }
);

/**
 * Docker reads per routed command on this fixture (two services, one route).
 * These are the measured counts, used as upper bounds: a new read fails here
 * and has to be justified by raising its bound in the same change. Before
 * HACK-2981 the same commands took 627, 970, 718, 91, 970, 970 and 1,524
 * reads; before HACK-2986 they took 459, 698, 518, 67, 698, 698 and 742.
 * Before HACK-2987 preparation took 264.
 * The lock-free load takes none: a bound of 0 is exact.
 */
const ROUTED_READ_BOUNDS = {
  prepare: 199,
  preparationStop: 497,
  publish: 451,
  load: 0,
  start: 497,
  stop: 497,
  rollback: 675,
} as const;
routedCase(
  "Docker reads per routed command stay within their pinned bounds",
  async (h) => {
    const reads: Record<string, number> = {};
    const measured = async <T>(name: string, run: () => Promise<T>) => {
      const before = h.commands.length;
      const result = await run();
      reads[name] = h.commands.length - before;
      return result;
    };
    // The product's own bounds: the 60 s proof cap and the caller deadline
    // `hack up` and `hack down` pass.
    const store = await h.store({ timeoutMs: 60_000 });
    try {
      const generation = await measured("prepare", () =>
        store.prepare({ binary: h.compiler })
      );
      expect(
        await measured("preparationStop", () =>
          h.operation(store, generation, "stop", {
            preparation: true,
            deadlineMs: DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS,
          })
        )
      ).toBe(0);
      await measured("publish", () =>
        store.publish({ generation, binary: h.compiler })
      );
      const active = await measured("load", () => store.loadActive());
      if (!active) {
        throw new Error("Synthetic active generation missing");
      }
      for (const operation of ["start", "stop"] as const) {
        expect(
          await measured(operation, () =>
            h.operation(store, active, operation, {
              deadlineMs: DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS,
            })
          )
        ).toBe(0);
      }
      await measured("rollback", () => store.rollback());
      expect((await h.receipt()).publication?.phase).toBe("rolled-back");
      console.info(JSON.stringify({ fixture: "routed-read-counts", reads }));
      const outside = Object.entries(ROUTED_READ_BOUNDS)
        .map(([name, bound]) => ({ name, bound, reads: reads[name] ?? 0 }))
        .filter(
          (row) =>
            !(row.reads <= row.bound && (row.bound === 0 || row.reads > 0))
        );
      expect(outside).toEqual([]);
      expect(h.model.sqlRow).toBe(ROUTING_CANARY);
    } finally {
      await store.close();
    }
  },
  COUNT_CASE_BUDGET_MS
);
