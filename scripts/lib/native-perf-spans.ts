/**
 * Pure span-aggregation and before/after benchmark-diff helpers for Hack v5
 * native performance profiling (HACK-3487 / HACK-3478).
 *
 * Consumes `hack.timings/1` JSONL files via `readTimingLine` and optional
 * `hack-native-perf-matched/1` benchmark JSON reports without spawning
 * external processes or performing filesystem I/O.
 */

import {
  readTimingLine,
  type TimingRecord,
} from "../../src/lib/timing-record.ts";

export interface NumericSummary {
  readonly count: number;
  readonly median: number;
  readonly p95: number;
  readonly min: number;
  readonly max: number;
}

export interface TraceSpanSummary {
  readonly trace: string;
  readonly totalMs: number;
  readonly stepTotalsMs: Readonly<Record<string, number>>;
  readonly stepCounts: Readonly<Record<string, number>>;
  readonly recordCount: number;
  readonly truncated: boolean;
}

export interface StepAggregate {
  readonly step: string;
  readonly traceCount: number;
  readonly totalCalls: number;
  readonly medianMs: number;
  readonly p95Ms: number;
  readonly minMs: number;
  readonly maxMs: number;
  readonly shareOfTotalPct: number | null;
}

export interface SpanDiffRow {
  readonly step: string;
  readonly baselineMedianMs: number | null;
  readonly candidateMedianMs: number | null;
  readonly deltaMs: number | null;
  readonly changePct: number | null;
  readonly speedup: number | null;
}

export interface ParsedTimingSeries {
  readonly traces: readonly TraceSpanSummary[];
  readonly skippedLines: number;
  readonly totalMedianMs: number | null;
  readonly steps: readonly StepAggregate[];
}

export interface MatchedMetricPoint {
  readonly median: number;
}

export interface MatchedShapeReport {
  readonly shape: string;
  readonly native: {
    readonly commands: Readonly<Record<string, MatchedMetricPoint | null>>;
    readonly idleMemoryProjectUpBytes?: {
      readonly footprint?: MatchedMetricPoint | null;
      readonly rss?: MatchedMetricPoint | null;
    };
    readonly hostDiskAllocatedBytes?: number | null;
  };
  readonly compose?: {
    readonly commands: Readonly<Record<string, MatchedMetricPoint | null>>;
    readonly idleMemoryProjectUpBytes?: {
      readonly footprint?: MatchedMetricPoint | null;
      readonly rss?: MatchedMetricPoint | null;
    };
    readonly hostDiskAllocatedBytes?: number | null;
  };
}

export interface BenchmarkReportDiffRow {
  readonly shape: string;
  readonly metric: string;
  readonly unit: "s" | "MB";
  readonly beforeNative: number | null;
  readonly afterNative: number | null;
  readonly compose: number | null;
  readonly delta: number | null;
  readonly changePct: number | null;
  readonly afterVsComposeRatio: number | null;
}

export function summarizeMs(values: readonly number[]): NumericSummary {
  const finite = values
    .filter((value) => Number.isFinite(value))
    .sort((a, b) => a - b);
  if (finite.length === 0) {
    return {
      count: 0,
      median: Number.NaN,
      p95: Number.NaN,
      min: Number.NaN,
      max: Number.NaN,
    };
  }
  const mid = Math.floor(finite.length / 2);
  const median =
    finite.length % 2 === 1
      ? (finite[mid] ?? Number.NaN)
      : ((finite[mid - 1] ?? 0) + (finite[mid] ?? 0)) / 2;
  const p95Index = Math.min(
    finite.length - 1,
    Math.max(0, Math.ceil(finite.length * 0.95) - 1)
  );
  return {
    count: finite.length,
    median,
    p95: finite[p95Index] ?? Number.NaN,
    min: finite[0] ?? Number.NaN,
    max: finite.at(-1) ?? Number.NaN,
  };
}

function groupRecordsByTrace(documents: readonly string[]): {
  readonly byTrace: Map<string, TimingRecord[]>;
  readonly skippedLines: number;
} {
  const byTrace = new Map<string, TimingRecord[]>();
  let skippedLines = 0;

  for (const doc of documents) {
    for (const rawLine of doc.split(/\r?\n/)) {
      const line = rawLine.trim();
      if (line.length === 0) {
        continue;
      }
      const record = readTimingLine(line);
      if (!record) {
        skippedLines += 1;
        continue;
      }
      const existing = byTrace.get(record.trace);
      if (existing) {
        existing.push(record);
      } else {
        byTrace.set(record.trace, [record]);
      }
    }
  }

  return { byTrace, skippedLines };
}

