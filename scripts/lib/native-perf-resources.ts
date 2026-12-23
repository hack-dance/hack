import { lstatSync, realpathSync } from "node:fs";
import { dirname, isAbsolute, join } from "node:path";
import { isRecord } from "../../src/lib/guards.ts";
import { round } from "./native-perf-bench.ts";

type Counter = {
  readonly pid: number;
  readonly cpuSeconds: number | null;
};

function sumCpu(rows: readonly Counter[]) {
  let total = 0;
  for (const row of rows) {
    if (
      row.cpuSeconds === null ||
      !Number.isFinite(row.cpuSeconds) ||
      row.cpuSeconds < 0
    ) {
      return null;
    }
    total += row.cpuSeconds;
  }
  return round(total);
}

/** Only process IDs and counters belong in the report. Never store argv. */
export function cpuObservation(opts: {
  readonly sampledAtMs: number;
  readonly vm: readonly Counter[];
  readonly helpers: readonly Counter[];
}) {
  return {
    sampledAtMs: opts.sampledAtMs,
    vmPids: opts.vm.map((row) => row.pid),
    helperPids: opts.helpers.map((row) => row.pid),
    vmCpuSeconds: opts.vm.length ? sumCpu(opts.vm) : null,
    helperCpuSeconds: sumCpu(opts.helpers),
    cpuSecondsByPid: Object.fromEntries(
      [...opts.vm, ...opts.helpers].map((row) => [row.pid, row.cpuSeconds])
    ),
  };
}

type CpuObservation = ReturnType<typeof cpuObservation>;

function samePids(a: readonly number[], b: readonly number[]) {
  return a.length === b.length && a.every((pid) => b.includes(pid));
}

// A counter reset on one PID cannot be offset by growth on a different PID.
// Require continuity across every available read, including warm snapshots.
function cpuDelta(points: readonly CpuObservation[]) {
  let previous = points[0];
  if (!previous?.vmPids.length || points.length < 2) {
    return null;
  }
  let delta = 0;
  for (const [index, point] of points.entries()) {
    const pids = [...point.vmPids, ...point.helperPids];
    if (
      !Number.isFinite(point.sampledAtMs) ||
      (index > 0 && point.sampledAtMs <= previous.sampledAtMs) ||
      !samePids(previous.vmPids, point.vmPids) ||
      !samePids(previous.helperPids, point.helperPids) ||
      new Set(pids).size !== pids.length
    ) {
      return null;
    }
    for (const pid of pids) {
      const before = previous.cpuSecondsByPid[pid];
      const after = point.cpuSecondsByPid[pid];
      if (
        before == null ||
        after == null ||
        !Number.isFinite(after) ||
        before < 0 ||
        after < before
      ) {
        return null;
      }
      delta += after - before;
    }
    previous = point;
  }
  return delta;
}

export function summarizeCpuWindow(points: readonly CpuObservation[]) {
  const first = points[0];
  const last = points.at(-1);
  const elapsed =
    first && last ? (last.sampledAtMs - first.sampledAtMs) / 1000 : 0;
  const valid = elapsed > 0 && Number.isFinite(elapsed);
  const delta = valid ? cpuDelta(points) : null;
  return {
    windowSeconds: valid ? round(elapsed) : null,
    cpuDeltaSeconds: delta === null ? null : round(delta),
    cpuPercentOfOneCore:
      delta === null ? null : round((100 * delta) / elapsed, 2),
  };
}

/** Include the requested span between process reads, even if the first
 * footprint measurement alone takes longer than the nominal window. */
export async function collectWindow<
  T extends { readonly sampledAtMs: number },
>(opts: {
  readonly windowMs: number;
  readonly intervalMs: number;
  readonly now: () => number;
  readonly pause: (ms: number) => Promise<void>;
  readonly snapshot: () => T;
}) {
  let last = opts.snapshot();
  const finish = last.sampledAtMs + opts.windowMs;
  const points = [last];
  while (last.sampledAtMs < finish) {
    const next = Math.min(last.sampledAtMs + opts.intervalMs, finish);
    await opts.pause(Math.max(0, next - opts.now()));
    last = opts.snapshot();
    points.push(last);
  }
  return points;
}

function byteCount(value: unknown) {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0
    ? value
    : null;
}

/** A missing member invalidates its sum. Empty, observed lists are valid. */
export function sumBytes(values: readonly (number | null)[]) {
  let sum = 0;
  for (const value of values) {
    if (value === null || byteCount(value) === null) {
      return null;
    }
    sum += value;
  }
  return byteCount(sum);
}

const DU_LINE = /^(\d+)[ \t]+[^\r\n]+\r?\n?$/;
const DECIMAL = /^\d+$/;
type SizeResult = { readonly exitCode: number; readonly stdout: string };

export function allocatedBytes(result: SizeResult) {
  const match = DU_LINE.exec(result.stdout);
  return result.exitCode === 0 && match
    ? byteCount(Number(match[1]) * 1024)
    : null;
}

/** Each distinct configured tag is inspected once. Shared layers can recur
 * across images, so these are logical bytes, never allocated host storage. */
export function logicalImageBytes(
  images: readonly string[],
  inspect: (ref: string) => SizeResult
) {
  if (!images.length) {
    return null;
  }
  const sizes: (number | null)[] = [];
  for (const ref of new Set(images)) {
    const { exitCode, stdout } = inspect(ref);
    const raw = stdout.trim();
    if (exitCode !== 0 || !DECIMAL.test(raw)) {
      return null;
    }
    sizes.push(byteCount(Number(raw)));
  }
  return sumBytes(sizes);
}

function usageSum(list: unknown, field: string) {
  if (!Array.isArray(list)) {
    return null;
  }
  return sumBytes(
    list.map((entry: unknown) =>
      isRecord(entry) ? byteCount(entry[field]) : null
    )
  );
}

/** Docker uses -1 when a size is unknown. Keep independent categories usable. */
export function engineDiskUsage(data: unknown) {
  const df = isRecord(data) ? data : {};
  const volumes = Array.isArray(df.Volumes)
    ? df.Volumes.map((volume: unknown) =>
        isRecord(volume) ? volume.UsageData : null
      )
    : null;
  return {
    engineImagesBytes: byteCount(df.LayersSize),
    engineVolumesBytes: usageSum(volumes, "Size"),
    engineContainersRwBytes: usageSum(df.Containers, "SizeRw"),
    engineBuildCacheBytes: usageSum(df.BuildCache, "Size"),
  };
}

/** Read only the pool's supplied Unix socket. Refuse redirects and error bodies. */
export async function queryUnixEngineDf(opts: {
  readonly socketPath: string;
  readonly nativeHome: string;
}) {
  try {
    const { socketPath, nativeHome } = opts;
    // The pool uses a short alias to fit macOS socket paths. Canonicalize
    // its parent only, since realpath can fail on a socket with EOPNOTSUPP.
    const run = join(nativeHome, ".hack-local/run");
    const parent = realpathSync(dirname(socketPath));
    if (
      !(
        isAbsolute(socketPath) &&
        (parent === run || parent.startsWith(`${run}/`)) &&
        lstatSync(socketPath).isSocket()
      )
    ) {
      return engineDiskUsage(null);
    }
    const response = await fetch("http://localhost/system/df", {
      unix: socketPath,
      redirect: "error",
      signal: AbortSignal.timeout(30_000),
    });
    if (response.status === 200) {
      return engineDiskUsage(await response.json());
    }
    await response.body?.cancel();
  } catch {
    // Disk telemetry is optional. Preserve unavailable measurements as null.
  }
  return engineDiskUsage(null);
}
