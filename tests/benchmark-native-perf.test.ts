import { describe, expect, test } from "bun:test";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
} from "node:fs";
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
  summarizeMemorySamples,
  summarizeNumbers,
} from "../scripts/lib/native-perf-bench.ts";
import {
  allocatedBytes,
  collectWindow,
  cpuObservation,
  engineDiskUsage,
  logicalImageBytes,
  queryUnixEngineDf,
  sumBytes,
  summarizeCpuWindow,
} from "../scripts/lib/native-perf-resources.ts";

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

  test("missing VM observations never become zero-byte warm or idle samples", () => {
    const absent = {
      vmPids: [],
      vmRssBytes: 0,
      vmFootprintBytes: null,
      helperRssBytes: 100,
      helperFootprintBytes: 80,
    };
    expect(summarizeMemorySamples([absent])).toEqual({
      medianRssBytes: null,
      peakRssBytes: null,
      medianFootprintBytes: null,
      peakFootprintBytes: null,
    });
    const active = {
      ...absent,
      vmPids: [1],
      vmRssBytes: 200,
      vmFootprintBytes: 120,
    };
    // A failed footprint query leaves the independently observed RSS usable.
    const partial = { ...active, vmRssBytes: 240, helperFootprintBytes: null };
    expect(summarizeMemorySamples([absent, partial])).toMatchObject({
      peakRssBytes: 340,
      peakFootprintBytes: null,
    });
    expect(summarizeMemorySamples([absent, active, partial])).toEqual({
      medianRssBytes: 320,
      peakRssBytes: 340,
      medianFootprintBytes: 200,
      peakFootprintBytes: 200,
    });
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

  test("an unreadable CPU counter never becomes an observed zero", () => {
    const [row] = parsePsRows("  234 123456 - /opt/hack-vmm");
    expect(row).toMatchObject({
      pid: 234,
      rssBytes: 123_456 * 1024,
      cpuSeconds: null,
    });
    expect(parsePsCpuSeconds("0:00.00")).toBe(0);
    expect(parsePsCpuSeconds("102:05.01")).toBeCloseTo(6125.01);
    for (const bad of [
      "",
      "-",
      "0:60",
      "2:99:03",
      "1-35:00:00",
      `${"9".repeat(400)}:10`,
    ]) {
      expect(parsePsCpuSeconds(bad)).toBeNull();
    }
  });

  test("CPU time spans the first and last process reads, excluding the final footprint query", async () => {
    for (const delay of [0, 250, 6000]) {
      let now = 100;
      const points = await collectWindow({
        windowMs: 5000,
        intervalMs: 2000,
        now: () => now,
        pause: async (ms) => {
          now += ms;
        },
        snapshot: () => {
          const sample = cpuObservation({
            sampledAtMs: now,
            vm: [{ pid: 1, cpuSeconds: now / 4000 }],
            helpers: [],
          });
          now += delay;
          return sample;
        },
      });
      expect(points.map((p) => p.sampledAtMs)).toEqual(
        delay === 6000 ? [100, 6100] : [100, 2100, 4100, 5100]
      );
      expect(summarizeCpuWindow(points)).toEqual({
        windowSeconds: delay === 6000 ? 6 : 5,
        cpuDeltaSeconds: delay === 6000 ? 1.5 : 1.25,
        cpuPercentOfOneCore: 25,
      });
    }
  });

  test("process churn or a single counter reset anywhere in the window invalidates CPU", () => {
    const observation = (
      sampledAtMs: number,
      vm: number | null,
      helper: number,
      pid = 42
    ) =>
      cpuObservation({
        sampledAtMs,
        vm: [{ pid, cpuSeconds: vm }],
        helpers: [{ pid: 99, cpuSeconds: helper }],
      });
    const first = observation(0, 1, 2);
    const last = observation(10_000, 3, 9);
    expect(summarizeCpuWindow([first, last])).toEqual({
      windowSeconds: 10,
      cpuDeltaSeconds: 9,
      cpuPercentOfOneCore: 90,
    });
    expect(
      summarizeCpuWindow([first, observation(10_000, 1, 2)]).cpuPercentOfOneCore
    ).toBe(0);
    for (const middle of [
      observation(5000, 0.5, 6),
      observation(5000, 2, 1),
      observation(5000, 2, 6, 44),
      observation(5000, null, 6),
      observation(5000, Number.NaN, 6),
      observation(0, 2, 5),
      observation(5000, 2, 5, 99),
      cpuObservation({ sampledAtMs: 5000, vm: [], helpers: [] }),
    ]) {
      expect(summarizeCpuWindow([first, middle, last])).toEqual({
        windowSeconds: 10,
        cpuDeltaSeconds: null,
        cpuPercentOfOneCore: null,
      });
    }
    expect(summarizeCpuWindow([first])).toEqual({
      windowSeconds: null,
      cpuDeltaSeconds: null,
      cpuPercentOfOneCore: null,
    });
    const observed = { pid: 77, cpuSeconds: 1, command: "synthetic-private" };
    expect(
      JSON.stringify(
        cpuObservation({ sampledAtMs: 0, vm: [observed], helpers: [] })
      )
    ).not.toContain(observed.command);
  });

  test("only complete disk observations contribute to byte totals", () => {
    const ok = (stdout: string) => ({ exitCode: 0, stdout });
    expect(allocatedBytes(ok("12\tfixture with spaces\n"))).toBe(12 * 1024);
    expect(allocatedBytes(ok("0\tempty\n"))).toBe(0);
    expect(allocatedBytes({ exitCode: 1, stdout: "0\tpartial\n" })).toBeNull();
    for (const text of [
      "",
      "12",
      "12\tfile\n15\tmore",
      "-2\tfile",
      "9007199254740991\tfile",
    ]) {
      expect(allocatedBytes(ok(text))).toBeNull();
    }
    expect(sumBytes([3, null])).toBeNull();
    expect(sumBytes([Number.MAX_SAFE_INTEGER, 1])).toBeNull();
    expect(sumBytes([0, 5])).toBe(5);
    const inspected: string[] = [];
    const refs = ["api", "app", "api"];
    expect(
      logicalImageBytes(refs, (ref) => {
        inspected.push(ref);
        return ok("20\n");
      })
    ).toBe(40);
    expect(inspected).toEqual(["api", "app"]);
    expect(logicalImageBytes([], () => ok("0"))).toBeNull();
    for (const reply of [
      { exitCode: 1, stdout: "9" },
      ok(""),
      ok("-1"),
      ok("1.5"),
      ok("1\n2"),
      ok("1e5"),
      ok("9007199254740992"),
    ]) {
      expect(
        logicalImageBytes(refs, (ref) => (ref === "api" ? ok("20") : reply))
      ).toBeNull();
    }
  });

  test("unknown guest storage leaves independently measured categories intact", () => {
    const df = {
      LayersSize: 33,
      Volumes: [{ UsageData: { Size: 11 } }, { UsageData: { Size: 2 } }],
      Containers: [],
      BuildCache: [{ Size: 4 }],
    };
    expect(engineDiskUsage(df)).toEqual({
      engineImagesBytes: 33,
      engineVolumesBytes: 13,
      engineContainersRwBytes: 0,
      engineBuildCacheBytes: 4,
    });
    for (const missing of [
      {},
      { UsageData: {} },
      { UsageData: { Size: -1 } },
      { UsageData: { Size: "5" } },
    ]) {
      expect(
        engineDiskUsage({ ...df, Volumes: [...df.Volumes, missing] })
      ).toEqual({
        engineImagesBytes: 33,
        engineVolumesBytes: null,
        engineContainersRwBytes: 0,
        engineBuildCacheBytes: 4,
      });
    }
    expect(
      engineDiskUsage({ LayersSize: 0, Images: [{ Size: 99 }] })
        .engineImagesBytes
    ).toBe(0);
    expect(
      engineDiskUsage({ Images: [{ Size: 99 }] }).engineImagesBytes
    ).toBeNull();
    expect(
      engineDiskUsage({ Containers: [{ SizeRw: 0 }, {}] })
        .engineContainersRwBytes
    ).toBeNull();
  });

  test("engine usage reads the selected short Unix socket and refuses error replies", async () => {
    const root = realpathSync(mkdtempSync(join(tmpdir(), "df-")));
    const nativeHome = join(root, "n");
    const run = join(nativeHome, ".hack-local/run");
    const short = join(root, "r");
    const socketPath = join(short, "d");
    const seen: string[] = [];
    let status = 200;
    try {
      mkdirSync(run, { recursive: true, mode: 0o700 });
      symlinkSync(run, short);
      const server = Bun.serve({
        unix: socketPath,
        fetch(req) {
          seen.push(`${req.method} ${new URL(req.url).pathname}`);
          return Response.json(
            { LayersSize: 52 },
            { status, headers: { Location: "/unexpected" } }
          );
        },
      });
      try {
        const query = () => queryUnixEngineDf({ nativeHome, socketPath });
        expect((await query()).engineImagesBytes).toBe(52);
        for (status of [302, 500]) {
          expect(await query()).toEqual(engineDiskUsage(null));
        }
        expect(
          await queryUnixEngineDf({
            socketPath,
            nativeHome: join(root, "other"),
          })
        ).toEqual(engineDiskUsage(null));
        expect(seen).toEqual(new Array(3).fill("GET /system/df"));
      } finally {
        await server.stop(true);
      }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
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
