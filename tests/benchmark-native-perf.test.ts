import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildAlternatingSchedule,
  formatBytes,
  formatRatioVsCompose,
  formatSeconds,
  materializeMultiFileTree,
  parseFootprintMetrics,
  parsePsCpuSeconds,
  parsePsRows,
  parseTopMemBytes,
  renderComparisonTable,
  summarizeNumbers,
} from "../scripts/lib/native-perf-bench.ts";

const REPO_ROOT = resolve(import.meta.dir, "..");

describe("native-perf matched benchmark helpers", () => {
  test("buildAlternatingSchedule alternates native and compose order per pair", () => {
    expect(buildAlternatingSchedule(0)).toEqual([]);
    expect(buildAlternatingSchedule(4)).toEqual([
      ["native", "compose"],
      ["compose", "native"],
      ["native", "compose"],
      ["compose", "native"],
    ]);
  });

  test("summarizeNumbers computes median, nearest-rank p95, min, and max", () => {
    expect(summarizeNumbers([])).toEqual({
      n: 0,
      median: null,
      p95: null,
      min: null,
      max: null,
      samples: [],
    });

    const odd = summarizeNumbers([5.1, 2.3, 4.4, Number.NaN, 1.2, 3.0]);
    expect(odd.n).toBe(5);
    expect(odd.median).toBe(3);
    expect(odd.min).toBe(1.2);
    expect(odd.max).toBe(5.1);
    expect(odd.p95).toBe(5.1);

    const even = summarizeNumbers([1, 2, 3, 4]);
    expect(even.median).toBe(2.5);
  });

  test("parsePsCpuSeconds and parsePsRows decode macOS ps output", () => {
    expect(parsePsCpuSeconds("0:01.25")).toBeCloseTo(1.25, 4);
    expect(parsePsCpuSeconds("12:34.50")).toBeCloseTo(754.5, 4);
    expect(parsePsCpuSeconds("1-02:03:04.5")).toBeCloseTo(93_784.5, 4);

    const rows = parsePsRows(
      [
        "  123 524288 0:15.20 /opt/hack-vmm --machine-dir /tmp/hnp-a/n",
        "  456  10240 0:00.40 /opt/hack-native graph serve",
        "malformed line",
      ].join("\n")
    );
    expect(rows).toHaveLength(2);
    expect(rows[0]).toEqual({
      pid: 123,
      rssBytes: 524_288 * 1024,
      cpuSeconds: 15.2,
      command: "/opt/hack-vmm --machine-dir /tmp/hnp-a/n",
    });
  });

  test("parseFootprintMetrics extracts current and peak phys_footprint bytes", () => {
    const sample = [
      "hack-vmm [78509]: 64-bit",
      "        Footprint: 400 MB",
      "        phys_footprint: 1998585856 B",
      "        phys_footprint_peak: 2415919104 B",
    ].join("\n");
    expect(parseFootprintMetrics(sample)).toEqual({
      physFootprintBytes: 1_998_585_856,
      physFootprintPeakBytes: 2_415_919_104,
    });
    expect(parseFootprintMetrics("no metrics")).toEqual({
      physFootprintBytes: null,
      physFootprintPeakBytes: null,
    });
  });

  test("parseTopMemBytes handles macOS top memory suffixes", () => {
    expect(parseTopMemBytes("550M")).toBe(550 * 1024 * 1024);
    expect(parseTopMemBytes("1.5G+")).toBe(Math.round(1.5 * 1024 ** 3));
    expect(parseTopMemBytes("invalid")).toBeNull();
  });

  test("formatRatioVsCompose classifies 5x aim, 2x target, ahead, and behind", () => {
    expect(
      formatRatioVsCompose({ nativeValue: 0.2, composeValue: 1.2 }).status
    ).toBe("aim-5x");
    expect(
      formatRatioVsCompose({ nativeValue: 0.5, composeValue: 1.3 }).status
    ).toBe("target-2x");
    expect(
      formatRatioVsCompose({ nativeValue: 1.0, composeValue: 1.3 }).status
    ).toBe("ahead");
    const behind = formatRatioVsCompose({
      nativeValue: 4.5,
      composeValue: 1.3,
    });
    expect(behind.status).toBe("behind");
    expect(behind.label).toContain("worse");
  });

  test("materializeMultiFileTree writes deterministic files and manifest", () => {
    const tempDir = mkdtempSync(join(tmpdir(), "hack-perf-tree-"));
    try {
      const result = materializeMultiFileTree({
        rootDir: tempDir,
        dirCount: 3,
        filesPerDir: 4,
      });
      expect(result.totalFiles).toBe(13);
      expect(result.totalBytes).toBeGreaterThan(0);
      const manifest = JSON.parse(
        readFileSync(join(tempDir, "manifest.json"), "utf8")
      ) as { fileCount: number };
      expect(manifest.fileCount).toBe(12);
    } finally {
      rmSync(tempDir, { recursive: true, force: true });
    }
  });

  test("renderComparisonTable formats markdown table with ratios", () => {
    const md = renderComparisonTable({
      title: "web-postgres",
      subtitle: "5 alternating pairs",
      rows: [
        {
          metric: "Warm up",
          nativeText: formatSeconds(0.4),
          composeText: formatSeconds(1.2),
          nativeValue: 0.4,
          composeValue: 1.2,
        },
        {
          metric: "Idle memory",
          nativeText: formatBytes(300 * 1024 * 1024),
          composeText: formatBytes(1500 * 1024 * 1024),
          nativeValue: 300 * 1024 * 1024,
          composeValue: 1500 * 1024 * 1024,
        },
      ],
    });
    expect(md).toContain("### web-postgres");
    expect(md).toContain("3.00x better (meets >=2x target)");
    expect(md).toContain("5.00x better (meets 5-10x aim)");
  });

  test("perf-multiservice fixture defines all 6 services and Dockerfile build", () => {
    const fixtureRoot = join(REPO_ROOT, "scripts/fixtures/perf-multiservice");
    const composePath = join(fixtureRoot, ".hack/docker-compose.yml");
    expect(existsSync(composePath)).toBe(true);
    expect(existsSync(join(fixtureRoot, "api/Dockerfile"))).toBe(true);
    const parsed = Bun.YAML.parse(readFileSync(composePath, "utf8")) as {
      services: Record<string, Record<string, unknown>>;
    };
    expect(Object.keys(parsed.services).sort()).toEqual([
      "api",
      "cache",
      "db",
      "migrate",
      "web",
      "worker",
    ]);
    expect(parsed.services.api?.build).toBeDefined();
  });

  test("benchmark-native-perf.ts --dry-run prints valid JSON plan without side effects", () => {
    const result = Bun.spawnSync(
      [
        process.execPath,
        join(REPO_ROOT, "scripts/benchmark-native-perf.ts"),
        "--dry-run",
        "--pairs",
        "3",
        "--shape",
        "all",
      ],
      { cwd: REPO_ROOT, timeout: 30_000 }
    );
    expect(result.exitCode).toBe(0);
    const plan = JSON.parse(result.stdout.toString()) as {
      schema: string;
      dryRun: boolean;
      config: { shapes: string[]; pairs: number; schedule: string[][] };
    };
    expect(plan.schema).toBe("hack-native-perf-matched/1");
    expect(plan.dryRun).toBe(true);
    expect(plan.config.shapes).toEqual(["web-postgres", "multi-service"]);
    expect(plan.config.pairs).toBe(3);
    expect(plan.config.schedule).toHaveLength(3);
  });
});
