/**
 * Pure measurement, statistical summary, pair-schedule, and report-formatting
 * helpers for `scripts/benchmark-native-perf.ts`.
 *
 * Kept side-effect-light (except the deterministic multi-file generator) so
 * every parser, schedule, and ratio calculation can be unit-tested without
 * booting a VM or touching Docker.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export type BenchEngine = "native" | "compose";

export type ShapeId = "web-postgres" | "multi-service";

export type NumericSummary = {
  readonly n: number;
  readonly median: number | null;
  readonly p95: number | null;
  readonly min: number | null;
  readonly max: number | null;
  readonly samples: readonly number[];
};

export type CommandSample = {
  readonly shape?: ShapeId;
  readonly pair: number;
  readonly engine: BenchEngine;
  readonly command: string;
  readonly ok: boolean;
  readonly exitCode: number;
  readonly wallSeconds: number;
  readonly first200Seconds?: number | null;
  readonly applicationVerified?: boolean;
  readonly cliCpuSeconds: number | null;
  readonly loadBefore: number;
  readonly loadAfter: number;
  readonly flagged: boolean;
  readonly detail?: string;
};

/** Only fixed diagnostics can reach the report. CLI output can include credentials. */
export function commandFailure(result: {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}): string {
  const output = `${result.stdout}\n${result.stderr}`;
  const reason = [
    [/timed? out|timeout|deadline/i, "timeout"],
    [/permission denied|operation not permitted/i, "permission denied"],
    [/connection refused|cannot connect/i, "connection refused"],
    [/no space left/i, "disk full"],
    [/in use|busy|lease held/i, "resource busy"],
    [/not found|no such file/i, "missing dependency"],
    [/unhealthy|not ready/i, "readiness failure"],
  ] as const;
  const category = reason.find(([pattern]) => pattern.test(output))?.[1];
  return `rc=${result.exitCode}, ${category ?? "command failure"}, stdout=${Buffer.byteLength(result.stdout)}B, stderr=${Buffer.byteLength(result.stderr)}B`;
}

export function sampleFailure(opts: {
  readonly result: Parameters<typeof commandFailure>[0];
  readonly first200Seconds?: number | null;
  readonly markerOk?: boolean;
  readonly slept?: boolean;
  readonly closed?: boolean;
  readonly traced?: boolean;
}): string | undefined {
  if (opts.result.exitCode !== 0) {
    return commandFailure(opts.result);
  }
  if (opts.first200Seconds === null) {
    return "application boot unverified";
  }
  if (opts.markerOk === false) {
    return "database marker missing";
  }
  if (opts.slept === false) {
    return "pause transition unverified";
  }
  if (opts.closed === false) {
    return "endpoint closure unverified";
  }
  if (opts.traced === false) {
    return "timing record missing or incomplete";
  }
}

export type ProcessMemorySnapshot = {
  readonly pid: number;
  readonly name: string;
  readonly rssBytes: number;
  readonly footprintBytes: number | null;
  readonly peakFootprintBytes: number | null;
  readonly cpuSeconds: number;
};

export type FootprintMetrics = {
  readonly physFootprintBytes: number | null;
  readonly physFootprintPeakBytes: number | null;
};

export type MemoryWindowSummary = {
  readonly sampleCount: number;
  readonly medianRssBytes: number | null;
  readonly peakRssBytes: number | null;
  readonly medianFootprintBytes: number | null;
  readonly peakFootprintBytes: number | null;
  readonly cpuDeltaSeconds: number | null;
  readonly windowSeconds: number;
  readonly cpuPercentOfOneCore: number | null;
};

export type DiskBreakdown = {
  readonly totalBytes: number;
  readonly providersBytes?: number;
  readonly artifactsBytes?: number;
  readonly vmDisksBytes?: number;
  readonly cliHomeBytes?: number;
  readonly projectBytes?: number;
  readonly engineImagesBytes?: number;
  readonly engineVolumesBytes?: number;
  readonly engineContainersRwBytes?: number;
  readonly engineBuildCacheBytes?: number;
  readonly sharedWithOtherProjects?: boolean;
};

