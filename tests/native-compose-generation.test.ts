import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  link,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rename,
  rm,
  symlink,
  unlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  nativeComposeEffectRefusal,
  retainNativeComposeEffectRefusal,
} from "../src/lib/native-compose-effect-diagnostics.ts";
import {
  type NativeComposeGeneration,
  type NativeComposeGenerationStore,
  type NativeComposeMutation,
  type NativeComposeReservation,
  openNativeComposeGenerationStore,
  readNativeComposeNetworkTopology,
} from "../src/lib/native-compose-generation.ts";
import { NativeComposeGenerationError } from "../src/lib/native-compose-private-state.ts";
import type { NativeComposeRetainedVolume } from "../src/lib/native-compose-retained-storage.ts";
import {
  type NativeComposeRouteClaims,
  openNativeComposeRouteClaims,
} from "../src/lib/native-compose-route-claims.ts";
import { fixtureGitEnv } from "./helpers/fixture-git.ts";
import {
  mkdirOwnedFixture,
  ownedFixtureCommand,
} from "./helpers/owned-fixture.ts";

const REVISION = createHash("sha256").update("synthetic input").digest("hex");
const fixtures: string[] = [];
const stores: NativeComposeGenerationStore[] = [];
const routeStores: NativeComposeRouteClaims[] = [];
const children: Bun.Subprocess<"ignore", "pipe", "pipe">[] = [];
afterEach(async () => {
  for (const child of children.splice(0)) {
    if (child.exitCode === null) {
      child.kill("SIGKILL");
    }
    await child.exited;
  }
  await Promise.all(stores.splice(0).map((store) => store.close()));
  await Promise.all(routeStores.splice(0).map((store) => store.close()));
  await Promise.all(
    fixtures.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});
async function fixture(): Promise<string> {
  const parent = await realpath(
    await mkdtemp(join(tmpdir(), "native-compose-generation-"))
  );
  fixtures.push(parent);
  const root = join(parent, "checkout");
  await mkdirOwnedFixture(join(root, ".hack"), true);
  await writeFile(
    join(root, ".hack", "hack.project.json"),
    JSON.stringify({ schema_version: 1, name: "fixture" })
  );
  return root;
}
async function store(
  root: string,
  instance: string | null = null,
  mode?: "prepare" | "saved"
) {
  const result = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance,
    mode,
  });
  stores.push(result);
  return result;
}
function document(
  reservation: NativeComposeReservation,
  value = "synthetic-secret"
) {
  const labels = {
    "io.hack.native-config.version": "1",
    "io.hack.native-config.instance": reservation.identity.composeProject,
    "io.hack.native-config.owner": reservation.identity.ownerToken,
  };
  return JSON.stringify({
    name: reservation.identity.composeProject,
    services: {
      app: {
        image: "fixture:1",
        environment: { TOKEN: value },
        labels: {
          ...labels,
          "io.hack.native-config.generation": reservation.generationId,
          "io.hack.native-config.workload": "service",
        },
      },
    },
    volumes: {
      data: { labels: { ...labels, "io.hack.native-config.storage": "data" } },
    },
    networks: { default: { labels } },
  });
}
async function publish(
  mutation: NativeComposeMutation,
  assertFresh: () => Promise<void> = async () => {}
) {
  const reservation = mutation.reserveGeneration();
  return await mutation.publish({
    reservation,
    composeJson: document(reservation),
    profiles: ["dev"],
    inputRevision: REVISION,
    assertFresh,
  });
}
async function activate(
  owner: NativeComposeGenerationStore
): Promise<NativeComposeGeneration> {
  return await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await mutation.runEffect({
      generation,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    });
    return generation;
  });
}
function receiptPath(owner: NativeComposeGenerationStore) {
  return join(
    owner.identity.checkoutRoot,
    ".hack",
    ".internal",
    "native-compose",
    owner.identity.instanceId,
    "receipt.json"
  );
}
async function rejected(effect: Promise<unknown>, code: string) {
  await expect(effect).rejects.toMatchObject({ code });
}

const binding = { daemon: "a".repeat(64), selection: "b".repeat(64) };

test("an engine-bound receipt rejects malformed identity and storage versions before mutation", async () => {
  const owner = await store(await fixture());
  await activateWithStorage(owner);
  const file = receiptPath(owner);
  const legacy = await Bun.file(file).json();
  const valid = { ...legacy, version: 4, stateVersion: 2, engine: binding };
  await writeFile(file, JSON.stringify(valid));
  const bound = await owner.loadCurrent();
  expect(bound.engine).toEqual(binding);
  expect(Object.isFrozen(bound.engine)).toBe(true);
  expect(bound.retainedStorage).toEqual([volumeFact(owner)]);
  for (const change of [
    { engine: undefined },
    { engine: { daemon: "bad", selection: binding.selection } },
    { engine: { ...binding, selection: "invalid" } },
    { engine: { ...binding, extra: true } },
    { stateVersion: undefined },
    { stateVersion: 1 },
    { stateVersion: 3 },
    { stateVersion: 4 },
    { version: 2 },
    { extra: true },
  ]) {
    const bad = JSON.stringify({ ...valid, ...change });
    await writeFile(file, bad);
    await rejected(owner.loadCurrent(), "E_NATIVE_COMPOSE_STATE");
    let entered = false;
    await rejected(
      owner.withMutation(async () => {
        entered = true;
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
    expect(entered).toBe(false);
    expect(await Bun.file(file).text()).toBe(bad);
  }
});

test("cancellation at final publication keeps the bound intent and an unbound stop cannot clear it", async () => {
  const owner = await store(await fixture());
  let ran = false;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        engine: {
          binding,
          assertCurrent: async () => {},
          assertCompletion: async () => {},
          assertId: () => {},
          assertActive() {
            if (ran) {
              throw new Error("cancelled after final staging");
            }
          },
        },
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          ran = true;
          return { outcome: "complete", value: 0 };
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
    expect(ran).toBe(true);
    const pending = await owner.loadCurrent();
    expect(pending.generation).toBeNull();
    expect(pending.pending?.operation).toBe("up");
    expect(pending.engine).toEqual(binding);
    let stopped = false;
    await rejected(
      mutation.runEffect({
        generation,
        operation: "down",
        recoverPending: true,
        assertOwned: async () => {},
        effect: async () => {
          stopped = true;
          return { outcome: "complete", value: 0 };
        },
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
    expect(stopped).toBe(false);
    expect((await owner.loadCurrent()).pending).toEqual(pending.pending);
  });
});

const VOLUME_CREATED = "2026-10-08T00:00:00.123456789Z";
const VOLUME_REBORN = "2026-10-08T00:00:01.123456789Z";
function volumeFact(owner: NativeComposeGenerationStore) {
  const project = owner.identity.composeProject;
  return {
    name: `hack-${project.length}-${project}-4-data`,
    storage: "data",
    createdAt: VOLUME_CREATED,
  };
}

async function activateWithStorage(owner: NativeComposeGenerationStore) {
  const volume = volumeFact(owner);
  let observed: readonly NativeComposeRetainedVolume[] = [];
  const generation = await owner.withMutation(async (mutation) => {
    const published = await publish(mutation);
    await mutation.runEffect({
      generation: published,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      captureStorage: () => observed,
      effect: async () => {
        observed = [volume];
        return { outcome: "complete", value: 0 };
      },
    });
    return published;
  });
  return { generation, volume };
}

test("captured physical storage survives reopen and completed down without public serialization", async () => {
  const root = await fixture();
  const owner = await store(root);
  expect((await owner.loadCurrent()).retainedStorage).toBeNull();
  const { generation, volume } = await activateWithStorage(owner);
  const current = await owner.loadCurrent();
  expect(current.retainedStorage).toEqual([volume]);
  expect(Object.isFrozen(current.retainedStorage)).toBe(true);
  expect(Object.isFrozen(current.retainedStorage?.[0])).toBe(true);
  expect(JSON.stringify(current)).not.toContain("retainedStorage");
  expect(JSON.stringify(current)).not.toContain(VOLUME_CREATED);
  await owner.close();
  const saved = await store(root, null, "saved");
  const reopened = await saved.loadCurrent();
  expect(reopened.retainedStorage).toEqual([volume]);
  expect(reopened.generation?.generationId).toBe(generation.generationId);
  if (!reopened.generation) {
    throw new Error("Missing saved storage generation");
  }
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation: reopened.generation ?? generation,
      operation: "down",
      assertOwned: async () => {},
      captureStorage: () => [volume],
      effect: async () => ({ outcome: "complete", value: 0 }),
    })
  );
  const stopped = await saved.loadCurrent();
  expect(stopped).toMatchObject({ stopped: true, pending: null });
  expect(stopped.retainedStorage).toEqual([volume]);
  expect(stopped.generation?.generationId).toBe(generation.generationId);
});

test("legacy v1 receipt captures existing storage durably before stop effects", async () => {
  const root = await fixture();
  const owner = await store(root);
  await activate(owner);
  await owner.close();
  const saved = await store(root, null, "saved");
  const current = await saved.loadCurrent();
  expect(current.retainedStorage).toBeNull();
  const generation = current.generation;
  if (!generation) {
    throw new Error("Missing legacy generation");
  }
  const volume = volumeFact(saved);
  let effects = 0;
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation,
      operation: "down",
      assertOwned: async () => {},
      captureStorage: () => [volume],
      effect: async () => {
        effects += 1;
        expect((await saved.loadCurrent()).retainedStorage).toEqual([volume]);
        return { outcome: "complete", value: 0 };
      },
    })
  );
  expect(effects).toBe(1);
  expect((await saved.loadCurrent()).retainedStorage).toEqual([volume]);
  expect(await Bun.file(receiptPath(saved)).json()).toMatchObject({
    version: 2,
    storage: [volume],
  });
});

test.each([
  "missing",
  "reborn",
] as const)("captured retained storage refuses %s facts before a new effect or intent", async (change) => {
  const owner = await store(await fixture());
  const { generation, volume } = await activateWithStorage(owner);
  const before = await Bun.file(receiptPath(owner)).text();
  let effects = 0;
  await owner.withMutation(async (mutation) => {
    const proposed = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation: proposed,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        captureStorage: () =>
          change === "missing" ? [] : [{ ...volume, createdAt: VOLUME_REBORN }],
        effect: async () => {
          effects += 1;
          return { outcome: "complete", value: 0 };
        },
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
  });
  expect(effects).toBe(0);
  expect(await Bun.file(receiptPath(owner)).text()).toBe(before);
  const current = await owner.loadCurrent();
  expect(current.pending).toBeNull();
  expect(current.generation?.generationId).toBe(generation.generationId);
  expect(current.retainedStorage).toEqual([volume]);
});

test("capture before uncertain startup remains durable through source-free saved recovery", async () => {
  const root = await fixture();
  const owner = await store(root);
  const volume = volumeFact(owner);
  let generationId = "";
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    generationId = generation.generationId;
    expect(
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        captureStorage: () => [volume],
        effect: async () => {
          expect((await owner.loadCurrent()).retainedStorage).toEqual([volume]);
          return { outcome: "uncertain", value: 17 };
        },
      })
    ).toEqual({ outcome: "uncertain", value: 17 });
  });
  await owner.close();
  await writeFile(join(root, ".hack", "hack.project.json"), "invalid");
  const saved = await store(root, null, "saved");
  const pending = await saved.loadPending();
  if (!pending) {
    throw new Error("Missing storage recovery generation");
  }
  expect(pending.generationId).toBe(generationId);
  expect((await saved.loadCurrent()).retainedStorage).toEqual([volume]);
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation: pending,
      operation: "down",
      recoverPending: true,
      assertOwned: async () => {},
      captureStorage: () => [volume],
      effect: async () => ({ outcome: "complete", value: 0 }),
    })
  );
  const recovered = await saved.loadCurrent();
  expect(recovered).toMatchObject({ stopped: true, pending: null });
  expect(recovered.retainedStorage).toEqual([volume]);
});

