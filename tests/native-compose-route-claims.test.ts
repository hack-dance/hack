import { afterEach, expect, spyOn, test } from "bun:test";
import { createHash } from "node:crypto";
import * as fs from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  type NativeComposeRouteAttempt,
  type NativeComposeRouteBinding,
  type NativeComposeRouteClaims,
  type NativeComposeRouteOwner,
  openNativeComposeRouteClaims,
} from "../src/lib/native-compose-route-claims.ts";
import { waitForFileContent } from "./helpers/wait-for-file-content.ts";

const BARRIER_BUDGET_MS = 5000;
/**
 * Gap between creating the rollback barrier and writing its reference. It makes
 * the empty-file window happen on every run, so a case that waits for existence
 * alone and then kills the writer fails every time.
 */
const TORN_BARRIER_GAP_MS = 50;
const BINDING: NativeComposeRouteBinding = {
  engineId: "fixture-engine:1",
  proxyId: "a".repeat(64),
  networkId: "b".repeat(64),
};
const OWNER: NativeComposeRouteOwner = {
  composeProject: "hack-fixture-one",
  ownerToken: "1".repeat(32),
};
const OTHER: NativeComposeRouteOwner = {
  composeProject: "hack-fixture-two",
  ownerToken: "2".repeat(32),
};
const HOST = "app.fixture.hack.local";
const GENERATION = "c".repeat(32);
const roots: string[] = [];
const stores: NativeComposeRouteClaims[] = [];
const children: Bun.Subprocess<"ignore", "pipe", "pipe">[] = [];
afterEach(async () => {
  for (const child of children.splice(0)) {
    if (child.exitCode === null) {
      child.kill("SIGKILL");
    }
    await child.exited;
  }
  await Promise.all(stores.splice(0).map((store) => store.close()));
  await Promise.all(
    roots.splice(0).map((root) => fs.rm(root, { recursive: true, force: true }))
  );
});
function hash(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}
async function fixture(): Promise<string> {
  const root = await fs.realpath(
    await fs.mkdtemp(join(tmpdir(), "native-route-claims-"))
  );
  roots.push(root);
  // Existing Hack home can be 0755. The new route state must still be private.
  await fs.chmod(root, 0o755);
  return root;
}
async function store(root: string, owner = OWNER, binding = BINDING) {
  const result = await openNativeComposeRouteClaims({
    root: join(root, "compose-routing"),
    owner,
    binding,
  });
  stores.push(result);
  return result;
}
function namespace(root: string, binding = BINDING) {
  return join(root, "compose-routing", hash(binding.engineId));
}
function claimPath(root: string, hostname = HOST) {
  return join(namespace(root), "claims", `${hash(hostname)}.json`);
}
function ownerPath(root: string, owner = OWNER) {
  return join(namespace(root), "owners", hash(JSON.stringify(owner)));
}
function attemptPath(
  root: string,
  attempt: NativeComposeRouteAttempt,
  owner = OWNER
) {
  return join(ownerPath(root, owner), "attempts", attempt.reference.attemptId);
}
async function acquire(result: NativeComposeRouteClaims, names = [HOST]) {
  return await result.acquire({
    hostnames: names,
    generationIdentity: GENERATION,
  });
}
async function complete(
  result: NativeComposeRouteClaims,
  attempt: NativeComposeRouteAttempt
) {
  await result.markEffectsPossible(attempt);
  await result.complete({ attempt, assertTransition: async () => {} });
}
/** A barrier only: a case that reads the file uses waitForFileContent. */
async function waitForFile(path: string) {
  const deadline = performance.now() + BARRIER_BUDGET_MS;
  while (!(await Bun.file(path).exists())) {
    if (performance.now() >= deadline) {
      throw new Error("fixture barrier timed out");
    }
    await Bun.sleep(10);
  }
}
function spawn(source: string) {
  const child = Bun.spawn([process.execPath, "--no-env-file", "-e", source], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  children.push(child);
  return child;
}

test("claims are private complete files and exact immutable references reopen", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result, ["z.fixture.hack.local", HOST, HOST]);
  expect(attempt.hostnames).toEqual([HOST, "z.fixture.hack.local"]);
  const info = await fs.lstat(claimPath(root));
  expect(info.mode & 0o777).toBe(0o600);
  expect(info.nlink).toBe(1);
  expect((await fs.lstat(join(root, "compose-routing"))).mode & 0o777).toBe(
    0o700
  );
  expect((await fs.lstat(root)).mode & 0o777).toBe(0o755);
  const reserved = await Bun.file(
    join(attemptPath(root, attempt), "reserved.json")
  ).json();
  expect(reserved.entries[0].anchor.ino).toBe(info.ino);
  expect(reserved.entries[0].anchor.hash).toBe(
    hash(await Bun.file(claimPath(root)).text())
  );
  expect(await (await store(root)).reopen(attempt.reference)).toEqual(attempt);
  expect(
    (await Bun.file(claimPath(root)).text()).includes("generationIdentity")
  ).toBe(false);
});

test("same-owner restart adopts only the pinned claim and keeps old/new union until verified release", async () => {
  const root = await fixture();
  const result = await store(root);
  const first = await acquire(result);
  await complete(result, first);
  const original = await fs.lstat(claimPath(root));
  const second = await result.acquire({
    hostnames: [HOST, "new.fixture.hack.local"],
    generationIdentity: "d".repeat(32),
  });
  expect((await fs.lstat(claimPath(root))).ino).toBe(original.ino);
  await complete(result, second);
  let proved: readonly string[] = [];
  await result.release({
    keepHostnames: ["new.fixture.hack.local"],
    assertAbsent: async (selection) => {
      proved = selection.hostnames;
    },
  });
  expect(proved).toEqual([HOST]);
  expect(await Bun.file(claimPath(root)).exists()).toBe(false);
  expect(
    await Bun.file(claimPath(root, "new.fixture.hack.local")).exists()
  ).toBe(true);
  expect((await result.reopen(first.reference)).phase).toBe("complete");
});

