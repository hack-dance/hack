import { expect, test } from "bun:test";
import type {
  NativeAuthoredReceipt,
  NativeAuthoredReview,
} from "../src/backends/native-authored-graph-protocol.ts";
import { releasePendingRouteLeases } from "../src/backends/native-authored-project-start.ts";
import {
  createNativeAuthoredRouteHttps,
  nativeAuthoredReceiptRoute,
} from "../src/backends/native-authored-route-https.ts";
import type {
  NativeHttpsLease,
  NativeHttpsLeaseIdentity,
} from "../src/backends/native-https-owner.ts";

/**
 * HACK-2908: the shared HTTPS lease of a routed native-format run. The shared
 * owner is replaced by seams; nothing here starts a process or opens a socket.
 */
const RUN = "b".repeat(32);
const REVIEW = {
  provenance: { namespace: "a".repeat(64), run: RUN },
  review_id: "c".repeat(64),
} as unknown as NativeAuthoredReview;
const SELECTION = {
  caddyBinary: "/fixture/caddy",
  caddySha256: "d".repeat(64),
  httpsPort: 18_443,
};
function receipt(routed: boolean): NativeAuthoredReceipt {
  return {
    owner: "e".repeat(32),
    boot: "12345678-abcd-abcd-abcd-123456789abc",
    resources: {
      "container:web": {
        kind: "container",
        ...(routed
          ? { routing: { hostnames: ["fixture.hack.local"], port: 80 } }
          : {}),
      },
      "network:default": { kind: "network" },
    },
  } as unknown as NativeAuthoredReceipt;
}
function identity(attempt: string): NativeHttpsLeaseIdentity {
  return {
    version: 1,
    ownerGeneration: "1".repeat(32),
    leaseId: "2".repeat(32),
    owner: "e".repeat(32),
    run: RUN,
    attempt,
    namespace: "a".repeat(64),
    planId: "c".repeat(64),
  };
}

function harness(opts: {
  /** `"unproven"` is a 403 without the upstream proof (the authority's refusal). */
  readonly statuses?: readonly (number | "throw" | "unproven")[];
  readonly selection?: typeof SELECTION | undefined;
  readonly failAfterIntent?: boolean;
  readonly remainingMs?: () => number;
}) {
  const events: string[] = [];
  const statuses = [...(opts.statuses ?? [200])];
  let requested: Record<string, unknown> | undefined;
  const exited = Promise.withResolvers<{ component: string; code: number }>();
  const lease = {
    identity: identity("f".repeat(32)),
    exited: exited.promise,
    verifyHostname: (hostname: string, path: string) => {
      events.push(`verify ${hostname}${path}`);
      const next = statuses.length > 1 ? statuses.shift() : statuses[0];
      return next === "throw"
        ? Promise.reject(new Error("private upstream detail"))
        : Promise.resolve(
            typeof next === "number"
              ? { statusCode: next, upstreamVerified: true }
              : { statusCode: 403, upstreamVerified: false }
          );
    },
    releaseAfterCleanup: () => {
      events.push("release");
      return Promise.resolve();
    },
  } as unknown as NativeHttpsLease;
  const route = createNativeAuthoredRouteHttps({
    runtime: { binary: "/fixture/native", home: "/fixture/home" },
    run: RUN,
    review: REVIEW,
    selection: "selection" in opts ? opts.selection : SELECTION,
    record: (value) => {
      events.push(`record ${value.leaseId}`);
      return Promise.resolve();
    },
    clear: () => {
      events.push("clear");
      return Promise.resolve();
    },
    remaining: opts.remainingMs ?? (() => 60_000),
    sleep: () => {
      events.push("sleep");
      return Promise.resolve();
    },
    acquireLease: async (request) => {
      requested = request as unknown as Record<string, unknown>;
      await request.onIntent?.(identity(request.lease.attempt));
      if (opts.failAfterIntent) {
        throw new Error("owner refused");
      }
      events.push("acquired");
      return lease;
    },
    recoverLease: (request) => {
      // Every recovery this adapter asks for is a native-format one.
      expect(request.releasedIsFinal).toBe(true);
      events.push(`recover ${request.identity.leaseId}`);
      return Promise.resolve();
    },
  });
  return {
    route,
    events,
    requested: () => requested,
    ownerExits: async () => {
      exited.resolve({ component: "caddy", code: 1 });
      await Promise.resolve();
      await Promise.resolve();
    },
  };
}

