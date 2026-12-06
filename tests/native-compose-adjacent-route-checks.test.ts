import { expect, test } from "bun:test";
import { nativeComposeAdjacentRouteChecks } from "../src/lib/native-compose-command.ts";

// Every shape of a prepared `up` or `restart`, with what each reuse point does.
// `arm`: arming takes the entry guard's routing check as its own.
// `pass`: the first finalization pass stands on the verified route transition.
const SHAPES = [
  { storage: false, builds: 0, afterHooks: false, arm: true, pass: true },
  { storage: false, builds: 0, afterHooks: true, arm: true, pass: false },
  { storage: false, builds: 1, afterHooks: false, arm: false, pass: true },
  { storage: false, builds: 2, afterHooks: true, arm: false, pass: false },
  { storage: true, builds: 0, afterHooks: false, arm: false, pass: true },
  { storage: true, builds: 0, afterHooks: true, arm: false, pass: false },
  { storage: true, builds: 1, afterHooks: false, arm: false, pass: true },
  { storage: true, builds: 1, afterHooks: true, arm: false, pass: false },
] as const;

test("arming takes the guard's routing check only when no enrollment and no build run between them", () => {
  for (const { arm, pass: _pass, ...shape } of SHAPES) {
    expect([
      shape,
      nativeComposeAdjacentRouteChecks(shape).armFollowsGuard,
    ]).toEqual([shape, arm]);
  }
});

test("a verified route transition stands in for one following check, and only without an after hook", () => {
  for (const { arm: _arm, pass, ...shape } of SHAPES) {
    const checks = nativeComposeAdjacentRouteChecks(shape);
    // Nothing verified yet: every check before the transition reads routing.
    expect([shape, checks.takeVerifiedTransition()]).toEqual([shape, false]);
    checks.transitionVerified();
    expect([shape, checks.takeVerifiedTransition()]).toEqual([shape, pass]);
    // One use: the second finalization pass and anything later read again.
    expect(checks.takeVerifiedTransition()).toBe(false);
    expect(checks.takeVerifiedTransition()).toBe(false);
  }
});
