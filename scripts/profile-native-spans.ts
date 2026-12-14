#!/usr/bin/env bun
/**
 * Summarize `hack.timings/1` JSONL traces, compare baseline vs candidate
 * timing files, or diff two `benchmark-native-perf.ts` JSON reports for PR
 * before/after tables (HACK-3487 / HACK-3478).
 *
 * Examples:
 *   bun scripts/profile-native-spans.ts --input run1.jsonl --input run2.jsonl
 *   bun scripts/profile-native-spans.ts --baseline smol.jsonl --candidate vmm.jsonl
 *   bun scripts/profile-native-spans.ts --before-report before.json --after-report after.json
 */

import { readFileSync } from "node:fs";
import {
  compareBenchmarkReports,
  compareTimingSeries,
  type MatchedShapeReport,
  parseTimingDocuments,
  renderBenchmarkDiffMarkdown,
  renderSingleSeriesMarkdown,
  renderSpanDiffMarkdown,
} from "./lib/native-perf-spans.ts";

interface CliOptions {
  readonly inputs: readonly string[];
  readonly baselines: readonly string[];
  readonly candidates: readonly string[];
  readonly baselineLabel: string;
  readonly candidateLabel: string;
  readonly beforeReport?: string;
  readonly afterReport?: string;
  readonly format: "markdown" | "json";
  readonly top: number;
}

function usage(): string {
  return [
    "Usage: bun scripts/profile-native-spans.ts [options]",
    "",
    "Modes:",
    "  --input <file>                  Summarize one or more hack.timings/1 JSONL files",
    "  --baseline <file>               Baseline hack.timings/1 file (repeatable)",
    "  --candidate <file>              Candidate hack.timings/1 file (repeatable)",
    "  --before-report <file>          Before JSON report from benchmark-native-perf.ts",
    "  --after-report <file>           After JSON report from benchmark-native-perf.ts",
    "",
    "Options:",
    "  --baseline-label <label>        Label for baseline column (default: baseline)",
    "  --candidate-label <label>       Label for candidate column (default: candidate)",
    "  --format <markdown|json>        Output format (default: markdown)",
    "  --top <n>                       Max rows shown in markdown tables (default: 20)",
    "  -h, --help                      Show this help message",
  ].join("\n");
}

function requireValue(
  argv: readonly string[],
  index: number,
  flag: string
): string {
  const value = argv[index + 1];
  if (value === undefined || value.startsWith("-")) {
    throw new Error(`Missing value for ${flag}`);
  }
  return value;
}

interface MutableCliOptions {
  inputs: string[];
  baselines: string[];
  candidates: string[];
  baselineLabel: string;
  candidateLabel: string;
  beforeReport?: string;
  afterReport?: string;
  format: "markdown" | "json";
  top: number;
}

function applyFlagValue(
  state: MutableCliOptions,
  flag: string,
  value: string
): void {
  switch (flag) {
    case "--input":
      state.inputs.push(value);
      return;
    case "--baseline":
      state.baselines.push(value);
      return;
    case "--candidate":
      state.candidates.push(value);
      return;
    case "--baseline-label":
      state.baselineLabel = value;
      return;
    case "--candidate-label":
      state.candidateLabel = value;
      return;
    case "--before-report":
      state.beforeReport = value;
      return;
    case "--after-report":
      state.afterReport = value;
      return;
    case "--format":
      if (value !== "markdown" && value !== "json") {
        throw new Error(
          `Invalid --format "${value}" (expected markdown or json)`
        );
      }
      state.format = value;
      return;
    case "--top": {
      const parsed = Number.parseInt(value, 10);
      if (!Number.isSafeInteger(parsed) || parsed < 1) {
        throw new Error("--top must be a positive integer");
      }
      state.top = parsed;
      return;
    }
    default:
      throw new Error(`Unknown argument: ${flag}`);
  }
}

function parseArgs(argv: readonly string[]): CliOptions {
  const state: MutableCliOptions = {
    inputs: [],
    baselines: [],
    candidates: [],
    baselineLabel: "baseline",
    candidateLabel: "candidate",
    format: "markdown",
    top: 20,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i] ?? "";
    if (arg === "-h" || arg === "--help") {
      console.log(usage());
      process.exit(0);
    }
    const value = requireValue(argv, i, arg);
    applyFlagValue(state, arg, value);
    i += 1;
  }

  return state;
}

function readShapesFromReport(path: string): readonly MatchedShapeReport[] {
  const parsed: unknown = JSON.parse(readFileSync(path, "utf8"));
  if (
    typeof parsed !== "object" ||
    parsed === null ||
    !("shapes" in parsed) ||
    !Array.isArray(parsed.shapes)
  ) {
    throw new Error(
      `Invalid benchmark report JSON at ${path}: missing shapes array`
    );
  }
  return parsed.shapes as readonly MatchedShapeReport[];
}

function main(): void {
  const opts = parseArgs(process.argv.slice(2));

  if (opts.beforeReport || opts.afterReport) {
    if (!(opts.beforeReport && opts.afterReport)) {
      throw new Error("Both --before-report and --after-report are required");
    }
    const rows = compareBenchmarkReports({
      beforeShapes: readShapesFromReport(opts.beforeReport),
      afterShapes: readShapesFromReport(opts.afterReport),
    });
    if (opts.format === "json") {
      console.log(JSON.stringify({ mode: "benchmark-diff", rows }, null, 2));
      return;
    }
    console.log(renderBenchmarkDiffMarkdown(rows));
    return;
  }

  if (opts.baselines.length > 0 || opts.candidates.length > 0) {
    if (opts.baselines.length === 0 || opts.candidates.length === 0) {
      throw new Error("Both --baseline and --candidate files are required");
    }
    const baseline = parseTimingDocuments(
      opts.baselines.map((p) => readFileSync(p, "utf8"))
    );
    const candidate = parseTimingDocuments(
      opts.candidates.map((p) => readFileSync(p, "utf8"))
    );
    const rows = compareTimingSeries({ baseline, candidate });
    if (opts.format === "json") {
      console.log(
        JSON.stringify(
          {
            mode: "span-diff",
            baseline: {
              label: opts.baselineLabel,
              traces: baseline.traces.length,
              totalMedianMs: baseline.totalMedianMs,
            },
            candidate: {
              label: opts.candidateLabel,
              traces: candidate.traces.length,
              totalMedianMs: candidate.totalMedianMs,
            },
            rows,
          },
          null,
          2
        )
      );
      return;
    }
    console.log(
      renderSpanDiffMarkdown({
        baselineLabel: opts.baselineLabel,
        candidateLabel: opts.candidateLabel,
        rows,
        top: opts.top,
      })
    );
    return;
  }

  if (opts.inputs.length === 0) {
    throw new Error(
      "Provide --input, --baseline/--candidate, or --before-report/--after-report"
    );
  }
  const series = parseTimingDocuments(
    opts.inputs.map((p) => readFileSync(p, "utf8"))
  );
  if (opts.format === "json") {
    console.log(JSON.stringify({ mode: "single", ...series }, null, 2));
    return;
  }
  console.log(
    renderSingleSeriesMarkdown({
      title: "Native Span Breakdown",
      series,
      top: opts.top,
    })
  );
}

main();