test("an owner that exits under the held lease is reported once, and never after a release began", async () => {
  const lost = harness({});
  let calls = 0;
  await lost.route.acquire(receipt(true), () => {
    calls += 1;
  });
  expect(calls).toBe(0);
  await lost.ownerExits();
  expect(calls).toBe(1);

  const released = harness({});
  let late = 0;
  await released.route.acquire(receipt(true), () => {
    late += 1;
  });
  await released.route.release();
  await released.ownerExits();
  expect(late).toBe(0);
});

test("a routed run records its intent, takes the lease, sees the host answer, and releases after removal", async () => {
  const { route, events, requested } = harness({
    statuses: [502, "throw", "unproven", 200],
  });
  await route.acquire(receipt(true));
  expect(requested()).toMatchObject({
    ...SELECTION,
    pool: {
      owner: "e".repeat(32),
      bootId: "12345678-abcd-abcd-abcd-123456789abc",
    },
    lease: { run: RUN, namespace: "a".repeat(64), planId: "c".repeat(64) },
  });
  expect((requested()?.lease as { attempt: string }).attempt).toMatch(
    /^[a-f0-9]{32}$/
  );
  // The identity is recorded before the lease exists; a 5xx, no answer, or an
  // answer without the upstream proof (the hostname authority's own 403) waits.
  expect(events).toEqual([
    `record ${"2".repeat(32)}`,
    "acquired",
    "verify fixture.hack.local/",
    "sleep",
    "verify fixture.hack.local/",
    "sleep",
    "verify fixture.hack.local/",
    "sleep",
    "verify fixture.hack.local/",
  ]);
  events.length = 0;
  await route.release();
  expect(events).toEqual(["release", `recover ${"2".repeat(32)}`, "clear"]);
  // Released once: a second call has nothing to do.
  await route.release();
  expect(events).toEqual(["release", `recover ${"2".repeat(32)}`, "clear"]);
});

test("a redirect or a client error counts as an answer; only 5xx and silence wait", async () => {
  for (const status of [200, 204, 302, 404]) {
    const { route, events } = harness({ statuses: [status] });
    await route.acquire(receipt(true));
    expect(events.filter((event) => event === "sleep")).toEqual([]);
  }
});

test("an unrouted run takes no lease and has nothing to release", async () => {
  const { route, events } = harness({});
  await route.acquire(receipt(false));
  await route.release();
  expect(events).toEqual([]);
  expect(nativeAuthoredReceiptRoute(receipt(false))).toBeUndefined();
  expect(nativeAuthoredReceiptRoute(receipt(true))).toEqual({
    hostnames: ["fixture.hack.local"],
    port: 80,
  });
});

test("an acquisition that fails after its intent is recovered by identity, and the record cleared only then", async () => {
  const { route, events } = harness({ failAfterIntent: true });
  await expect(route.acquire(receipt(true))).rejects.toThrow("owner refused");
  expect(events).toEqual([`record ${"2".repeat(32)}`]);
  events.length = 0;
  await route.release();
  expect(events).toEqual([`recover ${"2".repeat(32)}`, "clear"]);
});