test("explicit pending recovery captures first observed storage before teardown", async () => {
  const root = await fixture();
  const owner = await store(root);
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await mutation.runEffect({
      generation,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => ({ outcome: "uncertain", value: 1 }),
    });
  });
  const saved = await store(root, null, "saved");
  expect((await saved.loadCurrent()).retainedStorage).toBeNull();
  const pending = await saved.loadPending();
  if (!pending) {
    throw new Error("Missing cold partial generation");
  }
  const volume = volumeFact(saved);
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation: pending,
      operation: "down",
      recoverPending: true,
      assertOwned: async () => {},
      captureStorage: () => [volume],
      effect: async () => {
        expect((await saved.loadCurrent()).retainedStorage).toEqual([volume]);
        return { outcome: "complete", value: 0 };
      },
    })
  );
  expect((await saved.loadCurrent()).retainedStorage).toEqual([volume]);
});

test("an uncertain effect retains a newly verified post-effect volume birth", async () => {
  const owner = await store(await fixture());
  const volume = volumeFact(owner);
  let engineFacts: readonly NativeComposeRetainedVolume[] = [];
  let observed: readonly NativeComposeRetainedVolume[] = [];
  const assertOwned = async () => {
    observed = engineFacts;
  };
  let generationId = "";
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    generationId = generation.generationId;
    expect(
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned,
        captureStorage: () => observed,
        effect: async () => {
          engineFacts = [volume];
          await assertOwned();
          return { outcome: "uncertain", value: 17 };
        },
      })
    ).toEqual({ outcome: "uncertain", value: 17 });
  });
  const current = await owner.loadCurrent();
  expect(current.retainedStorage).toEqual([volume]);
  expect(current.generation).toBeNull();
  expect(current.pending?.generationId).toBe(generationId);
});

test("a thrown effect retains its latest verified volume birth without reporting ready", async () => {
  const owner = await store(await fixture());
  const volume = volumeFact(owner);
  let engineFacts: readonly NativeComposeRetainedVolume[] = [];
  let observed: readonly NativeComposeRetainedVolume[] = [];
  const assertOwned = async () => {
    observed = engineFacts;
  };
  let generationId = "";
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    generationId = generation.generationId;
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned,
        captureStorage: () => observed,
        effect: async () => {
          engineFacts = [volume];
          await assertOwned();
          throw new Error("synthetic-private-effect-canary");
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  const current = await owner.loadCurrent();
  expect(current.retainedStorage).toEqual([volume]);
  expect(current.generation).toBeNull();
  expect(current.pending?.generationId).toBe(generationId);
  expect(await Bun.file(receiptPath(owner)).text()).not.toContain(
    "synthetic-private-effect-canary"
  );
});

test("a finalizer's rebirth observation cannot overwrite captured storage or complete readiness", async () => {
  const owner = await store(await fixture());
  const volume = volumeFact(owner);
  let observed: readonly NativeComposeRetainedVolume[] = [];
  let generationId = "";
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    generationId = generation.generationId;
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        captureStorage: () => observed,
        effect: async () => {
          observed = [volume];
          return { outcome: "complete", value: 0 };
        },
        beforeComplete: async () => {
          expect((await owner.loadCurrent()).retainedStorage).toEqual([volume]);
          observed = [{ ...volume, createdAt: VOLUME_REBORN }];
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  const current = await owner.loadCurrent();
  expect(current.generation).toBeNull();
  expect(current.pending?.generationId).toBe(generationId);
  expect(current.retainedStorage).toEqual([volume]);
});

test("identical-content receipt replacement during capture refuses before engine entry", async () => {
  const owner = await store(await fixture());
  const { generation, volume } = await activateWithStorage(owner);
  const original = await Bun.file(receiptPath(owner)).text();
  let effects = 0;
  await owner.withMutation((mutation) =>
    rejected(
      mutation.runEffect({
        generation,
        operation: "restart",
        assertFresh: async () => {},
        assertOwned: async () => {
          // Adversarial synthetic receipt seam: content parity is insufficient under a live owner.
          const replacement = `${receiptPath(owner)}.replacement`;
          await writeFile(replacement, original, { mode: 0o600 });
          await rename(replacement, receiptPath(owner));
        },
        captureStorage: () => [volume],
        effect: async () => {
          effects += 1;
          return { outcome: "complete", value: 0 };
        },
      }),
      "E_NATIVE_COMPOSE_STATE"
    )
  );
  expect(effects).toBe(0);
  expect(await Bun.file(receiptPath(owner)).text()).toBe(original);
  expect((await owner.loadCurrent()).retainedStorage).toEqual([volume]);
});

test.each([
  "missing",
  "null",
  "duplicate",
  "missing-birth",
  "invalid-birth",
  "extra-field",
] as const)("version-two storage receipt refuses %s facts without rewriting it", async (change) => {
  const owner = await store(await fixture());
  await activate(owner);
  const volume = volumeFact(owner);
  // Existing synthetic-receipt tamper seam; no live managed journal is edited.
  const value: Record<string, unknown> = await Bun.file(
    receiptPath(owner)
  ).json();
  value.version = 2;
  value.storage = [volume];
  if (change === "missing") {
    Reflect.deleteProperty(value, "storage");
  } else if (change === "null") {
    value.storage = null;
  } else if (change === "duplicate") {
    value.storage = [volume, volume];
  } else if (change === "missing-birth") {
    value.storage = [{ name: volume.name, storage: volume.storage }];
  } else if (change === "invalid-birth") {
    value.storage = [
      { ...volume, createdAt: "synthetic-private-storage-canary" },
    ];
  } else {
    value.storage = [{ ...volume, extra: "synthetic-private-storage-canary" }];
  }
  const changed = JSON.stringify(value);
  await writeFile(receiptPath(owner), changed, { mode: 0o600 });
  await rejected(owner.loadCurrent(), "E_NATIVE_COMPOSE_STATE");
  let actions = 0;
  await rejected(
    owner.withMutation(async () => {
      actions += 1;
    }),
    "E_NATIVE_COMPOSE_STATE"
  );
  expect(actions).toBe(0);
  expect(await Bun.file(receiptPath(owner)).text()).toBe(changed);
});

async function routeStore(
  root: string,
  owner: { readonly composeProject: string; readonly ownerToken: string }
) {
  const result = await openNativeComposeRouteClaims({
    root: join(root, "claims"),
    binding: {
      engineId: "fixture-engine:1",
      proxyId: "a".repeat(64),
      networkId: "b".repeat(64),
    },
    owner: {
      composeProject: owner.composeProject,
      ownerToken: owner.ownerToken,
    },
  });
  routeStores.push(result);
  return result;
}

/**
 * Each case opens three private stores and takes real route claims through
 * acquire, complete and hostname handoff. Under load the cases went past Bun's
 * 5 s default in 2 of 10 runs (HACK-1459).
 */
const DEPENDENT_ROUTE_FINALIZER_BUDGET_MS = 30_000;
test.each(["complete", "failed"] as const)(
  "dependent route finalizer %s preserves receipt ordering and hostname handoff",
  async (outcome) => {
    const root = await fixture();
    const owner = await store(root);
    const old = await activate(owner);
    const claims = await routeStore(root, owner.identity);
    const foreign = await routeStore(root, {
      composeProject: "foreign-finalizer-fixture",
      ownerToken: "e".repeat(32),
    });
    const oldHost = "old.fixture.test";
    const newHost = "new.fixture.test";
    const oldClaim = await claims.acquire({
      hostnames: [oldHost],
      generationIdentity: old.generationId,
    });
    await claims.markEffectsPossible(oldClaim);
    await claims.complete({
      attempt: oldClaim,
      assertTransition: async () => {},
    });
    let ownershipChecks = 0;
    await owner.withMutation(async (mutation) => {
      const generation = await publish(mutation);
      const attempt = await claims.acquire({
        hostnames: [oldHost, newHost],
        generationIdentity: generation.generationId,
      });
      const effect = mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {
          ownershipChecks += 1;
        },
        effect: async () => {
          await claims.markEffectsPossible(attempt);
          return { outcome: "complete", value: 0 };
        },
        beforeComplete: async () => {
          const pending = await owner.loadCurrent();
          expect(pending.generation?.generationId).toBe(old.generationId);
          expect(pending.pending?.generationId).toBe(generation.generationId);
          expect(ownershipChecks).toBe(3);
          await claims.complete({
            attempt,
            assertTransition: async () => {
              if (outcome === "failed") {
                throw new Error("private-finalizer-canary");
              }
            },
          });
          await claims.release({
            keepHostnames: [newHost],
            assertAbsent: async () => {},
          });
          const handoff = await foreign.acquire({
            hostnames: [oldHost],
            generationIdentity: "f".repeat(32),
          });
          await foreign.rollback(handoff);
        },
      });
      if (outcome === "failed") {
        await rejected(effect, "E_NATIVE_COMPOSE_UNCERTAIN");
        await claims.retain(attempt);
        expect((await claims.reopen(attempt.reference)).phase).toBe("retained");
        for (const hostname of [oldHost, newHost]) {
          await expect(
            foreign.acquire({
              hostnames: [hostname],
              generationIdentity: "f".repeat(32),
            })
          ).rejects.toThrow();
        }
        await rejected(publish(mutation), "E_NATIVE_COMPOSE_UNCERTAIN");
      } else {
        expect(await effect).toEqual({ outcome: "complete", value: 0 });
      }
      const saved = await owner.loadCurrent();
      expect(saved.generation?.generationId).toBe(
        outcome === "complete" ? generation.generationId : old.generationId
      );
      expect(saved.pending?.generationId ?? null).toBe(
        outcome === "complete" ? null : generation.generationId
      );
      expect(ownershipChecks).toBe(outcome === "complete" ? 4 : 3);
      expect(await Bun.file(receiptPath(owner)).text()).not.toContain(
        "private-finalizer-canary"
      );
    });
  },
  DEPENDENT_ROUTE_FINALIZER_BUDGET_MS
);

test.each([
  "incomplete",
  "ownership-changed",
  "pending-changed",
] as const)("dependent finalizer refuses %s effects before claim completion", async (mode) => {
  const owner = await store(await fixture());
  const old = await activate(owner);
  let checks = 0;
  let finalizers = 0;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    const effect = mutation.runEffect({
      generation,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {
        checks += 1;
        if (mode === "ownership-changed" && checks === 3) {
          throw new Error("ownership changed after reap");
        }
      },
      effect: async () => {
        if (mode === "pending-changed") {
          const receipt = JSON.parse(await Bun.file(receiptPath(owner)).text());
          receipt.pending.token = "d".repeat(32);
          await Bun.write(receiptPath(owner), JSON.stringify(receipt));
        }
        return {
          outcome: mode === "incomplete" ? "uncertain" : "complete",
          value: 0,
        };
      },
      beforeComplete: async () => {
        finalizers += 1;
      },
    });
    if (mode === "incomplete") {
      expect(await effect).toEqual({ outcome: "uncertain", value: 0 });
    } else {
      await rejected(effect, "E_NATIVE_COMPOSE_UNCERTAIN");
    }
    expect(finalizers).toBe(0);
    const saved = await owner.loadCurrent();
    expect(saved.generation?.generationId).toBe(old.generationId);
    expect(saved.pending?.generationId).toBe(generation.generationId);
  });
});