function summarizeTrace(
  trace: string,
  records: readonly TimingRecord[]
): TraceSpanSummary {
  const stepTotals: Record<string, number> = {};
  const stepCounts: Record<string, number> = {};
  let truncated = false;
  let maxEndUs = 0;

  for (const rec of records) {
    if (rec.step === "timings.truncated") {
      truncated = true;
    }
    const durMs = rec.dur_us / 1000;
    stepTotals[rec.step] = (stepTotals[rec.step] ?? 0) + durMs;
    stepCounts[rec.step] = (stepCounts[rec.step] ?? 0) + 1;
    const endUs = rec.start_us + rec.dur_us;
    if (endUs > maxEndUs) {
      maxEndUs = endUs;
    }
  }

  return {
    trace,
    totalMs: stepTotals["command.total"] ?? maxEndUs / 1000,
    stepTotalsMs: stepTotals,
    stepCounts,
    recordCount: records.length,
    truncated,
  };
}

function aggregateSteps(
  traces: readonly TraceSpanSummary[],
  totalMedianMs: number | null
): StepAggregate[] {
  const allSteps = new Set<string>();
  for (const t of traces) {
    for (const step of Object.keys(t.stepTotalsMs)) {
      allSteps.add(step);
    }
  }

  const steps: StepAggregate[] = [];
  for (const step of allSteps) {
    const perTraceMs: number[] = [];
    let totalCalls = 0;
    for (const t of traces) {
      const ms = t.stepTotalsMs[step];
      if (ms !== undefined) {
        perTraceMs.push(ms);
        totalCalls += t.stepCounts[step] ?? 0;
      }
    }
    const stats = summarizeMs(perTraceMs);
    const shareOfTotalPct =
      totalMedianMs !== null && totalMedianMs > 0
        ? (stats.median / totalMedianMs) * 100
        : null;
    steps.push({
      step,
      traceCount: stats.count,
      totalCalls,
      medianMs: stats.median,
      p95Ms: stats.p95,
      minMs: stats.min,
      maxMs: stats.max,
      shareOfTotalPct,
    });
  }

  steps.sort((a, b) => b.medianMs - a.medianMs || a.step.localeCompare(b.step));
  return steps;
}

/**
 * Parse one or more `hack.timings/1` JSONL documents and aggregate per-step
 * summed durations across traces, ranked by descending median duration.
 */
export function parseTimingDocuments(
  documents: readonly string[]
): ParsedTimingSeries {
  const { byTrace, skippedLines } = groupRecordsByTrace(documents);
  const traces: TraceSpanSummary[] = [];
  for (const [trace, records] of byTrace.entries()) {
    traces.push(summarizeTrace(trace, records));
  }

  const totalSummary = summarizeMs(traces.map((t) => t.totalMs));
  const totalMedianMs =
    totalSummary.count > 0 && Number.isFinite(totalSummary.median)
      ? totalSummary.median
      : null;

  return {
    traces,
    skippedLines,
    totalMedianMs,
    steps: aggregateSteps(traces, totalMedianMs),
  };
}

/**
 * Compare two aggregated `hack.timings/1` series (`baseline` vs `candidate`),
 * sorted by largest absolute regression/improvement first.
 */
export function compareTimingSeries(opts: {
  readonly baseline: ParsedTimingSeries;
  readonly candidate: ParsedTimingSeries;
}): readonly SpanDiffRow[] {
  const baseByStep = new Map(opts.baseline.steps.map((s) => [s.step, s]));
  const candByStep = new Map(opts.candidate.steps.map((s) => [s.step, s]));
  const allSteps = new Set([...baseByStep.keys(), ...candByStep.keys()]);
  const rows: SpanDiffRow[] = [];

  for (const step of allSteps) {
    const base = baseByStep.get(step)?.medianMs ?? null;
    const cand = candByStep.get(step)?.medianMs ?? null;
    const deltaMs = base !== null && cand !== null ? cand - base : null;
    const changePct =
      base !== null && cand !== null && base > 0
        ? ((cand - base) / base) * 100
        : null;
    const speedup =
      base !== null && cand !== null && cand > 0 ? base / cand : null;
    rows.push({
      step,
      baselineMedianMs: base,
      candidateMedianMs: cand,
      deltaMs,
      changePct,
      speedup,
    });
  }

  rows.sort((a, b) => {
    const absA = Math.abs(
      a.deltaMs ?? a.candidateMedianMs ?? a.baselineMedianMs ?? 0
    );
    const absB = Math.abs(
      b.deltaMs ?? b.candidateMedianMs ?? b.baselineMedianMs ?? 0
    );
    return absB - absA || a.step.localeCompare(b.step);
  });

  return rows;
}

