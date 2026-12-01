import { expect, spyOn, test } from "bun:test";
import {
  waitForNativeAuthoredLostFrontendOwner,
  waitForNativeAuthoredStopOwnerExit,
} from "../src/backends/native-authored-live-stop.ts";
import { captureNativeAuthoredProcessIncarnation } from "../src/backends/native-authored-process-incarnation.ts";

import { installFixtureProcessCensus } from "./helpers/fixture-process-census.ts";

const budget = () => 60_000;

// An open input pipe keeps the owner alive until the test ends it.
function spawnOwner(detached = false) {
  return Bun.spawn(["/bin/cat"], { detached, stdin: "pipe", stdout: "ignore" });
}

async function reapOwner(child: ReturnType<typeof spawnOwner>) {
  child.stdin.end();
  await child.exited;
}

// HACK-2715 review round 2 (seen on a real VM): after a dispatched stop whose
// cleanup could not remove the run, the requester waits, bounded, for the
// recorded owner process to exit, so `hack down` can settle the run by the
// dead-owner recovery in the same command instead of reporting "unconfirmed".
test("HACK-2715 review round 2: a stop requester sees its owner exit, and only then", async () => {
  const owner = spawnOwner();
  let observedAlive = false;
  try {
    expect(
      await waitForNativeAuthoredStopOwnerExit(
        owner.pid,
        () => {
          // The requester checks its budget after observing a live owner.
          if (!observedAlive) {
            observedAlive = true;
            owner.stdin.end();
          }
          return budget();
        },
        undefined
      )
    ).toBe(true);
    expect(observedAlive).toBe(true);
  } finally {
    await reapOwner(owner);
  }

  // An owner that stays up is reported as not exited once the bound passes.
  const stays = spawnOwner();
  try {
    expect(
      await waitForNativeAuthoredStopOwnerExit(
        stays.pid,
        budget,
        undefined,
        300
      )
    ).toBe(false);
    // A canceled stop does not wait.
    const controller = new AbortController();
    controller.abort();
    expect(
      await waitForNativeAuthoredStopOwnerExit(
        stays.pid,
        budget,
        controller.signal
      )
    ).toBe(false);
    // An expired stop budget ends the wait too.
    expect(
      await waitForNativeAuthoredStopOwnerExit(
        stays.pid,
        () => {
          throw new Error("expired");
        },
        undefined
      )
    ).toBe(false);
  } finally {
    await reapOwner(stays);
  }
  // Never this process, and never an invalid pid.
  for (const pid of [process.pid, 0, 1, -5, 1.5]) {
    expect(
      await waitForNativeAuthoredStopOwnerExit(pid, budget, undefined, 100)
    ).toBe(false);
  }
});

// HACK-2775 (seen on a real VM): once the foreground `hack up` is gone, its
// graph owner stops the run by itself and exits. A recovery waits, bounded,
// for that exit; with the frontend still present it does not wait at all. The
// owner here is this test's child, captured as the CLI captures it: a recorded
// frontend other than this process stands for one that is gone, since the
// owner's parent no longer matches it.
async function withOwner(
  frontend: number,
  check: (
    child: ReturnType<typeof spawnOwner>,
    original: Awaited<
      ReturnType<typeof captureNativeAuthoredProcessIncarnation>
    >
  ) => Promise<void>
) {
  const child = spawnOwner(true);
  const restore = installFixtureProcessCensus(
    () => [process.pid, frontend, child.pid],
    { queryEachPid: true }
  );
  try {
    const original = await captureNativeAuthoredProcessIncarnation({
      pid: child.pid,
      selected: "/bin/cat",
      remaining: budget,
    });
    await check(child, original);
  } finally {
    restore();
    await reapOwner(child);
  }
}
async function goneFrontend(): Promise<number> {
  const frontend = Bun.spawn(["true"], { stdout: "ignore" });
  await frontend.exited;
  return frontend.pid;
}
test("HACK-2775: a recovery waits for the owner of a lost frontend to exit, and only then", async () => {
  const parent = await goneFrontend();
  await withOwner(parent, async (child, original) => {
    let announced = 0;
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        waitMs: 30_000,
        original: { ...original, parent },
        onWaiting: () => {
          announced++;
          // A slow census must observe the owner alive before we let it exit.
          child.stdin.end();
        },
      })
    ).toBe("exited");
    expect(announced).toBe(1);
    await child.exited;
    // An owner already gone is not waited for or announced.
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        waitMs: 30_000,
        original: { ...original, parent },
        onWaiting: () => announced++,
      })
    ).toBe("exited");
    expect(announced).toBe(1);
  });
}, 30_000);
test("HACK-2775: an owner still running at the bound is named; a present frontend, another boot or a reused PID is never waited for", async () => {
  const parent = await goneFrontend();
  await withOwner(parent, async (_child, original) => {
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        original: { ...original, parent },
        waitMs: 2000,
      })
    ).toBe("running");
    // An interrupted wait ends at once and reports the same.
    const controller = new AbortController();
    controller.abort();
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        waitMs: 30_000,
        original: { ...original, parent },
        signal: controller.signal,
      })
    ).toBe("running");
    let announced = 0;
    const onWaiting = () => announced++;
    // The owner is still the child of its recorded frontend (this process).
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        waitMs: 30_000,
        original,
        onWaiting,
      })
    ).toBe("frontend-present");
    // A record of an earlier host boot, or a live process that only shares
    // the recorded PID (another birth), is not the owner.
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        waitMs: 30_000,
        original: { ...original, parent, boot: "earlier-boot" },
        onWaiting,
      })
    ).toBe("exited");
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        waitMs: 30_000,
        original: { ...original, parent, birth: "Mon Jan  1 00:00:00 2001" },
        onWaiting,
      })
    ).toBe("exited");
    expect(announced).toBe(0);
  });
}, 30_000);

