#!/usr/bin/env bun
import { randomBytes } from "node:crypto";
import {
  appendFileSync,
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import {
  arch,
  cpus,
  homedir,
  hostname,
  loadavg,
  release,
  totalmem,
} from "node:os";
import { dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import {
  type BenchEngine,
  buildAlternatingSchedule,
  type CommandSample,
  type DiskBreakdown,
  formatBytes,
  formatSeconds,
  type MemoryWindowSummary,
  materializeMultiFileTree,
  parseFootprintMetrics,
  parsePsRows,
  renderComparisonTable,
  round,
  type ShapeComparisonRow,
  type ShapeId,
  summarizeCommandSamples,
  summarizeNumbers,
} from "./lib/native-perf-bench.ts";
/**
 * Repeatable matched benchmark comparing Hack Native (`hack-vmm`)
 * against Docker Compose (OrbStack) across two project shapes:
 *
 *   1. `web-postgres`  — `examples/configs/web-postgres` (2 services + deps initializer)
 *   2. `multi-service` — `scripts/fixtures/perf-multiservice` (6 services: Postgres,
 *                        Redis, migration initializer, Dockerfile-built API, worker,
 *                        and bind-mounted web server with 1,500+ generated files)
 *
 * Method (aligned with REPORT.md and the `hack-repo-performance` skill):
 *   - Exclusive `native-bench.lock` + zero pre-existing native VM processes.
 *   - 1-minute load gate before every timed run and alternating ABBA pairs.
 *   - Measures wall time per command (`first-start`, `warm-up` return & HTTP 200,
 *     `ps`, `exec`, `logs`, `restart`, `down`, `stopped-pool-up`, `pool-stop`,
 *     and `sleep`/`wake`), CLI + VM + container CPU time, peak and idle memory
 *     (resident RSS, macOS `phys_footprint`, `phys_footprint_peak`, guest
 *     `/proc/meminfo`, and container cgroup `memory.current`), and disk
 *     (host allocated bytes by category + guest/engine `/system/df`).
 *   - Retains shared images/caches. Failed teardown retains state and its lock.
 *
 * Usage:
 *   bun scripts/benchmark-native-perf.ts --dry-run
 *   bun scripts/benchmark-native-perf.ts \
 *     --bundle /path/to/candidate-bundle \
 *     --out /path/to/out-dir \
 *     [--shape web-postgres|multi-service|all] \
 *     [--pairs 5] [--max-load 30] [--idle-seconds 60] [--settle-seconds 60] \
 *     [--vmm auto|hack-vmm] [--compose-mode docker-compose|hack-compose] \
 *     [--lock-file ~/.local/state/hack-design/locks/native-bench.lock] \
 *     --engine-archive /path/to/docker.tgz --network-tools-directory /path/to/packages \
 *     --builder /path/to/buildx \
 *     [--work-root /short/existing/parent] [--keep-homes] [--no-lock] [--skip-sleep]
 */
import {
  acquireRunLock,
  createRunRoot,
  settleRun,
} from "./lib/native-perf-ownership.ts";
import {
  portIsClosed,
  restartWithProbe,
  startWithProbe,
  verifiedResponder,
  verifiedSleep,
} from "./lib/native-perf-probes.ts";

type Env = Record<string, string>;

type RunResult = {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
  readonly wallSeconds: number;
  readonly cpuSeconds: number | null;
};

type ShapeSpec = {
  readonly id: ShapeId;
  readonly label: string;
  readonly sourceDir: string;
  readonly nativePort: number;
  readonly composePort: number;
  readonly services: readonly string[];
  readonly execService: string;
  readonly hasBuild: boolean;
  readonly manyFiles: boolean;
  readonly markerPath: string | null;
};

const REPO_ROOT = resolve(dirname(import.meta.dir));
const DEFAULT_LOCK_FILE = join(
  homedir(),
  ".local/state/hack-design/locks/native-bench.lock"
);
const PROVIDER_VM_RE = /(^|\/)(hack-vmm|smolvm-bin|krun)$/;
const DOCKER_VM_RE =
  /OrbStack Helper|com\.docker\.(virtualization|krun|hyperkit)|vfkit|krunkit|limactl/;

const { values } = parseArgs({
  options: {
    "dry-run": { type: "boolean", default: false },
    bundle: { type: "string" },
    hack: { type: "string" },
    "native-tool": { type: "string" },
    out: { type: "string" },
    shape: { type: "string", default: "all" },
    pairs: { type: "string", default: "5" },
    "port-base": { type: "string", default: "18441" },
    "stopped-runs": { type: "string", default: "3" },
    "sleep-runs": { type: "string", default: "3" },
    "max-load": { type: "string", default: "30" },
    "load-wait-seconds": { type: "string", default: "3600" },
    "load-poll-seconds": { type: "string", default: "15" },
    "idle-seconds": { type: "string", default: "60" },
    "settle-seconds": { type: "string", default: "60" },
    vmm: { type: "string", default: "auto" },
    "compose-mode": { type: "string", default: "docker-compose" },
    "docker-context": { type: "string", default: "orbstack" },
    "lock-file": { type: "string", default: DEFAULT_LOCK_FILE },
    "no-lock": { type: "boolean", default: false },
    "allow-existing-vm": { type: "boolean", default: false },
    "accept-downloads": { type: "boolean" },
    "engine-archive": { type: "string" },
    "docker-archive": { type: "string" },
    "network-tools-directory": { type: "string" },
    builder: { type: "string" },
    "work-root": { type: "string" },
    "keep-homes": { type: "boolean", default: false },
    "skip-sleep": { type: "boolean", default: false },
    "skip-stopped-pool": { type: "boolean", default: false },
    "capture-timings": { type: "boolean", default: true },
  },
});

function fail(message: string): never {
  process.stderr.write(`benchmark-native-perf: ${message}\n`);
  process.exit(2);
}

function parsePositiveInt(name: keyof typeof values, min = 0): number {
  const raw = Number(values[name]);
  if (!(Number.isInteger(raw) && raw >= min)) {
    fail(`--${name} must be an integer >= ${min}`);
  }
  return raw;
}

function parsePositiveNumber(name: keyof typeof values): number {
  const raw = Number(values[name]);
  if (!(Number.isFinite(raw) && raw > 0)) {
    fail(`--${name} must be a positive number`);
  }
  return raw;
}

const dryRun = values["dry-run"] === true;
const shapeArg = values.shape ?? "all";
if (
  shapeArg !== "all" &&
  shapeArg !== "web-postgres" &&
  shapeArg !== "multi-service"
) {
  fail("--shape must be web-postgres, multi-service, or all");
}
const selectedShapes: readonly ShapeId[] =
  shapeArg === "all" ? ["web-postgres", "multi-service"] : [shapeArg];

const vmmArg = values.vmm ?? "auto";
if (vmmArg !== "auto" && vmmArg !== "hack-vmm") {
  fail("--vmm must be auto or hack-vmm");
}

const composeMode = values["compose-mode"] ?? "docker-compose";
if (composeMode !== "docker-compose" && composeMode !== "hack-compose") {
  fail("--compose-mode must be docker-compose or hack-compose");
}

const pairs = parsePositiveInt("pairs", 1);
const portBase = parsePositiveInt("port-base", 1024);
if (portBase > 65_532) {
  fail("--port-base must leave room for four ports");
}
const stoppedRuns = parsePositiveInt("stopped-runs", 0);
const sleepRuns = parsePositiveInt("sleep-runs", 0);
const maxLoad = parsePositiveNumber("max-load");
const loadWaitSeconds = parsePositiveInt("load-wait-seconds", 0);
const loadPollSeconds = parsePositiveInt("load-poll-seconds", 1);
const idleSeconds = parsePositiveInt("idle-seconds", 5);
const settleSeconds = parsePositiveInt("settle-seconds", 0);
const dockerContext = values["docker-context"] ?? "orbstack";
const lockFile = resolve(values["lock-file"] ?? DEFAULT_LOCK_FILE);
const noLock = values["no-lock"] === true;
const allowExistingVm = values["allow-existing-vm"] === true;
const keepHomes = values["keep-homes"] === true;
const skipSleep = values["skip-sleep"] === true;
const skipStoppedPool = values["skip-stopped-pool"] === true;
const captureTimings = values["capture-timings"] !== false;

function resolveExecutables(): {
  readonly hackBin: string;
  readonly nativeTool: string;
} {
  if (values.bundle) {
    const bundleDir = resolve(values.bundle);
    const hackV5 = join(bundleDir, "hack-v5");
    const hackCli = join(bundleDir, "hack-cli");
    const hackBin = existsSync(hackV5) ? hackV5 : hackCli;
    const nativeTool = join(bundleDir, "hack-native");
    return { hackBin, nativeTool };
  }
  const hackBin = values.hack
    ? resolve(values.hack)
    : join(REPO_ROOT, "dist/hack");
  const nativeTool = values["native-tool"]
    ? resolve(values["native-tool"])
    : join(REPO_ROOT, ".hack-local/target/release/hack-native");
  return { hackBin, nativeTool };
}

const { hackBin, nativeTool } = resolveExecutables();
const runId = randomBytes(12).toString("hex");
const outDir = resolve(
  values.out ?? join(REPO_ROOT, `.hack-local/runs/native-perf-${runId}`)
);
// Keep the isolated home root very short and free of symlink components (`/tmp` -> `/private/tmp` on macOS)
// so both macOS Unix sockets (<= 103 bytes) and native safe-home validation pass.
const defaultTmpBase = process.platform === "darwin" ? "/private/tmp" : "/tmp";
const workParent = resolve(values["work-root"] ?? defaultTmpBase);
let workRoot = join(workParent, "hnp-<exclusive-run>");
const interrupted = new AbortController();
let cleaningUp = false;
const teardowns: (() => Promise<void>)[] = [];

function checkpoint(): void {
  if (!cleaningUp) {
    interrupted.signal.throwIfAborted();
  }
}

async function pause(ms: number): Promise<void> {
  checkpoint();
  await new Promise<void>((resolvePause) => {
    const finish = () => {
      clearTimeout(timer);
      interrupted.signal.removeEventListener("abort", finish);
      resolvePause();
    };
    const timer = setTimeout(finish, ms);
    interrupted.signal.addEventListener("abort", finish, { once: true });
  });
  checkpoint();
}

const ALL_SHAPES: Record<ShapeId, ShapeSpec> = {
  "web-postgres": {
    id: "web-postgres",
    label: "web-postgres (2 services + deps)",
    sourceDir: join(REPO_ROOT, "examples/configs/web-postgres"),
    nativePort: portBase,
    composePort: portBase + 1,
    services: ["db", "web"],
    execService: "web",
    hasBuild: false,
    manyFiles: false,
    markerPath: null,
  },
  "multi-service": {
    id: "multi-service",
    label: "multi-service (6 services, Dockerfile build, 1,800+ files)",
    sourceDir: join(REPO_ROOT, "scripts/fixtures/perf-multiservice"),
    nativePort: portBase + 2,
    composePort: portBase + 3,
    services: ["db", "cache", "api", "worker", "web"],
    execService: "web",
    hasBuild: true,
    manyFiles: true,
    markerPath: "/marker",
  },
};

function log(message: string): void {
  const stamp = new Date().toISOString().slice(11, 19);
  const line = `[${stamp}] ${message}\n`;
  process.stderr.write(line);
  if (existsSync(outDir)) {
    appendFileSync(join(outDir, "console.log"), line);
  }
}

function load1(): number {
  return round(loadavg()[0] ?? 0, 2);
}

function listHostProcesses() {
  const result = Bun.spawnSync([
    "/bin/ps",
    "-A",
    "-ww",
    "-o",
    "pid=,rss=,time=,command=",
  ]);
  if (result.exitCode !== 0) {
    throw new Error("process inspection failed; ownership uncertain");
  }
  return parsePsRows(result.stdout.toString());
}

function countProviderVms(): number {
  return listHostProcesses().filter((row) =>
    PROVIDER_VM_RE.test(row.command.split(" ")[0] ?? "")
  ).length;
}

function measureFootprint(pid: number) {
  const result = Bun.spawnSync([
    "/usr/bin/footprint",
    "--format",
    "bytes",
    "--noCategories",
    "--pid",
    String(pid),
  ]);
  if (result.exitCode !== 0) {
    return { physFootprintBytes: null, physFootprintPeakBytes: null };
  }
  return parseFootprintMetrics(result.stdout.toString());
}

function duAllocatedBytes(targetPath: string): number {
  if (!existsSync(targetPath)) {
    return 0;
  }
  const result = Bun.spawnSync(["/usr/bin/du", "-sk", targetPath]);
  if (result.exitCode !== 0) {
    return 0;
  }
  const kib = Number(result.stdout.toString().trim().split(/\s+/)[0] ?? "0");
  return Number.isFinite(kib) ? kib * 1024 : 0;
}

async function runCmd(opts: {
  readonly argv: readonly string[];
  readonly cwd: string;
  readonly env: Env;
  readonly timeoutSeconds?: number;
}): Promise<RunResult> {
  checkpoint();
  const started = performance.now();
  const child = Bun.spawn([...opts.argv], {
    cwd: opts.cwd,
    env: opts.env,
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: (opts.timeoutSeconds ?? 300) * 1000,
  });
  const [outcomeOut, outcomeErr, outcomeExit] = await Promise.allSettled([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  if (
    outcomeOut.status !== "fulfilled" ||
    outcomeErr.status !== "fulfilled" ||
    outcomeExit.status !== "fulfilled"
  ) {
    throw new Error(
      "command stream or exit observation failed after settlement"
    );
  }
  const stdout = outcomeOut.value;
  const stderr = outcomeErr.value;
  const exitCode = outcomeExit.value;
  const wallSeconds = (performance.now() - started) / 1000;
  const usage = child.resourceUsage();
  const cpuSeconds = usage
    ? (Number(usage.cpuTime.user) + Number(usage.cpuTime.system)) / 1_000_000
    : null;
  return { exitCode, stdout, stderr, wallSeconds, cpuSeconds };
}

async function waitForLoadGate(label: string): Promise<number> {
  const deadline = performance.now() + loadWaitSeconds * 1000;
  let current = load1();
  if (current < maxLoad) {
    return current;
  }
  log(
    `load gate (${label}): load ${current} >= ${maxLoad}, waiting up to ${loadWaitSeconds}s`
  );
  while (performance.now() < deadline) {
    await pause(loadPollSeconds * 1000);
    current = load1();
    if (current < maxLoad) {
      log(`load gate (${label}): cleared at load ${current}`);
      return current;
    }
  }
  throw new Error(`load gate (${label}) timed out; measurement inconclusive`);
}

const responderBoots = new Map<number, string>();

function responderIdentity(port: number): string {
  return `${runId}-${port}`;
}

async function pollHttp200(opts: {
  readonly port: number;
  readonly startedMs: number;
  readonly timeoutSeconds?: number;
  readonly signal?: AbortSignal;
  readonly previousBoot?: string;
  readonly requiredBoot?: string;
}): Promise<number | null> {
  const deadline = performance.now() + (opts.timeoutSeconds ?? 180) * 1000;
  const url = `http://127.0.0.1:${opts.port}/`;
  while (performance.now() < deadline && !opts.signal?.aborted) {
    checkpoint();
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(1000) });
      const boot = response.headers.get("x-bench-boot");
      if (
        verifiedResponder({
          status: response.status,
          identity: response.headers.get("x-bench-identity"),
          expected: responderIdentity(opts.port),
          boot,
          previousBoot: opts.previousBoot,
          requiredBoot: opts.requiredBoot,
        })
      ) {
        responderBoots.set(opts.port, boot ?? "");
        return (performance.now() - opts.startedMs) / 1000;
      }
    } catch {
      // Service not listening yet.
    }
    if (opts.signal?.aborted) {
      break;
    }
    await pause(25);
  }
  return null;
}

function runUpAndPoll200(opts: {
  readonly port: number;
  readonly timeoutSeconds?: number;
  readonly runUp: () => Promise<RunResult>;
  readonly requiredBoot?: string;
}): Promise<{ readonly res: RunResult; readonly first200: number | null }> {
  return startWithProbe({
    requiredBoot: opts.requiredBoot,
    closed: () => verifyPortClosed(opts.port),
    poll: (signal) =>
      pollHttp200({
        port: opts.port,
        startedMs: performance.now(),
        timeoutSeconds: opts.timeoutSeconds ?? 180,
        signal,
        requiredBoot: opts.requiredBoot,
      }),
    start: opts.runUp,
    succeeded: (res) => res.exitCode === 0,
  });
}

const verifyPortClosed = portIsClosed;

async function writeMarker(port: number, path: string): Promise<string | null> {
  const token = randomBytes(12).toString("hex");
  try {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method: "POST",
      body: token,
      signal: AbortSignal.timeout(5000),
    });
    return response.ok && (await verifyMarker(port, path, token))
      ? token
      : null;
  } catch {
    return null;
  }
}