const PS_LINE = /^\s*(\d+)\s+(\d+)\s+(\S+)\s+(.*)$/;
const CPU_TIME = /^(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)$/;
const PHYS_FOOTPRINT = /^\s*phys_footprint:\s+(\d+)\s+B\s*$/m;
const PHYS_FOOTPRINT_PEAK = /^\s*phys_footprint_peak:\s+(\d+)\s+B\s*$/m;
const TOP_MEM_UNIT: Record<string, number> = {
  B: 1,
  K: 1024,
  M: 1024 ** 2,
  G: 1024 ** 3,
  T: 1024 ** 4,
};
const TOP_MEM_PATTERN = /^([\d.]+)([BKMGT])[+-]?$/;

/**
 * Generates an alternating ABBA pair schedule so neither engine systematically
 * sees earlier or later host drift across `pairs` matched rounds.
 *
 * Pair 1: `[native, compose]`
 * Pair 2: `[compose, native]`
 * Pair 3: `[native, compose]`
 * ...
 */
export function buildAlternatingSchedule(
  pairs: number
): readonly (readonly [BenchEngine, BenchEngine])[] {
  const count = Math.max(0, Math.floor(pairs));
  const schedule: [BenchEngine, BenchEngine][] = [];
  for (let index = 0; index < count; index += 1) {
    schedule.push(
      index % 2 === 0 ? ["native", "compose"] : ["compose", "native"]
    );
  }
  return schedule;
}

/** Computes median, nearest-rank p95, min, and max over finite numbers. */
export function summarizeNumbers(values: readonly number[]): NumericSummary {
  const finite = values
    .filter((value) => Number.isFinite(value))
    .sort((a, b) => a - b);
  if (finite.length === 0) {
    return {
      n: 0,
      median: null,
      p95: null,
      min: null,
      max: null,
      samples: [],
    };
  }
  const middle = Math.floor(finite.length / 2);
  const medianValue =
    finite.length % 2 === 1
      ? (finite[middle] ?? null)
      : ((finite[middle - 1] ?? 0) + (finite[middle] ?? 0)) / 2;
  const p95Index = Math.max(0, Math.ceil(finite.length * 0.95) - 1);
  return {
    n: finite.length,
    median: medianValue === null ? null : round(medianValue, 4),
    p95: round(finite[p95Index] ?? 0, 4),
    min: round(finite[0] ?? 0, 4),
    max: round(finite.at(-1) ?? 0, 4),
    samples: finite.map((value) => round(value, 4)),
  };
}

/** Rounds a finite number to `digits` decimal places. */
export function round(value: number, digits = 3): number {
  const scale = 10 ** digits;
  return Math.round(value * scale) / scale;
}

/** Parses `ps -o time=` cumulative CPU time into seconds. */
export function parsePsCpuSeconds(text: string): number {
  const match = CPU_TIME.exec(text.trim());
  if (!match) {
    return 0;
  }
  return (
    Number(match[1] ?? 0) * 86_400 +
    Number(match[2] ?? 0) * 3600 +
    Number(match[3]) * 60 +
    Number(match[4])
  );
}

/** Parses `ps -A -ww -o pid=,rss=,time=,command=` rows. */
export function parsePsRows(output: string): readonly {
  readonly pid: number;
  readonly rssBytes: number;
  readonly cpuSeconds: number;
  readonly command: string;
}[] {
  const rows: {
    pid: number;
    rssBytes: number;
    cpuSeconds: number;
    command: string;
  }[] = [];
  for (const line of output.split("\n")) {
    const match = PS_LINE.exec(line);
    if (!match) {
      continue;
    }
    const pid = Number(match[1]);
    const rssKib = Number(match[2]);
    if (!(Number.isInteger(pid) && Number.isFinite(rssKib))) {
      continue;
    }
    rows.push({
      pid,
      rssBytes: rssKib * 1024,
      cpuSeconds: parsePsCpuSeconds(match[3] ?? ""),
      command: match[4] ?? "",
    });
  }
  return rows;
}

/**
 * Parses `footprint --format bytes --noCategories --pid <pid>` output for both
 * current `phys_footprint` and `phys_footprint_peak`.
 */
export function parseFootprintMetrics(output: string): FootprintMetrics {
  const current = PHYS_FOOTPRINT.exec(output);
  const peak = PHYS_FOOTPRINT_PEAK.exec(output);
  return {
    physFootprintBytes: current ? Number(current[1]) : null,
    physFootprintPeakBytes: peak ? Number(peak[1]) : null,
  };
}