// HACK-2797 (seen on a real VM at load 110): the first census of the wait
// expired, and the wait took that for a present frontend, so the recovery ran
// at once against the owner that was still stopping and refused. A census
// that cannot be read is no answer: the wait reads again within its budget.
test("HACK-2797: a census that cannot be read does not end the wait for a lost frontend's owner", async () => {
  const parent = await goneFrontend();
  await withOwner(parent, async (child, original) => {
    const spawn = Bun.spawn;
    let failed = 0;
    const census = spyOn(Bun, "spawn").mockImplementation(((
      command: string[],
      options: Parameters<typeof Bun.spawn>[1]
    ) => {
      if (command[0] === "/bin/ps" && command[1] === "-Aww" && failed === 0) {
        failed++;
        // A census child that ends without a listing, as an expired one does.
        return spawn(["/usr/bin/false"], options);
      }
      return spawn(command, options);
    }) as typeof Bun.spawn);
    let announced = 0;
    try {
      expect(
        await waitForNativeAuthoredLostFrontendOwner({
          original: { ...original, parent },
          waitMs: 30_000,
          onWaiting: () => {
            announced++;
            child.stdin.end();
          },
        })
      ).toBe("exited");
      expect(failed).toBe(1);
      expect(announced).toBe(1);
    } finally {
      census.mockRestore();
    }
  });
}, 30_000);
test("HACK-2797 review: a census that keeps refusing decides nothing after a few reads instead of stalling the command", async () => {
  const parent = await goneFrontend();
  await withOwner(parent, async (_child, original) => {
    const spawn = Bun.spawn;
    let reads = 0;
    const census = spyOn(Bun, "spawn").mockImplementation(((
      command: string[],
      options: Parameters<typeof Bun.spawn>[1]
    ) => {
      if (command[0] === "/bin/ps" && command[1] === "-Aww") {
        reads++;
        return spawn(["/usr/bin/false"], options);
      }
      return spawn(command, options);
    }) as typeof Bun.spawn);
    let announced = 0;
    const started = performance.now();
    try {
      expect(
        await waitForNativeAuthoredLostFrontendOwner({
          original: { ...original, parent },
          waitMs: 60_000,
          onWaiting: () => announced++,
        })
      ).toBe("frontend-present");
      expect(performance.now() - started).toBeLessThan(20_000);
      expect(announced).toBe(0);
      expect(reads).toBeGreaterThanOrEqual(3);
      // An invalid bound decides nothing at once.
      expect(
        await waitForNativeAuthoredLostFrontendOwner({
          original: { ...original, parent },
          waitMs: Number.NaN,
        })
      ).toBe("frontend-present");
    } finally {
      census.mockRestore();
    }
  });
}, 30_000);