async function verifyMarker(
  port: number,
  path: string,
  expected: string
): Promise<boolean> {
  try {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      signal: AbortSignal.timeout(5000),
    });
    if (
      response.status !== 200 ||
      response.headers.get("x-bench-identity") !== responderIdentity(port)
    ) {
      return false;
    }
    const body = await response.text();
    const parsed: unknown = JSON.parse(body);
    return (
      typeof parsed === "object" &&
      parsed !== null &&
      "tokens" in parsed &&
      Array.isArray(parsed.tokens) &&
      parsed.tokens.includes(expected)
    );
  } catch {
    return false;
  }
}

// --- Process & Memory sampling -----------------------------------------------

type LaneSamplePoint = {
  readonly at: string;
  readonly vmPids: readonly number[];
  readonly vmRssBytes: number;
  readonly vmFootprintBytes: number | null;
  readonly vmPeakFootprintBytes: number | null;
  readonly vmCpuSeconds: number;
  readonly helperRssBytes: number;
  readonly helperFootprintBytes: number | null;
  readonly helperCpuSeconds: number;
  readonly helperCount: number;
};

function sumFootprintForPids(
  pids: readonly number[],
  strict: boolean
): { readonly current: number | null; readonly peak: number | null } {
  let current: number | null = 0;
  let peak: number | null = 0;
  for (const pid of pids) {
    const fp = measureFootprint(pid);
    if (fp.physFootprintBytes === null) {
      if (strict) {
        current = null;
      }
    } else if (current !== null) {
      current += fp.physFootprintBytes;
    }
    if (fp.physFootprintPeakBytes === null) {
      if (strict) {
        peak = null;
      }
    } else if (peak !== null) {
      peak += fp.physFootprintPeakBytes;
    }
  }
  return { current, peak };
}

