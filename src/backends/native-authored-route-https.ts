import { randomBytes } from "node:crypto";
import type {
  NativeAuthoredReceipt,
  NativeAuthoredReview,
  NativeAuthoredRoute,
} from "./native-authored-graph-protocol.ts";
import {
  acquireNativeHttpsLease,
  type NativeHttpsLease,
  type NativeHttpsLeaseIdentity,
  recoverNativeHttpsLease,
} from "./native-https-owner.ts";
import type { NativeRuntimeSelection } from "./native-runtime-client.ts";

/** The native HTTPS frontend a routed native-format project is served through. */
export type NativeAuthoredHttpsSelection = {
  readonly caddyBinary: string;
  readonly caddySha256: string;
  readonly httpsPort: number;
};

/** How long a published route may take to answer through the HTTPS frontend. */
const ROUTE_ANSWER_BUDGET_MS = 30_000;
const ROUTE_ANSWER_POLL_MS = 250;
/** How long a stopped start waits to settle a lease request it abandoned. */
const ABANDONED_SETTLE_MS = 10_000;

function refused(): Error {
  return new Error(
    "Native route HTTPS is unavailable or its host did not answer; values omitted."
  );
}

/**
 * The shared HTTPS lease of a native-format run with one published route
 * (HACK-2908). The run's graph owner publishes the route before it reports
 * ready; this frontend then takes the lease, so the shared Caddy serves the
 * host, and waits until the host answers before the project is reported ready.
 *
 * The lease identity is recorded (`record`) before the lease request can be
 * delivered and cleared (`clear`) only after its release is confirmed. A
 * frontend that dies in between leaves that record for `hack down`, which
 * releases the lease by identity once the run is proven removed.
 */
export type NativeAuthoredRouteHttps = {
  /**
   * Called with the runtime's ready receipt, before the frontend publishes
   * ready. A run without a route takes no lease. `onLost` is called once if
   * the shared HTTPS owner exits while the lease is held and no release has
   * begun: the route no longer answers, so the caller stops the run.
   */
  readonly acquire: (
    receipt: NativeAuthoredReceipt,
    onLost?: () => void
  ) => Promise<void>;
  /**
   * Called once the run is confirmed removed: releases the lease, or recovers
   * an intent whose acquisition never completed, then clears the record. A
   * run that never reached `acquire` is a no-op.
   */
  readonly release: () => Promise<void>;
};

/** The one routed service of a receipt, if any. */
export function nativeAuthoredReceiptRoute(
  receipt: NativeAuthoredReceipt
): NativeAuthoredRoute | undefined {
  return Object.values(receipt.resources).find((resource) => resource.routing)
    ?.routing;
}