test("ownership drift during the finalizer retains pending generation intent", async () => {
  const owner = await store(await fixture());
  const old = await activate(owner);
  let owned = true;
  let finalizers = 0;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {
          if (!owned) {
            throw new Error("private-post-finalizer-ownership-canary");
          }
        },
        effect: async () => ({ outcome: "complete", value: 0 }),
        beforeComplete: async () => {
          finalizers += 1;
          owned = false;
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
    expect(finalizers).toBe(1);
    const saved = await owner.loadCurrent();
    expect(saved.generation?.generationId).toBe(old.generationId);
    expect(saved.pending?.generationId).toBe(generation.generationId);
    expect(await Bun.file(receiptPath(owner)).text()).not.toContain(
      "private-post-finalizer-ownership-canary"
    );
  });
});

test("effect captures its dependent finalizer before the first asynchronous check", async () => {
  const owner = await store(await fixture());
  const events: string[] = [];
  const entered = Promise.withResolvers<void>();
  const resume = Promise.withResolvers<void>();
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    const options = {
      generation,
      operation: "up" as const,
      assertFresh: async () => {
        entered.resolve();
        await resume.promise;
      },
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete" as const, value: 0 }),
      beforeComplete: async () => {
        events.push("original");
      },
    };
    const effect = mutation.runEffect(options);
    await entered.promise;
    options.beforeComplete = async () => {
      events.push("replacement");
    };
    resume.resolve();
    expect(await effect).toEqual({ outcome: "complete", value: 0 });
    expect(events).toEqual(["original"]);
    expect((await owner.loadCurrent()).pending).toBeNull();
  });
});

/**
 * Spawns a child that retires a route and SIGKILLs mid-down, then recovers the
 * pending stop. The old 10 s Bun timeout expired under load before the harness
 * finished (HACK-1901 leftover after #419/#504). Harness-only: product clocks
 * stay on HACK-1458. Match DEPENDENT_ROUTE_FINALIZER_BUDGET_MS headroom.
 */
const SIGKILL_ROUTE_RETIREMENT_BUDGET_MS = 30_000;

test.each(["recovery", "finite-down"] as const)(
  "SIGKILL after %s route retirement preserves the pending stop generation for idempotent recovery",
  async (mode) => {
    const root = await fixture();
    const owner = await store(root);
    const generation = await owner.withMutation(async (mutation) => {
      const published = await publish(mutation);
      await mutation.runEffect({
        generation: published,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({
          outcome: mode === "recovery" ? "uncertain" : "complete",
          value: 0,
        }),
      });
      return published;
    });
    const claims = await routeStore(root, owner.identity);
    const attempt = await claims.acquire({
      hostnames: ["crash.fixture.test"],
      generationIdentity: generation.generationId,
    });
    await claims.markEffectsPossible(attempt);
    if (mode === "recovery") {
      await claims.retain(attempt);
    } else {
      await claims.complete({ attempt, assertTransition: async () => {} });
    }
    const generationModule = new URL(
      "../src/lib/native-compose-generation.ts",
      import.meta.url
    ).href;
    const claimsModule = new URL(
      "../src/lib/native-compose-route-claims.ts",
      import.meta.url
    ).href;
    const binding = {
      engineId: "fixture-engine:1",
      proxyId: "a".repeat(64),
      networkId: "b".repeat(64),
    };
    const claimOwner = {
      composeProject: owner.identity.composeProject,
      ownerToken: owner.identity.ownerToken,
    };
    const child = Bun.spawn(
      [
        process.execPath,
        "-e",
        `
    import {openNativeComposeGenerationStore} from ${JSON.stringify(generationModule)};
    import {openNativeComposeRouteClaims} from ${JSON.stringify(claimsModule)};
    const owner=await openNativeComposeGenerationStore({projectRoot:${JSON.stringify(root)},instance:null,mode:"saved"});
    const claims=await openNativeComposeRouteClaims({root:${JSON.stringify(join(root, "claims"))},binding:${JSON.stringify(binding)},owner:${JSON.stringify(claimOwner)}});
    const generation=await owner.${mode === "recovery" ? "loadPending()" : "loadCurrent().then(s=>s.generation)"};
    if(!generation) throw new Error("missing recovery generation");
    await owner.withMutation(m=>m.runEffect({generation,operation:"down",${mode === "recovery" ? "recoverPending:true" : 'assertFresh:async()=>{},downHooks:{after:{prepare:async()=>async()=>({outcome:"complete",value:0,ready:true})}}'},assertOwned:async()=>{},effect:async()=>({outcome:"complete",value:0}),beforeComplete:async()=>{
      await claims.recoverStopped({references:[${JSON.stringify(attempt.reference)}],assertAbsent:async()=>{}});
      await Bun.write(${JSON.stringify(join(root, "claims-retired"))},"retired");
      process.kill(process.pid,"SIGKILL");
    }}));
  `,
      ],
      { stdin: "ignore", stdout: "pipe", stderr: "pipe" }
    );
    children.push(child);
    expect(await child.exited).toBe(137);
    expect(await Bun.file(join(root, "claims-retired")).text()).toBe("retired");
    expect((await claims.reopen(attempt.reference)).phase).toBe("stopped");
    expect((await owner.loadCurrent()).pending?.generationId).toBe(
      generation.generationId
    );
    const foreign = await routeStore(root, {
      composeProject: "foreign-crash-fixture",
      ownerToken: "e".repeat(32),
    });
    const replacement = await foreign.acquire({
      hostnames: ["crash.fixture.test"],
      generationIdentity: "f".repeat(32),
    });
    await owner.recoverInterruptedLock();
    let proofs = 0;
    await owner.withMutation((mutation) =>
      mutation.runEffect({
        generation,
        operation: "down",
        recoverPending: true,
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
        beforeComplete: () =>
          claims.recoverStopped({
            references: [attempt.reference],
            assertAbsent: async ({ hostnames }) => {
              expect(hostnames).toEqual([]);
              proofs += 1;
            },
          }),
      })
    );
    expect(proofs).toBe(1);
    const saved = await owner.loadCurrent();
    expect(saved.pending).toBeNull();
    expect(saved.generation?.generationId).toBe(generation.generationId);
    expect(saved.stopped).toBe(true);
    expect((await foreign.reopen(replacement.reference)).phase).toBe(
      "reserved"
    );
    await foreign.rollback(replacement);
  },
  SIGKILL_ROUTE_RETIREMENT_BUDGET_MS
);

test("finite host intent is private, durable before effects, and cleared after verified completion", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    expect(
      await mutation.runBeforeHooks({
        assertFresh: async () => {},
        effect: async () => {
          const saved = await owner.loadCurrent();
          expect(saved.generation).toBeNull();
          expect(saved.beforeHooksPending).toBe(true);
          const receipt = JSON.parse(await Bun.file(receiptPath(owner)).text());
          expect(Object.keys(receipt.beforeHooks)).toEqual(["token", "phase"]);
          expect(receipt.beforeHooks.phase).toBe("before");
          expect(receipt.beforeHooks.token).toMatch(/^[a-f0-9]{32}$/);
          return { outcome: "complete", value: 17 };
        },
      })
    ).toEqual({ outcome: "complete", value: 17 });
  });
  expect((await owner.loadCurrent()).beforeHooksPending).toBe(false);
});

test("uncertain host completion survives reopen, blocks publication and replay, and retaining down cannot clear it", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  await owner.withMutation(async (mutation) => {
    await mutation.runBeforeHooks({
      assertFresh: async () => {},
      effect: async () => ({ outcome: "uncertain", value: 1 }),
    });
    await rejected(publish(mutation), "E_NATIVE_COMPOSE_UNCERTAIN");
    await rejected(
      mutation.runBeforeHooks({
        assertFresh: async () => {},
        effect: async () => {
          throw new Error("replayed");
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          throw new Error("started");
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  const saved = await store(root, null, "saved");
  expect((await saved.loadCurrent()).beforeHooksPending).toBe(true);
  await saved.withMutation(async (mutation) => {
    await mutation.runEffect({
      generation: (await saved.loadCurrent()).generation ?? generation,
      operation: "down",
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    });
  });
  const after = await saved.loadCurrent();
  expect(after.stopped).toBe(true);
  expect(after.beforeHooksPending).toBe(true);
});

test("host exception and freshness failure after journaling preserve redacted uncertainty", async () => {
  for (const mode of ["effect", "freshness"] as const) {
    const owner = await store(await fixture());
    let checks = 0;
    let effects = 0;
    await owner.withMutation(async (mutation) => {
      await rejected(
        mutation.runBeforeHooks({
          assertFresh: async () => {
            if (++checks === 2 && mode === "freshness") {
              throw new Error("synthetic-private-value");
            }
          },
          effect: async () => {
            effects++;
            throw new Error("synthetic-private-value");
          },
        }),
        "E_NATIVE_COMPOSE_UNCERTAIN"
      );
    });
    expect(effects).toBe(mode === "effect" ? 1 : 0);
    expect((await owner.loadCurrent()).beforeHooksPending).toBe(true);
    expect(await Bun.file(receiptPath(owner)).text()).not.toContain(
      "synthetic-private-value"
    );
  }
});

test("after intent follows engine readiness and binds the pending generation before ready commit", async () => {
  const owner = await store(await fixture());
  const order: string[] = [];
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    expect(
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          order.push("engine-ready");
          return { outcome: "complete", value: 0 };
        },
        afterHooks: {
          prepare: async () => {
            order.push("private-values");
            expect((await owner.loadCurrent()).hostHookPhase).toBeNull();
            return async () => {
              order.push("after");
              const saved = await owner.loadCurrent();
              expect(saved.generation).toBeNull();
              expect(saved.hostHookPhase).toBe("after");
              const receipt = await Bun.file(receiptPath(owner)).json();
              expect(receipt.beforeHooks).toEqual({
                token: expect.stringMatching(/^[a-f0-9]{32}$/),
                phase: "after",
                pendingToken: receipt.pending.token,
                generationId: generation.generationId,
                operation: "up",
              });
              return { outcome: "complete", value: 0, ready: true };
            };
          },
        },
        beforeComplete: async () => {
          order.push("final-readiness");
          expect((await owner.loadCurrent()).pending?.generationId).toBe(
            generation.generationId
          );
          expect((await owner.loadCurrent()).hostHookPhase).toBeNull();
        },
      })
    ).toEqual({ outcome: "complete", value: 0 });
  });
  expect(order).toEqual([
    "engine-ready",
    "private-values",
    "after",
    "final-readiness",
  ]);
  expect((await owner.loadCurrent()).pending).toBeNull();
  expect((await owner.loadCurrent()).stopped).toBe(false);
});