function snapshotLaneProcesses(opts: {
  readonly engine: BenchEngine;
  readonly nativeHome: string;
  readonly withFootprint: boolean;
}): LaneSamplePoint {
  const rows = listHostProcesses();
  const isNative = opts.engine === "native";
  const vmRows = isNative
    ? rows.filter(
        (row) =>
          PROVIDER_VM_RE.test(row.command.split(" ")[0] ?? "") &&
          row.command.includes(opts.nativeHome)
      )
    : rows.filter((row) => DOCKER_VM_RE.test(row.command));
  const helperRows = isNative
    ? rows.filter(
        (row) =>
          !PROVIDER_VM_RE.test(row.command.split(" ")[0] ?? "") &&
          row.pid !== process.pid &&
          (row.command.includes(opts.nativeHome) ||
            row.command.includes("/hkp-"))
      )
    : [];

  const vmFp = opts.withFootprint
    ? sumFootprintForPids(
        vmRows.map((row) => row.pid),
        true
      )
    : { current: null, peak: null };
  const helperFp =
    opts.withFootprint && helperRows.length > 0
      ? sumFootprintForPids(
          helperRows.map((row) => row.pid),
          false
        ).current
      : opts.withFootprint
        ? 0
        : null;

  return {
    at: new Date().toISOString(),
    vmPids: vmRows.map((row) => row.pid),
    vmRssBytes: vmRows.reduce((acc, row) => acc + row.rssBytes, 0),
    vmFootprintBytes: vmFp.current,
    vmPeakFootprintBytes: vmFp.peak,
    vmCpuSeconds: round(
      vmRows.reduce((acc, row) => acc + row.cpuSeconds, 0),
      3
    ),
    helperRssBytes: helperRows.reduce((acc, row) => acc + row.rssBytes, 0),
    helperFootprintBytes: helperFp,
    helperCpuSeconds: round(
      helperRows.reduce((acc, row) => acc + row.cpuSeconds, 0),
      3
    ),
    helperCount: helperRows.length,
  };
}

async function measureMemoryWindow(opts: {
  readonly engine: BenchEngine;
  readonly nativeHome: string;
  readonly settleSec: number;
  readonly windowSec: number;
  readonly intervalSec?: number;
}): Promise<MemoryWindowSummary> {
  if (opts.settleSec > 0) {
    await pause(opts.settleSec * 1000);
  }
  const intervalSec = opts.intervalSec ?? 5;
  const started = performance.now();
  const points: LaneSamplePoint[] = [];
  const first = snapshotLaneProcesses({
    engine: opts.engine,
    nativeHome: opts.nativeHome,
    withFootprint: true,
  });
  points.push(first);

  while ((performance.now() - started) / 1000 < opts.windowSec) {
    await pause(intervalSec * 1000);
    points.push(
      snapshotLaneProcesses({
        engine: opts.engine,
        nativeHome: opts.nativeHome,
        withFootprint: true,
      })
    );
  }
  const elapsed = (performance.now() - started) / 1000;
  const last = points.at(-1) ?? first;
  const rssValues = points.map((p) => p.vmRssBytes + p.helperRssBytes);
  const fpValues = points
    .map((p) =>
      p.vmFootprintBytes === null
        ? null
        : p.vmFootprintBytes + (p.helperFootprintBytes ?? 0)
    )
    .filter((v): v is number => v !== null);
  const peakFpValues = points
    .map((p) => p.vmPeakFootprintBytes)
    .filter((v): v is number => v !== null);

  const rssSummary = summarizeNumbers(rssValues);
  const fpSummary = summarizeNumbers(fpValues);
  const cpuDelta =
    last.vmCpuSeconds +
    last.helperCpuSeconds -
    (first.vmCpuSeconds + first.helperCpuSeconds);
  const safeCpuDelta = cpuDelta >= 0 ? round(cpuDelta, 3) : null;

  return {
    sampleCount: points.length,
    medianRssBytes: rssSummary.median,
    peakRssBytes: rssSummary.max,
    medianFootprintBytes: fpSummary.median,
    peakFootprintBytes:
      peakFpValues.length > 0
        ? Math.max(...peakFpValues, fpSummary.max ?? 0)
        : fpSummary.max,
    cpuDeltaSeconds: safeCpuDelta,
    windowSeconds: round(elapsed, 2),
    cpuPercentOfOneCore:
      safeCpuDelta !== null && elapsed > 0
        ? round((safeCpuDelta / elapsed) * 100, 2)
        : null,
  };
}

// --- Engine disk & guest inspection -----------------------------------------

function queryUnixEngineDf(socketPath: string): {
  readonly imagesBytes: number;
  readonly volumesBytes: number;
  readonly containersRwBytes: number;
  readonly buildCacheBytes: number;
} | null {
  if (!existsSync(socketPath)) {
    return null;
  }
  const py = [
    "import http.client, json, socket, sys",
    "class U(http.client.HTTPConnection):",
    "  def __init__(s, p): super().__init__('localhost', timeout=30); s.p = p",
    "  def connect(s): s.sock = socket.socket(socket.AF_UNIX); s.sock.settimeout(30); s.sock.connect(s.p)",
    "c = U(sys.argv[1]); c.request('GET', '/system/df')",
    "d = json.loads(c.getresponse().read())",
    "imgs = d.get('LayersSize') or sum(i.get('Size') or 0 for i in (d.get('Images') or []))",
    "vols = sum((v.get('UsageData') or {}).get('Size', 0) for v in (d.get('Volumes') or []))",
    "ctrs = sum(x.get('SizeRw') or 0 for x in (d.get('Containers') or []))",
    "bc = sum(b.get('Size') or 0 for b in (d.get('BuildCache') or []))",
    "print(json.dumps({'imagesBytes': imgs, 'volumesBytes': vols, 'containersRwBytes': ctrs, 'buildCacheBytes': bc}))",
  ].join("\n");
  const result = Bun.spawnSync(["/usr/bin/python3", "-c", py, socketPath]);
  if (result.exitCode !== 0) {
    return null;
  }
  try {
    return JSON.parse(result.stdout.toString().trim()) as {
      imagesBytes: number;
      volumesBytes: number;
      containersRwBytes: number;
      buildCacheBytes: number;
    };
  } catch {
    return null;
  }
}

function measureNativeDisk(opts: {
  readonly nativeHome: string;
  readonly cliHome: string;
  readonly projectDir: string;
  readonly engineSocket: string | null;
}): DiskBreakdown {
  const hackLocal = join(opts.nativeHome, ".hack-local");
  const providersBytes = duAllocatedBytes(join(hackLocal, "providers"));
  const artifactsBytes = duAllocatedBytes(join(hackLocal, "artifacts"));
  const vmDisksBytes = duAllocatedBytes(join(hackLocal, "run"));
  const cliHomeBytes = duAllocatedBytes(opts.cliHome);
  const projectBytes = duAllocatedBytes(opts.projectDir);
  const totalBytes = duAllocatedBytes(opts.nativeHome) + cliHomeBytes;
  const df = opts.engineSocket ? queryUnixEngineDf(opts.engineSocket) : null;
  return {
    totalBytes,
    providersBytes,
    artifactsBytes,
    vmDisksBytes,
    cliHomeBytes,
    projectBytes,
    engineImagesBytes: df?.imagesBytes,
    engineVolumesBytes: df?.volumesBytes,
    engineContainersRwBytes: df?.containersRwBytes,
    engineBuildCacheBytes: df?.buildCacheBytes,
    sharedWithOtherProjects: false,
  };
}

function measureComposeDisk(opts: {
  readonly projectName: string;
  readonly composeEnv: Env;
  readonly projectDir: string;
  readonly composeImages: readonly string[];
}): DiskBreakdown {
  let imagesBytes = 0;
  for (const image of new Set(opts.composeImages)) {
    const inspect = Bun.spawnSync(
      ["docker", "image", "inspect", "--format", "{{.Size}}", image],
      { env: opts.composeEnv }
    );
    if (inspect.exitCode === 0) {
      const parsed = Number(inspect.stdout.toString().trim());
      if (Number.isFinite(parsed)) {
        imagesBytes += parsed;
      }
    }
  }
  const orbDataDir = join(
    homedir(),
    "Library/Group Containers/H.group.dev.kdrag0n.MacVirt"
  );
  const orbDiskBytes = existsSync(orbDataDir)
    ? duAllocatedBytes(orbDataDir)
    : 0;
  const projectBytes = duAllocatedBytes(opts.projectDir);
  return {
    totalBytes: imagesBytes + projectBytes,
    vmDisksBytes: orbDiskBytes > 0 ? orbDiskBytes : undefined,
    projectBytes,
    engineImagesBytes: imagesBytes,
    sharedWithOtherProjects: true,
  };
}

