import { expect, test } from "bun:test";
import type {
  NativeAuthoredReceipt,
  NativeAuthoredReview,
} from "../src/backends/native-authored-graph-protocol.ts";
import { releasePendingRouteLeases } from "../src/backends/native-authored-project-start.ts";
import {
  createNativeAuthoredRouteHttps,
  NativeAuthoredRouteUnansweredError,
  nativeAuthoredReceiptRoute,
  nativeAuthoredRouteUnanswered,
  nativeAuthoredRouteUnansweredText,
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
function receipt(
  routed: boolean,
  hostnames: readonly string[] = ["fixture.hack.local"]
): NativeAuthoredReceipt {
  return {
    owner: "e".repeat(32),
    boot: "12345678-abcd-abcd-abcd-123456789abc",
    resources: {
      "container:web": {
        kind: "container",
        key: "web",
        ...(routed ? { routing: { hostnames: [...hostnames], port: 80 } } : {}),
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
  /**
   * A number is an answer with the upstream proof. `"unproven"` is a 403
   * without it (the authority's refusal) and `"no-upstream"` a 502 without it
   * (the frontend's own answer for a port nothing listens on).
   */
  readonly statuses?: readonly (
    | number
    | "throw"
    | "unproven"
    | "no-upstream"
    | "stall"
  )[];
  /** The start's own stop: a cancel, or its deadline. */
  readonly signal?: AbortSignal;
  /** Whether that stop was the caller's cancel. */
  readonly canceled?: () => boolean;
  readonly selection?: typeof SELECTION | undefined;
  readonly failAfterIntent?: boolean;
  readonly remainingMs?: () => number;
}) {
  const events: string[] = [];
  const unanswered: unknown[] = [];
  // A clock that only the injected sleep moves, so a 30 s wait takes no time.
  let clock = 1000;
  const statuses = [...(opts.statuses ?? [200])];
  let requested: Record<string, unknown> | undefined;
  const exited = Promise.withResolvers<{ component: string; code: number }>();
  const lease = {
    identity: identity("f".repeat(32)),
    exited: exited.promise,
    verifyHostname: (hostname: string, path: string) => {
      events.push(`verify ${hostname}${path}`);
      const next = statuses.length > 1 ? statuses.shift() : statuses[0];
      if (next === "throw") {
        return Promise.reject(new Error("private upstream detail"));
      }
      if (next === "stall") {
        return new Promise<never>(() => undefined);
      }
      if (typeof next === "number") {
        return Promise.resolve({ statusCode: next, upstreamVerified: true });
      }
      return Promise.resolve({
        statusCode: next === "no-upstream" ? 502 : 403,
        upstreamVerified: false,
      });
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
    ...(opts.signal ? { signal: opts.signal } : {}),
    ...(opts.canceled ? { canceled: opts.canceled } : {}),
    sleep: (ms) => {
      events.push("sleep");
      clock += ms;
      return Promise.resolve();
    },
    now: () => clock,
    onUnanswered: (value) => {
      unanswered.push(value);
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
    unanswered,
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
  const { route, events, unanswered } = harness({
    statuses: [502],
    remainingMs: () => {
      left -= 1;
      if (left < 0) {
        throw new Error("Native startup expired or canceled; values omitted.");
      }
      return 60_000;
    },
  });
  // HACK-2946: the start's own budget ended the wait. The message stays the
  // closed one, the start's refusal is the cause, and the route is named.
  const failure = await route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect(failure).toBeInstanceOf(NativeAuthoredRouteUnansweredError);
  const refusal = failure as NativeAuthoredRouteUnansweredError;
  expect(refusal.message).toBe(
    "Native route HTTPS is unavailable or its host did not answer; values omitted."
  );
  expect((refusal.cause as Error).message).toContain(
    "Native startup expired or canceled"
  );
  expect(refusal.route).toEqual({
    hostname: "fixture.hack.local",
    port: 80,
    service: "web",
    seen: "service",
    statusCode: 502,
    waitedMs: 250,
  });
  expect(unanswered).toEqual([refusal.route]);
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

// HACK-2946: a routed project is reported ready only after its service
// answered one request made through the route. The wait is bounded, and when
// it ends without an answer the failure names the route and the port and
// says how far the last request got.
const BOUND_MS = 30_000;
const POLL_MS = 250;

test("HACK-2946: a service that never listens is not reported ready; after the bounded wait the failure names the route and the port", async () => {
  const { route, events, unanswered } = harness({
    statuses: ["no-upstream"],
  });
  const failure = await route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect(failure).toBeInstanceOf(NativeAuthoredRouteUnansweredError);
  const seen = (failure as NativeAuthoredRouteUnansweredError).route;
  expect(seen).toEqual({
    hostname: "fixture.hack.local",
    port: 80,
    service: "web",
    seen: "frontend",
    statusCode: 502,
    waitedMs: BOUND_MS,
  });
  expect(unanswered).toEqual([seen]);
  // One request at once, then one every 250 ms until the bound: no more.
  expect(events.filter((event) => event.startsWith("verify"))).toHaveLength(
    BOUND_MS / POLL_MS + 1
  );
  expect(events.filter((event) => event === "sleep")).toHaveLength(
    BOUND_MS / POLL_MS
  );
  expect(nativeAuthoredRouteUnansweredText(seen)).toBe(
    "The route https://fixture.hack.local did not answer within 30 s: the native HTTPS frontend answered with status 502 by itself, and no answer came from port 80 of service web. Check that the service listens on port 80, on an address other containers can reach (0.0.0.0, not only 127.0.0.1). A service that needs longer to start needs a health check."
  );
  // The lease was taken, so the stop that follows still releases it.
  events.length = 0;
  await route.release();
  expect(events).toEqual(["release", `recover ${"2".repeat(32)}`, "clear"]);
});

// HACK-3048: a project with `oauth.enabled` serves its project host and the
// OAuth alias host. Here the project is on its own domain, so the alias host
// is the second of the run's sorted hosts.
const TWO_HOSTS = ["fixture.acme.test", "fixture.hack.gy"];

test("HACK-3048: a run with the project host and the alias host takes one lease and is ready only after both answered", async () => {
  const { route, events } = harness({ statuses: [502, 200] });
  await route.acquire(receipt(true, TWO_HOSTS));
  expect(nativeAuthoredReceiptRoute(receipt(true, TWO_HOSTS))).toEqual({
    hostnames: TWO_HOSTS,
    port: 80,
  });
  expect(events).toEqual([
    `record ${"2".repeat(32)}`,
    "acquired",
    "verify fixture.acme.test/",
    "sleep",
    "verify fixture.acme.test/",
    "verify fixture.hack.gy/",
  ]);
  // One lease for the run, released once for both hosts.
  events.length = 0;
  await route.release();
  expect(events).toEqual(["release", `recover ${"2".repeat(32)}`, "clear"]);
});

test("HACK-3048: an alias host that never answers fails the start and names that host; the one lease is still released", async () => {
  const { route, events, unanswered } = harness({
    statuses: [200, "no-upstream"],
  });
  const failure = await route.acquire(receipt(true, TWO_HOSTS)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect(failure).toBeInstanceOf(NativeAuthoredRouteUnansweredError);
  const seen = (failure as NativeAuthoredRouteUnansweredError).route;
  expect(seen).toEqual({
    hostname: "fixture.hack.gy",
    port: 80,
    service: "web",
    seen: "frontend",
    statusCode: 502,
    waitedMs: BOUND_MS,
  });
  expect(unanswered).toEqual([seen]);
  // The project host answered its one request; only the alias host waited.
  expect(
    events.filter((event) => event === "verify fixture.acme.test/")
  ).toHaveLength(1);
  expect(
    events.filter((event) => event === "verify fixture.hack.gy/")
  ).toHaveLength(BOUND_MS / POLL_MS + 1);
  expect(nativeAuthoredRouteUnansweredText(seen)).toStartWith(
    "The route https://fixture.hack.gy did not answer within 30 s:"
  );
  events.length = 0;
  await route.release();
  expect(events).toEqual(["release", `recover ${"2".repeat(32)}`, "clear"]);
});

test("HACK-2946: the failure says which of the three things the last request showed", async () => {
  const silent = harness({ statuses: ["throw"] });
  const noAnswer = await silent.route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect((noAnswer as NativeAuthoredRouteUnansweredError).route).toEqual({
    hostname: "fixture.hack.local",
    port: 80,
    service: "web",
    seen: "silent",
    waitedMs: BOUND_MS,
  });
  expect(
    nativeAuthoredRouteUnansweredText(
      (noAnswer as NativeAuthoredRouteUnansweredError).route
    )
  ).toBe(
    "The route https://fixture.hack.local did not answer within 30 s: no answer came back from the native HTTPS frontend, so port 80 of service web was not reached. Check the native runtime with hack doctor."
  );

  const failing = harness({ statuses: [503] });
  const status = await failing.route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect((status as NativeAuthoredRouteUnansweredError).route).toMatchObject({
    seen: "service",
    statusCode: 503,
    waitedMs: BOUND_MS,
  });
  expect(
    nativeAuthoredRouteUnansweredText(
      (status as NativeAuthoredRouteUnansweredError).route
    )
  ).toBe(
    "The route https://fixture.hack.local did not answer within 30 s: the service answered on port 80 of service web with status 503, and only a status below 500 counts as serving."
  );

  // The hostname authority's own refusal reached no service either, but it
  // says nothing about the service's port, so the hint is the runtime.
  const refusedHost = harness({ statuses: ["unproven"] });
  const authority = await refusedHost.route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect(
    nativeAuthoredRouteUnansweredText(
      (authority as NativeAuthoredRouteUnansweredError).route
    )
  ).toBe(
    "The route https://fixture.hack.local did not answer within 30 s: the native HTTPS frontend answered with status 403 by itself, so port 80 of service web was not reached. Check the native runtime with hack doctor."
  );
  // What was seen last is what is reported.
  const late = harness({ statuses: ["throw", "no-upstream", 500] });
  const last = await late.route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect((last as NativeAuthoredRouteUnansweredError).route).toMatchObject({
    seen: "service",
    statusCode: 500,
  });
});

test("HACK-2946: a serving project is reported ready after one request, with no wait; a slow one as soon as it answers", async () => {
  const fast = harness({ statuses: [200] });
  await fast.route.acquire(receipt(true));
  expect(fast.events).toEqual([
    `record ${"2".repeat(32)}`,
    "acquired",
    "verify fixture.hack.local/",
  ]);
  expect(fast.unanswered).toEqual([]);

  const slow = harness({ statuses: ["no-upstream", "no-upstream", 204] });
  await slow.route.acquire(receipt(true));
  expect(slow.events.filter((event) => event === "sleep")).toHaveLength(2);
  expect(slow.unanswered).toEqual([]);
});

test("HACK-2946: a start with less budget than the bound waits only for what is left", async () => {
  const { route, unanswered } = harness({
    statuses: ["no-upstream"],
    remainingMs: () => 2000,
  });
  await expect(route.acquire(receipt(true))).rejects.toBeInstanceOf(
    NativeAuthoredRouteUnansweredError
  );
  expect(unanswered).toEqual([
    {
      hostname: "fixture.hack.local",
      port: 80,
      service: "web",
      seen: "frontend",
      statusCode: 502,
      waitedMs: 2000,
    },
  ]);
});

test("HACK-2946: a start canceled while it waits for the route blames no route", async () => {
  const stop = new AbortController();
  const { route, events, unanswered } = harness({
    statuses: ["no-upstream", "stall"],
    signal: stop.signal,
    canceled: () => stop.signal.aborted,
  });
  const acquiring = route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  // The second request never settles; the cancel ends the wait.
  while (events.filter((event) => event.startsWith("verify")).length < 2) {
    await Bun.sleep(1);
  }
  stop.abort();
  const failure = await acquiring;
  expect(failure).toBeInstanceOf(Error);
  expect(failure).not.toBeInstanceOf(NativeAuthoredRouteUnansweredError);
  expect((failure as Error).message).toBe(
    "Native route HTTPS is unavailable or its host did not answer; values omitted."
  );
  expect(unanswered).toEqual([]);

  // The same when the cancel is noticed between two requests, by the start's
  // own budget check: the refusal of that check is kept as it is.
  const between = new AbortController();
  let checks = 0;
  const later = harness({
    statuses: ["no-upstream"],
    signal: between.signal,
    canceled: () => between.signal.aborted,
    remainingMs: () => {
      checks += 1;
      // The lease wait and the wait's own bound ask first; the third check
      // follows the first unanswered request.
      if (checks < 3) {
        return 60_000;
      }
      between.abort();
      throw new Error("Native startup expired or canceled; values omitted.");
    },
  });
  await expect(later.route.acquire(receipt(true))).rejects.toThrow(
    "Native startup expired or canceled; values omitted."
  );
  expect(later.unanswered).toEqual([]);
});

test("HACK-2946: the start's deadline aborts the same signal as a cancel, and still names the route", async () => {
  // The start aborts its graph signal when its own deadline passes. That is
  // not the caller's cancel, so a wait it cuts short still names the route.
  const deadline = new AbortController();
  const { route, events, unanswered } = harness({
    statuses: ["no-upstream", "stall"],
    signal: deadline.signal,
    canceled: () => false,
  });
  const acquiring = route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  while (events.filter((event) => event.startsWith("verify")).length < 2) {
    await Bun.sleep(1);
  }
  deadline.abort();
  const failure = await acquiring;
  expect(failure).toBeInstanceOf(NativeAuthoredRouteUnansweredError);
  expect(unanswered).toEqual([
    {
      hostname: "fixture.hack.local",
      port: 80,
      service: "web",
      seen: "frontend",
      statusCode: 502,
      waitedMs: 250,
    },
  ]);
});

test("HACK-2946: a request that outlasts the bound ends the wait at the bound", async () => {
  // The clock does not move while a request is stalled, so the real timer of
  // the bounded wait is what ends it: a budget of 20 ms is all that is left.
  const { route, unanswered } = harness({
    statuses: ["stall"],
    remainingMs: () => 20,
  });
  const failure = await route.acquire(receipt(true)).then(
    () => undefined,
    (error: unknown) => error
  );
  expect(failure).toBeInstanceOf(NativeAuthoredRouteUnansweredError);
  expect(unanswered).toEqual([
    {
      hostname: "fixture.hack.local",
      port: 80,
      service: "web",
      seen: "silent",
      waitedMs: 0,
    },
  ]);
});

test("HACK-2946: only a closed shape is printed for an unanswered route", () => {
  const route = {
    hostname: "fixture.hack.local",
    port: 80,
    service: "web",
    seen: "frontend" as const,
    statusCode: 502,
    waitedMs: 30_000,
  };
  expect(nativeAuthoredRouteUnanswered(route)).toEqual(route);
  // A service name of another shape is left out, not printed.
  expect(
    nativeAuthoredRouteUnanswered({ ...route, service: "web\nInjected line" })
  ).toEqual({
    hostname: "fixture.hack.local",
    port: 80,
    seen: "frontend",
    statusCode: 502,
    waitedMs: 30_000,
  });
  for (const invalid of [
    undefined,
    null,
    "route",
    { ...route, hostname: "Fixture.hack.local" },
    { ...route, hostname: "fixture.hack.local\nmore" },
    { ...route, port: 0 },
    { ...route, port: 70_000 },
    { ...route, port: "80" },
    { ...route, seen: "other" },
    { ...route, statusCode: undefined },
    { ...route, seen: "silent" },
    { ...route, seen: "service", statusCode: 404 },
    { ...route, statusCode: 99 },
    { ...route, waitedMs: -1 },
    { ...route, waitedMs: 1.5 },
  ]) {
    expect(nativeAuthoredRouteUnanswered(invalid)).toBeUndefined();
  }
  expect(
    nativeAuthoredRouteUnansweredText({
      hostname: "fixture.hack.local",
      port: 3000,
      seen: "frontend",
      statusCode: 502,
      waitedMs: 400,
    })
  ).toBe(
    "The route https://fixture.hack.local did not answer within 1 s: the native HTTPS frontend answered with status 502 by itself, and no answer came from port 3000. Check that the service listens on port 3000, on an address other containers can reach (0.0.0.0, not only 127.0.0.1). A service that needs longer to start needs a health check."
  );
});