/**
 * Compare two `benchmark-native-perf.ts` JSON reports (`before` vs `after`)
 * to generate a concise PR before/after delta table.
 */
export function compareBenchmarkReports(opts: {
  readonly beforeShapes: readonly MatchedShapeReport[];
  readonly afterShapes: readonly MatchedShapeReport[];
}): readonly BenchmarkReportDiffRow[] {
  const beforeMap = new Map(opts.beforeShapes.map((s) => [s.shape, s]));
  const afterMap = new Map(opts.afterShapes.map((s) => [s.shape, s]));
  const shapes = [...new Set([...beforeMap.keys(), ...afterMap.keys()])];
  const rows: BenchmarkReportDiffRow[] = [];

  for (const shape of shapes) {
    const before = beforeMap.get(shape);
    const after = afterMap.get(shape);
    const cmdNames = new Set([
      ...Object.keys(before?.native.commands ?? {}),
      ...Object.keys(after?.native.commands ?? {}),
    ]);
    for (const cmd of cmdNames) {
      const bVal = before?.native.commands[cmd]?.median ?? null;
      const aVal = after?.native.commands[cmd]?.median ?? null;
      const cVal =
        after?.compose?.commands[cmd]?.median ??
        before?.compose?.commands[cmd]?.median ??
        null;
      rows.push(
        buildBenchmarkDiffRow({
          shape,
          metric: cmd,
          unit: "s",
          beforeNative: bVal,
          afterNative: aVal,
          compose: cVal,
        })
      );
    }

    const toMb = (bytes: number | null | undefined): number | null =>
      typeof bytes === "number" && Number.isFinite(bytes)
        ? bytes / (1024 * 1024)
        : null;

    const fpBefore = toMb(
      before?.native.idleMemoryProjectUpBytes?.footprint?.median
    );
    const fpAfter = toMb(
      after?.native.idleMemoryProjectUpBytes?.footprint?.median
    );
    const fpCompose = toMb(
      after?.compose?.idleMemoryProjectUpBytes?.footprint?.median ??
        before?.compose?.idleMemoryProjectUpBytes?.footprint?.median
    );
    if (fpBefore !== null || fpAfter !== null) {
      rows.push(
        buildBenchmarkDiffRow({
          shape,
          metric: "idle_footprint",
          unit: "MB",
          beforeNative: fpBefore,
          afterNative: fpAfter,
          compose: fpCompose,
        })
      );
    }

    const diskBefore = toMb(before?.native.hostDiskAllocatedBytes);
    const diskAfter = toMb(after?.native.hostDiskAllocatedBytes);
    const diskCompose = toMb(
      after?.compose?.hostDiskAllocatedBytes ??
        before?.compose?.hostDiskAllocatedBytes
    );
    if (diskBefore !== null || diskAfter !== null) {
      rows.push(
        buildBenchmarkDiffRow({
          shape,
          metric: "host_disk",
          unit: "MB",
          beforeNative: diskBefore,
          afterNative: diskAfter,
          compose: diskCompose,
        })
      );
    }
  }

  return rows;
}

function buildBenchmarkDiffRow(opts: {
  readonly shape: string;
  readonly metric: string;
  readonly unit: "s" | "MB";
  readonly beforeNative: number | null;
  readonly afterNative: number | null;
  readonly compose: number | null;
}): BenchmarkReportDiffRow {
  const { beforeNative, afterNative, compose } = opts;
  const delta =
    beforeNative !== null && afterNative !== null
      ? afterNative - beforeNative
      : null;
  const changePct =
    beforeNative !== null && afterNative !== null && beforeNative > 0
      ? ((afterNative - beforeNative) / beforeNative) * 100
      : null;
  const afterVsComposeRatio =
    afterNative !== null && compose !== null && afterNative > 0
      ? compose / afterNative
      : null;
  return {
    ...opts,
    delta,
    changePct,
    afterVsComposeRatio,
  };
}