test("a host that never answers fails the start with a closed message and keeps the lease for release", async () => {
  let left = 3;
  const { route, events } = harness({
    statuses: [502],
    remainingMs: () => {
      left -= 1;
      if (left < 0) {
        throw new Error("Native startup expired or canceled; values omitted.");
      }
      return 60_000;
    },
  });
  await expect(route.acquire(receipt(true))).rejects.toThrow(
    "Native startup expired or canceled"
  );
  expect(events).not.toContain("release");
  events.length = 0;
  await route.release();
  expect(events).toEqual(["release", `recover ${"2".repeat(32)}`, "clear"]);
});

test("a routed receipt without a selected HTTPS frontend is never reported ready", async () => {
  const { route, events } = harness({ selection: undefined });
  await expect(route.acquire(receipt(true))).rejects.toThrow(
    "Native route HTTPS is unavailable"
  );
  expect(events).toEqual([]);
  await route.release();
  expect(events).toEqual([]);
});

test("a second acquisition in one lifetime refuses", async () => {
  const { route } = harness({});
  await route.acquire(receipt(true));
  await expect(route.acquire(receipt(true))).rejects.toThrow(
    "Native route HTTPS is unavailable"
  );
});

test("a start releases every lease an earlier owner left recorded, and stops at the first refusal", async () => {
  const runs = ["a".repeat(32), "b".repeat(32)];
  const pending = runs.map((run) => ({
    run,
    identity: { ...identity("3".repeat(32)), run },
  }));
  const events: string[] = [];
  const admission = (left: typeof pending) => ({
    httpsLease: {
      record: () => Promise.resolve(),
      pending: () => Promise.resolve(left),
      clear: (run: string) => {
        events.push(`clear ${run[0]}`);
        return Promise.resolve();
      },
    },
  });
  const runtime = { binary: "/fixture/native", home: "/fixture/home" };
  await releasePendingRouteLeases({
    runtime,
    remaining: () => 60_000,
    admission: admission(pending),
    recover: (request) => {
      // As a recovery does: the earlier boot's shared owner may be archived.
      expect(request.archivePreviousBoot).toBe(true);
      expect(request.releasedIsFinal).toBe(true);
      events.push(`recover ${request.identity.run[0]}`);
      return Promise.resolve();
    },
  });
  expect(events).toEqual(["recover a", "clear a", "recover b", "clear b"]);

  events.length = 0;
  await expect(
    releasePendingRouteLeases({
      runtime,
      remaining: () => 60_000,
      admission: admission(pending),
      recover: (request) => {
        events.push(`recover ${request.identity.run[0]}`);
        return Promise.reject(new Error("owner refused"));
      },
      forgotten: () => Promise.resolve(false),
    })
  ).rejects.toThrow("owner refused");
  // The refused record is kept, and the later one is not attempted.
  expect(events).toEqual(["recover a"]);
});

test("a refused confirmation after a successful release does not fail the stop", async () => {
  const events: string[] = [];
  const route = createNativeAuthoredRouteHttps({
    runtime: { binary: "/fixture/native", home: "/fixture/home" },
    run: RUN,
    review: REVIEW,
    selection: SELECTION,
    record: () => Promise.resolve(),
    clear: () => {
      events.push("clear");
      return Promise.resolve();
    },
    remaining: () => 60_000,
    sleep: () => Promise.resolve(),
    acquireLease: async (request) => {
      await request.onIntent?.(identity(request.lease.attempt));
      return {
        identity: identity(request.lease.attempt),
        exited: new Promise(() => undefined),
        verifyHostname: () =>
          Promise.resolve({ statusCode: 200, upstreamVerified: true }),
        releaseAfterCleanup: () => {
          events.push("release");
          return Promise.resolve();
        },
      } as unknown as NativeHttpsLease;
    },
    recoverLease: () => {
      events.push("confirm");
      return Promise.reject(new Error("owner refused"));
    },
  });
  await route.acquire(receipt(true));
  await route.release();
  expect(events).toEqual(["release", "confirm", "clear"]);
});

