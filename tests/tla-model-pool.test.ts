import { describe, expect, test } from "bun:test";
import {
  parseModelJobs,
  runModelChecks,
} from "../scripts/lib/tla-model-pool.ts";

describe("TLA model pool", () => {
  test("runs one check at a time unless --jobs says otherwise", () => {
    expect(parseModelJobs([])).toBe(1);
    expect(parseModelJobs(["--jobs=4"])).toBe(4);
    for (const invalid of [
      ["--jobs=0"],
      ["--jobs=100"],
      ["--jobs=2.5"],
      ["--jobs"],
      ["4"],
      ["--jobs=4", "--jobs=4"],
    ]) {
      expect(() => parseModelJobs(invalid)).toThrow("Usage");
    }
  });

  test("runs every check once and never runs two checks in one lane", async () => {
    const jobs = 3;
    const busy = new Set<number>();
    const ran: number[] = [];
    let peak = 0;
    const checks = Array.from(
      { length: 20 },
      (_, index) => async (lane: number) => {
        expect(lane).toBeGreaterThanOrEqual(0);
        expect(lane).toBeLessThan(jobs);
        expect(busy.has(lane)).toBe(false);
        busy.add(lane);
        peak = Math.max(peak, busy.size);
        await Promise.resolve();
        busy.delete(lane);
        ran.push(index);
      }
    );
    await runModelChecks({ checks, jobs, controller: new AbortController() });
    expect(ran.sort((a, b) => a - b)).toEqual(checks.map((_, index) => index));
    expect(peak).toBe(jobs);
  });

  test("the first failure aborts running checks, starts no more and waits for them to end", async () => {
    const controller = new AbortController();
    const events: string[] = [];
    const checks = [
      async () => {
        await Promise.resolve();
        throw new Error("control failed");
      },
      // Settles only once aborted, like a Java child that is then killed.
      () =>
        new Promise<void>((settle) => {
          controller.signal.addEventListener("abort", () => {
            events.push("peer ended");
            settle();
          });
        }),
      () => {
        events.push("started after failure");
        return Promise.resolve();
      },
    ];
    await expect(
      runModelChecks({ checks, jobs: 2, controller })
    ).rejects.toThrow("control failed");
    expect(events).toEqual(["peer ended"]);
  });

  test("an interrupted gate starts nothing and reports no failure of its own", async () => {
    const controller = new AbortController();
    controller.abort();
    let started = 0;
    await runModelChecks({
      checks: [
        () => {
          started += 1;
          return Promise.resolve();
        },
      ],
      jobs: 2,
      controller,
    });
    expect(started).toBe(0);
  });
});
