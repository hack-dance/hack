import { describe, expect, test } from "bun:test";
import {
  type ModelCheck,
  parseModelJobs,
  runModelChecks,
  runModelPlan,
} from "../scripts/lib/tla-model-pool.ts";

describe("model scheduling", () => {
  const cases = [
    ["start-graph", "positive"],
    ["start-graph", "negative"],
    ["runtime-service", "positive"],
    ["runtime-service", "negative"],
    ["start-graph", "positive-reboot"],
    ["step-store", "positive"],
  ] as const;

  function plan(
    run: (index: number, lane: number) => Promise<void>
  ): ModelCheck[] {
    return cases.map(([model, control], index) => ({
      model,
      control,
      run: (lane) => run(index, lane),
    }));
  }

  test("only the two longest positive controls run alone after the pool drains", async () => {
    const started: number[] = [];
    let running = 0;
    let peak = 0;
    const checks = plan(async (index, lane) => {
      if (index === 0 || index === 2) {
        expect(running).toBe(0);
        expect(lane).toBe(0);
      }
      started.push(index);
      running += 1;
      peak = Math.max(peak, running);
      await Promise.resolve();
      running -= 1;
    });
    await runModelPlan({ checks, jobs: 4, controller: new AbortController() });
    expect(peak).toBe(4);
    expect(started).toEqual([1, 3, 4, 5, 0, 2]);
    expect(running).toBe(0);
  });

  test("one job keeps the original order", async () => {
    const started: number[] = [];
    const checks = plan(async (index) => {
      started.push(index);
    });
    await runModelPlan({ checks, jobs: 1, controller: new AbortController() });
    expect(started).toEqual([0, 1, 2, 3, 4, 5]);
  });

  for (const index of [1, 0]) {
    test(`failure or cancellation at check ${index} stops later exclusive work`, async () => {
      for (const fail of [true, false]) {
        const controller = new AbortController();
        const started: number[] = [];
        const checks = plan(async (id) => {
          started.push(id);
          if (id === index) {
            if (fail) {
              throw new Error("control failed");
            }
            controller.abort();
          }
        });
        const result = runModelPlan({ checks, jobs: 4, controller });
        if (fail) {
          await expect(result).rejects.toThrow("control failed");
        } else {
          await result;
        }
        expect(started).toContain(index);
        expect(started.includes(0)).toBe(index === 0);
        expect(started).not.toContain(2);
        expect(controller.signal.aborted).toBe(true);
      }
    });
  }
});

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