test("a recorded lease whose run the runtime no longer keeps is dropped, so the start is not refused for ever", async () => {
  // The runtime's history keeps a removed run's journal while a shared HTTPS
  // lease naming it is unsettled, so a forgotten run has none outstanding:
  // the record is of a request the owner never admitted.
  const run = "a".repeat(32);
  const events: string[] = [];
  const write = process.stderr.write;
  const lines: string[] = [];
  process.stderr.write = ((text: string) => {
    lines.push(text);
    return true;
  }) as typeof process.stderr.write;
  try {
    await releasePendingRouteLeases({
      runtime: { binary: "/fixture/native", home: "/fixture/home" },
      remaining: () => 60_000,
      admission: {
        httpsLease: {
          record: () => Promise.resolve(),
          pending: () =>
            Promise.resolve([
              { run, identity: { ...identity("3".repeat(32)), run } },
            ]),
          clear: (cleared: string) => {
            events.push(`clear ${cleared[0]}`);
            return Promise.resolve();
          },
        },
      },
      recover: () => Promise.reject(new Error("owner refused")),
      forgotten: (asked) => {
        events.push(`forgotten? ${asked[0]}`);
        return Promise.resolve(true);
      },
    });
  } finally {
    process.stderr.write = write;
  }
  expect(events).toEqual(["forgotten? a", "clear a"]);
  expect(lines.join("")).toContain("can no longer be settled");
});

test("a stalled lease request does not outlast the start's stop; its intent settles it afterwards", async () => {
  const events: string[] = [];
  const stop = new AbortController();
  const stalled = Promise.withResolvers<NativeHttpsLease>();
  const route = createNativeAuthoredRouteHttps({
    runtime: { binary: "/fixture/native", home: "/fixture/home" },
    run: RUN,
    review: REVIEW,
    selection: SELECTION,
    record: (value) => {
      events.push(`record ${value.leaseId}`);
      return Promise.resolve();
    },
    clear: () => {
      events.push("clear");
      return Promise.resolve();
    },
    remaining: () => 60_000,
    signal: stop.signal,
    sleep: () => Promise.resolve(),
    acquireLease: async (request) => {
      await request.onIntent?.(identity(request.lease.attempt));
      events.push("requested");
      return await stalled.promise;
    },
    recoverLease: (request) => {
      events.push(`recover ${request.identity.leaseId}`);
      return Promise.resolve();
    },
  });
  const acquiring = route.acquire(receipt(true));
  await Promise.resolve();
  await Promise.resolve();
  stop.abort();
  await expect(acquiring).rejects.toThrow("unavailable");
  // The request never answered: the release goes by the recorded intent.
  await route.release();
  expect(events).toEqual([
    `record ${"2".repeat(32)}`,
    "requested",
    `recover ${"2".repeat(32)}`,
    "clear",
  ]);
});

test("a stopped start does not wait on a stalled owner again to settle its abandoned request; the record stays", async () => {
  const events: string[] = [];
  const stop = new AbortController();
  const route = createNativeAuthoredRouteHttps({
    runtime: { binary: "/fixture/native", home: "/fixture/home" },
    run: RUN,
    review: REVIEW,
    selection: SELECTION,
    record: () => Promise.resolve(),
    clear: () => {
      events.push("clear");
      return Promise.resolve();
    },
    remaining: () => 60_000,
    signal: stop.signal,
    // The settle budget is short here; the owner never answers.
    sleep: () => Promise.resolve(),
    abandonedSettleMs: 20,
    acquireLease: async (request) => {
      await request.onIntent?.(identity(request.lease.attempt));
      return await new Promise<NativeHttpsLease>(() => undefined);
    },
    recoverLease: () => {
      events.push("recover");
      return new Promise<void>(() => undefined);
    },
  });
  const acquiring = route.acquire(receipt(true));
  await Promise.resolve();
  await Promise.resolve();
  stop.abort();
  await expect(acquiring).rejects.toThrow("unavailable");
  await expect(route.release()).rejects.toThrow("unavailable");
  expect(events).toEqual(["recover"]);
});