test.each([
  "nonzero",
  "orphan",
] as const)("after %s retains pending and blocks readiness", async (mode) => {
  const root = await fixture();
  const owner = await store(root);
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    expect(
      await mutation.runEffect({
        generation,
        operation: "restart",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
        afterHooks: {
          prepare: async () => async () => ({
            outcome: mode === "orphan" ? "uncertain" : "complete",
            ready: false,
            value: 17,
          }),
        },
        beforeComplete: async () => {
          throw new Error("ready must not commit");
        },
      })
    ).toEqual({ outcome: "uncertain", value: 17 });
  });
  const saved = await store(root, null, "saved");
  expect((await saved.loadCurrent()).generation).toBeNull();
  expect((await saved.loadCurrent()).pending?.operation).toBe("restart");
  expect((await saved.loadCurrent()).hostHookPhase).toBe(
    mode === "orphan" ? "after" : null
  );
  const pending = await saved.loadPending();
  if (!pending) {
    throw new Error("Expected recoverable pending generation");
  }
  await saved.withMutation(async (mutation) => {
    await mutation.runEffect({
      generation: pending,
      operation: "down",
      recoverPending: true,
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    });
  });
  expect((await saved.loadCurrent()).stopped).toBe(true);
  expect((await saved.loadCurrent()).hostHookPhase).toBe(
    mode === "orphan" ? "after" : null
  );
});

test("incomplete engine effect never acquires or executes an after phase", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    expect(
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "uncertain", value: 1 }),
        afterHooks: {
          prepare: async () => {
            throw new Error("after acquired before readiness");
          },
        },
      })
    ).toEqual({ outcome: "uncertain", value: 1 });
  });
  expect((await owner.loadCurrent()).hostHookPhase).toBeNull();
});

test.each([
  "run",
  "down",
] as const)("after callback refuses %s before effects", async (operation) => {
  const owner = await store(await fixture());
  let effects = 0;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation,
        assertOwned: async () => {},
        effect: async () => {
          effects++;
          return { outcome: "complete", value: 0 };
        },
        afterHooks: {
          prepare: async () => async () => ({
            outcome: "complete",
            ready: true,
            value: 0,
          }),
        },
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
  });
  expect(effects).toBe(0);
  expect((await owner.loadCurrent()).pending).toBeNull();
});

test("freshness change after finite after completion keeps engine pending through the final receipt boundary", async () => {
  const owner = await store(await fixture());
  let fresh = true;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertOwned: async () => {},
        assertFresh: async () => {
          if (!fresh) {
            throw new Error("synthetic-private-value");
          }
        },
        effect: async () => ({ outcome: "complete", value: 0 }),
        afterHooks: {
          prepare: async () => async () => {
            fresh = false;
            return { outcome: "complete", ready: true, value: 0 };
          },
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  const current = await owner.loadCurrent();
  expect(current.pending?.operation).toBe("up");
  expect(current.generation).toBeNull();
  expect(current.hostHookPhase).toBeNull();
  expect(await Bun.file(receiptPath(owner)).text()).not.toContain(
    "synthetic-private-value"
  );
});

test("old token-only intent remains uncertain before across decoding and retained down", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  await owner.withMutation(async (mutation) => {
    await mutation.runBeforeHooks({
      assertFresh: async () => {},
      effect: async () => ({ outcome: "uncertain", value: 1 }),
    });
  });
  const receipt = await Bun.file(receiptPath(owner)).json();
  Reflect.deleteProperty(receipt.beforeHooks, "phase");
  await Bun.write(receiptPath(owner), JSON.stringify(receipt));
  const saved = await store(root, null, "saved");
  expect((await saved.loadCurrent()).hostHookPhase).toBe("before");
  await saved.withMutation(async (mutation) => {
    await mutation.runEffect({
      generation: (await saved.loadCurrent()).generation ?? generation,
      operation: "down",
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    });
  });
  expect((await saved.loadCurrent()).hostHookPhase).toBe("before");
  expect((await saved.loadCurrent()).beforeHooksPending).toBe(true);
});

test.each([
  "pendingToken",
  "generationId",
  "operation",
] as const)("after completion refuses a changed %s binding without clearing intent", async (binding) => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
        afterHooks: {
          prepare: async () => async () => {
            const receipt = await Bun.file(receiptPath(owner)).json();
            receipt.beforeHooks[binding] =
              binding === "operation" ? "restart" : "f".repeat(32);
            await Bun.write(receiptPath(owner), JSON.stringify(receipt));
            return { outcome: "complete", ready: true, value: 0 };
          },
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  const current = await owner.loadCurrent();
  expect(current.pending?.operation).toBe("up");
  expect(current.generation).toBeNull();
  expect(current.hostHookPhase).toBe("after");
});

test.each([
  "approval",
  "execution",
] as const)("after %s failure retains engine pending and only journals possible host effects", async (failure) => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
        afterHooks: {
          prepare: async () => {
            if (failure === "approval") {
              throw new Error("synthetic-private-value");
            }
            return async () => {
              throw new Error("synthetic-private-value");
            };
          },
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  const current = await owner.loadCurrent();
  expect(current.pending?.operation).toBe("up");
  expect(current.generation).toBeNull();
  expect(current.hostHookPhase).toBe(failure === "execution" ? "after" : null);
  expect(await Bun.file(receiptPath(owner)).text()).not.toContain(
    "synthetic-private-value"
  );
});

test("an unknown saved host phase refuses without clearing its durable intent", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    await mutation.runBeforeHooks({
      assertFresh: async () => {},
      effect: async () => ({ outcome: "uncertain", value: 1 }),
    });
  });
  const path = receiptPath(owner);
  const receipt = await Bun.file(path).json();
  receipt.beforeHooks.phase = "unknown";
  const changed = JSON.stringify(receipt);
  await Bun.write(path, changed);
  await rejected(owner.loadCurrent(), "E_NATIVE_COMPOSE_STATE");
  expect(await Bun.file(path).text()).toBe(changed);
});

test.each([
  { phase: "before", boundary: "effect" },
  { phase: "after", boundary: "effect" },
  { phase: "before", boundary: "finalizer" },
  { phase: "after", boundary: "finalizer" },
] as const)("startup refuses a new $phase intent at the $boundary completion boundary", async ({
  phase,
  boundary,
}) => {
  const owner = await store(await fixture());
  let generationId = "";
  const inject = async () => {
    const receipt = await Bun.file(receiptPath(owner)).json();
    receipt.beforeHooks = {
      token: "e".repeat(32),
      phase,
      ...(phase === "after"
        ? {
            pendingToken: receipt.pending.token,
            generationId,
            operation: "up",
          }
        : {}),
    };
    await Bun.write(receiptPath(owner), JSON.stringify(receipt));
  };
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    generationId = generation.generationId;
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          if (boundary === "effect") {
            await inject();
          }
          return { outcome: "complete", value: 0 };
        },
        ...(boundary === "finalizer"
          ? {
              afterHooks: {
                prepare: async () => async () => ({
                  outcome: "complete" as const,
                  ready: true,
                  value: 0,
                }),
              },
              beforeComplete: inject,
            }
          : {}),
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  const current = await owner.loadCurrent();
  expect(current.generation).toBeNull();
  expect(current.pending?.generationId).toBe(generationId);
  expect(current.hostHookPhase).toBe(phase);
  expect(current.beforeHooksPending).toBe(true);
});

test("random reservation precedes render; exact immutable document and private receipts survive reopen", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  expect(generation.generationId).toMatch(/^[a-f0-9]{32}$/);
  expect(generation.generationId).not.toBe(REVISION.slice(0, 32));
  expect(generation.profiles).toEqual(["dev"]);
  expect((await lstat(generation.composeFile)).mode & 0o777).toBe(0o600);
  expect((await lstat(dirname(generation.composeFile))).mode & 0o777).toBe(
    0o700
  );
  const reopened = await store(root, null, "saved");
  expect(reopened.identity).toEqual(owner.identity);
  const saved = await reopened.loadCurrent();
  expect(saved.stopped).toBe(false);
  expect(saved.generation?.composeFile).toBe(generation.composeFile);
  expect(saved.pending).toBeNull();
  if (!saved.generation) {
    throw new Error("Missing saved fixture generation");
  }
  await reopened.withLease({
    generation: saved.generation,
    run: async (pinned) => {
      const privateDocument = await reopened.readGenerationDocument(pinned);
      expect(privateDocument.name).toBe(generation.identity.composeProject);
      expect(Object.keys(privateDocument.services ?? {})).toEqual(["app"]);
    },
  });
  expect(JSON.stringify(saved)).not.toContain(REVISION);
  expect(JSON.stringify(saved)).not.toContain("synthetic-secret");
  // readdir order is filesystem-defined (sorted on APFS, hashed on ext4).
  expect((await readdir(dirname(generation.composeFile))).sort()).toEqual([
    "compose.json",
    "manifest.json",
  ]);
});

test("generation accepts only the fixed external ingress and never claims it as owned", async () => {
  const root = await fixture();
  const owner = await store(root);
  await owner.withMutation(async (mutation) => {
    const reservation = mutation.reserveGeneration();
    const content = JSON.parse(document(reservation));
    content.networks.ingress = { name: "hack-dev", external: true };
    content.services.app.networks = ["default", "ingress"];
    const generation = await mutation.publish({
      reservation,
      composeJson: JSON.stringify(content),
      profiles: [],
      inputRevision: REVISION,
      assertFresh: async () => {},
    });
    expect(
      (await owner.readGenerationDocument(generation)).networks
    ).toMatchObject({ ingress: { name: "hack-dev", external: true } });
  });
  for (const invalid of [
    { name: "foreign", external: true },
    { name: "hack-dev", external: false },
    { name: "hack-dev", external: true, labels: {} },
  ]) {
    await owner.withMutation(async (mutation) => {
      const reservation = mutation.reserveGeneration();
      const content = JSON.parse(document(reservation));
      content.networks.ingress = invalid;
      await rejected(
        mutation.publish({
          reservation,
          composeJson: JSON.stringify(content),
          profiles: [],
          inputRevision: REVISION,
          assertFresh: async () => {},
        }),
        "E_NATIVE_COMPOSE_STATE"
      );
    });
  }
});

function customNetworkDocument(reservation: NativeComposeReservation) {
  const content = JSON.parse(document(reservation));
  const project = reservation.identity.composeProject;
  const labels = content.networks.default.labels;
  content.networks = {
    data: {
      name: `hack-net-${project.length}-${project}-4-data`,
      driver: "bridge",
      internal: true,
      labels,
    },
  };
  content.services.app.networks = { data: { aliases: ["query"] } };
  return content;
}

test("closed custom-only saved topology survives private publication and reopen with exact instance names", async () => {
  const root = await fixture();
  const first = await store(root, "first");
  const second = await store(root, "second");
  const names: string[] = [];
  for (const owner of [first, second]) {
    await owner.withMutation(async (mutation) => {
      const reservation = mutation.reserveGeneration();
      const content = customNetworkDocument(reservation);
      const generation = await mutation.publish({
        reservation,
        composeJson: JSON.stringify(content),
        profiles: [],
        inputRevision: REVISION,
        assertFresh: async () => {},
      });
      const saved = await owner.readGenerationDocument(generation);
      const topology = readNativeComposeNetworkTopology(saved, owner.identity);
      expect(topology.networks).toEqual([
        { name: content.networks.data.name, driver: "bridge", internal: true },
      ]);
      expect(topology.workloads).toEqual([
        {
          service: "app",
          networks: [
            {
              logicalName: "data",
              name: content.networks.data.name,
              aliases: ["query"],
              external: false,
            },
          ],
        },
      ]);
      expect(Object.hasOwn(saved.networks ?? {}, "default")).toBe(false);
      names.push(topology.networks[0]?.name ?? "missing");
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
      });
    });
  }
  expect(names[0]).not.toBe(names[1]);
  const reopened = await store(root, "first", "saved");
  const generation = (await reopened.loadCurrent()).generation;
  if (!generation) {
    throw new Error("Missing custom fixture generation");
  }
  expect(
    readNativeComposeNetworkTopology(
      await reopened.readGenerationDocument(generation),
      reopened.identity
    ).networks[0]?.name
  ).toBe(names[0]);
});