// --- Per-shape runner --------------------------------------------------------

function prepareProjectCopy(opts: {
  readonly spec: ShapeSpec;
  readonly destDir: string;
  readonly projectName: string;
  readonly loopbackPort: number;
  readonly forCompose: boolean;
}): { readonly generatedFiles: number } {
  mkdirSync(opts.destDir, { recursive: true });
  cpSync(opts.spec.sourceDir, opts.destDir, { recursive: true });

  const serverPath = join(
    opts.destDir,
    opts.spec.id === "web-postgres" ? "src/server.ts" : "web/server.ts"
  );
  let originalServer = readFileSync(serverPath, "utf8");
  if (opts.spec.id === "multi-service") {
    if (
      originalServer.split("Bun.serve({").length !== 2 ||
      originalServer.split("\n});").length !== 2
    ) {
      throw new Error(
        "benchmark fixture server shape changed; instrumentation is inconclusive"
      );
    }
    originalServer = originalServer
      .replace("Bun.serve({", "export default {")
      .replace("\n});", "\n};");
  }
  const originalPath = join(dirname(serverPath), "benchmark-original.ts");
  writeFileSync(originalPath, originalServer);
  writeFileSync(
    serverPath,
    [
      'import original from "./benchmark-original.ts";',
      "const boot = crypto.randomUUID();",
      "export default { ...original, async fetch(request: Request) {",
      "  const response = await original.fetch(request);",
      "  const headers = new Headers(response.headers);",
      `  headers.set("x-bench-identity", ${JSON.stringify(responderIdentity(opts.loopbackPort))});`,
      '  headers.set("x-bench-boot", boot);',
      "  return new Response(response.body, { status: response.status, headers });",
      "} };",
      "",
    ].join("\n")
  );

  // Rename the project identically on both lanes so neither collides with user projects.
  const composePath = join(opts.destDir, ".hack/docker-compose.yml");
  const hackConfigPath = join(opts.destDir, ".hack/hack.config.json");
  const originalName =
    opts.spec.id === "web-postgres" ? "web-postgres" : "perf-multiservice";
  for (const filePath of [
    composePath,
    hackConfigPath,
    join(opts.destDir, "package.json"),
  ]) {
    if (existsSync(filePath)) {
      const content = readFileSync(filePath, "utf8").replaceAll(
        originalName,
        opts.projectName
      );
      writeFileSync(filePath, content);
    }
  }

  let generatedFiles = 0;
  if (opts.spec.manyFiles) {
    const sharedTree = materializeMultiFileTree({
      rootDir: join(opts.destDir, "shared/generated"),
      dirCount: 30,
      filesPerDir: 50,
    });
    const apiTree = materializeMultiFileTree({
      rootDir: join(opts.destDir, "api/src/generated"),
      dirCount: 10,
      filesPerDir: 30,
    });
    generatedFiles = sharedTree.totalFiles + apiTree.totalFiles;
  }

  // Publish `web` on loopback identically on both engines.
  const extraWebEnv =
    opts.spec.id === "web-postgres"
      ? "      DATABASE_URL: postgres://app:app@db:5432/app\n"
      : "";
  // Every launcher reads this base file, including hack-compose. Do not rely on
  // a secondary override that only the direct Docker invocation would load.
  let composeText = readFileSync(composePath, "utf8");
  if (composeText.split("    labels:\n").length !== 2) {
    throw new Error("benchmark fixture web mapping changed");
  }
  composeText = composeText.replace(
    "    labels:\n",
    `    ports:\n      - "127.0.0.1:${opts.loopbackPort}:3000"\n${extraWebEnv ? `    environment:\n${extraWebEnv}` : ""}    labels:\n`
  );
  if (opts.forCompose) {
    if (composeText.split("    external: true").length !== 2) {
      throw new Error("benchmark fixture network mapping changed");
    }
    composeText = composeText.replace(
      "    external: true",
      `    external: false\n    name: ${opts.projectName}-dev`
    );
  }
  writeFileSync(composePath, composeText);
  return { generatedFiles };
}

function buildNativeEnv(opts: { readonly homeRoot: string }): Env {
  const userHome = join(opts.homeRoot, "u");
  const env: Env = {
    PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
    LANG: "C",
    LC_ALL: "C",
    HOME: userHome,
    XDG_CONFIG_HOME: join(userHome, ".config"),
    XDG_DATA_HOME: join(userHome, ".local/share"),
    XDG_STATE_HOME: join(userHome, ".local/state"),
    XDG_CACHE_HOME: join(userHome, ".cache"),
    TMPDIR: `${join(opts.homeRoot, "t")}/`,
    HACK_HOME: join(opts.homeRoot, "c"),
    HACK_NATIVE_BINARY: nativeTool,
    HACK_NATIVE_HOME: join(opts.homeRoot, "n"),
    HACK_RUNTIME_BACKEND: "native",
    HACK_NATIVE_SHARED_SOURCE: "1",
    HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
    HACK_NO_INTERACTIVE: "1",
    HACK_DAEMON_AUTOSTART_DISABLE: "1",
    NO_COLOR: "1",
    DOCKER_HOST: `unix://${join(opts.homeRoot, "no-docker.sock")}`,
  };
  if (vmmArg !== "auto") {
    env.HACK_NATIVE_VMM = vmmArg;
  }
  return env;
}

function buildComposeEnv(): Env {
  return {
    ...(process.env as Env),
    DOCKER_CONTEXT: dockerContext,
    HACK_RUNTIME_BACKEND: "compose",
    HACK_NO_INTERACTIVE: "1",
    HACK_DAEMON_AUTOSTART_DISABLE: "1",
    NO_COLOR: "1",
  };
}

function makeSample(opts: {
  readonly pair: number;
  readonly engine: BenchEngine;
  readonly command: string;
  readonly result: RunResult;
  readonly ok: boolean;
  readonly loadBefore: number;
  readonly loadAfter: number;
  readonly first200Seconds?: number | null;
}): CommandSample {
  const sample: CommandSample = {
    pair: opts.pair,
    engine: opts.engine,
    command: opts.command,
    ok: opts.ok,
    exitCode: opts.result.exitCode,
    wallSeconds: round(opts.result.wallSeconds, 3),
    ...(opts.first200Seconds === undefined
      ? {}
      : {
          applicationVerified: opts.ok && opts.first200Seconds !== null,
          first200Seconds:
            opts.first200Seconds === null
              ? null
              : round(opts.first200Seconds, 3),
        }),
    cliCpuSeconds:
      opts.result.cpuSeconds === null ? null : round(opts.result.cpuSeconds, 3),
    loadBefore: opts.loadBefore,
    loadAfter: opts.loadAfter,
    flagged: Math.max(opts.loadBefore, opts.loadAfter) >= maxLoad,
    ...(opts.result.exitCode === 0
      ? {}
      : { detail: opts.result.stderr.slice(-400) }),
  };
  appendFileSync(join(outDir, "samples.jsonl"), `${JSON.stringify(sample)}\n`);
  return sample;
}

type ShapeRunners = {
  readonly spec: ShapeSpec;
  readonly shapeOut: string;
  readonly nativeProject: string;
  readonly nativeHome: string;
  readonly hk: (
    args: readonly string[],
    extraEnv?: Env,
    timeoutSeconds?: number
  ) => Promise<RunResult>;
  readonly nTool: (
    args: readonly string[],
    timeoutSeconds?: number
  ) => Promise<RunResult>;
  readonly dc: (
    args: readonly string[],
    timeoutSeconds?: number
  ) => Promise<RunResult>;
};