test("the start's leftover-lease sweep stops waiting when the start is stopped, and keeps the record", async () => {
  const stop = new AbortController();
  const events: string[] = [];
  const sweeping = releasePendingRouteLeases({
    runtime: { binary: "/fixture/native", home: "/fixture/home" },
    remaining: () => 60_000,
    signal: stop.signal,
    admission: {
      httpsLease: {
        record: () => Promise.resolve(),
        pending: () =>
          Promise.resolve([
            {
              run: "a".repeat(32),
              identity: { ...identity("3".repeat(32)), run: "a".repeat(32) },
            },
          ]),
        clear: () => {
          events.push("clear");
          return Promise.resolve();
        },
      },
    },
    // The shared owner never answers.
    recover: () => new Promise<void>(() => undefined),
    forgotten: () => {
      events.push("forgotten?");
      return Promise.resolve(true);
    },
  });
  await Promise.resolve();
  stop.abort();
  await expect(sweeping).rejects.toThrow("unavailable");
  // A stopped start decides nothing about the record.
  expect(events).toEqual([]);
});

test("HACK-2962: only the command line asks the start to end the process when its graph owner is lost", async () => {
  // The start ends the process only through the hook it is given. A caller
  // that passes none (every test that forgets to) gets the "retained"
  // refusal, so a test can never end its own runner this way.
  const read = (path: string) =>
    Bun.file(new URL(`../src/${path}`, import.meta.url)).text();
  const start = await read("backends/native-authored-project-start.ts");
  expect(start).toContain("ctx.options.exitOnOwnerLost !== undefined &&");
  expect(start).toContain("await ctx.options.exitOnOwnerLost();");
  expect(start).not.toContain("exitOnOwnerLost ??");
  // The command line passes it for `up`, and restart forwards it.
  expect(await read("lib/native-authored-command.ts")).toContain(
    "exitOnOwnerLost: exitNativeAuthoredOwnerLost,"
  );
  const restart = await read("backends/native-authored-project-restart.ts");
  expect(restart).toContain("{ exitOnOwnerLost: opts.exitOnOwnerLost }");
  // The same holds for a pool boot that ended under a ready run: no default
  // exit in the library, the command line passes the hook, restart forwards.
  expect(start).toContain("ctx.options.exitOnPoolEnd !== undefined &&");
  expect(start).toContain("await ctx.options.exitOnPoolEnd();");
  expect(start).not.toContain("exitOnPoolEnd ??");
  expect(await read("lib/native-authored-command.ts")).toContain(
    "exitOnPoolEnd: exitNativeAuthoredPoolEnded,"
  );
  expect(restart).toContain("{ exitOnPoolEnd: opts.exitOnPoolEnd }");
  // Nothing else in the start ends the process.
  expect(start.match(/process\.exit\(/g)).toHaveLength(2);
});

test("HACK-2965: a start whose budget is already spent starts no lease work in its sweep", async () => {
  const events: string[] = [];
  await expect(
    releasePendingRouteLeases({
      runtime: { binary: "/fixture/native", home: "/fixture/home" },
      remaining: () => {
        throw new Error("budget spent");
      },
      admission: {
        httpsLease: {
          record: () => Promise.resolve(),
          pending: () =>
            Promise.resolve([
              {
                run: "a".repeat(32),
                identity: { ...identity("3".repeat(32)), run: "a".repeat(32) },
              },
            ]),
          clear: () => Promise.resolve(),
        },
      },
      recover: () => {
        events.push("recover");
        return Promise.reject(new Error("unhandled if started"));
      },
      forgotten: () => {
        events.push("forgotten?");
        return Promise.resolve(false);
      },
    })
  ).rejects.toThrow("budget spent");
  expect(events).toEqual([]);
});
