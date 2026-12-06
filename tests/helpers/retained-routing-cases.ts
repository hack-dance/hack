import { test as boundedTest } from "bun:test";
import {
  retainedRoutingFixture,
  retainedRoutingFixtureLifetime,
} from "./retained-routing-adoption.ts";

export type RetainedRoutingFixture = Awaited<
  ReturnType<typeof retainedRoutingFixture>
>;
type Lifetime = ReturnType<typeof retainedRoutingFixtureLifetime>;

/**
 * Ends one case's fixture. Returns no error only when every double and root
 * the case created is restored.
 */
async function endFixture(
  lifetime: Lifetime,
  fixture: RetainedRoutingFixture | undefined
): Promise<{ readonly restored: boolean; readonly failure?: unknown }> {
  if (!lifetime.canRestore()) {
    // Unsettled work keeps the doubles and root; HACK_HOME is still
    // restored so no later file inherits the fixture home (HACK-1327).
    fixture?.releaseEnvironment();
    return {
      restored: false,
      failure: new Error(
        "Retained routing fixture lifetime is unknown; values omitted."
      ),
    };
  }
  if (fixture === undefined) {
    lifetime.retain();
    return {
      restored: false,
      failure: new Error(
        "Retained routing fixture setup is incomplete; values omitted."
      ),
    };
  }
  try {
    await fixture.cleanup();
    return { restored: true };
  } catch (error: unknown) {
    lifetime.retain();
    return { restored: false, failure: error };
  }
}

/**
 * One test file's gated retained-routing cases. Each case gets a fresh
 * fixture as its argument and ends it afterwards. The fixture installs global
 * doubles, so a case refuses while an earlier case's fixture is still active
 * or its lifetime is unknown; the gate reopens only when every double and
 * root that case created is restored. `defaultTimeoutMs` is a hang guard for
 * the case, not a product deadline.
 */
export function createRetainedRoutingCases(defaultTimeoutMs: number) {
  let active = false;
  let uncertain = false;
  return (
    name: string,
    run: (fixture: RetainedRoutingFixture) => Promise<void>,
    timeoutMs = defaultTimeoutMs
  ) =>
    boundedTest(
      name,
      async () => {
        if (active || uncertain) {
          uncertain = true;
          throw new Error(
            "Prior retained routing fixture lifetime is unknown; values omitted."
          );
        }
        active = true;
        const lifetime = retainedRoutingFixtureLifetime(Date.now() + timeoutMs);
        let fixture: RetainedRoutingFixture | undefined;
        let failed = false;
        let failure: unknown;
        try {
          fixture = await retainedRoutingFixture(lifetime, {
            lightweightCompiler: true,
          });
          await run(fixture);
        } catch (error: unknown) {
          failed = true;
          failure = error;
        }
        const end = await endFixture(lifetime, fixture);
        if (end.restored) {
          active = false;
        } else {
          uncertain = true;
        }
        if (failed) {
          throw failure;
        }
        if (!end.restored) {
          throw end.failure;
        }
      },
      timeoutMs
    );
}