async function runNativePairArm(opts: {
  readonly runners: ShapeRunners;
  readonly pairNum: number;
  readonly activeMarker: string | null;
  readonly samples: CommandSample[];
}): Promise<{ readonly rssBytes: number; readonly footprintBytes: number }> {
  const { runners, pairNum, samples } = opts;
  const { spec, shapeOut, nativeProject, nativeHome, hk } = runners;
  const upArgs = ["up", "-d", "--path", nativeProject];
  if (captureTimings) {
    upArgs.push(
      "--timings-file",
      join(shapeOut, `timings-warm-${pairNum}.json`)
    );
  }
  const upLoad0 = load1();
  const { res: upRes, first200: f200 } = await runUpAndPoll200({
    port: spec.nativePort,
    timeoutSeconds: 300,
    runUp: () => hk(upArgs, undefined, 300),
  });
  const markerOk =
    !spec.markerPath ||
    (opts.activeMarker !== null &&
      (await verifyMarker(
        spec.nativePort,
        spec.markerPath,
        opts.activeMarker
      )));
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "native",
      command: "warm-up",
      result: upRes,
      ok: upRes.exitCode === 0 && f200 !== null && markerOk,
      loadBefore: upLoad0,
      loadAfter: load1(),
      first200Seconds: f200,
    })
  );
  const snap = snapshotLaneProcesses({
    engine: "native",
    nativeHome,
    withFootprint: true,
  });

  const psLoad0 = load1();
  const psRes = await hk(["ps", "--path", nativeProject], undefined, 60);
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "native",
      command: "ps",
      result: psRes,
      ok: psRes.exitCode === 0,
      loadBefore: psLoad0,
      loadAfter: load1(),
    })
  );

  const execLoad0 = load1();
  const execRes = await hk(
    ["exec", "--path", nativeProject, spec.execService, "--", "true"],
    undefined,
    60
  );
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "native",
      command: "exec",
      result: execRes,
      ok: execRes.exitCode === 0,
      loadBefore: execLoad0,
      loadAfter: load1(),
    })
  );

  const logsLoad0 = load1();
  const logsRes = await hk(
    ["logs", "--path", nativeProject, "--no-follow", "--tail", "50"],
    undefined,
    60
  );
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "native",
      command: "logs",
      result: logsRes,
      ok: logsRes.exitCode === 0,
      loadBefore: logsLoad0,
      loadAfter: load1(),
    })
  );

  const rstLoad0 = load1();
  const { res: rstRes, first200: rst200 } = await restartWithProbe({
    port: spec.nativePort,
    previousBoot:
      f200 === null ? undefined : responderBoots.get(spec.nativePort),
    restart: () =>
      hk(["restart", "--path", nativeProject, "--json"], undefined, 300),
    poll: pollHttp200,
  });
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "native",
      command: "restart",
      result: rstRes,
      ok: rstRes.exitCode === 0,
      loadBefore: rstLoad0,
      loadAfter: load1(),
      first200Seconds:
        !spec.markerPath ||
        (opts.activeMarker !== null &&
          (await verifyMarker(
            spec.nativePort,
            spec.markerPath,
            opts.activeMarker
          )))
          ? rst200
          : null,
    })
  );

  const dnLoad0 = load1();
  const dnRes = await hk(["down", "--path", nativeProject], undefined, 180);
  const closed = await verifyPortClosed(spec.nativePort);
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "native",
      command: "down",
      result: dnRes,
      ok: dnRes.exitCode === 0 && closed,
      loadBefore: dnLoad0,
      loadAfter: load1(),
    })
  );
  log(
    `${spec.id} pair ${pairNum} native: up=${upRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(f200)}) ps=${psRes.wallSeconds.toFixed(2)}s exec=${execRes.wallSeconds.toFixed(2)}s logs=${logsRes.wallSeconds.toFixed(2)}s restart=${rstRes.wallSeconds.toFixed(2)}s down=${dnRes.wallSeconds.toFixed(2)}s`
  );
  return {
    rssBytes: snap.vmRssBytes + snap.helperRssBytes,
    footprintBytes: snap.vmPeakFootprintBytes ?? snap.vmFootprintBytes ?? 0,
  };
}

async function runComposePairArm(opts: {
  readonly runners: ShapeRunners;
  readonly pairNum: number;
  readonly activeMarker: string | null;
  readonly samples: CommandSample[];
}): Promise<{ readonly rssBytes: number; readonly footprintBytes: number }> {
  const { runners, pairNum, samples } = opts;
  const { spec, nativeHome, dc } = runners;
  const upLoad0 = load1();
  const { res: upRes, first200: f200 } = await runUpAndPoll200({
    port: spec.composePort,
    timeoutSeconds: 300,
    runUp: () => dc(["up", "-d"], 300),
  });
  const markerOk =
    !spec.markerPath ||
    (opts.activeMarker !== null &&
      (await verifyMarker(
        spec.composePort,
        spec.markerPath,
        opts.activeMarker
      )));
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "compose",
      command: "warm-up",
      result: upRes,
      ok: upRes.exitCode === 0 && f200 !== null && markerOk,
      loadBefore: upLoad0,
      loadAfter: load1(),
      first200Seconds: f200,
    })
  );
  const snap = snapshotLaneProcesses({
    engine: "compose",
    nativeHome,
    withFootprint: true,
  });

  const psLoad0 = load1();
  const psRes = await dc(["ps"], 60);
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "compose",
      command: "ps",
      result: psRes,
      ok: psRes.exitCode === 0,
      loadBefore: psLoad0,
      loadAfter: load1(),
    })
  );

  const execLoad0 = load1();
  const execArgs =
    composeMode === "hack-compose"
      ? ["exec", spec.execService, "--", "true"]
      : ["exec", "-T", spec.execService, "true"];
  const execRes = await dc(execArgs, 60);
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "compose",
      command: "exec",
      result: execRes,
      ok: execRes.exitCode === 0,
      loadBefore: execLoad0,
      loadAfter: load1(),
    })
  );

  const logsLoad0 = load1();
  const logsArgs =
    composeMode === "hack-compose"
      ? ["logs", "--no-follow", "--tail", "50"]
      : ["logs", "--no-color", "--tail", "50"];
  const logsRes = await dc(logsArgs, 60);
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "compose",
      command: "logs",
      result: logsRes,
      ok: logsRes.exitCode === 0,
      loadBefore: logsLoad0,
      loadAfter: load1(),
    })
  );

  const rstLoad0 = load1();
  const { res: rstRes, first200: rst200 } = await restartWithProbe({
    port: spec.composePort,
    previousBoot:
      f200 === null ? undefined : responderBoots.get(spec.composePort),
    restart: () => dc(["restart"], 300),
    poll: pollHttp200,
  });
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "compose",
      command: "restart",
      result: rstRes,
      ok: rstRes.exitCode === 0,
      loadBefore: rstLoad0,
      loadAfter: load1(),
      first200Seconds:
        !spec.markerPath ||
        (opts.activeMarker !== null &&
          (await verifyMarker(
            spec.composePort,
            spec.markerPath,
            opts.activeMarker
          )))
          ? rst200
          : null,
    })
  );

  const dnLoad0 = load1();
  const dnRes = await dc(["down"], 180);
  const closed = await verifyPortClosed(spec.composePort);
  samples.push(
    makeSample({
      pair: pairNum,
      engine: "compose",
      command: "down",
      result: dnRes,
      ok: dnRes.exitCode === 0 && closed,
      loadBefore: dnLoad0,
      loadAfter: load1(),
    })
  );
  log(
    `${spec.id} pair ${pairNum} compose: up=${upRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(f200)}) ps=${psRes.wallSeconds.toFixed(2)}s exec=${execRes.wallSeconds.toFixed(2)}s logs=${logsRes.wallSeconds.toFixed(2)}s restart=${rstRes.wallSeconds.toFixed(2)}s down=${dnRes.wallSeconds.toFixed(2)}s`
  );
  return {
    rssBytes: snap.vmRssBytes,
    footprintBytes: snap.vmPeakFootprintBytes ?? snap.vmFootprintBytes ?? 0,
  };
}

async function runSleepWakeCycles(
  runners: ShapeRunners,
  samples: CommandSample[]
): Promise<void> {
  if (skipSleep || sleepRuns <= 0) {
    return;
  }
  const { spec, nativeProject, hk } = runners;
  const initial = await runUpAndPoll200({
    port: spec.nativePort,
    runUp: () => hk(["up", "-d", "--path", nativeProject], undefined, 300),
  });
  if (initial.first200 === null) {
    throw new Error("sleep baseline application boot is unverified");
  }
  await pause(2000);
  for (let i = 1; i <= sleepRuns; i += 1) {
    await waitForLoadGate(`${spec.id} sleep/wake ${i}`);
    const requiredBoot = responderBoots.get(spec.nativePort);
    if (!requiredBoot) {
      throw new Error("wake baseline is unverified");
    }
    const beforeSleep = await hk(
      ["ps", "--path", nativeProject, "--json"],
      undefined,
      60
    );
    const slLoad0 = load1();
    const slRes = await hk(
      ["down", "--path", nativeProject],
      { HACK_NATIVE_SLEEP: "1" },
      180
    );
    const afterSleep = await hk(
      ["ps", "--path", nativeProject, "--json"],
      undefined,
      60
    );
    const slept =
      slRes.exitCode === 0 &&
      beforeSleep.exitCode === 0 &&
      afterSleep.exitCode === 0 &&
      verifiedSleep({
        before: beforeSleep.stdout,
        after: afterSleep.stdout,
        services: spec.services,
      });
    samples.push(
      makeSample({
        pair: i,
        engine: "native",
        command: "sleep",
        result: slRes,
        ok: slRes.exitCode === 0,
        loadBefore: slLoad0,
        loadAfter: load1(),
      })
    );
    await pause(2000);
    const wkLoad0 = load1();
    const { res: wkRes, first200: wk200 } = await runUpAndPoll200({
      port: spec.nativePort,
      requiredBoot,
      timeoutSeconds: 300,
      runUp: () =>
        hk(
          ["up", "-d", "--path", nativeProject],
          { HACK_NATIVE_SLEEP: "1" },
          300
        ),
    });
    samples.push(
      makeSample({
        pair: i,
        engine: "native",
        command: "wake",
        result: wkRes,
        ok: slept && wkRes.exitCode === 0 && wk200 !== null,
        loadBefore: wkLoad0,
        loadAfter: load1(),
        first200Seconds: slept ? wk200 : null,
      })
    );
    log(
      `${spec.id} sleep/wake ${i}: sleep=${slRes.wallSeconds.toFixed(2)}s wake=${wkRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(wk200)})`
    );
  }
  await hk(["down", "--path", nativeProject], undefined, 180);
}