test("legacy version-one saved documents retain implicit outbound default semantics", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const reservation = mutation.reserveGeneration();
    const explicit = JSON.parse(document(reservation));
    const { networks: _omitted, ...implicit } = explicit;
    for (const content of [explicit, implicit]) {
      expect(readNativeComposeNetworkTopology(content, owner.identity)).toEqual(
        {
          networks: [
            {
              name: `${owner.identity.composeProject}_default`,
              driver: "bridge",
              internal: false,
            },
          ],
          workloads: [
            {
              service: "app",
              networks: [
                {
                  logicalName: "default",
                  name: `${owner.identity.composeProject}_default`,
                  aliases: [],
                  external: false,
                },
              ],
            },
          ],
        }
      );
    }
  });
});

test("saved custom topology refuses foreign names, policies, missing definitions, extra attachments and ambiguous aliases before publication", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const reservation = mutation.reserveGeneration();
    for (const change of [
      "physical-name",
      "owner",
      "driver",
      "internal-type",
      "missing",
      "unused",
      "extra-attachment-key",
      "null-aliases",
      "duplicate-aliases",
      "service-alias",
      "invalid-alias",
      "empty-attachments",
    ]) {
      const content = customNetworkDocument(reservation);
      if (change === "physical-name") {
        content.networks.data.name = "foreign";
      }
      if (change === "owner") {
        content.networks.data.labels["io.hack.native-config.owner"] =
          "f".repeat(32);
      }
      if (change === "driver") {
        content.networks.data.driver = "host";
      }
      if (change === "internal-type") {
        content.networks.data.internal = "false";
      }
      if (change === "missing") {
        content.networks = {};
      }
      if (change === "unused") {
        content.networks.unused = {
          ...content.networks.data,
          name: `hack-net-${owner.identity.composeProject.length}-${owner.identity.composeProject}-6-unused`,
        };
      }
      if (change === "extra-attachment-key") {
        content.services.app.networks.data.priority = 100;
      }
      if (change === "null-aliases") {
        content.services.app.networks.data.aliases = null;
      }
      if (change === "duplicate-aliases") {
        content.services.app.networks.data.aliases = ["query", "query"];
      }
      if (change === "service-alias") {
        content.services.app.networks.data.aliases = ["app"];
      }
      if (change === "invalid-alias") {
        content.services.app.networks.data.aliases = ["../host"];
      }
      if (change === "empty-attachments") {
        content.services.app.networks = {};
      }
      await rejected(
        mutation.publish({
          reservation,
          composeJson: JSON.stringify(content),
          profiles: [],
          inputRevision: REVISION,
          assertFresh: async () => {},
        }),
        "E_NATIVE_COMPOSE_STATE"
      );
    }
  });
});

test("complete cold run retains its dependency generation for saved observation and stop", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await owner.withMutation(async (mutation) => {
    const published = await publish(mutation);
    const result = await mutation.runEffect({
      generation: published,
      operation: "run",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 7 }),
    });
    expect(result).toEqual({ outcome: "complete", value: 7 });
    return published;
  });
  const saved = await store(root, null, "saved");
  const current = await saved.loadCurrent();
  expect(current.generation?.generationId).toBe(generation.generationId);
  expect(current.stopped).toBe(false);
  expect(current.pending).toBeNull();
  if (!current.generation) {
    throw new Error("Missing cold-run generation");
  }
  const savedGeneration = current.generation;
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation: savedGeneration,
      operation: "down",
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    })
  );
  expect((await saved.loadCurrent()).stopped).toBe(true);
  expect(await Bun.file(generation.composeFile).exists()).toBe(true);
});

test("run of another generation refuses before effects or intent when current exists", async () => {
  const root = await fixture();
  const owner = await store(root);
  const current = await activate(owner);
  let effects = 0;
  await owner.withMutation(async (mutation) => {
    const other = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation: other,
        operation: "run",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          effects += 1;
          return { outcome: "complete", value: 0 };
        },
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
  });
  expect(effects).toBe(0);
  const saved = await owner.loadCurrent();
  expect(saved.generation?.generationId).toBe(current.generationId);
  expect(saved.pending).toBeNull();
});

test("complete run of the saved generation preserves the current anchor", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  const before = JSON.parse(await Bun.file(receiptPath(owner)).text()) as {
    current: unknown;
  };
  await owner.withMutation((mutation) =>
    mutation.runEffect({
      generation,
      operation: "run",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    })
  );
  const after = JSON.parse(await Bun.file(receiptPath(owner)).text()) as {
    current: unknown;
  };
  expect(after.current).toEqual(before.current);
  const current = await owner.loadCurrent();
  expect(current.generation?.generationId).toBe(generation.generationId);
  expect(current.stopped).toBe(false);
  expect(current.pending).toBeNull();
});

test("same authored names use distinct instance projects and files", async () => {
  const root = await fixture();
  const first = await store(root);
  const branch = await store(root, "feature");
  const firstGeneration = await activate(first);
  const branchGeneration = await activate(branch);
  expect(first.identity.composeProject).not.toBe(
    branch.identity.composeProject
  );
  expect(firstGeneration.composeFile).not.toBe(branchGeneration.composeFile);
  await rejected(
    first.withMutation((mutation) =>
      mutation.runEffect({
        generation: branchGeneration,
        operation: "down",
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
      })
    ),
    "E_NATIVE_COMPOSE_STATE"
  );
  expect((await branch.loadCurrent()).stopped).toBe(false);
});

test("saved observation needs no authored decode or environment access; stop retains generations/data", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  await writeFile(join(root, ".hack", "hack.project.json"), "invalid now");
  const marker = join(root, "retained-data");
  await writeFile(marker, "database marker");
  const saved = await store(root, null, "saved");
  const current = (await saved.loadCurrent()).generation;
  expect(current).not.toBeNull();
  if (!current) {
    throw new Error("Missing fixture generation");
  }
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation: current,
      operation: "down",
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    })
  );
  expect((await saved.loadCurrent()).stopped).toBe(true);
  expect(await Bun.file(generation.composeFile).text()).toContain("fixture:1");
  expect(await Bun.file(marker).text()).toBe("database marker");
  await rejected(
    saved.withMutation(async (mutation) => await publish(mutation)),
    "E_NATIVE_COMPOSE_STATE"
  );
});

test("saved open with no receipt creates no runtime directories", async () => {
  const root = await fixture();
  await rejected(
    openNativeComposeGenerationStore({
      projectRoot: root,
      instance: null,
      mode: "saved",
    }),
    "E_NATIVE_COMPOSE_STATE"
  );
  expect(
    await Bun.file(join(root, ".hack", ".internal", "receipt.json")).exists()
  ).toBe(false);
  expect(await readdir(join(root, ".hack"))).toEqual(["hack.project.json"]);
});

test("freshness refusal before publication/effect produces no engine callback", async () => {
  const owner = await store(await fixture());
  let effects = 0;
  await rejected(
    owner.withMutation((mutation) =>
      publish(mutation, async () => {
        throw new Error("synthetic-secret");
      })
    ),
    "E_NATIVE_COMPOSE_STALE"
  );
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {
          throw new Error("changed");
        },
        assertOwned: async () => {},
        effect: async () => {
          effects += 1;
          return { outcome: "complete", value: 0 };
        },
      }),
      "E_NATIVE_COMPOSE_STALE"
    );
  });
  expect(effects).toBe(0);
  expect((await owner.loadCurrent()).pending).toBeNull();
});

test("publication interrupted after immutable files cannot become current or overwrite a successor", async () => {
  const owner = await store(await fixture());
  let checks = 0;
  await rejected(
    owner.withMutation((mutation) =>
      publish(mutation, async () => {
        checks += 1;
        if (checks === 2) {
          throw new Error("changed");
        }
      })
    ),
    "E_NATIVE_COMPOSE_STALE"
  );
  expect((await owner.loadCurrent()).generation).toBeNull();
  const generations = join(dirname(receiptPath(owner)), "generations");
  const abandoned = await readdir(generations);
  expect(abandoned).toHaveLength(1);
  await activate(owner);
  expect(await readdir(generations)).toHaveLength(2);
  expect(
    await Bun.file(
      join(generations, abandoned[0] ?? "missing", "compose.json")
    ).exists()
  ).toBe(true);
});

test("failed Compose outcome stays uncertain and cannot be silently replayed", async () => {
  const owner = await store(await fixture());
  let generation: NativeComposeGeneration | undefined;
  await owner.withMutation(async (mutation) => {
    generation = await publish(mutation);
    expect(
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "uncertain", value: 1 }),
      })
    ).toEqual({ outcome: "uncertain", value: 1 });
  });
  expect((await owner.loadCurrent()).pending?.operation).toBe("up");
  expect((await owner.loadPending())?.generationId).toBe(
    generation?.generationId
  );
  await rejected(
    owner.withMutation((mutation) => publish(mutation)),
    "E_NATIVE_COMPOSE_UNCERTAIN"
  );
});

test("thrown effect is redacted; explicit saved owned down can reconcile pending without freshness", async () => {
  const root = await fixture();
  const owner = await store(root);
  await rejected(
    owner.withMutation(async (mutation) => {
      const generation = await publish(mutation);
      await mutation.runEffect({
        generation,
        operation: "run",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          throw new Error("synthetic-secret");
        },
      });
    }),
    "E_NATIVE_COMPOSE_UNCERTAIN"
  );
  await writeFile(join(root, ".hack", "hack.project.json"), "invalid");
  const saved = await store(root, null, "saved");
  const pending = await saved.loadPending();
  if (!pending) {
    throw new Error("Missing pending generation");
  }
  let stops = 0;
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation: pending,
      operation: "down",
      recoverPending: true,
      assertOwned: async () => {},
      effect: async () => {
        stops += 1;
        expect((await saved.loadCurrent()).pending?.recoveryToken).toMatch(
          /^[a-f0-9]{32}$/
        );
        return { outcome: "complete", value: 0 };
      },
    })
  );
  expect(stops).toBe(1);
  expect((await saved.loadCurrent()).pending).toBeNull();
  expect(await Bun.file(pending.composeFile).exists()).toBe(true);
});

test("failed recovery preserves the original pending generation", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await mutation.runEffect({
      generation,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => ({ outcome: "uncertain", value: 1 }),
    });
  });
  const generation = await owner.loadPending();
  if (!generation) {
    throw new Error("Missing pending generation");
  }
  await owner.withMutation((mutation) =>
    mutation.runEffect({
      generation,
      operation: "down",
      recoverPending: true,
      assertOwned: async () => {},
      effect: async () => ({ outcome: "uncertain", value: 1 }),
    })
  );
  expect((await owner.loadCurrent()).pending?.operation).toBe("up");
  expect((await owner.loadCurrent()).pending?.generationId).toBe(
    generation.generationId
  );
});

test("freshness failure after journaling preserves intent and invokes no effect", async () => {
  const owner = await store(await fixture());
  let effects = 0;
  await rejected(
    owner.withMutation(async (mutation) => {
      const generation = await publish(mutation);
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {
          if ((await owner.loadCurrent()).pending !== null) {
            throw new Error("changed");
          }
        },
        assertOwned: async () => {},
        effect: async () => {
          effects += 1;
          return { outcome: "complete", value: 0 };
        },
      });
    }),
    "E_NATIVE_COMPOSE_UNCERTAIN"
  );
  expect(effects).toBe(0);
  expect((await owner.loadCurrent()).pending?.operation).toBe("up");
});