export function createNativeAuthoredRouteHttps(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly run: string;
  readonly review: NativeAuthoredReview;
  readonly selection: NativeAuthoredHttpsSelection | undefined;
  readonly record: (identity: NativeHttpsLeaseIdentity) => Promise<void>;
  readonly clear: () => Promise<void>;
  /** Milliseconds left of the start's own budget; throws once it is spent. */
  readonly remaining: () => number;
  /** The start's own stop (a cancel, a stop request, its deadline). */
  readonly signal?: AbortSignal;
  /** Test seams; production uses the shared owner. */
  readonly acquireLease?: typeof acquireNativeHttpsLease;
  readonly recoverLease?: typeof recoverNativeHttpsLease;
  readonly sleep?: (ms: number) => Promise<void>;
}): NativeAuthoredRouteHttps {
  let lease: NativeHttpsLease | undefined;
  let intent: NativeHttpsLeaseIdentity | undefined;
  let releasing = false;
  /** An acquisition this start stopped waiting for; it may still commit. */
  let abandoned: Promise<NativeHttpsLease | undefined> | undefined;
  const sleep = opts.sleep ?? ((ms: number) => Bun.sleep(ms));

  /**
   * An answer below 500 that carries the upstream proof came from the service
   * through Caddy and the publisher. Without the proof it may be the hostname
   * authority's own refusal (a 403), which reached no service.
   */
  const answers = async (held: NativeHttpsLease, hostname: string) => {
    const deadline =
      performance.now() + Math.min(opts.remaining(), ROUTE_ANSWER_BUDGET_MS);
    while (true) {
      const response = await held
        .verifyHostname(hostname, "/")
        .catch(() => undefined);
      if (
        response &&
        response.upstreamVerified === true &&
        Number.isInteger(response.statusCode) &&
        response.statusCode < 500
      ) {
        return;
      }
      opts.remaining();
      if (performance.now() >= deadline) {
        throw refused();
      }
      await sleep(ROUTE_ANSWER_POLL_MS);
    }
  };

  return {
    acquire: async (receipt, onLost) => {
      const route = nativeAuthoredReceiptRoute(receipt);
      if (!route) {
        return;
      }
      // The source asked the owner to publish only with a selection; a routed
      // receipt without one cannot be served and must not be reported ready.
      if (!opts.selection || lease || intent) {
        throw refused();
      }
      const acquiring = (opts.acquireLease ?? acquireNativeHttpsLease)({
        runtime: opts.runtime,
        ...opts.selection,
        pool: { owner: receipt.owner, bootId: receipt.boot },
        lease: {
          run: opts.run,
          attempt: randomBytes(16).toString("hex"),
          namespace: opts.review.provenance.namespace,
          planId: opts.review.review_id,
        },
        onIntent: async (identity) => {
          intent = identity;
          await opts.record(identity);
        },
      });
      // The shared owner has its own waits (up to two minutes for a request).
      // This start's budget and its stop bound the wait here instead: the
      // graph is already stopping, and the recorded intent lets the release
      // settle whatever the abandoned request did.
      const settled = acquiring.then(
        (held) => held,
        () => undefined
      );
      const stopped = Promise.withResolvers<"stopped">();
      const stop = () => stopped.resolve("stopped");
      const timer = setTimeout(stop, Math.max(1, opts.remaining()));
      opts.signal?.addEventListener("abort", stop, { once: true });
      if (opts.signal?.aborted) {
        stop();
      }
      try {
        const first = await Promise.race([acquiring, stopped.promise]);
        if (first === "stopped") {
          abandoned = settled;
          throw refused();
        }
        lease = first;
      } finally {
        clearTimeout(timer);
        opts.signal?.removeEventListener("abort", stop);
      }
      for (const hostname of route.hostnames) {
        await answers(lease, hostname);
      }
      // Compose-format starts stop their graph when the shared owner exits
      // under them; a native-format run does the same through `onLost`.
      lease.exited.then(
        () => {
          if (!releasing) {
            onLost?.();
          }
        },
        () => undefined
      );
    },
    release: async () => {
      releasing = true;
      // An abandoned acquisition that has finished by now is released as a
      // held lease; one still in flight is settled by its recorded intent.
      if (!lease && abandoned) {
        lease = await Promise.race([abandoned, sleep(0).then(() => undefined)]);
      }
      if (lease) {
        await lease.releaseAfterCleanup();
        // If the shared owner had exited, that release fell back to a
        // recovery that verifies the run but records nothing for the lease.
        // Confirm it once more as a native-format caller: after an ordinary
        // release this finds the owner's record and returns; after an exited
        // owner it records the settlement, so the runtime's history stops
        // keeping the run's journal for a lease nobody will settle again.
        // The lease itself is already released, so a refusal here only costs
        // that journal its place in the history; it must not fail the stop.
        await (opts.recoverLease ?? recoverNativeHttpsLease)({
          runtime: opts.runtime,
          identity: lease.identity,
          releasedIsFinal: true,
        }).catch(() => undefined);
      } else if (intent) {
        const settling = (opts.recoverLease ?? recoverNativeHttpsLease)({
          runtime: opts.runtime,
          identity: intent,
          releasedIsFinal: true,
        });
        if (abandoned) {
          // The owner that stalled the request may stall this too. A stopped
          // start does not wait for it again: the record stays, and the next
          // start in the project settles the lease before it begins.
          settling.catch(() => undefined);
          const first = await Promise.race([
            settling.then(() => "settled" as const),
            sleep(ABANDONED_SETTLE_MS).then(() => "stalled" as const),
          ]);
          if (first === "stalled") {
            throw refused();
          }
        } else {
          await settling;
        }
      } else {
        return;
      }
      lease = undefined;
      intent = undefined;
      await opts.clear();
    },
  };
}
