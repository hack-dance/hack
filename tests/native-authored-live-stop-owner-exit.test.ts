import { expect, spyOn, test } from "bun:test";
import {
  waitForNativeAuthoredLostFrontendOwner,
  waitForNativeAuthoredStopOwnerExit,
} from "../src/backends/native-authored-live-stop.ts";
import { captureNativeAuthoredProcessIncarnation } from "../src/backends/native-authored-process-incarnation.ts";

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
// owner here is this test's child, captured as the CLI captures it: a recorded
// frontend other than this process stands for one that is gone, since the
// owner's parent no longer matches it.
async function owner() {
  const child = Bun.spawn(["/bin/sleep", "30"], {
    stdout: "ignore",
    detached: true,
  });
  const original = await captureNativeAuthoredProcessIncarnation({
    pid: child.pid,
    selected: "/bin/sleep",
    remaining: budget,
  });
  return { child, original };
}
async function goneFrontend(): Promise<number> {
  const frontend = Bun.spawn(["true"], { stdout: "ignore" });
  await frontend.exited;
  return frontend.pid;
}
test("HACK-2775: a recovery waits for the owner of a lost frontend to exit, and only then", async () => {
  const parent = await goneFrontend();
  const { child, original } = await owner();
  let announced = 0;
  // The owner exits only once the wait has started: a slow census on a
  // loaded host must not see it gone before it is announced.
  expect(
    await waitForNativeAuthoredLostFrontendOwner({
      original: { ...original, parent },
      waitMs: 30_000,
      onWaiting: () => {
        announced++;
        setTimeout(() => child.kill("SIGTERM"), 300);
      },
    })
  ).toBe("exited");
  expect(announced).toBe(1);
  await child.exited;
  // An owner already gone is not waited for or announced.
  expect(
    await waitForNativeAuthoredLostFrontendOwner({
      original: { ...original, parent },
      waitMs: 30_000,
      onWaiting: () => announced++,
    })
  ).toBe("exited");
  expect(announced).toBe(1);
}, 30_000);
test("HACK-2775: an owner still running at the bound is named; a present frontend, another boot or a reused PID is never waited for", async () => {
  const parent = await goneFrontend();
  const { child, original } = await owner();
  try {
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
        original: { ...original, parent },
        signal: controller.signal,
        waitMs: 30_000,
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
        original: { ...original, parent, boot: "earlier-boot" },
        waitMs: 30_000,
        onWaiting,
      })
    ).toBe("exited");
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        original: { ...original, parent, birth: "Mon Jan  1 00:00:00 2001" },
        waitMs: 30_000,
        onWaiting,
      })
    ).toBe("exited");
    expect(announced).toBe(0);
  } finally {
    child.kill("SIGKILL");
    await child.exited;
  }
}, 30_000);

// HACK-2797 (seen on a real VM at load 110): the first census of the wait
// expired, and the wait took that for a present frontend, so the recovery ran
// at once against the owner that was still stopping and refused. A census
// that cannot be read is no answer: the wait reads again within its budget.
test("HACK-2797: a census that cannot be read does not end the wait for a lost frontend's owner", async () => {
  const parent = await goneFrontend();
  const { child, original } = await owner();
  const spawn = Bun.spawn;
  let failed = 0;
  const census = spyOn(Bun, "spawn").mockImplementation(((
    command: string[],
    options: Parameters<typeof Bun.spawn>[1]
  ) => {
    if (command[0] === "/bin/ps" && failed === 0) {
      failed++;
      // A census child that ends without a listing, as an expired one does.
      return spawn(["/usr/bin/false"], options);
    }
    return spawn(command, options);
  }) as typeof Bun.spawn);
  let announced = 0;
  try {
    setTimeout(() => child.kill("SIGTERM"), 1000);
    expect(
      await waitForNativeAuthoredLostFrontendOwner({
        original: { ...original, parent },
        waitMs: 30_000,
        onWaiting: () => announced++,
      })
    ).toBe("exited");
    expect(failed).toBe(1);
    expect(announced).toBe(1);
  } finally {
    census.mockRestore();
    child.kill("SIGKILL");
    await child.exited;
  }
}, 30_000);
test("HACK-2797 review: a census that keeps refusing decides nothing after a few reads instead of stalling the command", async () => {
  const parent = await goneFrontend();
  const { child, original } = await owner();
  const spawn = Bun.spawn;
  let reads = 0;
  const census = spyOn(Bun, "spawn").mockImplementation(((
    command: string[],
    options: Parameters<typeof Bun.spawn>[1]
  ) => {
    if (command[0] === "/bin/ps") {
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
    child.kill("SIGKILL");
    await child.exited;
  }
}, 30_000);