test("lease pins old generation while a successor publishes; observations work while mutation is busy", async () => {
  const root = await fixture();
  const owner = await store(root);
  const old = await activate(owner);
  const saved = await store(root, null, "saved");
  await owner.withLease({
    generation: old,
    run: async (pinned) => {
      const leases = join(dirname(receiptPath(owner)), "leases");
      expect(await readdir(leases)).toHaveLength(1);
      await owner.withMutation(async (mutation) => {
        expect((await saved.loadCurrent()).generation?.generationId).toBe(
          old.generationId
        );
        await rejected(
          saved.withMutation(async () => {}),
          "E_NATIVE_COMPOSE_BUSY"
        );
        const next = await publish(mutation);
        await mutation.runEffect({
          generation: next,
          operation: "restart",
          assertFresh: async () => {},
          assertOwned: async () => {},
          effect: async () => ({ outcome: "complete", value: 0 }),
        });
        expect(next.generationId).not.toBe(pinned.generationId);
      });
      expect(await Bun.file(pinned.composeFile).exists()).toBe(true);
    },
  });
  expect(
    await readdir(join(dirname(receiptPath(owner)), "leases"))
  ).toHaveLength(0);
  expect(await Bun.file(old.composeFile).exists()).toBe(true);
});

test("parallel operations inside one mutation refuse before double application", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    let finish: (() => void) | undefined;
    const held = new Promise<void>((resolveDone) => {
      finish = resolveDone;
    });
    const first = mutation.runEffect({
      generation,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => {
        await held;
        return { outcome: "complete", value: 0 };
      },
    });
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
      }),
      "E_NATIVE_COMPOSE_BUSY"
    );
    finish?.();
    await first;
  });
});

// Unlinking first lets the filesystem immediately reuse the recorded inode.
// Create the copy while the original is still linked so identity is the only
// changed input to the generation check.
async function replaceWithIdenticalCopy(path: string): Promise<void> {
  const original = await lstat(path, { bigint: true });
  const replacement = `${path}.replacement`;
  await writeFile(replacement, await Bun.file(path).bytes(), {
    flag: "wx",
    mode: 0o600,
  });
  await rename(replacement, path);
  const current = await lstat(path, { bigint: true });
  expect(current.dev).toBe(original.dev);
  expect(current.ino).not.toBe(original.ino);
}

for (const mutation of [
  "symlink",
  "hardlink",
  "permissions",
  "content",
  "replacement",
] as const) {
  test(`document ${mutation} tamper refuses before effect`, async () => {
    const owner = await store(await fixture());
    const generation = await activate(owner);
    const path = generation.composeFile;
    if (mutation === "symlink") {
      await rename(path, `${path}.old`);
      await symlink(`${path}.old`, path);
    }
    if (mutation === "hardlink") {
      await link(path, `${path}.linked`);
    }
    if (mutation === "permissions") {
      await chmod(path, 0o644);
    }
    if (mutation === "content") {
      await writeFile(path, "{}", { mode: 0o600 });
    }
    if (mutation === "replacement") {
      await replaceWithIdenticalCopy(path);
    }
    let effects = 0;
    await rejected(
      owner.withMutation((context) =>
        context.runEffect({
          generation,
          operation: "down",
          assertOwned: async () => {},
          effect: async () => {
            effects += 1;
            return { outcome: "complete", value: 0 };
          },
        })
      ),
      "E_NATIVE_COMPOSE_STATE"
    );
    expect(effects).toBe(0);
  });
}

test("saved receipt rejects a replacement manifest with identical bytes", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  const path = join(dirname(generation.composeFile), "manifest.json");
  await replaceWithIdenticalCopy(path);
  const saved = await store(root, null, "saved");
  await rejected(saved.loadCurrent(), "E_NATIVE_COMPOSE_STATE");
});

for (const changed of [
  "version",
  "extra",
  "instance",
  "private-hash",
] as const) {
  test(`receipt ${changed} tamper is refused`, async () => {
    const root = await fixture();
    const owner = await store(root);
    await activate(owner);
    const path = receiptPath(owner);
    const value: Record<string, unknown> = JSON.parse(
      await Bun.file(path).text()
    );
    if (changed === "version") {
      value.version = 2;
    }
    if (changed === "extra") {
      value.extra = "invented";
    }
    if (changed === "instance") {
      value.identity = { ...owner.identity, instance: "other" };
    }
    if (changed === "private-hash") {
      value.current = {
        generationId: "a".repeat(32),
        manifestHash: "secret",
        manifest: { dev: 1, ino: 1 },
      };
    }
    await writeFile(path, JSON.stringify(value), { mode: 0o600 });
    await rejected(owner.loadCurrent(), "E_NATIVE_COMPOSE_STATE");
  });
}

test("private directory rebound after preparation cannot authorize an effect", async () => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  const privateRoot = join(root, ".hack", ".internal", "native-compose");
  await rename(privateRoot, `${privateRoot}.old`);
  await symlink(`${privateRoot}.old`, privateRoot);
  let effects = 0;
  await rejected(
    owner.withMutation((mutation) =>
      mutation.runEffect({
        generation,
        operation: "down",
        assertOwned: async () => {},
        effect: async () => {
          effects += 1;
          return { outcome: "complete", value: 0 };
        },
      })
    ),
    "E_NATIVE_COMPOSE_STATE"
  );
  expect(effects).toBe(0);
});

