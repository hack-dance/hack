import { expect, test } from "bun:test";
import {
  waitForNativeAuthoredLostFrontendOwner,
  waitForNativeAuthoredStopOwnerExit,
} from "../src/backends/native-authored-live-stop.ts";

const budget = () => 60_000;

// HACK-2715 review round 2 (seen on a real VM): after a dispatched stop whose
// cleanup could not remove the run, the requester waits, bounded, for the
// recorded owner process to exit, so `hack down` can settle the run by the
// dead-owner recovery in the same command instead of reporting "unconfirmed".
test("HACK-2715 review round 2: a stop requester sees its owner exit, and only then", async () => {
  const owner = Bun.spawn(["sleep", "30"], { stdout: "ignore" });
  setTimeout(() => owner.kill("SIGTERM"), 200);
  expect(
    await waitForNativeAuthoredStopOwnerExit(owner.pid, budget, undefined)
  ).toBe(true);
  await owner.exited;

  // An owner that stays up is reported as not exited once the bound passes.
  const stays = Bun.spawn(["sleep", "30"], { stdout: "ignore" });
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
    stays.kill("SIGKILL");
    await stays.exited;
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
// owner here is this test's child: a recorded frontend other than this process
// stands for one that is gone, since the owner's parent no longer matches it.
function incarnation(pid: number, parent: number) {
  return {
    pid,
    group: pid,
    parent,
  } as unknown as Parameters<
    typeof waitForNativeAuthoredLostFrontendOwner
  >[0]["original"];
}
async function goneFrontend(): Promise<number> {
  const frontend = Bun.spawn(["true"], { stdout: "ignore" });
  await frontend.exited;
  return frontend.pid;
}
test("HACK-2775: a recovery waits for the owner of a lost frontend to exit, and only then", async () => {
  const parent = await goneFrontend();
  const owner = Bun.spawn(["sleep", "30"], {
    stdout: "ignore",
    detached: true,
  });
  let announced = 0;
  setTimeout(() => owner.kill("SIGTERM"), 300);
  expect(
    await waitForNativeAuthoredLostFrontendOwner({
      original: incarnation(owner.pid, parent),
      onWaiting: () => announced++,
    })
  ).toBe("exited");
  expect(announced).toBe(1);
  await owner.exited;
  // An owner already gone is not waited for or announced.
  expect(
    await waitForNativeAuthoredLostFrontendOwner({
      original: incarnation(owner.pid, parent),
      onWaiting: () => announced++,
    })
  ).toBe("exited");
  expect(announced).toBe(1);
});
test("HACK-2775: an owner still running at the bound is named, and a present frontend is never waited for", async () => {
  const parent = await goneFrontend();
  const owner = Bun.spawn(["sleep", "30"], {
    stdout: "ignore",
    detached: true,
  });
  try {
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        original: incarnation(owner.pid, parent),
        waitMs: 300,
      })
    ).toBe("running");
    // An interrupted wait ends at once and reports the same.
    const controller = new AbortController();
    controller.abort();
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        original: incarnation(owner.pid, parent),
        signal: controller.signal,
      })
    ).toBe("running");
    // The owner is still the child of its recorded frontend (this process):
    // the frontend is present and nothing is awaited.
    let announced = 0;
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        original: incarnation(owner.pid, process.pid),
        onWaiting: () => announced++,
      })
    ).toBe("frontend-present");
    expect(announced).toBe(0);
  } finally {
    owner.kill("SIGKILL");
    await owner.exited;
  }
});