/** Parses a macOS `top -stats pid,mem` memory value like `550M` or `1.86G`. */
export function parseTopMemBytes(token: string): number | null {
  const match = TOP_MEM_PATTERN.exec(token.trim());
  if (!match) {
    return null;
  }
  const unit = TOP_MEM_UNIT[match[2] ?? ""];
  if (!unit) {
    return null;
  }
  return Math.round(Number(match[1]) * unit);
}

/**
 * Evaluates a lower-is-better ratio (`compose / native`):
 * - `>= 5.0` => meets 5-10x aim
 * - `>= 2.0` => meets 2-3x target
 * - `>= 1.0` => faster/lighter than Compose, below 2x target
 * - `< 1.0`  => slower/heavier than Compose
 */
export function formatRatioVsCompose(opts: {
  readonly nativeValue: number | null;
  readonly composeValue: number | null;
}): {
  readonly factor: number | null;
  readonly label: string;
  readonly status: "aim-5x" | "target-2x" | "ahead" | "behind" | "n/a";
} {
  const { nativeValue, composeValue } = opts;
  if (
    nativeValue === null ||
    composeValue === null ||
    !(Number.isFinite(nativeValue) && Number.isFinite(composeValue)) ||
    nativeValue <= 0 ||
    composeValue <= 0
  ) {
    return { factor: null, label: "n/a", status: "n/a" };
  }
  const factor = composeValue / nativeValue;
  if (factor >= 5) {
    return {
      factor: round(factor, 2),
      label: `${factor.toFixed(2)}x better (meets 5-10x aim)`,
      status: "aim-5x",
    };
  }
  if (factor >= 2) {
    return {
      factor: round(factor, 2),
      label: `${factor.toFixed(2)}x better (meets >=2x target)`,
      status: "target-2x",
    };
  }
  if (factor >= 1) {
    return {
      factor: round(factor, 2),
      label: `${factor.toFixed(2)}x better (below 2x target)`,
      status: "ahead",
    };
  }
  const slower = nativeValue / composeValue;
  return {
    factor: round(factor, 2),
    label: `${slower.toFixed(2)}x worse`,
    status: "behind",
  };
}

/** Formats bytes into a concise human-readable GiB/MiB string. */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) {
    return "n/a";
  }
  if (bytes >= 1024 ** 3) {
    return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
  }
  if (bytes >= 1024 ** 2) {
    return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  }
  if (bytes >= 1024) {
    return `${(bytes / 1024).toFixed(1)} KiB`;
  }
  return `${Math.round(bytes)} B`;
}

/** Formats seconds into a concise string. */
export function formatSeconds(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) {
    return "n/a";
  }
  return `${seconds.toFixed(2)} s`;
}

/**
 * Materializes a deterministic multi-directory tree of source/data files inside
 * an isolated benchmark workspace so VirtioFS / bind-mount traversal and
 * BuildKit context hashing see a realistic many-file project without bloating
 * the repository checkout.
 */
export function materializeMultiFileTree(opts: {
  readonly rootDir: string;
  readonly dirCount?: number;
  readonly filesPerDir?: number;
}): { readonly totalFiles: number; readonly totalBytes: number } {
  const dirCount = opts.dirCount ?? 30;
  const filesPerDir = opts.filesPerDir ?? 50;
  mkdirSync(opts.rootDir, { recursive: true });
  let totalFiles = 0;
  let totalBytes = 0;
  for (let dirIdx = 0; dirIdx < dirCount; dirIdx += 1) {
    const dirName = `pkg-${String(dirIdx).padStart(2, "0")}`;
    const dirPath = join(opts.rootDir, dirName);
    mkdirSync(dirPath, { recursive: true });
    for (let fileIdx = 0; fileIdx < filesPerDir; fileIdx += 1) {
      const fileName = `mod-${String(fileIdx).padStart(3, "0")}.ts`;
      const content = [
        `// Deterministic benchmark fixture module ${dirName}/${fileName}`,
        `export const MODULE_ID = "${dirName}/${fileName}";`,
        `export const MODULE_INDEX = ${dirIdx * filesPerDir + fileIdx};`,
        `export function checksum(seed: number): number { return (seed * 31 + ${dirIdx * 97 + fileIdx}) >>> 0; }`,
        "",
      ].join("\n");
      writeFileSync(join(dirPath, fileName), content);
      totalFiles += 1;
      totalBytes += Buffer.byteLength(content, "utf8");
    }
  }
  const manifest = `${JSON.stringify({ dirCount, filesPerDir, fileCount: totalFiles }, null, 2)}\n`;
  writeFileSync(join(opts.rootDir, "manifest.json"), manifest);
  totalFiles += 1;
  totalBytes += Buffer.byteLength(manifest, "utf8");
  return { totalFiles, totalBytes };
}