test("foreign same-origin collision refuses before caller effect and preserves owner", async () => {
  const root = await fixture();
  const winner = await store(root);
  const attempt = await acquire(winner);
  const original = await Bun.file(claimPath(root)).text();
  const loser = await store(root, OTHER);
  let effects = 0;
  await expect(
    (async () => {
      await acquire(loser);
      effects += 1;
    })()
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_CONFLICT" });
  expect(effects).toBe(0);
  expect(await Bun.file(claimPath(root)).text()).toBe(original);
  expect(await winner.reopen(attempt.reference)).toEqual(attempt);
});

test("retained stopped recovery marks only exact referenced uncertainty and keeps its hostname claimed", async () => {
  const root = await fixture(),
    result = await store(root),
    attempt = await acquire(result);
  const original = await Bun.file(claimPath(root)).text();
  await result.markEffectsPossible(attempt);
  await result.recoverRetainedStopped({
    references: [attempt.reference],
    assertStopped: async (selection) => {
      expect(selection).toEqual({
        hostnames: [HOST],
        binding: BINDING,
        owner: OWNER,
      });
    },
  });
  expect((await result.reopen(attempt.reference)).phase).toBe("stopped");
  expect(await Bun.file(claimPath(root)).text()).toBe(original);
  await result.assertHeld(attempt.reference);
  await expect(acquire(await store(root, OTHER))).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_ROUTE_CONFLICT",
  });
  await expect(
    result.complete({ attempt, assertTransition: async () => {} })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
});
test("retained handoff refuses unknown children and failed restored-source proof without releasing a claim", async () => {
  const root = await fixture(),
    result = await store(root),
    attempt = await acquire(result);
  await result.markEffectsPossible(attempt);
  let callbacks = 0;
  await expect(
    result.releaseRetained({
      assertStoppedAndRestored: async () => {
        callbacks++;
      },
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  expect(callbacks).toBe(0);
  const bytes = await Bun.file(claimPath(root)).text();
  await expect(
    result.recoverRetainedStopped({
      references: [],
      assertStopped: async () => {},
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  await expect(
    result.recoverRetainedStopped({
      references: [attempt.reference],
      assertStopped: async () => {
        throw new Error("synthetic stopped proof refused");
      },
    })
  ).rejects.toThrow();
  expect((await result.reopen(attempt.reference)).phase).toBe("armed");
  expect(await Bun.file(claimPath(root)).text()).toBe(bytes);
  await result.recoverRetainedStopped({
    references: [attempt.reference],
    assertStopped: async () => {},
  });
  await expect(
    result.releaseRetained({
      assertStoppedAndRestored: async () => {
        throw new Error("synthetic restored source refused");
      },
    })
  ).rejects.toThrow();
  expect(await Bun.file(claimPath(root)).text()).toBe(bytes);
});
test("retained rollback handoff is exact, revalidates claim incarnation and is resumable after removal", async () => {
  const root = await fixture(),
    result = await store(root),
    attempt = await acquire(result);
  await complete(result, attempt);
  const bytes = await fs.readFile(claimPath(root));
  await expect(
    result.releaseRetained({
      assertStoppedAndRestored: async () => {
        await fs.rename(claimPath(root), `${claimPath(root)}.original`);
        await fs.writeFile(claimPath(root), bytes, { mode: 0o600 });
      },
    })
  ).rejects.toThrow();
  await fs.unlink(claimPath(root));
  await fs.rename(`${claimPath(root)}.original`, claimPath(root));
  const callbacks: (readonly string[])[] = [];
  await result.releaseRetained({
    assertStoppedAndRestored: async (selection) => {
      callbacks.push(selection.hostnames);
    },
  });
  expect(await Bun.file(claimPath(root)).exists()).toBe(false);
  await result.releaseRetained({
    assertStoppedAndRestored: async (selection) => {
      callbacks.push(selection.hostnames);
    },
  });
  expect(callbacks).toEqual([[HOST], []]);
  await expect(result.assertHeld(attempt.reference)).rejects.toThrow();
  expect((await result.reopen(attempt.reference)).reference).toEqual(
    attempt.reference
  );
});

test("real simultaneous independent processes have exactly one hostname winner and effect", async () => {
  const root = await fixture();
  const module = new URL(
    "../src/lib/native-compose-route-claims.ts",
    import.meta.url
  ).href;
  const launched = [OWNER, OTHER].map((owner, index) =>
    spawn(`
    import {openNativeComposeRouteClaims} from ${JSON.stringify(module)};
    const root = ${JSON.stringify(root)};
    const index = ${index};
    const store = await openNativeComposeRouteClaims({ root: root + "/compose-routing", binding: ${JSON.stringify(BINDING)}, owner: ${JSON.stringify(owner)} });
    await Bun.write(root + "/ready-" + index, "ready");
    while (!await Bun.file(root + "/go").exists()) await Bun.sleep(5);
    try {
      const attempt = await store.acquire({hostnames: [${JSON.stringify(HOST)}], generationIdentity: ${JSON.stringify(GENERATION)}});
      await store.markEffectsPossible(attempt);
      await Bun.write(root + "/effect-" + index, "owned synthetic effect");
      await store.complete({attempt, assertTransition: async () => {}});
      console.log("winner");
    } catch (error) { console.log("refused"); }
    await store.close();
  `)
  );
  await Promise.all(
    [0, 1].map((index) => waitForFile(join(root, `ready-${index}`)))
  );
  await Bun.write(join(root, "go"), "go");
  const outputs = await Promise.all(
    launched.map(async (child) => {
      const [out, err, code] = await Promise.all([
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
        child.exited,
      ]);
      expect(code).toBe(0);
      expect(err).toBe("");
      return out.trim();
    })
  );
  expect(outputs.sort()).toEqual(["refused", "winner"]);
  const effects = await Promise.all(
    [0, 1].map((index) => Bun.file(join(root, `effect-${index}`)).exists())
  );
  expect(effects.filter(Boolean)).toHaveLength(1);
  expect((await fs.lstat(claimPath(root))).nlink).toBe(1);
}, 10_000);

test("sorted partial publication rolls back only newly proven claims and leaves adopted claims", async () => {
  const root = await fixture();
  const result = await store(root);
  const old = await acquire(result, ["a.fixture.hack.local"]);
  await complete(result, old);
  const before = await Bun.file(claimPath(root, "a.fixture.hack.local")).text();
  const original = fs.link;
  const order: string[] = [];
  const spy = spyOn(fs, "link").mockImplementation(async (from, to) => {
    order.push(String(to));
    if (String(to) === claimPath(root, "z.fixture.hack.local")) {
      throw new Error("synthetic private failure");
    }
    return await original(from, to);
  });
  try {
    await expect(
      acquire(result, [
        "z.fixture.hack.local",
        "m.fixture.hack.local",
        "a.fixture.hack.local",
      ])
    ).rejects.toThrow("values omitted");
  } finally {
    spy.mockRestore();
  }
  expect(order.indexOf(claimPath(root, "m.fixture.hack.local"))).toBeLessThan(
    order.indexOf(claimPath(root, "z.fixture.hack.local"))
  );
  expect(await Bun.file(claimPath(root, "m.fixture.hack.local")).exists()).toBe(
    false
  );
  expect(await Bun.file(claimPath(root, "z.fixture.hack.local")).exists()).toBe(
    false
  );
  expect(await Bun.file(claimPath(root, "a.fixture.hack.local")).text()).toBe(
    before
  );
  expect((await acquire(result, ["fresh.fixture.hack.local"])).phase).toBe(
    "reserved"
  );
});

test("claim publication completed before reservation can be adopted after interruption", async () => {
  const root = await fixture();
  const result = await store(root);
  const original = fs.link;
  const spy = spyOn(fs, "link").mockImplementation(async (from, to) => {
    if (String(to).endsWith("/reserved.json")) {
      throw new Error("injected before reservation");
    }
    return await original(from, to);
  });
  try {
    await expect(acquire(result)).rejects.toThrow();
  } finally {
    spy.mockRestore();
  }
  // The handled failure rolls new claims back. An actual abrupt kill would retain
  // intent+claim; simulate that exact durable prefix using the original intent.
  const attempts = await fs.readdir(join(ownerPath(root), "attempts"));
  const intent = await Bun.file(
    join(ownerPath(root), "attempts", attempts[0] ?? "", "intent.json")
  ).json();
  await fs.rm(join(ownerPath(root), "releases"), { recursive: true });
  await fs.mkdir(join(ownerPath(root), "releases"), { mode: 0o700 });
  await fs.unlink(
    join(ownerPath(root), "attempts", attempts[0] ?? "", "aborted.json")
  );
  await fs.writeFile(claimPath(root), JSON.stringify(intent.claims[0]), {
    mode: 0o600,
  });
  await result.close();
  const reopened = await store(root);
  expect((await acquire(reopened)).phase).toBe("reserved");
});

test("explicit unarmed rollback removes only new claims, persists abort and keeps adopted current names", async () => {
  const root = await fixture();
  const result = await store(root);
  const current = await acquire(result);
  await complete(result, current);
  const before = await Bun.file(claimPath(root)).text();
  const next = await acquire(result, [HOST, "new.fixture.hack.local"]);
  await result.rollback(next);
  expect(await Bun.file(claimPath(root)).text()).toBe(before);
  expect(
    await Bun.file(claimPath(root, "new.fixture.hack.local")).exists()
  ).toBe(false);
  expect((await result.reopen(next.reference)).phase).toBe("aborted");
  await expect(result.markEffectsPossible(next)).rejects.toThrow(
    "values omitted"
  );
  await expect(result.rollback(next)).rejects.toThrow("values omitted");
});

test("rollback refuses reopened or armed attempts and preserves their claims", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  const saved = await result.reopen(attempt.reference);
  await expect(result.rollback(saved)).rejects.toThrow("values omitted");
  await result.markEffectsPossible(attempt);
  await expect(result.rollback(attempt)).rejects.toThrow("values omitted");
  expect(await Bun.file(claimPath(root)).exists()).toBe(true);
});

test("binding property order does not create a new namespace or prevent legitimate reopen", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  const reordered = await store(root, OWNER, {
    networkId: BINDING.networkId,
    engineId: BINDING.engineId,
    proxyId: BINDING.proxyId,
  });
  expect(await reordered.reopen(attempt.reference)).toEqual(attempt);
});

test("reset owner nonce for same Compose instance cannot adopt previous claims", async () => {
  const root = await fixture();
  await acquire(await store(root));
  const reset = await store(root, { ...OWNER, ownerToken: "f".repeat(32) });
  await expect(acquire(reset)).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_ROUTE_CONFLICT",
  });
});

test("live reference retarget cannot complete or release a reopened unknown armed attempt", async () => {
  const root = await fixture();
  const original = await store(root);
  const unknown = await acquire(original);
  await original.markEffectsPossible(unknown);
  const reopened = await store(root);
  const fresh = await acquire(reopened, [HOST, "fresh.fixture.hack.local"]);
  Reflect.set(fresh, "reference", unknown.reference);
  let proofCalls = 0;
  await expect(
    reopened.complete({
      attempt: fresh,
      assertTransition: async () => {
        proofCalls += 1;
      },
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  expect(proofCalls).toBe(0);
  expect((await reopened.reopen(unknown.reference)).phase).toBe("armed");
  await expect(
    reopened.release({
      assertAbsent: async () => {
        proofCalls += 1;
      },
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  expect(proofCalls).toBe(0);
  expect(await Bun.file(claimPath(root)).exists()).toBe(true);
});

test("operation options are captured before await and issued attempts are deeply immutable", async () => {
  const root = await fixture();
  const result = await store(root);
  const options = { hostnames: [HOST], generationIdentity: GENERATION };
  const pending = result.acquire(options);
  options.generationIdentity = "d".repeat(32);
  options.hostnames.push("late.fixture.hack.local");
  const attempt = await pending;
  expect(attempt.reference.generationIdentity).toBe(GENERATION);
  expect(attempt.hostnames).toEqual([HOST]);
  expect(Object.isFrozen(attempt)).toBe(true);
  expect(Object.isFrozen(attempt.reference)).toBe(true);
  expect(Object.isFrozen(attempt.reference.intent)).toBe(true);
  expect(Object.isFrozen(attempt.reference.reservation)).toBe(true);
  expect(Object.isFrozen(attempt.hostnames)).toBe(true);
  await result.markEffectsPossible(attempt);
  let first = 0;
  let replacement = 0;
  const completion = {
    attempt,
    assertTransition: async () => {
      first += 1;
    },
  };
  const completing = result.complete(completion);
  completion.assertTransition = async () => {
    replacement += 1;
  };
  await completing;
  expect(first).toBe(1);
  expect(replacement).toBe(0);
  const release = {
    assertAbsent: async () => {
      first += 1;
    },
  };
  const releasing = result.release(release);
  release.assertAbsent = async () => {
    replacement += 1;
  };
  await releasing;
  expect(first).toBe(2);
  expect(replacement).toBe(0);
});

test("invalid runtime binding/owner shapes stay inside the fixed redacted refusal boundary", async () => {
  const root = await fixture();
  for (const value of [
    { root: join(root, "compose-routing"), owner: OWNER, binding: null },
    { root: join(root, "compose-routing"), owner: null, binding: BINDING },
    {
      root: join(root, "compose-routing"),
      owner: OWNER,
      binding: { ...BINDING, secret: "synthetic-private-canary" },
    },
  ]) {
    await expect(
      Reflect.apply(openNativeComposeRouteClaims, undefined, [value])
    ).rejects.toMatchObject({
      name: "NativeComposeRouteClaimError",
      code: "E_NATIVE_COMPOSE_ROUTE_STATE",
    });
  }
});

test("interrupted deletion intent refuses replacement of the original claim inode before fresh proof", async () => {
  const root = await fixture();
  const result = await store(root);
  await complete(result, await acquire(result));
  const original = fs.unlink;
  const spy = spyOn(fs, "unlink").mockImplementation(async (path) => {
    if (String(path) === claimPath(root)) {
      throw new Error("interrupted exact unlink");
    }
    return await original(path);
  });
  try {
    await expect(
      result.release({ assertAbsent: async () => {} })
    ).rejects.toThrow();
  } finally {
    spy.mockRestore();
  }
  const text = await Bun.file(claimPath(root)).text();
  await fs.rename(claimPath(root), `${claimPath(root)}.old`);
  await fs.writeFile(claimPath(root), text, { mode: 0o600 });
  let proofs = 0;
  await expect(
    result.release({
      assertAbsent: async () => {
        proofs += 1;
      },
    })
  ).rejects.toThrow("values omitted");
  expect(proofs).toBe(0);
  expect(await Bun.file(claimPath(root)).text()).toBe(text);
});

test("interrupted rollback before deletion-intent publication never hides its exact new claims", async () => {
  const root = await fixture();
  const current = await store(root);
  await complete(current, await acquire(current));
  const old = await Bun.file(claimPath(root)).text();
  const foreignHost = "foreign.fixture.hack.local";
  await acquire(await store(root, OTHER), [foreignHost]);
  const foreign = await Bun.file(claimPath(root, foreignHost)).text();
  const newHost = "new.fixture.hack.local";
  const module = new URL(
    "../src/lib/native-compose-route-claims.ts",
    import.meta.url
  ).href;
  const child = spawn(`
    import {spyOn} from "bun:test";
    import {writeFileSync} from "node:fs";
    import * as fs from "node:fs/promises";
    import {openNativeComposeRouteClaims} from ${JSON.stringify(module)};
    const root = ${JSON.stringify(root)};
    const store = await openNativeComposeRouteClaims({root: root + "/compose-routing", binding: ${JSON.stringify(BINDING)}, owner: ${JSON.stringify(OWNER)}});
    const attempt = await store.acquire({hostnames:[${JSON.stringify(HOST)},${JSON.stringify(newHost)}], generationIdentity:${JSON.stringify(GENERATION)}});
    const original = fs.open;
    spyOn(fs, "open").mockImplementation(async (...args) => {
      if (String(args[0]).includes("/releases/") && String(args[0]).endsWith(".tmp")) {
        writeFileSync(root + "/rollback-barrier", "");
        await Bun.sleep(${TORN_BARRIER_GAP_MS});
        await Bun.write(root + "/rollback-barrier", JSON.stringify(attempt.reference));
        await Bun.sleep(60_000);
      }
      return await original(...args);
    });
    await store.rollback(attempt);
  `);
  const reference = await waitForFileContent({
    path: join(root, "rollback-barrier"),
    budgetMs: BARRIER_BUDGET_MS,
    what: "rollback barrier",
    complete: (text) => {
      try {
        return JSON.parse(text) as NativeComposeRouteAttempt["reference"];
      } catch {
        return undefined;
      }
    },
  });
  child.kill("SIGKILL");
  await child.exited;
  const reopened = await store(root);
  const saved = await reopened.reopen(reference);
  expect(["reserved", "aborted"]).toContain(saved.phase);
  let observed: readonly string[] = [];
  await reopened.release({
    keepHostnames: [HOST],
    assertAbsent: async ({ hostnames }) => {
      observed = hostnames;
    },
  });
  expect(observed).toEqual([newHost]);
  expect(await Bun.file(claimPath(root, newHost)).exists()).toBe(false);
  expect(await Bun.file(claimPath(root)).text()).toBe(old);
  expect(await Bun.file(claimPath(root, foreignHost)).text()).toBe(foreign);
}, 10_000);

test("armed interrupted process retains claims; reopened snapshot cannot clear it", async () => {
  const root = await fixture();
  const module = new URL(
    "../src/lib/native-compose-route-claims.ts",
    import.meta.url
  ).href;
  const child = spawn(`
    import {rename} from "node:fs/promises";
    import {openNativeComposeRouteClaims} from ${JSON.stringify(module)};
    const root = ${JSON.stringify(root)};
    const store = await openNativeComposeRouteClaims({root: root + "/compose-routing", binding: ${JSON.stringify(BINDING)}, owner: ${JSON.stringify(OWNER)}});
    const attempt = await store.acquire({hostnames:[${JSON.stringify(HOST)}], generationIdentity:${JSON.stringify(GENERATION)}});
    await store.markEffectsPossible(attempt);
    await Bun.write(root + "/attempt-pending", JSON.stringify(attempt.reference));
    await rename(root + "/attempt-pending", root + "/attempt");
    await Bun.sleep(60_000);
  `);
  await waitForFile(join(root, "attempt"));
  child.kill("SIGKILL");
  await child.exited;
  const reopened = await store(root);
  const attempt = await reopened.reopen(
    await Bun.file(join(root, "attempt")).json()
  );
  expect(attempt.phase).toBe("armed");
  let proofCalls = 0;
  await expect(
    reopened.complete({
      attempt,
      assertTransition: async () => {
        proofCalls += 1;
      },
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  await expect(
    reopened.release({
      assertAbsent: async () => {
        proofCalls += 1;
      },
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  expect(proofCalls).toBe(0);
  expect(await Bun.file(claimPath(root)).exists()).toBe(true);
  await expect(acquire(await store(root, OTHER))).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_ROUTE_CONFLICT",
  });
}, 10_000);

test("explicit retained attempt survives new flows and cannot be overridden by an absence callback", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await result.markEffectsPossible(attempt);
  await result.retain(attempt);
  const reopened = await store(root);
  expect((await reopened.reopen(attempt.reference)).phase).toBe("retained");
  const next = await acquire(reopened, [HOST, "new.fixture.hack.local"]);
  await expect(reopened.markEffectsPossible(next)).rejects.toMatchObject({
    code: "E_NATIVE_COMPOSE_ROUTE_RETAINED",
  });
  await expect(
    reopened.release({ assertAbsent: async () => {} })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  expect(await Bun.file(claimPath(root)).exists()).toBe(true);
  expect(
    await Bun.file(claimPath(root, "new.fixture.hack.local")).exists()
  ).toBe(true);
});

test.each([
  "armed",
  "retained",
] as const)("explicit verified stop recovers an anchored %s attempt without startup completion authority", async (phase) => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await result.markEffectsPossible(attempt);
  if (phase === "retained") {
    await result.retain(attempt);
  }
  const reopened = await store(root);
  const foreign = await store(root, OTHER);
  const otherHost = "other.fixture.hack.local";
  const other = await acquire(foreign, [otherHost]);
  const canary = await Bun.file(claimPath(root, otherHost)).text();
  let proofs = 0;
  await reopened.recoverStopped({
    references: [attempt.reference],
    assertAbsent: async (observed) => {
      expect(observed).toEqual({
        binding: BINDING,
        owner: OWNER,
        hostnames: [HOST],
      });
      expect((await reopened.reopen(attempt.reference)).phase).toBe(phase);
      expect(await Bun.file(claimPath(root)).exists()).toBe(true);
      proofs += 1;
    },
  });
  expect(proofs).toBe(1);
  expect((await reopened.reopen(attempt.reference)).phase).toBe("stopped");
  expect(await Bun.file(claimPath(root)).exists()).toBe(false);
  expect(await Bun.file(claimPath(root, otherHost)).text()).toBe(canary);
  await expect(
    reopened.complete({ attempt, assertTransition: async () => {} })
  ).rejects.toThrow();
  const replacement = await acquire(foreign);
  await foreign.rollback(replacement);
  const restart = await acquire(reopened);
  await reopened.markEffectsPossible(restart);
  await reopened.retain(restart);
  await foreign.rollback(other);
});

test.each([
  "missing-reference",
  "failed-proof",
  "journal-drift",
] as const)("verified stop recovery refuses %s without retiring uncertain claims", async (failure) => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await result.markEffectsPossible(attempt);
  let proofs = 0;
  await expect(
    result.recoverStopped({
      references: failure === "missing-reference" ? [] : [attempt.reference],
      assertAbsent: async () => {
        proofs += 1;
        if (failure === "failed-proof") {
          throw new Error("private-recovery-proof-canary");
        }
        if (failure === "journal-drift") {
          await result.retain(attempt);
        }
      },
    })
  ).rejects.toThrow("values omitted");
  expect(proofs).toBe(failure === "missing-reference" ? 0 : 1);
  expect(await Bun.file(claimPath(root)).exists()).toBe(true);
  expect(
    await Bun.file(join(attemptPath(root, attempt), "stopped.json")).exists()
  ).toBe(false);
  await expect(acquire(await store(root, OTHER))).rejects.toThrow();
});

test("normal verified release touches only this owner; other claim and network canary survive", async () => {
  const root = await fixture();
  const one = await store(root);
  const two = await store(root, OTHER);
  await complete(one, await acquire(one));
  const otherHost = "other.fixture.hack.local";
  await complete(two, await acquire(two, [otherHost]));
  const otherBefore = await Bun.file(claimPath(root, otherHost)).text();
  const canary = join(root, "network-canary");
  await Bun.write(canary, "network unchanged");
  let proof = false;
  await one.release({
    assertAbsent: async ({ binding, owner, hostnames }) => {
      expect(binding).toEqual(BINDING);
      expect(owner).toEqual(OWNER);
      expect(hostnames).toEqual([HOST]);
      proof = true;
    },
  });
  expect(proof).toBe(true);
  expect(await Bun.file(claimPath(root)).exists()).toBe(false);
  expect(await Bun.file(claimPath(root, otherHost)).text()).toBe(otherBefore);
  expect(await Bun.file(canary).text()).toBe("network unchanged");
  const replacement = await acquire(two);
  expect(replacement.phase).toBe("reserved");
  expect(
    (
      await one.reopen(
        (
          await acquire(one, ["another.fixture.hack.local"])
        ).reference
      )
    ).phase
  ).toBe("reserved");
});

test("failed absence proof retains every claim and does not publish deletion intent", async () => {
  const root = await fixture();
  const result = await store(root);
  await complete(result, await acquire(result));
  await expect(
    result.release({
      assertAbsent: async () => {
        throw new Error("stopped container is still present");
      },
    })
  ).rejects.toThrow("values omitted");
  expect(await Bun.file(claimPath(root)).exists()).toBe(true);
  expect(await fs.readdir(join(ownerPath(root), "releases"))).toEqual([]);
});

test("non-retiring absence proof keeps the completed journal and exact claim inode", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await complete(result, attempt);
  const path = claimPath(root);
  const before = await fs.lstat(path);
  const text = await Bun.file(path).text();
  const journal = await fs.readdir(attemptPath(root, attempt));
  let proofs = 0;
  await result.verifyAbsent({
    references: [attempt.reference],
    assertAbsent: async (selection) => {
      expect(selection).toEqual({
        binding: BINDING,
        owner: OWNER,
        hostnames: [HOST],
      });
      proofs += 1;
    },
  });
  expect(proofs).toBe(1);
  expect((await fs.lstat(path)).ino).toBe(before.ino);
  expect(await Bun.file(path).text()).toBe(text);
  expect(await fs.readdir(attemptPath(root, attempt))).toEqual(journal);
  expect(await fs.readdir(join(ownerPath(root), "releases"))).toEqual([]);
  expect((await result.reopen(attempt.reference)).phase).toBe("complete");
});

test.each([
  "armed",
  "retained",
] as const)("non-retiring absence refuses anchored %s uncertainty before proof or journal writes", async (phase) => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await result.markEffectsPossible(attempt);
  if (phase === "retained") {
    await result.retain(attempt);
  }
  const journal = await fs.readdir(attemptPath(root, attempt));
  const claim = await Bun.file(claimPath(root)).text();
  let proofs = 0;
  await expect(
    result.verifyAbsent({
      references: [attempt.reference],
      assertAbsent: async () => {
        proofs += 1;
      },
    })
  ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_ROUTE_RETAINED" });
  expect(proofs).toBe(0);
  expect(await fs.readdir(attemptPath(root, attempt))).toEqual(journal);
  expect(await fs.readdir(join(ownerPath(root), "releases"))).toEqual([]);
  expect(await Bun.file(claimPath(root)).text()).toBe(claim);
  expect((await result.reopen(attempt.reference)).phase).toBe(phase);
});

test.each([
  "wrong-reference",
  "journal-drift",
] as const)("non-retiring absence refuses %s and retains claims", async (failure) => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await complete(result, attempt);
  const before = await Bun.file(claimPath(root)).text();
  let proofs = 0;
  await expect(
    result.verifyAbsent({
      references: [
        failure === "wrong-reference"
          ? { ...attempt.reference, generationIdentity: "e".repeat(32) }
          : attempt.reference,
      ],
      assertAbsent: async () => {
        proofs += 1;
        await acquire(result, ["drift.fixture.hack.local"]);
      },
    })
  ).rejects.toThrow("values omitted");
  expect(proofs).toBe(failure === "wrong-reference" ? 0 : 1);
  expect(await Bun.file(claimPath(root)).text()).toBe(before);
  expect(await fs.readdir(join(ownerPath(root), "releases"))).toEqual([]);
  expect(
    await Bun.file(join(attemptPath(root, attempt), "stopped.json")).exists()
  ).toBe(false);
});

for (const change of [
  "inode",
  "symlink",
  "hardlink",
  "mode",
  "malformed",
  "growth",
] as const) {
  test(`saved claim ${change} refuses before effect or deletion proof`, async () => {
    const root = await fixture();
    const result = await store(root);
    const attempt = await acquire(result);
    const path = claimPath(root);
    const text = await Bun.file(path).text();
    if (change === "inode") {
      // Retain the original inode so immediate filesystem reuse cannot make
      // this replacement indistinguishable from the saved file identity.
      const original = join(root, "original-claim.json");
      await fs.rename(path, original);
      await fs.writeFile(path, text, { mode: 0o600 });
      expect((await fs.stat(path)).ino).not.toBe((await fs.stat(original)).ino);
    }
    if (change === "symlink") {
      await fs.rename(path, `${path}.old`);
      await fs.symlink(`${path}.old`, path);
    }
    if (change === "hardlink") {
      await fs.link(path, `${path}.extra`);
    }
    if (change === "mode") {
      await fs.chmod(path, 0o644);
    }
    if (change === "malformed") {
      await fs.writeFile(path, "{synthetic-private-canary");
    }
    if (change === "growth") {
      await fs.writeFile(path, "x".repeat(65 * 1024));
    }
    let proofs = 0;
    await expect(result.reopen(attempt.reference)).rejects.toThrow(
      "values omitted"
    );
    await expect(
      result.complete({
        attempt,
        assertTransition: async () => {
          proofs += 1;
        },
      })
    ).rejects.toThrow("values omitted");
    await expect(
      result.release({
        assertAbsent: async () => {
          proofs += 1;
        },
      })
    ).rejects.toThrow("values omitted");
    expect(proofs).toBe(0);
    expect(await fs.lstat(path)).toBeDefined();
  });
}

test("growth during descriptor read refuses despite original reported file size", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  const original = fs.open;
  const spy = spyOn(fs, "open").mockImplementation(async (...args) => {
    const handle = await original(...args);
    if (String(args[0]) === claimPath(root)) {
      const read = handle.read.bind(handle);
      handle.read = async (...readArgs: Parameters<typeof handle.read>) => {
        await fs.appendFile(claimPath(root), " ");
        return await read(...readArgs);
      };
    }
    return handle;
  });
  try {
    await expect(result.reopen(attempt.reference)).rejects.toThrow(
      "values omitted"
    );
  } finally {
    spy.mockRestore();
  }
});

for (const field of ["proxyId", "networkId"] as const) {
  test(`ingress ${field} replacement keeps stable engine namespace and refuses adoption`, async () => {
    const root = await fixture();
    const result = await store(root);
    await complete(result, await acquire(result));
    const before = await Bun.file(claimPath(root)).text();
    const replaced = await store(root, OWNER, {
      ...BINDING,
      [field]: "f".repeat(64),
    });
    await expect(acquire(replaced)).rejects.toThrow("values omitted");
    expect(await Bun.file(claimPath(root)).text()).toBe(before);
    expect(await fs.readdir(join(root, "compose-routing"))).toEqual([
      hash(BINDING.engineId),
    ]);
  });
}

test("private ancestor replacement refuses and never unlinks through replacement", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await complete(result, attempt);
  const path = join(root, "compose-routing");
  await fs.rename(path, `${path}.old`);
  await fs.symlink(`${path}.old`, path);
  let proof = false;
  await expect(
    result.release({
      assertAbsent: async () => {
        proof = true;
      },
    })
  ).rejects.toThrow("values omitted");
  expect(proof).toBe(false);
  expect(await Bun.file(claimPath(root)).exists()).toBe(true);
});

test("claim replacement in the proof callback cannot authorize deletion of a new inode", async () => {
  const root = await fixture();
  const result = await store(root);
  await complete(result, await acquire(result));
  const before = await Bun.file(claimPath(root)).text();
  await expect(
    result.release({
      assertAbsent: async () => {
        const original = join(root, "original-claim.json");
        await fs.rename(claimPath(root), original);
        await fs.writeFile(claimPath(root), before, { mode: 0o600 });
        expect((await fs.stat(claimPath(root))).ino).not.toBe(
          (await fs.stat(original)).ino
        );
      },
    })
  ).rejects.toThrow("values omitted");
  expect(await Bun.file(claimPath(root)).text()).toBe(before);
});

test("private reference and journal replacement cannot reopen or authorize effects", async () => {
  const root = await fixture();
  const result = await store(root);
  const attempt = await acquire(result);
  await expect(
    result.reopen({ ...attempt.reference, generationIdentity: "e".repeat(32) })
  ).rejects.toThrow();
  const path = join(attemptPath(root, attempt), "intent.json");
  const text = await Bun.file(path).text();
  const original = join(root, "original-intent.json");
  await fs.rename(path, original);
  await fs.writeFile(path, text, { mode: 0o600 });
  expect((await fs.stat(path)).ino).not.toBe((await fs.stat(original)).ino);
  await expect(result.markEffectsPossible(attempt)).rejects.toThrow(
    "values omitted"
  );
  await expect((await store(root)).reopen(attempt.reference)).rejects.toThrow(
    "values omitted"
  );
});

for (const hostname of [
  "APP.example.com",
  "localhost",
  "../evil.example",
  "a.example:443",
  "*.example.com",
  "a.example.",
  "a..example",
  "https://a.example",
  `${"a".repeat(64)}.example`,
]) {
  test(`invalid hostname ${hostname} cannot publish a claim`, async () => {
    const root = await fixture();
    const result = await store(root);
    await expect(acquire(result, [hostname])).rejects.toThrow("values omitted");
    expect(await fs.readdir(join(namespace(root), "claims"))).toEqual([]);
  });
}

test.each([
  "",
  "unfinished",
])("compaction removes interrupted publication temporary %j and empty attempts", async (contents) => {
  const root = await fixture();
  const result = await store(root);
  const obsolete = await acquire(result);
  await complete(result, obsolete);
  const current = await acquire(result);
  await complete(result, current);
  await fs.writeFile(
    join(
      ownerPath(root),
      "attempts",
      obsolete.reference.attemptId,
      `${"a".repeat(32)}.tmp`
    ),
    contents,
    { mode: 0o600 }
  );
  await fs.mkdir(join(ownerPath(root), "attempts", "b".repeat(32)), {
    mode: 0o700,
  });
  await fs.mkdir(join(ownerPath(root), "attempts", "d".repeat(32)), {
    mode: 0o700,
  });
  await fs.writeFile(
    join(ownerPath(root), "attempts", "d".repeat(32), `${"e".repeat(32)}.tmp`),
    contents,
    { mode: 0o600 }
  );
  await result.compact({ references: [current.reference] });
  expect(await fs.readdir(join(ownerPath(root), "attempts"))).toEqual([
    current.reference.attemptId,
  ]);
  expect(await fs.readdir(join(ownerPath(root), "retired"))).toEqual([]);
  await result.assertHeld(current.reference);
});

test("compaction retires aborted and stopped attempts but preserves a stopped pin", async () => {
  const root = await fixture();
  const result = await store(root);
  const aborted = await acquire(result);
  await result.rollback(aborted);
  const stopped = await acquire(result);
  await result.markEffectsPossible(stopped);
  await result.recoverRetainedStopped({
    references: [stopped.reference],
    assertStopped: async () => {},
  });
  await result.compact({ references: [stopped.reference] });
  expect((await result.reopen(stopped.reference)).phase).toBe("stopped");
  await expect(result.reopen(aborted.reference)).rejects.toThrow();
  const current = await acquire(result);
  await complete(result, current);
  await result.compact({ references: [current.reference] });
  await expect(result.reopen(stopped.reference)).rejects.toThrow();
});

test("settled lifecycle attempts have constant directory and Linux descriptor counts", async () => {
  const root = await fixture();
  const result = await store(root);
  const original = await acquire(result);
  const descriptors = async () =>
    process.platform === "linux"
      ? (await fs.readdir("/proc/self/fd")).length
      : null;
  let previous = await acquire(result);
  await complete(result, previous);
  await result.compact({
    references: [original.reference, previous.reference],
  });
  const baseline = await descriptors();
  for (let index = 0; index < 24; index++) {
    const current = await acquire(result);
    await complete(result, current);
    await result.compact({
      references: [original.reference, current.reference],
    });
    expect(await fs.readdir(join(ownerPath(root), "attempts"))).toHaveLength(2);
    expect(await fs.readdir(join(ownerPath(root), "retired"))).toHaveLength(0);
    if (baseline !== null) {
      expect(await descriptors()).toBe(baseline);
    }
    await expect(result.reopen(previous.reference)).rejects.toThrow();
    await result.assertHeld(original.reference);
    await result.assertHeld(current.reference);
    previous = current;
  }
}, 120_000);

test("compaction preserves uncertainty, referenced attempts and sole active claim witnesses", async () => {
  const root = await fixture();
  const result = await store(root);
  const settled = await acquire(result);
  await complete(result, settled);
  await result.compact({ references: [] });
  expect((await result.reopen(settled.reference)).phase).toBe("complete");
  const unknown = await acquire(result);
  await result.markEffectsPossible(unknown);
  await result.compact({ references: [settled.reference] });
  expect((await result.reopen(unknown.reference)).phase).toBe("armed");
  await result.assertHeld(unknown.reference);
  await result.compact({ references: [] });
  await expect(result.reopen(settled.reference)).rejects.toThrow();
});

test("interrupted retired-file cleanup resumes without a partial active journal", async () => {
  const root = await fixture();
  const result = await store(root);
  const original = await acquire(result);
  const obsolete = await acquire(result);
  await complete(result, obsolete);
  const current = await acquire(result);
  await complete(result, current);
  const references = [original.reference, current.reference];
  const unlink = fs.unlink;
  const failure = spyOn(fs, "unlink").mockImplementation(async (path) => {
    if (String(path).includes("/retired/")) {
      throw Object.assign(new Error("synthetic interrupted cleanup"), {
        code: "EIO",
      });
    }
    return await unlink(path);
  });
  try {
    await expect(result.compact({ references })).rejects.toThrow();
  } finally {
    failure.mockRestore();
    await result.close();
  }
  expect(await fs.readdir(join(ownerPath(root), "attempts"))).toHaveLength(2);
  expect(await fs.readdir(join(ownerPath(root), "retired"))).toHaveLength(1);
  const reopened = await store(root);
  await reopened.compact({ references });
  expect(await fs.readdir(join(ownerPath(root), "retired"))).toHaveLength(0);
  await reopened.assertHeld(original.reference);
  await reopened.assertHeld(current.reference);
});

test("retired cleanup can retry on the same open store without leaking a directory handle", async () => {
  const root = await fixture();
  const result = await store(root);
  const original = await acquire(result);
  const obsolete = await acquire(result);
  await complete(result, obsolete);
  const current = await acquire(result);
  await complete(result, current);
  const references = [original.reference, current.reference];
  const unlink = fs.unlink;
  const failure = spyOn(fs, "unlink").mockImplementation(async (path) => {
    if (String(path).includes("/retired/")) {
      throw Object.assign(new Error("synthetic interrupted cleanup"), {
        code: "EIO",
      });
    }
    return await unlink(path);
  });
  try {
    await expect(result.compact({ references })).rejects.toThrow();
  } finally {
    failure.mockRestore();
  }
  await result.compact({ references });
  await result.assertHeld(original.reference);
  await result.assertHeld(current.reference);
  expect(await fs.readdir(join(ownerPath(root), "retired"))).toHaveLength(0);
});

/** Record directory syncs, mkdir and link in call order, starting now. */
function recordWrites() {
  const events: string[] = [];
  const open = fs.open;
  const mkdir = fs.mkdir;
  const link = fs.link;
  const spies = [
    spyOn(fs, "open").mockImplementation(async (...args) => {
      const handle = await open(...args);
      const sync = handle.sync.bind(handle);
      handle.sync = async () => {
        events.push(`sync ${String(args[0])}`);
        await sync();
      };
      return handle;
    }),
    spyOn(fs, "mkdir").mockImplementation((async (
      ...args: Parameters<typeof fs.mkdir>
    ) => {
      events.push(`mkdir ${String(args[0])}`);
      return await mkdir(...args);
    }) as typeof fs.mkdir),
    spyOn(fs, "link").mockImplementation(async (...args) => {
      events.push(`link ${String(args[1])}`);
      await link(...args);
    }),
  ];
  return {
    events,
    restore: () => {
      for (const spy of spies) {
        spy.mockRestore();
      }
    },
  };
}

test("an existing store is opened and read without mkdir or sync; the first write syncs the chain first", async () => {
  const root = await fixture();
  const writer = await store(root);
  const attempt = await acquire(writer);
  await complete(writer, attempt);
  await writer.close();
  const writes = recordWrites();
  try {
    const reader = await store(root);
    await reader.reopen(attempt.reference);
    await reader.assertHeld(attempt.reference);
    expect(writes.events).toEqual([]);
    await acquire(reader, ["second.fixture.hack.local"]);
  } finally {
    writes.restore();
  }
  const first = writes.events.findIndex((event) => !event.startsWith("sync "));
  expect(writes.events[first]).toStartWith(
    `mkdir ${join(ownerPath(root), "attempts")}/`
  );
  const synced = new Set(writes.events.slice(0, first));
  for (const path of [
    root,
    join(root, "compose-routing"),
    namespace(root),
    join(namespace(root), "claims"),
    join(namespace(root), "owners"),
    ownerPath(root),
    join(ownerPath(root), "attempts"),
    join(ownerPath(root), "retired"),
    join(ownerPath(root), "releases"),
  ]) {
    expect(synced.has(`sync ${path}`)).toBe(true);
  }
});

test("a partly created store syncs every directory it found before it creates the next one", async () => {
  const root = await fixture();
  // A writer that stopped after mkdir and before its sync: the store root, the
  // namespace and the owners directory exist; the claims directory does not.
  await fs.mkdir(join(namespace(root), "owners"), {
    recursive: true,
    mode: 0o700,
  });
  const writes = recordWrites();
  try {
    await store(root);
  } finally {
    writes.restore();
  }
  const { events } = writes;
  const before = (earlier: string, later: string) => {
    const from = events.indexOf(earlier);
    const to = events.indexOf(later);
    expect(from).toBeGreaterThanOrEqual(0);
    expect(to).toBeGreaterThan(from);
  };
  const claims = join(namespace(root), "claims");
  before(`sync ${join(root, "compose-routing")}`, `mkdir ${claims}`);
  before(`sync ${root}`, `mkdir ${claims}`);
  before(`sync ${namespace(root)}`, `mkdir ${claims}`);
  before(`mkdir ${claims}`, `sync ${claims}`);
  before(`sync ${join(namespace(root), "owners")}`, `mkdir ${ownerPath(root)}`);
  before(`mkdir ${ownerPath(root)}`, `sync ${ownerPath(root)}`);
  expect(events.filter((event) => event.startsWith("mkdir "))).toEqual(
    [
      claims,
      ownerPath(root),
      join(ownerPath(root), "attempts"),
      join(ownerPath(root), "retired"),
      join(ownerPath(root), "releases"),
    ].map((path) => `mkdir ${path}`)
  );
});

const SWAPS = {
  "symlink to the moved store": async (root: string) => {
    const path = join(root, "compose-routing");
    await fs.rename(path, `${path}.old`);
    await fs.symlink(`${path}.old`, path);
  },
  "new directory holding the moved namespace": async (root: string) => {
    const path = join(root, "compose-routing");
    await fs.rename(path, `${path}.old`);
    await fs.mkdir(path, { mode: 0o700 });
    await fs.rename(
      join(`${path}.old`, hash(BINDING.engineId)),
      namespace(root)
    );
  },
  "copy in place of the file's own directory": async (root: string) => {
    const claims = join(namespace(root), "claims");
    await fs.rename(claims, `${claims}.old`);
    await fs.mkdir(claims, { mode: 0o700 });
    await fs.writeFile(
      claimPath(root),
      await fs.readFile(join(`${claims}.old`, `${hash(HOST)}.json`)),
      { mode: 0o600 }
    );
  },
} as const;

/** Run the swap once, after the descent, at the open of the claim file. */
function swapAtClaimRead(root: string, swap: (root: string) => Promise<void>) {
  const open = fs.open;
  const state = { swapped: false };
  const spy = spyOn(fs, "open").mockImplementation(async (...args) => {
    if (!state.swapped && String(args[0]) === claimPath(root)) {
      state.swapped = true;
      await swap(root);
    }
    return await open(...args);
  });
  return { state, restore: () => spy.mockRestore() };
}

for (const [name, swap] of Object.entries(SWAPS)) {
  test(`${name} between the descent and a file read refuses before proof or unlink`, async () => {
    const root = await fixture();
    const result = await store(root);
    const attempt = await acquire(result);
    await complete(result, attempt);
    const claim = await fs.lstat(claimPath(root));
    const text = await Bun.file(claimPath(root)).text();
    const armed = swapAtClaimRead(root, swap);
    let proof = false;
    try {
      await expect(
        result.release({
          assertAbsent: async () => {
            proof = true;
          },
        })
      ).rejects.toThrow("values omitted");
    } finally {
      armed.restore();
    }
    expect(armed.state.swapped).toBe(true);
    expect(proof).toBe(false);
    const moved = name.startsWith("copy")
      ? join(namespace(root), "claims.old", `${hash(HOST)}.json`)
      : claimPath(root);
    expect((await fs.lstat(moved)).ino).toBe(claim.ino);
    expect(await Bun.file(moved).text()).toBe(text);
    expect(await Bun.file(claimPath(root)).text()).toBe(text);
    await expect(result.assertHeld(attempt.reference)).rejects.toThrow(
      "values omitted"
    );
  });

  test(`${name} between the descent and a file read refuses a read-only reopen`, async () => {
    const root = await fixture();
    const writer = await store(root);
    const attempt = await acquire(writer);
    await complete(writer, attempt);
    const reader = await store(root);
    const armed = swapAtClaimRead(root, swap);
    try {
      await expect(reader.reopen(attempt.reference)).rejects.toThrow(
        "values omitted"
      );
    } finally {
      armed.restore();
    }
    expect(armed.state.swapped).toBe(true);
  });
}

test("a deeper home adds the same cost to a read whatever the number of journal files", async () => {
  const LEVELS = 6;
  const lstats = async (levels: number, attempts: number) => {
    let home = await fixture();
    for (let level = 0; level < levels; level++) {
      home = join(home, `level-${level}`);
      await fs.mkdir(home, { mode: 0o755 });
    }
    const writer = await store(home);
    let last = await acquire(writer);
    await complete(writer, last);
    for (let index = 1; index < attempts; index++) {
      last = await acquire(writer, [`host-${index}.fixture.hack.local`]);
      await complete(writer, last);
    }
    await writer.close();
    const spy = spyOn(fs, "lstat");
    try {
      const reader = await store(home);
      await reader.reopen(last.reference);
      await reader.assertHeld(last.reference);
      return spy.mock.calls.length;
    } finally {
      spy.mockRestore();
    }
  };
  const few = (await lstats(LEVELS, 1)) - (await lstats(0, 1));
  const many = (await lstats(LEVELS, 5)) - (await lstats(0, 5));
  // One lstat per level when the store opens and one per full check: ten full
  // checks in an open, a reopen and an assertHeld. None per file.
  expect(few).toBe(LEVELS * 11);
  expect(many).toBe(few);
}, 60_000);

test("an attempt directory swapped only while its files are read is refused at that read", async () => {
  const root = await fixture();
  const writer = await store(root);
  await complete(writer, await acquire(writer));
  const uncertain = await acquire(writer, ["retained.fixture.hack.local"]);
  await writer.markEffectsPossible(uncertain);
  await writer.retain(uncertain);
  await writer.close();
  // The same intent and reservation without the armed and retained markers:
  // read alone, this journal has no uncertainty left.
  const real = attemptPath(root, uncertain);
  const parked = join(root, "parked");
  const forged = join(root, "forged");
  await fs.mkdir(forged, { mode: 0o700 });
  for (const file of ["intent.json", "reserved.json"]) {
    await fs.writeFile(
      join(forged, file),
      await fs.readFile(join(real, file)),
      { mode: 0o600 }
    );
  }
  const reader = await store(root);
  const open = fs.open;
  const lstat = fs.lstat;
  const state = { swapped: false, inPlace: false };
  const restore = async () => {
    if (state.inPlace) {
      state.inPlace = false;
      await fs.rename(real, forged);
      await fs.rename(parked, real);
    }
  };
  const opened = spyOn(fs, "open").mockImplementation(async (...args) => {
    if (!state.swapped && String(args[0]) === join(real, "intent.json")) {
      state.swapped = true;
      state.inPlace = true;
      await fs.rename(real, parked);
      await fs.rename(forged, real);
    }
    return await open(...args);
  });
  // The original comes back when the next check of every held directory starts.
  const named = spyOn(fs, "lstat").mockImplementation((async (
    ...args: Parameters<typeof fs.lstat>
  ) => {
    if (String(args[0]) === "/") {
      await restore();
    }
    return await lstat(...args);
  }) as typeof fs.lstat);
  let proof = false;
  try {
    await expect(
      reader.verifyAbsent({
        references: [],
        assertAbsent: async () => {
          proof = true;
        },
      })
    ).rejects.toThrow();
  } finally {
    opened.mockRestore();
    named.mockRestore();
    await restore();
  }
  expect(state.swapped).toBe(true);
  expect(proof).toBe(false);
  expect(await Bun.file(join(real, "retained.json")).exists()).toBe(true);
});
