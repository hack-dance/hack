import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  compareBenchmarkReports,
  compareTimingSeries,
  parseTimingDocuments,
  renderBenchmarkDiffMarkdown,
  renderSingleSeriesMarkdown,
  renderSpanDiffMarkdown,
} from "../scripts/lib/native-perf-spans.ts";

const REPO_ROOT = resolve(import.meta.dir, "..");
const tempDirs: string[] = [];

afterEach(() => {
  for (const dir of tempDirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

function timingLine(opts: {
  readonly trace: string;
  readonly span: string;
  readonly step: string;
  readonly startUs: number;
  readonly durUs: number;
}): string {
  return JSON.stringify({
    schema: "hack.timings/1",
    trace: opts.trace,
    span: opts.span,
    parent: null,
    proc: "runtime",
    clock: "host",
    origin_unix_us: 1_700_000_000_000_000,
    origin_mono_us: 1_000_000,
    step: opts.step,
    start_us: opts.startUs,
    dur_us: opts.durUs,
    outcome: "ok",
    attrs: {},
  });
}

describe("native-perf-spans helpers", () => {
  test("parseTimingDocuments aggregates per-step sums across traces and skips invalid lines", () => {
    const trace1 = "a".repeat(32);
    const trace2 = "b".repeat(32);
    const doc = [
      timingLine({
        trace: trace1,
        span: "1".repeat(16),
        step: "command.total",
        startUs: 0,
        durUs: 2_000_000,
      }),
      timingLine({
        trace: trace1,
        span: "2".repeat(16),
        step: "vm.boot",
        startUs: 100_000,
        durUs: 1_200_000,
      }),
      timingLine({
        trace: trace1,
        span: "3".repeat(16),
        step: "container.create",
        startUs: 1_300_000,
        durUs: 150_000,
      }),
      timingLine({
        trace: trace1,
        span: "4".repeat(16),
        step: "container.create",
        startUs: 1_450_000,
        durUs: 250_000,
      }),
      "not-json-garbage",
      timingLine({
        trace: trace2,
        span: "5".repeat(16),
        step: "command.total",
        startUs: 0,
        durUs: 2_400_000,
      }),
      timingLine({
        trace: trace2,
        span: "6".repeat(16),
        step: "vm.boot",
        startUs: 100_000,
        durUs: 1_600_000,
      }),
      timingLine({
        trace: trace2,
        span: "7".repeat(16),
        step: "container.create",
        startUs: 1_700_000,
        durUs: 300_000,
      }),
    ].join("\n");

    const parsed = parseTimingDocuments([doc]);
    expect(parsed.traces).toHaveLength(2);
    expect(parsed.skippedLines).toBe(1);
    expect(parsed.totalMedianMs).toBeCloseTo(2200, 1);

    const vmBoot = parsed.steps.find((s) => s.step === "vm.boot");
    expect(vmBoot?.medianMs).toBeCloseTo(1400, 1);
    expect(vmBoot?.totalCalls).toBe(2);

    const create = parsed.steps.find((s) => s.step === "container.create");
    // trace1 summed 150 + 250 = 400ms; trace2 = 300ms -> median 350ms
    expect(create?.medianMs).toBeCloseTo(350, 1);
    expect(create?.totalCalls).toBe(3);

    const md = renderSingleSeriesMarkdown({
      title: "Warm Start",
      series: parsed,
    });
    expect(md).toContain("`vm.boot`");
    expect(md).toContain("1400.0 ms");
  });

  test("compareTimingSeries computes signed deltas and speedup ratios sorted by impact", () => {
    const base = parseTimingDocuments([
      [
        timingLine({
          trace: "1".repeat(32),
          span: "a".repeat(16),
          step: "command.total",
          startUs: 0,
          durUs: 10_000_000,
        }),
        timingLine({
          trace: "1".repeat(32),
          span: "b".repeat(16),
          step: "vm.boot",
          startUs: 0,
          durUs: 6_000_000,
        }),
        timingLine({
          trace: "1".repeat(32),
          span: "c".repeat(16),
          step: "env.stage",
          startUs: 0,
          durUs: 200_000,
        }),
      ].join("\n"),
    ]);
    const cand = parseTimingDocuments([
      [
        timingLine({
          trace: "2".repeat(32),
          span: "d".repeat(16),
          step: "command.total",
          startUs: 0,
          durUs: 4_000_000,
        }),
        timingLine({
          trace: "2".repeat(32),
          span: "e".repeat(16),
          step: "vm.boot",
          startUs: 0,
          durUs: 2_000_000,
        }),
        timingLine({
          trace: "2".repeat(32),
          span: "f".repeat(16),
          step: "env.stage",
          startUs: 0,
          durUs: 100_000,
        }),
      ].join("\n"),
    ]);

    const diff = compareTimingSeries({ baseline: base, candidate: cand });
    expect(diff[0]?.step).toBe("command.total");
    expect(diff[0]?.deltaMs).toBeCloseTo(-6000, 1);
    expect(diff[0]?.speedup).toBeCloseTo(2.5, 2);

    const bootRow = diff.find((r) => r.step === "vm.boot");
    expect(bootRow?.deltaMs).toBeCloseTo(-4000, 1);
    expect(bootRow?.speedup).toBeCloseTo(3.0, 2);

    const md = renderSpanDiffMarkdown({
      baselineLabel: "next.37",
      candidateLabel: "pr-1573",
      rows: diff,
    });
    expect(md).toContain("Span Diff: pr-1573 vs next.37");
    expect(md).toContain("-4000.0 ms");
    expect(md).toContain("3.00x");
  });

  test("compareBenchmarkReports diffs matched native-perf reports and tags Compose targets", () => {
    const rows = compareBenchmarkReports({
      beforeShapes: [
        {
          shape: "web-postgres",
          native: {
            commands: { warmUp: { median: 4.83 }, exec: { median: 1.09 } },
            idleMemoryProjectUpBytes: {
              footprint: { median: 1860 * 1024 * 1024 },
            },
            hostDiskAllocatedBytes: 1440 * 1024 * 1024,
          },
          compose: {
            commands: { warmUp: { median: 1.1 }, exec: { median: 0.18 } },
            idleMemoryProjectUpBytes: {
              footprint: { median: 1200 * 1024 * 1024 },
            },
            hostDiskAllocatedBytes: 1500 * 1024 * 1024,
          },
        },
      ],
      afterShapes: [
        {
          shape: "web-postgres",
          native: {
            commands: { warmUp: { median: 0.48 }, exec: { median: 0.07 } },
            idleMemoryProjectUpBytes: {
              footprint: { median: 580 * 1024 * 1024 },
            },
            hostDiskAllocatedBytes: 800 * 1024 * 1024,
          },
          compose: {
            commands: { warmUp: { median: 1.1 }, exec: { median: 0.18 } },
            idleMemoryProjectUpBytes: {
              footprint: { median: 1200 * 1024 * 1024 },
            },
            hostDiskAllocatedBytes: 1500 * 1024 * 1024,
          },
        },
      ],
    });

    const warmUp = rows.find((r) => r.metric === "warmUp");
    expect(warmUp?.delta).toBeCloseTo(-4.35, 2);
    expect(warmUp?.afterVsComposeRatio).toBeCloseTo(1.1 / 0.48, 2);

    const fp = rows.find((r) => r.metric === "idle_footprint");
    expect(fp?.delta).toBeCloseTo(-1280, 1);
    expect(fp?.afterVsComposeRatio).toBeCloseTo(1200 / 580, 2);

    const md = renderBenchmarkDiffMarkdown(rows);
    expect(md).toContain("(2x target)");
    expect(md).toContain("`idle_footprint`");
  });

  test("profile-native-spans.ts CLI outputs valid JSON diff for baseline vs candidate", () => {
    const dir = mkdtempSync(join(tmpdir(), "hack-span-prof-"));
    tempDirs.push(dir);
    const baseFile = join(dir, "base.jsonl");
    const candFile = join(dir, "cand.jsonl");
    writeFileSync(
      baseFile,
      `${timingLine({ trace: "a".repeat(32), span: "1".repeat(16), step: "vm.boot", startUs: 0, durUs: 5_000_000 })}\n`
    );
    writeFileSync(
      candFile,
      `${timingLine({ trace: "b".repeat(32), span: "2".repeat(16), step: "vm.boot", startUs: 0, durUs: 2_000_000 })}\n`
    );

    const result = Bun.spawnSync(
      [
        process.execPath,
        join(REPO_ROOT, "scripts/profile-native-spans.ts"),
        "--baseline",
        baseFile,
        "--candidate",
        candFile,
        "--format",
        "json",
      ],
      { cwd: REPO_ROOT, timeout: 30_000 }
    );
    expect(result.exitCode).toBe(0);
    const payload = JSON.parse(result.stdout.toString()) as {
      mode: string;
      rows: Array<{ step: string; deltaMs: number; speedup: number }>;
    };
    expect(payload.mode).toBe("span-diff");
    expect(payload.rows[0]?.step).toBe("vm.boot");
    expect(payload.rows[0]?.deltaMs).toBeCloseTo(-3000, 1);
    expect(payload.rows[0]?.speedup).toBeCloseTo(2.5, 2);
  });
});