export type ShapeComparisonRow = {
  readonly metric: string;
  readonly nativeText: string;
  readonly composeText: string;
  readonly nativeValue: number | null;
  readonly composeValue: number | null;
};

/** Renders a clean Markdown comparison table for one workload shape. */
export function renderComparisonTable(opts: {
  readonly title: string;
  readonly subtitle: string;
  readonly rows: readonly ShapeComparisonRow[];
}): string {
  const lines: string[] = [
    `### ${opts.title}`,
    "",
    opts.subtitle,
    "",
    "| Metric | Native (`hack-vmm`) | Compose (OrbStack) | Ratio vs Compose (target >=2x, aim 5-10x) |",
    "| --- | ---: | ---: | --- |",
  ];
  for (const row of opts.rows) {
    const ratio = formatRatioVsCompose({
      nativeValue: row.nativeValue,
      composeValue: row.composeValue,
    });
    lines.push(
      `| ${row.metric} | ${row.nativeText} | ${row.composeText} | ${ratio.label} |`
    );
  }
  lines.push("");
  return lines.join("\n");
}

export function summarizeCommandSamples(
  samples: readonly CommandSample[],
  engine: BenchEngine,
  command: string,
  useFirst200 = false
) {
  const qualified = samples.filter((s) => {
    const value = useFirst200 ? s.first200Seconds : s.wallSeconds;
    return (
      s.command === command &&
      s.ok &&
      !s.flagged &&
      typeof value === "number" &&
      Number.isFinite(value) &&
      (!useFirst200 || s.applicationVerified !== false)
    );
  });
  const nativeOnly = ["sleep", "wake", "stopped-pool-up", "pool-stop"].includes(
    command
  );
  const admitted = qualified.filter(
    (s) =>
      s.engine === engine &&
      (nativeOnly ||
        qualified.some(
          (peer) => peer.engine !== engine && peer.pair === s.pair
        ))
  );
  const nums = admitted
    .map((r) => (useFirst200 ? (r.first200Seconds ?? null) : r.wallSeconds))
    .filter((v): v is number => v !== null && Number.isFinite(v));
  return summarizeNumbers(nums);
}

/** Summaries use one observation per arm, from the same shape and round. */
export function summarizePairs(samples: readonly CommandSample[]) {
  const paired = ["warm-up", "ps", "exec", "logs", "restart", "down"];
  return paired.flatMap((command) => {
    const fields = ["wallSeconds", "cliCpuSeconds"] as const;
    const metrics =
      command === "warm-up" || command === "restart"
        ? [...fields, "first200Seconds" as const]
        : fields;
    return metrics.map((field) => {
      const rows = samples.filter(
        (s) =>
          s.command === command &&
          s.ok &&
          !s.flagged &&
          s.exitCode === 0 &&
          (field !== "first200Seconds" || s.applicationVerified === true)
      );
      const pairs = rows.flatMap((n) => {
        if (n.engine !== "native") {
          return [];
        }
        const match = rows.filter(
          (p) => p.pair === n.pair && p.shape === n.shape
        );
        const native = n[field];
        const compose = match.find((s) => s.engine === "compose")?.[field];
        if (
          match.length !== 2 ||
          typeof native !== "number" ||
          typeof compose !== "number" ||
          !Number.isFinite(native) ||
          !Number.isFinite(compose) ||
          native < 0 ||
          compose < 0
        ) {
          return [];
        }
        return [{ pair: n.pair, native, compose }];
      });
      return {
        command,
        field,
        pairIds: pairs.map((p) => p.pair),
        native: summarizeNumbers(pairs.map((p) => p.native)),
        compose: summarizeNumbers(pairs.map((p) => p.compose)),
        composeOverNative: summarizeNumbers(
          pairs
            .filter((p) => p.native > 0 && p.compose > 0)
            .map((p) => p.compose / p.native)
        ),
      };
    });
  });
}