async function runStoppedPoolCycles(
  runners: ShapeRunners,
  samples: CommandSample[]
): Promise<void> {
  if (skipStoppedPool || stoppedRuns <= 0) {
    return;
  }
  const { spec, nativeProject, hk, nTool } = runners;
  for (let i = 1; i <= stoppedRuns; i += 1) {
    const stopLoad0 = load1();
    const stopRes = await nTool(["runtime", "down", "--json"], 180);
    samples.push(
      makeSample({
        pair: i,
        engine: "native",
        command: "pool-stop",
        result: stopRes,
        ok: stopRes.exitCode === 0 && (await verifyPortClosed(spec.nativePort)),
        loadBefore: stopLoad0,
        loadAfter: load1(),
      })
    );
    await pause(3000);
    await waitForLoadGate(`${spec.id} stopped-pool ${i}`);
    const upLoad0 = load1();
    const { res: upRes, first200: up200 } = await runUpAndPoll200({
      port: spec.nativePort,
      timeoutSeconds: 300,
      runUp: () => hk(["up", "-d", "--path", nativeProject], undefined, 300),
    });
    samples.push(
      makeSample({
        pair: i,
        engine: "native",
        command: "stopped-pool-up",
        result: upRes,
        ok: upRes.exitCode === 0 && up200 !== null,
        loadBefore: upLoad0,
        loadAfter: load1(),
        first200Seconds: up200,
      })
    );
    log(
      `${spec.id} stopped-pool ${i}: pool-stop=${stopRes.wallSeconds.toFixed(2)}s up=${upRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(up200)})`
    );
    await hk(["down", "--path", nativeProject], undefined, 180);
  }
}

function buildShapeComparisonRows(opts: {
  readonly samples: readonly CommandSample[];
  readonly nativeIdleProjectMem: MemoryWindowSummary;
  readonly nativeIdlePoolMem: MemoryWindowSummary;
  readonly composeIdleProjectMem: MemoryWindowSummary;
  readonly nativePeakFp: number;
  readonly composePeakFp: number;
  readonly activeLoopCpuNative: number;
  readonly activeLoopCpuCompose: number;
  readonly nativeDisk: DiskBreakdown;
  readonly composeDisk: DiskBreakdown;
}): ShapeComparisonRow[] {
  const med = (e: BenchEngine, c: string, f200 = false) =>
    summarizeCommandSamples(opts.samples, e, c, f200).median;
  const timeRow = (
    metric: string,
    command: string,
    useFirst200 = false
  ): ShapeComparisonRow => {
    const n = med("native", command, useFirst200);
    const c = med("compose", command, useFirst200);
    return {
      metric,
      nativeText: formatSeconds(n),
      composeText: formatSeconds(c),
      nativeValue: n,
      composeValue: c,
    };
  };
  return [
    timeRow("First start (new home -> HTTP 200)", "first-start", true),
    timeRow("Warm `up -d` -> first HTTP 200", "warm-up", true),
    timeRow("Warm `up -d` command return", "warm-up", false),
    timeRow("`ps`", "ps"),
    timeRow("`exec` (`true`)", "exec"),
    timeRow("`logs` (`--no-follow --tail 50`)", "logs"),
    timeRow("`restart` command return", "restart"),
    timeRow("`restart` -> verified new application boot", "restart", true),
    timeRow("`down`", "down"),
    {
      metric: "Sleep command return / Wake -> same application boot (native)",
      nativeText: `${formatSeconds(med("native", "sleep"))} / ${formatSeconds(med("native", "wake", true))}`,
      composeText: "n/a",
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Stopped-pool `up` -> HTTP 200 / pool stop (native)",
      nativeText: `${formatSeconds(med("native", "stopped-pool-up", true))} / ${formatSeconds(med("native", "pool-stop"))}`,
      composeText: "n/a",
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Idle VM memory, project up (phys_footprint)",
      nativeText: formatBytes(opts.nativeIdleProjectMem.medianFootprintBytes),
      composeText: `${formatBytes(opts.composeIdleProjectMem.medianFootprintBytes)} (shared VM)`,
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Idle VM memory, project up (resident RSS)",
      nativeText: formatBytes(opts.nativeIdleProjectMem.medianRssBytes),
      composeText: `${formatBytes(opts.composeIdleProjectMem.medianRssBytes)} (shared VM)`,
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Peak VM memory during dev loop (phys_footprint)",
      nativeText: formatBytes(opts.nativePeakFp || null),
      composeText: `${formatBytes(opts.composePeakFp || null)} (shared VM)`,
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Idle VM memory, pool only after down (footprint / RSS)",
      nativeText: `${formatBytes(opts.nativeIdlePoolMem.medianFootprintBytes)} / ${formatBytes(opts.nativeIdlePoolMem.medianRssBytes)}`,
      composeText: "n/a",
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Idle VM CPU (% of 1 core)",
      nativeText:
        opts.nativeIdleProjectMem.cpuPercentOfOneCore === null
          ? "n/a"
          : `${opts.nativeIdleProjectMem.cpuPercentOfOneCore.toFixed(1)}%`,
      composeText:
        opts.composeIdleProjectMem.cpuPercentOfOneCore === null
          ? "n/a"
          : `${opts.composeIdleProjectMem.cpuPercentOfOneCore.toFixed(1)}% (shared VM)`,
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: `Active dev-loop VM CPU (${pairs} alternating pairs)`,
      nativeText: formatSeconds(opts.activeLoopCpuNative),
      composeText: `${formatSeconds(opts.activeLoopCpuCompose)} (shared VM)`,
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Host disk allocated (total home / images+project)",
      nativeText: `${formatBytes(opts.nativeDisk.totalBytes)} (prov ${formatBytes(opts.nativeDisk.providersBytes)}, art ${formatBytes(opts.nativeDisk.artifactsBytes)}, vm ${formatBytes(opts.nativeDisk.vmDisksBytes)})`,
      composeText: `${formatBytes(opts.composeDisk.totalBytes)} (OrbStack VM ${formatBytes(opts.composeDisk.vmDisksBytes)})`,
      nativeValue: null,
      composeValue: null,
    },
  ];
}

function detectNativeEngine(nativeHome: string): string {
  const runningRows = listHostProcesses().filter((row) =>
    row.command.includes(nativeHome)
  );
  if (runningRows.some((row) => row.command.includes("hack-vmm"))) {
    return "hack-vmm";
  }
  if (runningRows.some((row) => row.command.includes("smolvm-bin"))) {
    return "smolvm";
  }
  return "unknown";
}