function fmtMs(value: number | null): string {
  return value === null || !Number.isFinite(value)
    ? "—"
    : `${value.toFixed(1)} ms`;
}

function fmtSignedMs(value: number | null): string {
  if (value === null || !Number.isFinite(value)) {
    return "—";
  }
  const sign = value > 0 ? "+" : "";
  return `${sign}${value.toFixed(1)} ms`;
}

function fmtSignedPct(value: number | null): string {
  if (value === null || !Number.isFinite(value)) {
    return "—";
  }
  const sign = value > 0 ? "+" : "";
  return `${sign}${value.toFixed(1)}%`;
}

export function renderSingleSeriesMarkdown(opts: {
  readonly title: string;
  readonly series: ParsedTimingSeries;
  readonly top?: number;
}): string {
  const limit = opts.top ?? 20;
  const shown = opts.series.steps.slice(0, limit);
  const lines = [
    `### ${opts.title} (traces=${opts.series.traces.length}, median total=${fmtMs(opts.series.totalMedianMs)})`,
    "",
    "| Step | Median | p95 | Min..Max | Share of total | Calls |",
    "| --- | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const s of shown) {
    const share =
      s.shareOfTotalPct === null ? "—" : `${s.shareOfTotalPct.toFixed(1)}%`;
    lines.push(
      `| \`${s.step}\` | ${fmtMs(s.medianMs)} | ${fmtMs(s.p95Ms)} | ${s.minMs.toFixed(1)}..${s.maxMs.toFixed(1)} ms | ${share} | ${s.totalCalls} |`
    );
  }
  return lines.join("\n");
}

export function renderSpanDiffMarkdown(opts: {
  readonly baselineLabel: string;
  readonly candidateLabel: string;
  readonly rows: readonly SpanDiffRow[];
  readonly top?: number;
}): string {
  const limit = opts.top ?? 20;
  const shown = opts.rows.slice(0, limit);
  const lines = [
    `### Span Diff: ${opts.candidateLabel} vs ${opts.baselineLabel}`,
    "",
    `| Step | ${opts.baselineLabel} | ${opts.candidateLabel} | Delta | Change | Speedup |`,
    "| --- | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const r of shown) {
    const speedup =
      r.speedup === null || !Number.isFinite(r.speedup)
        ? "—"
        : `${r.speedup.toFixed(2)}x`;
    lines.push(
      `| \`${r.step}\` | ${fmtMs(r.baselineMedianMs)} | ${fmtMs(r.candidateMedianMs)} | ${fmtSignedMs(r.deltaMs)} | ${fmtSignedPct(r.changePct)} | ${speedup} |`
    );
  }
  return lines.join("\n");
}

export function renderBenchmarkDiffMarkdown(
  rows: readonly BenchmarkReportDiffRow[]
): string {
  const lines = [
    "### Before vs After Native Performance",
    "",
    "| Shape | Metric | Before | After | Delta | Change | After vs Compose |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const r of rows) {
    const fmtVal = (v: number | null) => {
      if (v === null || !Number.isFinite(v)) {
        return "—";
      }
      return r.unit === "s" ? `${v.toFixed(2)} s` : `${v.toFixed(0)} MB`;
    };
    const fmtDelta = (v: number | null) => {
      if (v === null || !Number.isFinite(v)) {
        return "—";
      }
      const sign = v > 0 ? "+" : "";
      return r.unit === "s"
        ? `${sign}${v.toFixed(2)} s`
        : `${sign}${v.toFixed(0)} MB`;
    };
    const ratio =
      r.afterVsComposeRatio === null
        ? "—"
        : `${r.afterVsComposeRatio.toFixed(2)}x${
            r.afterVsComposeRatio >= 5
              ? " (5x aim)"
              : r.afterVsComposeRatio >= 2
                ? " (2x target)"
                : ""
          }`;
    lines.push(
      `| \`${r.shape}\` | \`${r.metric}\` | ${fmtVal(r.beforeNative)} | ${fmtVal(r.afterNative)} | ${fmtDelta(r.delta)} | ${fmtSignedPct(r.changePct)} | ${ratio} |`
    );
  }
  return lines.join("\n");
}