test("wrong reservation and forged generation/labels never reach an effect", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const reservation = mutation.reserveGeneration();
    await rejected(
      mutation.publish({
        reservation: { ...reservation },
        composeJson: document(reservation),
        profiles: [],
        inputRevision: REVISION,
        assertFresh: async () => {},
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
    const altered = JSON.parse(document(reservation));
    altered.services.app.labels["io.hack.native-config.generation"] =
      "b".repeat(32);
    await rejected(
      mutation.publish({
        reservation,
        composeJson: JSON.stringify(altered),
        profiles: [],
        inputRevision: REVISION,
        assertFresh: async () => {},
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation: { ...generation },
        operation: "down",
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
  });
});

test("mixed inputs and symlinked checkout refuse without creating managed state", async () => {
  const root = await fixture();
  await writeFile(join(root, ".hack", "docker-compose.yml"), "services: {}");
  await rejected(
    openNativeComposeGenerationStore({ projectRoot: root, instance: null }),
    "E_NATIVE_COMPOSE_STATE"
  );
  await unlink(join(root, ".hack", "docker-compose.yml"));
  const alias = `${root}-alias`;
  await symlink(root, alias);
  await rejected(
    openNativeComposeGenerationStore({ projectRoot: alias, instance: null }),
    "E_NATIVE_COMPOSE_STATE"
  );
  expect(await readdir(join(root, ".hack"))).toEqual(["hack.project.json"]);
});

async function interruptedWriter(root: string, hooks = false) {
  const source = join(
    import.meta.dir,
    "../src/lib/native-compose-generation.ts"
  );
  const engineProgram = [
    `import { openNativeComposeGenerationStore } from ${JSON.stringify(source)};`,
    "const owner = await openNativeComposeGenerationStore({ projectRoot: process.env.NC03_FIXTURE_ROOT, instance: null });",
    "await owner.withMutation(async (m) => {",
    "const reservation = m.reserveGeneration();",
    'const labels = { "io.hack.native-config.version": "1", "io.hack.native-config.instance": reservation.identity.composeProject, "io.hack.native-config.owner": reservation.identity.ownerToken, "io.hack.native-config.generation": reservation.generationId, "io.hack.native-config.workload": "service" };',
    'const generation = await m.publish({ reservation, composeJson: JSON.stringify({name: reservation.identity.composeProject, services: { app: { image: "fixture:1", labels } }}), profiles: [], inputRevision: "a".repeat(64), assertFresh: async () => {} });',
    'await m.runEffect({ generation, operation: "up", assertFresh: async () => {}, assertOwned: async () => {}, effect: async () => {',
    'process.stdout.write("pending\\n");',
    "await new Promise(() => { setInterval(() => {}, 60000); });",
    'return { outcome: "complete", value: 0 }; }}); });',
  ].join("\n");
  const hookProgram = [
    `import { openNativeComposeGenerationStore } from ${JSON.stringify(source)};`,
    "const owner = await openNativeComposeGenerationStore({ projectRoot: process.env.NC03_FIXTURE_ROOT, instance: null });",
    "await owner.withMutation(async (m) => { await m.runBeforeHooks({ assertFresh: async () => {}, effect: async () => {",
    'process.stdout.write("pending\\n");',
    "await new Promise(() => { setInterval(() => {}, 60000); });",
    'return { outcome: "complete", value: 0 }; }}); });',
  ].join("\n");
  const program = hooks ? hookProgram : engineProgram;
  const child = Bun.spawn([process.execPath, "--eval", program], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, NC03_FIXTURE_ROOT: root },
  });
  children.push(child);
  const timer = setTimeout(() => child.kill("SIGKILL"), 5000);
  const reader = child.stdout.getReader();
  try {
    const read = await reader.read();
    if (read.done || new TextDecoder().decode(read.value) !== "pending\n") {
      throw new Error(
        `Fixture writer did not reach durable intent: ${await new Response(child.stderr).text()}`
      );
    }
  } finally {
    clearTimeout(timer);
    reader.releaseLock();
  }
  return child;
}

test("SIGKILL before a hook PID is published leaves durable intent that dead-lock recovery cannot replay", async () => {
  const root = await fixture();
  const child = await interruptedWriter(root, true);
  child.kill("SIGKILL");
  await child.exited;
  const saved = await store(root, null, "saved");
  await saved.recoverInterruptedLock();
  const owner = await store(root);
  const current = await owner.loadCurrent();
  expect(current.generation).toBeNull();
  expect(current.beforeHooksPending).toBe(true);
  await owner.withMutation(async (mutation) => {
    await rejected(
      mutation.runBeforeHooks({
        assertFresh: async () => {},
        effect: async () => {
          throw new Error("must not replay");
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
});

test("SIGKILL leaves durable intent; explicit same-boot dead-owner recovery unblocks retaining stop", async () => {
  const root = await fixture();
  const child = await interruptedWriter(root);
  const saved = await store(root, null, "saved");
  const generation = await saved.loadPending();
  if (!generation) {
    throw new Error("Missing killed writer generation");
  }
  await rejected(saved.recoverInterruptedLock(), "E_NATIVE_COMPOSE_BUSY");
  await rejected(
    saved.withMutation(async () => {}),
    "E_NATIVE_COMPOSE_BUSY"
  );
  child.kill("SIGKILL");
  await child.exited;
  expect((await saved.loadCurrent()).pending?.operation).toBe("up");
  await rejected(
    saved.withMutation(async () => {}),
    "E_NATIVE_COMPOSE_BUSY"
  );
  await saved.recoverInterruptedLock();
  expect((await saved.loadCurrent()).pending?.generationId).toBe(
    generation.generationId
  );
  await rejected(
    saved.withMutation(async (mutation) => {
      await mutation.runEffect({
        generation,
        operation: "down",
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
      });
    }),
    "E_NATIVE_COMPOSE_UNCERTAIN"
  );
  await saved.withMutation((mutation) =>
    mutation.runEffect({
      generation,
      operation: "down",
      recoverPending: true,
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    })
  );
  expect((await saved.loadCurrent()).pending).toBeNull();
  expect(await Bun.file(generation.composeFile).exists()).toBe(true);
});

for (const unsafe of [
  "empty-owner",
  "wrong-boot",
  "unknown-birth",
  "symlink-owner",
  "recovery-guard",
] as const) {
  test(`explicit dead-lock recovery refuses ${unsafe}`, async () => {
    const root = await fixture();
    const child = await interruptedWriter(root);
    child.kill("SIGKILL");
    await child.exited;
    const saved = await store(root, null, "saved");
    const lock = join(dirname(receiptPath(saved)), "mutation.lock");
    const ownerPath = join(lock, "owner");
    if (unsafe === "empty-owner") {
      await writeFile(ownerPath, "", { mode: 0o600 });
    }
    if (unsafe === "wrong-boot" || unsafe === "unknown-birth") {
      const receipt = JSON.parse(await Bun.file(ownerPath).text());
      if (unsafe === "wrong-boot") {
        receipt.bootId = "00000000-0000-0000-0000-000000000000";
      } else {
        receipt.birth = null;
      }
      await writeFile(ownerPath, JSON.stringify(receipt), { mode: 0o600 });
    }
    if (unsafe === "symlink-owner") {
      await rename(ownerPath, `${ownerPath}.old`);
      await symlink(`${ownerPath}.old`, ownerPath);
    }
    if (unsafe === "recovery-guard") {
      await mkdir(join(dirname(lock), "recovery.lock"), { mode: 0o700 });
    }
    await expect(saved.recoverInterruptedLock()).rejects.toThrow();
    expect(await readdir(dirname(lock))).toContain("mutation.lock");
    expect((await saved.loadCurrent()).pending?.operation).toBe("up");
  });
}

/**
 * Four fixture `git` processes, then two stores whose identity verifies the
 * linked worktree with the product's own `git` reads, and two activations. It
 * took 2-4 s on an idle host and more than Bun's 5 s default at load average
 * above 100 (HACK-1459).
 */
const LINKED_WORKTREE_BUDGET_MS = 30_000;
test(
  "real linked worktree verifies shared repository but keeps checkout instance/data namespace separate",
  async () => {
    const root = await fixture();
    const git = async (args: readonly string[]) => {
      const child = Bun.spawn(
        ownedFixtureCommand(["git", "-C", root, ...args]),
        {
          env: fixtureGitEnv(),
          stdin: "ignore",
          stdout: "ignore",
          stderr: "pipe",
        }
      );
      expect(await child.exited).toBe(0);
    };
    await git(["init", "-q"]);
    await git(["add", ".hack/hack.project.json"]);
    await git([
      "-c",
      "user.name=Fixture",
      "-c",
      "user.email=fixture@example.invalid",
      "commit",
      "-qm",
      "fixture",
    ]);
    const linkedRoot = join(dirname(root), "linked");
    await git(["worktree", "add", "-q", "-b", "feature", linkedRoot]);
    const primary = await store(root);
    const linked = await store(linkedRoot, "feature");
    expect(primary.identity.repositoryRoot).toBe(
      linked.identity.repositoryRoot
    );
    expect(primary.identity.checkoutRoot).not.toBe(
      linked.identity.checkoutRoot
    );
    expect(primary.identity.composeProject).not.toBe(
      linked.identity.composeProject
    );
    const primaryGeneration = await activate(primary);
    const linkedGeneration = await activate(linked);
    expect(primaryGeneration.composeFile).not.toBe(
      linkedGeneration.composeFile
    );
  },
  LINKED_WORKTREE_BUDGET_MS
);

test("orphan recovery guard with absent mutation lock blocks admission and explicit recovery", async () => {
  const root = await fixture();
  const owner = await store(root);
  await activate(owner);
  const guard = join(dirname(receiptPath(owner)), "recovery.lock");
  await mkdir(guard, { mode: 0o700 });
  await rejected(
    owner.withMutation(async () => {}),
    "E_NATIVE_COMPOSE_BUSY"
  );
  await rejected(owner.recoverInterruptedLock(), "E_NATIVE_COMPOSE_BUSY");
  const saved = await store(root, null, "saved");
  expect((await saved.loadCurrent()).generation).not.toBeNull();
  expect(await readdir(dirname(guard))).toContain("recovery.lock");
});

test("checkout configuration directory replacement refuses saved rebinding", async () => {
  const root = await fixture();
  const owner = await store(root);
  await activate(owner);
  const old = join(root, ".hack.old");
  await rename(join(root, ".hack"), old);
  await mkdirOwnedFixture(join(root, ".hack"));
  await rename(join(old, ".internal"), join(root, ".hack", ".internal"));
  await writeFile(join(root, ".hack", "hack.project.json"), "{}");
  await rejected(
    openNativeComposeGenerationStore({
      projectRoot: root,
      instance: null,
      mode: "saved",
    }),
    "E_NATIVE_COMPOSE_STATE"
  );
});

test("owner label cannot adopt a replaced store's retained namespace", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const reservation = mutation.reserveGeneration();
    const value = JSON.parse(document(reservation));
    value.volumes.data.labels["io.hack.native-config.owner"] = "b".repeat(32);
    await rejected(
      mutation.publish({
        reservation,
        composeJson: JSON.stringify(value),
        profiles: [],
        inputRevision: REVISION,
        assertFresh: async () => {},
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
  });
});

test("reserved workload discriminator accepts jobs without inferring readiness", async () => {
  const owner = await store(await fixture());
  const generation = await owner.withMutation(async (mutation) => {
    const reservation = mutation.reserveGeneration();
    const value = JSON.parse(document(reservation));
    value.services.app.labels["io.hack.native-config.workload"] = "job";
    return await mutation.publish({
      reservation,
      composeJson: JSON.stringify(value),
      profiles: [],
      inputRevision: REVISION,
      assertFresh: async () => {},
    });
  });
  await owner.withLease({
    generation,
    run: async (pinned) => {
      expect(await owner.readGenerationDocument(pinned)).toMatchObject({
        services: {
          app: { labels: { "io.hack.native-config.workload": "job" } },
        },
      });
    },
  });
  expect((await owner.loadCurrent()).generation).toBeNull();
});

test("private artifact ignore is created and rebinding refuses effects", async () => {
  const owner = await store(await fixture());
  const generation = await activate(owner);
  const ignore = join(dirname(dirname(receiptPath(owner))), ".gitignore");
  expect(await Bun.file(ignore).text()).toBe("*\n");
  await writeFile(ignore, "!x", { mode: 0o600 });
  await rejected(
    owner.withMutation((mutation) =>
      mutation.runEffect({
        generation,
        operation: "down",
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
      })
    ),
    "E_NATIVE_COMPOSE_STATE"
  );
});

test("ownership callback failure is redacted and leaves no engine intent", async () => {
  const owner = await store(await fixture());
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await rejected(
      mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {
          throw new Error("synthetic-secret");
        },
        effect: async () => ({ outcome: "complete", value: 0 }),
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
  });
  expect((await owner.loadCurrent()).pending).toBeNull();
});

for (const unsafe of [
  "primitive",
  "missing-label",
  "missing-workload",
  "unknown-workload",
  "duplicate-profile",
  "revision",
  "oversized",
] as const) {
  test(`publication rejects ${unsafe} before private generation files`, async () => {
    const owner = await store(await fixture());
    await owner.withMutation(async (mutation) => {
      const reservation = mutation.reserveGeneration();
      let composeJson = document(reservation);
      if (unsafe === "primitive") {
        composeJson = "null";
      }
      if (unsafe === "missing-label") {
        const value = JSON.parse(composeJson);
        value.services.app.labels["io.hack.native-config.instance"] = undefined;
        composeJson = JSON.stringify(value);
      }
      if (unsafe === "missing-workload" || unsafe === "unknown-workload") {
        const value = JSON.parse(composeJson);
        value.services.app.labels["io.hack.native-config.workload"] =
          unsafe === "missing-workload" ? undefined : "worker";
        composeJson = JSON.stringify(value);
      }
      if (unsafe === "oversized") {
        composeJson = document(reservation, "x".repeat(8 * 1024 * 1024));
      }
      await rejected(
        mutation.publish({
          reservation,
          composeJson,
          profiles: unsafe === "duplicate-profile" ? ["dev", "dev"] : [],
          inputRevision: unsafe === "revision" ? "invalid" : REVISION,
          assertFresh: async () => {},
        }),
        "E_NATIVE_COMPOSE_STATE"
      );
    });
    expect(
      await readdir(join(dirname(receiptPath(owner)), "generations"))
    ).toHaveLength(0);
  });
}

test.each([
  "before",
  "after",
] as const)("finite down %s has exact phase/pending/operation/generation binding and known17 keeps stop pending", async (phase) => {
  const owner = await store(await fixture());
  const generation = await activate(owner);
  const events: string[] = [];
  let captured: unknown;
  await owner.withMutation(async (mutation) => {
    const hook = {
      prepare: async () => async () => {
        captured = (await Bun.file(receiptPath(owner)).json()).beforeHooks;
        events.push(phase);
        return { outcome: "complete" as const, value: 17, ready: false };
      },
    };
    const result = await mutation.runEffect({
      generation,
      operation: "down",
      assertFresh: async () => {},
      assertOwned: async () => {},
      downHooks: { [phase]: hook },
      effect: async () => {
        events.push("engine");
        return { outcome: "complete", value: 0 };
      },
      beforeComplete: async () => {
        events.push("retire");
      },
    });
    expect(result).toEqual({ outcome: "uncertain", value: 17 });
  });
  const state = await owner.loadCurrent();
  expect(captured).toEqual({
    token: expect.stringMatching(/^[a-f0-9]{32}$/),
    phase: `down.${phase}`,
    pendingToken: state.pending?.token,
    generationId: generation.generationId,
    operation: "down",
  });
  expect(events).toEqual(phase === "before" ? ["before"] : ["engine", "after"]);
  expect(state).toMatchObject({ stopped: false, beforeHooksPending: false });
  expect(state.pending?.generationId).toBe(generation.generationId);
});

test.each([
  "before",
  "after",
] as const)("unknown down %s persists across decoding and explicit saved engine recovery without replay", async (phase) => {
  const root = await fixture();
  const owner = await store(root);
  const generation = await activate(owner);
  const hook = {
    prepare: async () => async () => ({
      outcome: "uncertain" as const,
      value: 130,
      ready: false,
    }),
  };
  await owner.withMutation(async (mutation) => {
    const result = await mutation.runEffect({
      generation,
      operation: "down",
      assertFresh: async () => {},
      assertOwned: async () => {},
      downHooks: { [phase]: hook },
      effect: async () => ({ outcome: "complete", value: 0 }),
    });
    expect(result.outcome).toBe("uncertain");
  });
  const intent = (await Bun.file(receiptPath(owner)).json()).beforeHooks;
  const saved = await store(root, null, "saved");
  let prepared = false;
  await saved.withMutation(async (mutation) => {
    await rejected(
      mutation.runEffect({
        generation: (await saved.loadPending()) ?? generation,
        operation: "down",
        assertFresh: async () => {},
        assertOwned: async () => {},
        recoverPending: true,
        downHooks: {
          before: {
            prepare: async () => {
              prepared = true;
              return async () => ({
                outcome: "complete",
                value: 0,
                ready: true,
              });
            },
          },
        },
        effect: async () => ({ outcome: "complete", value: 0 }),
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
    await rejected(
      mutation.runEffect({
        generation: (await saved.loadPending()) ?? generation,
        operation: "down",
        recoverPending: true,
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
        beforeComplete: async () => {
          if ((await saved.loadCurrent()).beforeHooksPending) {
            throw new Error("host uncertainty retained");
          }
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  expect(prepared).toBe(false);
  expect((await Bun.file(receiptPath(owner)).json()).beforeHooks).toEqual(
    intent
  );
  expect(await saved.loadCurrent()).toMatchObject({
    stopped: false,
    beforeHooksPending: true,
    hostHookPhase: `down.${phase}`,
  });
  expect((await saved.loadCurrent()).pending?.generationId).toBe(
    generation.generationId
  );
});

test.each([
  "pendingToken",
  "generationId",
  "operation",
] as const)("down hook completion refuses changed %s without clearing exact intent", async (field) => {
  const owner = await store(await fixture());
  const generation = await activate(owner);
  await owner.withMutation(async (mutation) => {
    await rejected(
      mutation.runEffect({
        generation,
        operation: "down",
        assertFresh: async () => {},
        assertOwned: async () => {},
        downHooks: {
          before: {
            prepare: async () => async () => {
              const receipt = await Bun.file(receiptPath(owner)).json();
              receipt.beforeHooks[field] =
                field === "operation" ? "up" : "e".repeat(32);
              await Bun.write(receiptPath(owner), JSON.stringify(receipt));
              return { outcome: "complete", value: 0, ready: true };
            },
          },
        },
        effect: async () => ({ outcome: "complete", value: 0 }),
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  if (field !== "operation") {
    expect((await owner.loadCurrent()).hostHookPhase).toBe("down.before");
    expect((await owner.loadCurrent()).pending?.generationId).toBe(
      generation.generationId
    );
  } else {
    await expect(owner.loadCurrent()).rejects.toThrow();
  }
});

test.each([
  "effect",
  "finalizer",
] as const)("hook-enabled down refuses a late host intent at the %s completion boundary", async (boundary) => {
  const owner = await store(await fixture());
  const generation = await activate(owner);
  const inject = async () => {
    const receipt = await Bun.file(receiptPath(owner)).json();
    receipt.beforeHooks = {
      token: "e".repeat(32),
      phase: "down.after",
      pendingToken: receipt.pending.token,
      generationId: generation.generationId,
      operation: "down",
    };
    await Bun.write(receiptPath(owner), JSON.stringify(receipt));
  };
  let finalized = false;
  await owner.withMutation(async (mutation) => {
    await rejected(
      mutation.runEffect({
        generation,
        operation: "down",
        assertFresh: async () => {},
        assertOwned: async () => {},
        downHooks: {},
        effect: async () => {
          if (boundary === "effect") {
            await inject();
          }
          return { outcome: "complete", value: 0 };
        },
        beforeComplete: async () => {
          finalized = true;
          await inject();
        },
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  expect(finalized).toBe(boundary === "finalizer");
  expect(await owner.loadCurrent()).toMatchObject({
    stopped: false,
    beforeHooksPending: true,
    hostHookPhase: "down.after",
  });
  expect((await owner.loadCurrent()).pending?.generationId).toBe(
    generation.generationId
  );
});

test.each([
  "up",
  "restart",
  "run",
] as const)("down callback admission refuses %s before prepare/effect", async (operation) => {
  const owner = await store(await fixture());
  const generation = await activate(owner);
  let calls = 0;
  await owner.withMutation(async (mutation) => {
    await rejected(
      mutation.runEffect({
        generation,
        operation,
        assertFresh: async () => {},
        assertOwned: async () => {},
        downHooks: {
          before: {
            prepare: async () => {
              calls++;
              return async () => ({
                outcome: "complete",
                value: 0,
                ready: true,
              });
            },
          },
        },
        effect: async () => {
          calls++;
          return { outcome: "complete", value: 0 };
        },
      }),
      "E_NATIVE_COMPOSE_STATE"
    );
  });
  expect(calls).toBe(0);
  expect((await owner.loadCurrent()).pending).toBeNull();
});

test("finite down callbacks refuse a saved generation that is no longer current", async () => {
  const owner = await store(await fixture());
  const old = await activate(owner);
  let prepared = false;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    await mutation.runEffect({
      generation,
      operation: "restart",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => ({ outcome: "complete", value: 0 }),
    });
    await rejected(
      mutation.runEffect({
        generation: old,
        operation: "down",
        assertFresh: async () => {},
        assertOwned: async () => {},
        downHooks: {
          before: {
            prepare: async () => {
              prepared = true;
              return async () => ({
                outcome: "complete",
                value: 0,
                ready: true,
              });
            },
          },
        },
        effect: async () => ({ outcome: "complete", value: 0 }),
      }),
      "E_NATIVE_COMPOSE_UNCERTAIN"
    );
  });
  expect(prepared).toBe(false);
  expect((await owner.loadCurrent()).pending).toBeNull();
  expect((await owner.loadCurrent()).generation?.generationId).not.toBe(
    old.generationId
  );
});

test.each([
  "ownership",
  "freshness",
] as const)("effect diagnostic reaches original pre-intent %s refusal without executing or journaling", async (boundary) => {
  const owner = await store(await fixture());
  let effects = 0;
  let ownershipChecks = 0;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    const before = await Bun.file(receiptPath(owner)).text();
    let caught: unknown;
    try {
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {
          if (boundary === "freshness") {
            throw new Error("private-fresh-canary");
          }
        },
        assertOwned: async () => {
          ownershipChecks += 1;
          throw new Error("private-owner-canary");
        },
        effect: async () => {
          effects += 1;
          return { outcome: "complete", value: 0 };
        },
      });
    } catch (error) {
      caught = error;
    }
    expect(caught).toMatchObject({
      code:
        boundary === "ownership"
          ? "E_NATIVE_COMPOSE_STATE"
          : "E_NATIVE_COMPOSE_STALE",
    });
    expect(nativeComposeEffectRefusal(caught)).toEqual({
      stage: boundary === "ownership" ? "effect-ownership" : "effect-freshness",
      reason: boundary === "ownership" ? "unclassified" : "private-stale",
    });
    expect(await Bun.file(receiptPath(owner)).text()).toBe(before);
    expect(JSON.stringify(nativeComposeEffectRefusal(caught))).not.toContain(
      "canary"
    );
  });
  expect(effects).toBe(0);
  expect(ownershipChecks).toBe(boundary === "ownership" ? 1 : 0);
});

test.each([
  "object",
  "primitive",
  "inner-issued",
] as const)("effect diagnostic retains first %s failure across uncertain translation and cleanup failure", async (kind) => {
  const owner = await store(await fixture());
  let effects = 0;
  let captures = 0;
  let entered = false;
  const original = new Error("private-original-canary");
  if (kind === "inner-issued") {
    retainNativeComposeEffectRefusal(original, {
      stage: "storage-enrollment",
      reason: "private-state",
    });
  }
  let caught: unknown;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    try {
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        captureStorage: () => {
          captures += 1;
          if (entered) {
            throw new Error("private-secondary-cleanup-canary");
          }
          return [];
        },
        effect: async () => {
          effects += 1;
          entered = true;
          return await Promise.reject(
            kind === "primitive" ? "private-primitive-canary" : original
          );
        },
      });
    } catch (error) {
      caught = error;
    }
  });
  expect(effects).toBe(1);
  expect(captures).toBeGreaterThan(1);
  expect(caught).toBeInstanceOf(NativeComposeGenerationError);
  expect(caught).toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
  expect(nativeComposeEffectRefusal(caught)).toEqual(
    kind === "inner-issued"
      ? { stage: "storage-enrollment", reason: "private-state" }
      : { stage: "effect-execution", reason: "unclassified" }
  );
  expect((await owner.loadCurrent()).pending).not.toBeNull();
  expect(await Bun.file(receiptPath(owner)).text()).not.toContain("canary");
  expect(JSON.stringify(nativeComposeEffectRefusal(caught))).not.toContain(
    "canary"
  );
});

test("effect diagnostic isolates overlapping and inactive calls from an entered action stage", async () => {
  const owner = await store(await fixture());
  let escaped: NativeComposeMutation | undefined;
  let savedGeneration: NativeComposeGeneration | undefined;
  await owner.withMutation(async (mutation) => {
    escaped = mutation;
    const generation = await publish(mutation);
    savedGeneration = generation;
    let release = () => {};
    let entered = () => {};
    const held = new Promise<void>((done) => {
      release = done;
    });
    const started = new Promise<void>((done) => {
      entered = done;
    });
    const first = mutation.runEffect({
      generation,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => {
        entered();
        await held;
        return { outcome: "complete", value: 0 };
      },
    });
    try {
      await started;
      let caught: unknown;
      try {
        await mutation.runEffect({
          generation,
          operation: "up",
          assertFresh: async () => {},
          assertOwned: async () => {},
          effect: async () => {
            throw new Error("Second effect must not execute");
          },
        });
      } catch (error) {
        caught = error;
      }
      expect(caught).toMatchObject({ code: "E_NATIVE_COMPOSE_BUSY" });
      expect(nativeComposeEffectRefusal(caught)).toEqual({
        stage: "effect-entry",
        reason: "private-busy",
      });
    } finally {
      release();
      await first;
    }
  });
  if (!(escaped && savedGeneration)) {
    throw new Error(
      "Expected retained callback only for inactive-call negative"
    );
  }
  let inactive: unknown;
  try {
    await escaped.runEffect({
      generation: savedGeneration,
      operation: "up",
      assertFresh: async () => {},
      assertOwned: async () => {},
      effect: async () => {
        throw new Error("Inactive effect must not execute");
      },
    });
  } catch (error) {
    inactive = error;
  }
  expect(inactive).toMatchObject({ code: "E_NATIVE_COMPOSE_STATE" });
  expect(nativeComposeEffectRefusal(inactive)).toEqual({
    stage: "effect-entry",
    reason: "private-state",
  });
});

test("effect diagnostic restores finalization after a successful nested witness guard", async () => {
  const owner = await store(await fixture());
  let completions = 0;
  let caught: unknown;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    try {
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
        beforeComplete: async () => {
          completions += 1;
          throw new Error("private-finalizer-canary");
        },
      });
    } catch (error) {
      caught = error;
    }
  });
  expect(completions).toBe(1);
  expect(caught).toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
  expect(nativeComposeEffectRefusal(caught)).toEqual({
    stage: "effect-finalization",
    reason: "unclassified",
  });
  expect((await owner.loadCurrent()).pending).not.toBeNull();
});

test.each([
  "prepare",
  "execute",
] as const)("effect diagnostic restores finalization for a bound hook %s refusal", async (boundary) => {
  const owner = await store(await fixture());
  const order: string[] = [];
  let caught: unknown;
  await owner.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    try {
      await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          order.push("effect");
          return { outcome: "complete", value: 0 };
        },
        afterHooks: {
          prepare: async () => {
            order.push("prepare");
            if (boundary === "prepare") {
              throw new Error("private-hook-prepare-canary");
            }
            return async () => {
              order.push("execute");
              throw new Error("private-hook-execute-canary");
            };
          },
        },
      });
    } catch (error) {
      caught = error;
    }
  });
  expect(order).toEqual(
    boundary === "prepare"
      ? ["effect", "prepare"]
      : ["effect", "prepare", "execute"]
  );
  expect(caught).toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
  expect(nativeComposeEffectRefusal(caught)).toEqual({
    stage: "effect-finalization",
    reason: "unclassified",
  });
  expect((await owner.loadCurrent()).pending).not.toBeNull();
});