async function resolveNativeEngineSocket(
  nTool: ShapeRunners["nTool"]
): Promise<string | null> {
  const statusRes = await nTool(["runtime", "status", "--json"], 60);
  try {
    const parsed = JSON.parse(
      statusRes.stdout.slice(statusRes.stdout.indexOf("{"))
    ) as Record<string, unknown>;
    return typeof parsed.engine_socket === "string"
      ? parsed.engine_socket.replace(/^unix:\/\//, "")
      : null;
  } catch {
    return null;
  }
}

async function runAlternatingPairs(opts: {
  readonly runners: ShapeRunners;
  readonly activeMarkerNative: string | null;
  readonly activeMarkerCompose: string | null;
  readonly samples: CommandSample[];
}) {
  const { runners, samples } = opts;
  const { spec, nativeHome } = runners;
  const schedule = buildAlternatingSchedule(pairs);
  const nativeLoopBefore = snapshotLaneProcesses({
    engine: "native",
    nativeHome,
    withFootprint: true,
  });
  const composeLoopBefore = snapshotLaneProcesses({
    engine: "compose",
    nativeHome,
    withFootprint: true,
  });
  let nativePeakRss = nativeLoopBefore.vmRssBytes;
  let nativePeakFp = nativeLoopBefore.vmFootprintBytes ?? 0;
  let composePeakRss = composeLoopBefore.vmRssBytes;
  let composePeakFp = composeLoopBefore.vmFootprintBytes ?? 0;

  for (let idx = 0; idx < schedule.length; idx += 1) {
    const pairNum = idx + 1;
    for (const engine of schedule[idx] ?? ["native", "compose"]) {
      await waitForLoadGate(`${spec.id} pair ${pairNum} ${engine}`);
      await pause(2000);
      if (engine === "native") {
        const peak = await runNativePairArm({
          runners,
          pairNum,
          activeMarker: opts.activeMarkerNative,
          samples,
        });
        nativePeakRss = Math.max(nativePeakRss, peak.rssBytes);
        nativePeakFp = Math.max(nativePeakFp, peak.footprintBytes);
      } else {
        const peak = await runComposePairArm({
          runners,
          pairNum,
          activeMarker: opts.activeMarkerCompose,
          samples,
        });
        composePeakRss = Math.max(composePeakRss, peak.rssBytes);
        composePeakFp = Math.max(composePeakFp, peak.footprintBytes);
      }
    }
  }

  const nativeLoopAfter = snapshotLaneProcesses({
    engine: "native",
    nativeHome,
    withFootprint: true,
  });
  const composeLoopAfter = snapshotLaneProcesses({
    engine: "compose",
    nativeHome,
    withFootprint: true,
  });

  return {
    nativePeakRss,
    nativePeakFp,
    composePeakRss,
    composePeakFp,
    activeLoopCpuNative: round(
      Math.max(
        0,
        nativeLoopAfter.vmCpuSeconds +
          nativeLoopAfter.helperCpuSeconds -
          (nativeLoopBefore.vmCpuSeconds + nativeLoopBefore.helperCpuSeconds)
      ),
      2
    ),
    activeLoopCpuCompose: round(
      Math.max(
        0,
        composeLoopAfter.vmCpuSeconds - composeLoopBefore.vmCpuSeconds
      ),
      2
    ),
  };
}

function nativeSetupInputs(): string[] {
  const engine = values["engine-archive"] ?? values["docker-archive"];
  const network = values["network-tools-directory"];
  const builder = values.builder;
  const offline = [engine, network, builder].some((arg) => arg !== undefined);
  if (values["accept-downloads"]) {
    if (offline) {
      fail("--accept-downloads cannot be combined with offline setup inputs");
    }
    return ["--accept-downloads"];
  }
  if (dryRun && !offline) {
    return [];
  }
  if (
    values["engine-archive"] !== undefined &&
    values["docker-archive"] !== undefined
  ) {
    fail("pass only one of --engine-archive and --docker-archive");
  }
  if (!(engine && network)) {
    fail(
      "native setup requires --engine-archive and --network-tools-directory together, or --accept-downloads"
    );
  }
  if (
    !builder &&
    (builder !== undefined ||
      selectedShapes.some((id) => ALL_SHAPES[id].hasBuild))
  ) {
    fail("offline setup needs a valid --builder for shapes that build images");
  }
  return [
    "--engine-archive",
    resolve(engine),
    "--network-tools-directory",
    resolve(network),
    ...(builder ? ["--builder", resolve(builder)] : []),
  ];
}

const setupInputs = nativeSetupInputs();

async function runNativeSetup(
  spec: ShapeSpec,
  hk: ShapeRunners["hk"]
): Promise<void> {
  log(`${spec.id}: preparing isolated native home`);
  const setupRes = await hk(
    ["native", "setup", ...setupInputs, "--json"],
    undefined,
    600
  );
  if (setupRes.exitCode !== 0) {
    throw new Error(
      `native setup failed (rc=${setupRes.exitCode}): ${(setupRes.stderr || setupRes.stdout).slice(-500)}`
    );
  }
}

async function runFirstStartArm(opts: {
  readonly spec: ShapeSpec;
  readonly engine: BenchEngine;
  readonly port: number;
  readonly runUp: () => Promise<RunResult>;
  readonly samples: CommandSample[];
}): Promise<void> {
  await waitForLoadGate(`${opts.spec.id} first-start ${opts.engine}`);
  const loadBefore = load1();
  const { res, first200: f200 } = await runUpAndPoll200({
    port: opts.port,
    timeoutSeconds: 600,
    runUp: opts.runUp,
  });
  opts.samples.push(
    makeSample({
      pair: 0,
      engine: opts.engine,
      command: "first-start",
      result: res,
      ok: res.exitCode === 0 && f200 !== null,
      loadBefore,
      loadAfter: load1(),
      first200Seconds: f200,
    })
  );
  log(
    `${opts.spec.id} first-start ${opts.engine}: ret=${res.wallSeconds.toFixed(2)}s first200=${formatSeconds(f200)} rc=${res.exitCode}`
  );
  if (opts.engine === "native" && (res.exitCode !== 0 || f200 === null)) {
    throw new Error(
      `Native first start failed on ${opts.spec.id}: rc=${res.exitCode} ${(res.stderr || res.stdout).slice(-500)}`
    );
  }
}

async function runShapeBenchmark(spec: ShapeSpec) {
  checkpoint();
  log(`=== Starting shape: ${spec.label} ===`);
  const shapeOut = join(outDir, spec.id);
  mkdirSync(shapeOut, { recursive: true });

  const nativeRoot = join(workRoot, spec.id === "web-postgres" ? "wp" : "ms");
  const composeRoot = join(workRoot, `${spec.id}-compose`);
  const nativeProject = join(nativeRoot, "p");
  const composeProject = join(composeRoot, "project");
  const nativeHome = join(nativeRoot, "n");
  const cliHome = join(nativeRoot, "c");

  for (const dir of [
    nativeRoot,
    join(nativeRoot, "u/.config"),
    join(nativeRoot, "u/.local/share"),
    join(nativeRoot, "u/.local/state"),
    join(nativeRoot, "u/.cache"),
    join(nativeRoot, "t"),
    cliHome,
    nativeHome,
    composeRoot,
  ]) {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    chmodSync(dir, 0o700);
  }

  const projectSlug = `hackperf-${spec.id === "web-postgres" ? "wp" : "ms"}-${runId}`;
  const nativeCopy = prepareProjectCopy({
    spec,
    destDir: nativeProject,
    projectName: projectSlug,
    loopbackPort: spec.nativePort,
    forCompose: false,
  });
  prepareProjectCopy({
    spec,
    destDir: composeProject,
    projectName: `${projectSlug}-c`,
    loopbackPort: spec.composePort,
    forCompose: true,
  });

  const nativeEnv = buildNativeEnv({ homeRoot: nativeRoot });
  const composeEnv = buildComposeEnv();

  const hk: ShapeRunners["hk"] = (args, extraEnv, timeoutSeconds = 600) =>
    runCmd({
      argv: [hackBin, ...args],
      cwd: nativeProject,
      env: extraEnv ? { ...nativeEnv, ...extraEnv } : nativeEnv,
      timeoutSeconds,
    });
  const nTool: ShapeRunners["nTool"] = (args, timeoutSeconds = 600) =>
    runCmd({
      argv: [nativeTool, "--candidate-root", nativeHome, ...args],
      cwd: nativeRoot,
      env: nativeEnv,
      timeoutSeconds,
    });
  const composeFiles = [
    "-p",
    `${projectSlug}-c`,
    "-f",
    join(composeProject, ".hack/docker-compose.yml"),
  ];
  const dc: ShapeRunners["dc"] = (args, timeoutSeconds = 600) =>
    composeMode === "hack-compose"
      ? runCmd({
          argv: [hackBin, ...args, "--path", composeProject],
          cwd: composeProject,
          env: composeEnv,
          timeoutSeconds,
        })
      : runCmd({
          argv: ["docker", "compose", ...composeFiles, ...args],
          cwd: composeProject,
          env: composeEnv,
          timeoutSeconds,
        });

  const runners: ShapeRunners = {
    spec,
    shapeOut,
    nativeProject,
    nativeHome,
    hk,
    nTool,
    dc,
  };

  // Setup only stages files. No engine has started and no down is valid yet.
  await runNativeSetup(spec, hk);
  const configImagesResult = await runCmd({
    argv: ["docker", "compose", ...composeFiles, "config", "--images"],
    cwd: composeProject,
    env: composeEnv,
    timeoutSeconds: 60,
  });
  const composeImages = configImagesResult.stdout
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
  const samples: CommandSample[] = [];
  let teardown: Promise<void> | undefined;
  const cleanupShape = (): Promise<void> =>
    (teardown ??= (async () => {
      const stops = [
        () =>
          runCmd({
            argv: [
              "docker",
              "compose",
              ...composeFiles,
              "down",
              "-v",
              "--remove-orphans",
            ],
            cwd: composeProject,
            env: composeEnv,
            timeoutSeconds: 120,
          }),
        () => hk(["down", "--path", nativeProject], undefined, 120),
        () => nTool(["runtime", "down", "--json"], 120),
      ];
      const results: PromiseSettledResult<RunResult>[] = [];
      for (const stop of stops) {
        results.push(
          ...(await Promise.allSettled([Promise.resolve().then(stop)]))
        );
      }
      if (
        results.some((r) => r.status === "rejected" || r.value.exitCode !== 0)
      ) {
        throw new Error("teardown command failed; retaining run state");
      }
      if (
        listHostProcesses().some((row) => row.command.includes(nativeRoot)) ||
        !(await verifyPortClosed(spec.nativePort)) ||
        !(await verifyPortClosed(spec.composePort))
      ) {
        throw new Error("process or endpoint remains; retaining run state");
      }
    })());
  teardowns.push(cleanupShape);

  try {
    await runFirstStartArm({
      spec,
      engine: "native",
      port: spec.nativePort,
      runUp: () => hk(["up", "-d", "--path", nativeProject], undefined, 600),
      samples,
    });

    const nativeEngineSocket = await resolveNativeEngineSocket(nTool);
    const detectedVmmEngine = detectNativeEngine(nativeHome);
    const activeMarkerNative = spec.markerPath
      ? await writeMarker(spec.nativePort, spec.markerPath)
      : null;

    const nativeIdleProjectMem = await measureMemoryWindow({
      engine: "native",
      nativeHome,
      settleSec: settleSeconds,
      windowSec: idleSeconds,
    });
    const nativeDisk = measureNativeDisk({
      nativeHome,
      cliHome,
      projectDir: nativeProject,
      engineSocket: nativeEngineSocket,
    });
    await hk(["down", "--path", nativeProject], undefined, 180);
    const nativeIdlePoolMem = await measureMemoryWindow({
      engine: "native",
      nativeHome,
      settleSec: settleSeconds,
      windowSec: Math.min(idleSeconds, 30),
    });

    await runFirstStartArm({
      spec,
      engine: "compose",
      port: spec.composePort,
      runUp: () =>
        dc(spec.hasBuild ? ["up", "-d", "--build"] : ["up", "-d"], 600),
      samples,
    });
    const activeMarkerCompose = spec.markerPath
      ? await writeMarker(spec.composePort, spec.markerPath)
      : null;
    const composeIdleProjectMem = await measureMemoryWindow({
      engine: "compose",
      nativeHome,
      settleSec: settleSeconds,
      windowSec: idleSeconds,
    });
    const composeDisk = measureComposeDisk({
      projectName: `${projectSlug}-c`,
      composeEnv,
      projectDir: composeProject,
      composeImages,
    });
    await dc(["down"], 180);

    const loop = await runAlternatingPairs({
      runners,
      activeMarkerNative,
      activeMarkerCompose,
      samples,
    });

    await runSleepWakeCycles(runners, samples);
    await runStoppedPoolCycles(runners, samples);

    const rows = buildShapeComparisonRows({
      samples,
      nativeIdleProjectMem,
      nativeIdlePoolMem,
      composeIdleProjectMem,
      nativePeakFp: loop.nativePeakFp,
      composePeakFp: loop.composePeakFp,
      activeLoopCpuNative: loop.activeLoopCpuNative,
      activeLoopCpuCompose: loop.activeLoopCpuCompose,
      nativeDisk,
      composeDisk,
    });

    const markdown = renderComparisonTable({
      title: spec.label,
      subtitle: `Engine: \`${detectedVmmEngine}\`, Compose mode: \`${composeMode}\`, pairs: ${pairs} (ABBA, load gate < ${maxLoad}), generated files: ${nativeCopy.generatedFiles}.`,
      rows,
    });

    return {
      shape: spec.id,
      label: spec.label,
      detectedVmmEngine,
      generatedFiles: nativeCopy.generatedFiles,
      samples,
      memory: {
        nativeIdleProject: nativeIdleProjectMem,
        nativeIdlePoolOnly: nativeIdlePoolMem,
        composeIdleProject: composeIdleProjectMem,
        nativeActiveLoopPeakRssBytes: loop.nativePeakRss,
        nativeActiveLoopPeakFootprintBytes: loop.nativePeakFp,
        composeActiveLoopPeakRssBytes: loop.composePeakRss,
        composeActiveLoopPeakFootprintBytes: loop.composePeakFp,
      },
      cpu: {
        nativeActiveLoopSeconds: loop.activeLoopCpuNative,
        composeActiveLoopSeconds: loop.activeLoopCpuCompose,
      },
      disk: {
        native: nativeDisk,
        compose: composeDisk,
      },
      markdown,
    };
  } finally {
    cleaningUp = true;
    try {
      await cleanupShape();
    } finally {
      cleaningUp = false;
    }
  }
}

// --- Entrypoint --------------------------------------------------------------

async function main(): Promise<void> {
  const plan = {
    schema: "hack-native-perf-matched/1",
    dryRun,
    host: {
      hostname: hostname(),
      arch: arch(),
      osRelease: release(),
      cpus: cpus().length,
      memoryBytes: totalmem(),
      load1: load1(),
    },
    executables: {
      hackBin,
      hackExists: existsSync(hackBin),
      nativeTool,
      nativeToolExists: existsSync(nativeTool),
    },
    config: {
      shapes: selectedShapes,
      pairs,
      portBase,
      stoppedRuns,
      sleepRuns,
      maxLoad,
      idleSeconds,
      settleSeconds,
      vmm: vmmArg,
      nativeSetup: setupInputs,
      composeMode,
      dockerContext,
      lockFile: noLock ? null : lockFile,
      outDir,
      workRoot,
      workParent,
      schedule: buildAlternatingSchedule(pairs),
    },
  };

  if (dryRun) {
    process.stdout.write(`${JSON.stringify(plan, null, 2)}\n`);
    return;
  }

  if (!existsSync(hackBin)) {
    fail(`hack executable not found: ${hackBin}`);
  }
  if (!existsSync(nativeTool)) {
    fail(`hack-native executable not found: ${nativeTool}`);
  }
  if (!allowExistingVm && countProviderVms() > 0) {
    fail(
      "a native provider VM process is already running; refusing to start a matched benchmark"
    );
  }

  mkdirSync(outDir, { recursive: true, mode: 0o700 });
  const lock = noLock ? null : acquireRunLock(lockFile);
  let ownedRoot: ReturnType<typeof createRunRoot> | null = null;
  const onSignal = (): void => {
    interrupted.abort(new Error("benchmark interrupted"));
    process.exitCode = 130;
  };
  process.on("SIGINT", onSignal);
  process.on("SIGTERM", onSignal);

  try {
    ownedRoot = createRunRoot(workParent);
    workRoot = ownedRoot.path;
    const hackVersion = Bun.spawnSync([hackBin, "--version"])
      .stdout.toString()
      .trim()
      .split("\n")[0];
    const dockerVersion = Bun.spawnSync(
      ["docker", "version", "--format", "{{.Server.Version}}"],
      { env: buildComposeEnv() }
    )
      .stdout.toString()
      .trim();
    const composeVersion = Bun.spawnSync(
      ["docker", "compose", "version", "--short"],
      { env: buildComposeEnv() }
    )
      .stdout.toString()
      .trim();

    const shapeResults: Awaited<ReturnType<typeof runShapeBenchmark>>[] = [];
    for (const shapeId of selectedShapes) {
      shapeResults.push(await runShapeBenchmark(ALL_SHAPES[shapeId]));
      checkpoint();
    }

    const reportJson = {
      ...plan,
      config: { ...plan.config, workRoot },
      limitations: [
        "Shared Compose VM and native home CPU, memory and disk boundaries are incompatible; resource ratios are inconclusive.",
        "Readiness requires the isolated responder identity and restart requires a different application boot; missing evidence is inconclusive.",
      ],
      dryRun: false,
      versions: { hackVersion, dockerVersion, composeVersion },
      completedAt: new Date().toISOString(),
      results: shapeResults,
    };
    writeFileSync(
      join(outDir, "result.json"),
      `${JSON.stringify(reportJson, null, 2)}\n`
    );

    const reportMd = [
      `# Native vs Compose Matched Performance Baseline (${new Date().toISOString().slice(0, 10)})`,
      "",
      `- **Host:** ${hostname()} (${arch()}, ${cpus().length} CPUs, ${formatBytes(totalmem())})`,
      `- **Hack:** \`${hackVersion ?? "unknown"}\` (\`${hackBin}\`)`,
      `- **Docker / Compose:** \`${dockerVersion || "unknown"}\` / \`${composeVersion || "unknown"}\` (context \`${dockerContext}\`)`,
      `- **Load gate:** 1-minute load < ${maxLoad}; alternating ABBA pairs (${pairs} per shape)`,
      "",
      "Resource observations use incompatible native-home and shared-VM boundaries. Ratios are inconclusive; shared images and caches are retained.",
      "",
      ...shapeResults.map((r) => r.markdown),
    ].join("\n");
    writeFileSync(join(outDir, "REPORT.md"), `${reportMd}\n`);
    process.stdout.write(`${join(outDir, "REPORT.md")}\n`);
  } catch (error) {
    writeFileSync(
      join(outDir, "inconclusive.json"),
      `${JSON.stringify({ status: "inconclusive", workRoot, interrupted: interrupted.signal.aborted })}\n`
    );
    throw error;
  } finally {
    // Commands already in flight are awaited before control reaches this point.
    // Signals stop new work; teardown itself must run to completion.
    cleaningUp = true;
    await settleRun({
      teardowns,
      removeState: () => {
        if (!keepHomes) {
          ownedRoot?.remove();
        }
      },
      releaseLock: () => lock?.release(),
    });
    process.off("SIGINT", onSignal);
    process.off("SIGTERM", onSignal);
  }
}

await main();
