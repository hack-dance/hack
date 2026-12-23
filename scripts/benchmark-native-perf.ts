#!/usr/bin/env bun
import { randomBytes } from "node:crypto";
import {
  appendFileSync,
  chmodSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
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
import { readTimingLine } from "../src/lib/timing-record.ts";
import {
  type BenchEngine,
  buildAlternatingSchedule,
  type CommandSample,
  commandFailure,
  type DiskBreakdown,
  formatBytes,
  formatSeconds,
  type LaneMemory,
  type MemoryWindowSummary,
  materializeMultiFileTree,
  parseFootprintMetrics,
  parsePsRows,
  renderComparisonTable,
  round,
  type ShapeComparisonRow,
  type ShapeId,
  sampleFailure,
  summarizeCommandSamples,
  summarizeMemorySamples,
  summarizePairs,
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
 *     and `sleep`/`wake`), CLI and observed VM CPU time, peak and idle memory
 *     (resident RSS, macOS `phys_footprint`, `phys_footprint_peak`), and disk
 *     (host allocation for native and shared image size estimates for Compose).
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
 *     --oci-builder /path/to/buildkit.tar.gz [--builder /path/to/buildx] \
 *     [--work-root /short/existing/parent] [--keep-homes] [--no-lock] [--skip-sleep]
 */
import {
  acquireRunLock,
  createRunRoot,
  settleRun,
} from "./lib/native-perf-ownership.ts";
import {
  benchmarkOutputVerified,
  hackComposeArgs,
  portIsClosed,
  restartWithProbe,
  startWithProbe,
  verifiedResponder,
  verifiedSleep,
} from "./lib/native-perf-probes.ts";
import {
  observeBenchmarkProject,
  type ProjectEngine,
} from "./lib/native-perf-project.ts";
import {
  allocatedBytes,
  collectWindow,
  cpuObservation,
  logicalImageBytes,
  queryUnixEngineDf,
  sumBytes,
  summarizeCpuWindow,
} from "./lib/native-perf-resources.ts";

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
  readonly initializer: string;
  readonly execService: string;
  readonly hasBuild: boolean;
  readonly manyFiles: boolean;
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
    "oci-builder": { type: "string" },
    "work-root": { type: "string" },
    "keep-homes": { type: "boolean", default: false },
    "skip-sleep": { type: "boolean", default: false },
    "skip-stopped-pool": { type: "boolean", default: false },
    "capture-timings": { type: "boolean", default: false },
    "restart-timings": { type: "boolean", default: false },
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
const restartTimings = values["restart-timings"] === true;
const captureTimings = values["capture-timings"] === true || restartTimings;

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
    initializer: "deps",
    execService: "web",
    hasBuild: false,
    manyFiles: false,
  },
  "multi-service": {
    id: "multi-service",
    label: "multi-service (6 services, Dockerfile build, 1,800+ files)",
    sourceDir: join(REPO_ROOT, "scripts/fixtures/perf-multiservice"),
    nativePort: portBase + 2,
    composePort: portBase + 3,
    services: ["db", "cache", "api", "worker", "web"],
    initializer: "migrate",
    execService: "web",
    hasBuild: true,
    manyFiles: true,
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
  const result = Bun.spawnSync(
    ["/bin/ps", "-A", "-ww", "-o", "pid=,rss=,time=,command="],
    { timeout: 10_000 }
  );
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
  const result = Bun.spawnSync(
    [
      "/usr/bin/footprint",
      "--format",
      "bytes",
      "--noCategories",
      "--pid",
      String(pid),
    ],
    { timeout: 10_000 }
  );
  if (result.exitCode !== 0) {
    return { physFootprintBytes: null, physFootprintPeakBytes: null };
  }
  return parseFootprintMetrics(result.stdout.toString());
}

function duAllocatedBytes(targetPath: string): number | null {
  if (!existsSync(targetPath)) {
    return null;
  }
  const result = Bun.spawnSync(["/usr/bin/du", "-sk", targetPath], {
    timeout: 60_000,
  });
  return allocatedBytes({
    exitCode: result.exitCode,
    stdout: result.stdout.toString(),
  });
}

async function runCmd(opts: {
  readonly argv: readonly string[];
  readonly cwd: string;
  readonly env: Env;
  readonly privateInput?: Uint8Array;
  readonly timeoutSeconds?: number;
}): Promise<RunResult> {
  checkpoint();
  const started = performance.now();
  const child = Bun.spawn([...opts.argv], {
    cwd: opts.cwd,
    env: opts.env,
    stdin: opts.privateInput ?? "ignore",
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

function benchmarkProjectSlug(spec: ShapeSpec): string {
  return `hackperf-${spec.id === "web-postgres" ? "wp" : "ms"}-${runId}`;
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

async function writeMarker(port: number): Promise<string> {
  const token = randomBytes(12).toString("hex");
  try {
    const response = await fetch(`http://127.0.0.1:${port}/marker`, {
      method: "POST",
      body: token,
      signal: AbortSignal.timeout(5000),
    });
    if (response.ok && (await verifyMarker(port, token))) {
      return token;
    }
  } catch {
    // Never publish raw connection errors or the token.
  }
  throw new Error("database marker setup failed");
}

async function verifyMarker(port: number, expected: string): Promise<boolean> {
  try {
    const response = await fetch(`http://127.0.0.1:${port}/marker`, {
      signal: AbortSignal.timeout(5000),
    });
    if (
      response.status !== 200 ||
      response.headers.get("x-bench-identity") !== responderIdentity(port) ||
      response.headers.get("x-bench-boot") !== responderBoots.get(port)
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

type LaneSamplePoint = LaneMemory &
  ReturnType<typeof cpuObservation> & {
    readonly at: string;
    readonly vmPeakFootprintBytes: number | null;
  };

function sumFootprintForPids(pids: readonly number[]): {
  readonly current: number | null;
  readonly peak: number | null;
} {
  let current: number | null = 0;
  let peak: number | null = 0;
  for (const pid of pids) {
    const fp = measureFootprint(pid);
    if (fp.physFootprintBytes === null) {
      current = null;
    } else if (current !== null) {
      current += fp.physFootprintBytes;
    }
    if (fp.physFootprintPeakBytes === null) {
      peak = null;
    } else if (peak !== null) {
      peak += fp.physFootprintPeakBytes;
    }
  }
  return { current, peak };
}

// Bracket the process table read before any per-PID footprint queries.
function readProcessTable() {
  const started = performance.now();
  const rows = listHostProcesses();
  return {
    rows,
    sampledAtMs: (started + performance.now()) / 2,
    at: new Date().toISOString(),
  };
}

type Lane = {
  readonly engine: BenchEngine;
  readonly nativeHome: string;
};

function laneCounters(opts: Lane, table: ReturnType<typeof readProcessTable>) {
  const { rows, sampledAtMs, at } = table;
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
          row.command.includes(`${dirname(opts.nativeHome)}/`)
      )
    : [];

  return {
    at,
    ...cpuObservation({ sampledAtMs, vm: vmRows, helpers: helperRows }),
    vmRssBytes: vmRows.reduce((acc, row) => acc + row.rssBytes, 0),
    helperRssBytes: helperRows.reduce((acc, row) => acc + row.rssBytes, 0),
  };
}

function snapshotLaneProcesses(opts: Lane): LaneSamplePoint {
  const counters = laneCounters(opts, readProcessTable());
  const vmFp = counters.vmPids.length
    ? sumFootprintForPids(counters.vmPids)
    : { current: null, peak: null };
  return {
    ...counters,
    vmFootprintBytes: vmFp.current,
    vmPeakFootprintBytes: vmFp.peak,
    helperFootprintBytes: sumFootprintForPids(counters.helperPids).current,
  };
}

function loopCounters(nativeHome: string) {
  // One read gives both arms the same start and end timestamps.
  const table = readProcessTable();
  return {
    native: laneCounters({ nativeHome, engine: "native" }, table),
    compose: laneCounters({ nativeHome, engine: "compose" }, table),
  };
}

async function measureMemoryWindow(opts: {
  readonly engine: BenchEngine;
  readonly nativeHome: string;
  readonly settleSec: number;
  readonly windowSec: number;
  readonly intervalSec?: number;
}): Promise<
  MemoryWindowSummary & { observations: readonly LaneSamplePoint[] }
> {
  if (opts.settleSec > 0) {
    await pause(opts.settleSec * 1000);
  }
  const points = await collectWindow({
    windowMs: opts.windowSec * 1000,
    intervalMs: (opts.intervalSec ?? 5) * 1000,
    now: () => performance.now(),
    pause,
    snapshot: () => snapshotLaneProcesses(opts),
  });
  return {
    observations: points,
    sampleCount: points.length,
    ...summarizeMemorySamples(points),
    ...summarizeCpuWindow(points),
  };
}

// --- Engine disk & guest inspection -----------------------------------------

async function measureNativeDisk(opts: {
  readonly nativeHome: string;
  readonly cliHome: string;
  readonly projectDir: string;
  readonly engineSocket: string | null;
}): Promise<DiskBreakdown> {
  const hackLocal = join(opts.nativeHome, ".hack-local");
  const cliHomeBytes = duAllocatedBytes(opts.cliHome);
  return {
    totalBytes: sumBytes([duAllocatedBytes(opts.nativeHome), cliHomeBytes]),
    providersBytes: duAllocatedBytes(join(hackLocal, "providers")),
    artifactsBytes: duAllocatedBytes(join(hackLocal, "artifacts")),
    vmDisksBytes: duAllocatedBytes(join(hackLocal, "run")),
    directStateBytes: duAllocatedBytes(join(hackLocal, "direct")),
    imageStoreBytes: duAllocatedBytes(join(hackLocal, "cache", "erofs-store")),
    cliHomeBytes,
    projectBytes: duAllocatedBytes(opts.projectDir),
    ...(opts.engineSocket
      ? await queryUnixEngineDf({
          socketPath: opts.engineSocket,
          nativeHome: opts.nativeHome,
        })
      : {}),
    sharedWithOtherProjects: false,
  };
}

function measureComposeDisk(opts: {
  readonly composeEnv: Env;
  readonly projectDir: string;
  readonly composeImages: readonly string[];
}): DiskBreakdown {
  const imagesBytes = logicalImageBytes(opts.composeImages, (image) => {
    const inspect = Bun.spawnSync(
      ["docker", "image", "inspect", "--format", "{{.Size}}", image],
      { env: opts.composeEnv, timeout: 30_000 }
    );
    return { exitCode: inspect.exitCode, stdout: inspect.stdout.toString() };
  });
  // A shared engine's image estimates and the project copy's allocated
  // blocks do not add up to an attributable per-project disk total.
  return {
    totalBytes: null,
    vmDisksBytes:
      dockerContext === "orbstack"
        ? duAllocatedBytes(
            join(
              homedir(),
              "Library/Group Containers/H.group.dev.kdrag0n.MacVirt"
            )
          )
        : null,
    projectBytes: duAllocatedBytes(opts.projectDir),
    engineImagesBytes: imagesBytes,
    sharedWithOtherProjects: true,
  };
}

// --- Per-shape runner --------------------------------------------------------

// Only stage the benchmark's declared files. A checkout can also contain
// private overlays, old project state or a local dependency installation.
function copyFixtureInputs(spec: ShapeSpec, dest: string): void {
  const source = realpathSync(spec.sourceDir);
  const workload =
    spec.id === "web-postgres"
      ? [
          ".hack/hack.env.default.yaml",
          "bun.lock",
          "package.json",
          "src/server.ts",
        ]
      : [
          "api/Dockerfile",
          "api/src/server.ts",
          "migrate/migrate.ts",
          "web/server.ts",
          "worker/worker.ts",
        ];
  mkdirSync(dest, { mode: 0o700 });
  for (const file of [
    ".hack/docker-compose.yml",
    ".hack/hack.config.json",
    ...workload,
  ]) {
    const src = join(source, file);
    if (realpathSync(src) !== src) {
      throw new Error("Benchmark fixture input must not be a symbolic link");
    }
    const target = join(dest, file);
    mkdirSync(dirname(target), { recursive: true, mode: 0o700 });
    writeFileSync(target, readFileSync(src), { flag: "wx", mode: 0o600 });
  }
}

// Direct workloads usually run as UID 65534. Reproduce checkout modes in
// both private copies even under umask 077, including the generated inputs.
// The run root, its parent directories and the CLI configuration stay private.
function setWorkloadModes(dir: string): void {
  chmodSync(dir, 0o755);
  for (const item of readdirSync(dir, { withFileTypes: true })) {
    if (item.name === ".hack") {
      continue;
    }
    const file = join(dir, item.name);
    if (item.isDirectory()) {
      setWorkloadModes(file);
    } else if (item.isFile()) {
      chmodSync(file, 0o644);
    }
  }
}

function prepareProjectCopy(opts: {
  readonly spec: ShapeSpec;
  readonly destDir: string;
  readonly projectName: string;
  readonly loopbackPort: number;
  readonly forCompose: boolean;
}): { readonly generatedFiles: number } {
  copyFixtureInputs(opts.spec, opts.destDir);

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
  if (opts.spec.id === "web-postgres") {
    // Only the isolated copy gets this route. Exercise the real Postgres volume
    // without adding a query to the application's measured readiness response.
    originalServer += [
      "",
      'app.post("/marker", async (c) => {',
      "  const token = await c.req.text();",
      '  if (!/^[a-f0-9]{24}$/.test(token)) return c.text("invalid marker", 400);',
      "  await sql`create table if not exists perf_markers (token text primary key)`;",
      "  await sql`insert into perf_markers (token) values (${token})`;",
      "  return c.json({ ok: true });",
      "});",
      'app.get("/marker", async (c) => {',
      "  const rows = await sql`select token from perf_markers`;",
      "  return c.json({ tokens: rows.map(row => row.token) });",
      "});",
      "",
    ].join("\n");
  }
  const originalPath = join(dirname(serverPath), "benchmark-original.ts");
  writeFileSync(originalPath, originalServer);
  writeFileSync(
    join(opts.destDir, "benchmark-identity"),
    `${responderIdentity(opts.loopbackPort)}\n`,
    { flag: "wx", mode: 0o600 }
  );
  writeFileSync(
    serverPath,
    [
      'import original from "./benchmark-original.ts";',
      "const boot = crypto.randomUUID();",
      'console.log("hack-bench-boot " + boot);',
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
  setWorkloadModes(opts.destDir);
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

function buildComposeEnv(projectName?: string): Env {
  const { COMPOSE_PROJECT_NAME: _ignored, ...baseEnv } = process.env as Env;
  return {
    ...baseEnv,
    ...(projectName ? { COMPOSE_PROJECT_NAME: projectName } : {}),
    DOCKER_CONTEXT: dockerContext,
    HACK_RUNTIME_BACKEND: "compose",
    HACK_NO_INTERACTIVE: "1",
    HACK_DAEMON_AUTOSTART_DISABLE: "1",
    NO_COLOR: "1",
  };
}

function timingArgs(spec: ShapeSpec, phase: string, pair: number): string[] {
  if (!captureTimings || (phase === "restart" && !restartTimings)) {
    return [];
  }
  return [
    "--timings-file",
    join(outDir, spec.id, `timings-${phase}-${pair}.json`),
  ];
}

function capturedTiming(spec: ShapeSpec, phase: string, pair: number): boolean {
  const file = timingArgs(spec, phase, pair)[1];
  if (!file) {
    return true;
  }
  try {
    return readFileSync(file, "utf8")
      .split("\n")
      .some((line) => {
        const record = readTimingLine(line);
        return (
          record?.step === "command.total" &&
          record.proc === "cli" &&
          record.outcome === "ok" &&
          record.parent === null
        );
      });
  } catch {
    return false;
  }
}

function requireCommand(label: string, result: RunResult): void {
  if (result.exitCode !== 0) {
    const reason = `${label} failed (${commandFailure(result)})`;
    log(reason);
    throw new Error(reason);
  }
}

function makeSample(opts: {
  readonly spec: ShapeSpec;
  readonly pair: number;
  readonly engine: BenchEngine;
  readonly command: string;
  readonly result: RunResult;
  readonly markerOk?: boolean;
  readonly slept?: boolean;
  readonly closed?: boolean;
  readonly tracePhase?: string;
  readonly loadBefore: number;
  readonly loadAfter: number;
  readonly first200Seconds?: number | null;
}): CommandSample {
  const port =
    opts.engine === "native" ? opts.spec.nativePort : opts.spec.composePort;
  const outputVerified = benchmarkOutputVerified({
    command: opts.command,
    stdout: opts.result.stdout,
    services: opts.spec.services,
    identity: responderIdentity(port),
    boot: responderBoots.get(port),
    docker: opts.engine === "compose" && composeMode === "docker-compose",
    hackComposeProject:
      opts.engine === "compose" && composeMode === "hack-compose"
        ? `${benchmarkProjectSlug(opts.spec)}-c`
        : undefined,
  });
  const detail = sampleFailure({
    ...opts,
    outputVerified,
    traced: opts.tracePhase
      ? capturedTiming(opts.spec, opts.tracePhase, opts.pair)
      : undefined,
  });
  const sample: CommandSample = {
    shape: opts.spec.id,
    pair: opts.pair,
    engine: opts.engine,
    command: opts.command,
    ok: detail === undefined,
    outputVerified,
    exitCode: opts.result.exitCode,
    wallSeconds: round(opts.result.wallSeconds, 3),
    ...(opts.first200Seconds === undefined
      ? {}
      : {
          applicationVerified: detail === undefined,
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
    detail,
  };
  appendFileSync(join(outDir, "samples.jsonl"), `${JSON.stringify(sample)}\n`);
  if (detail) {
    const reason = `${opts.spec.id} ${opts.engine} ${opts.command} #${opts.pair} failed (${detail})`;
    log(reason);
    throw new Error(reason);
  }
  return sample;
}

type ShapeRunners = {
  readonly spec: ShapeSpec;
  readonly nativeProject: string;
  readonly nativeHome: string;
  readonly observeProject: () => Promise<ProjectEngine>;
  readonly hk: (
    args: readonly string[],
    extraEnv?: Env,
    timeoutSeconds?: number
  ) => Promise<RunResult>;
  readonly nTool: (
    args: readonly string[],
    timeoutSeconds?: number,
    privateInput?: Uint8Array
  ) => Promise<RunResult>;
  readonly dc: (
    args: readonly string[],
    timeoutSeconds?: number
  ) => Promise<RunResult>;
};

// Both web containers mount the copied workload at /app. Read a value the
// launcher never supplies in argv so an empty success cannot count as exec.
const EXEC_READ = ["cat", "/app/benchmark-identity"] as const;

async function runNativePairArm(opts: {
  readonly runners: ShapeRunners;
  readonly pairNum: number;
  readonly activeMarker: string;
  readonly samples: CommandSample[];
}): Promise<LaneSamplePoint> {
  const { runners, pairNum, samples } = opts;
  const { spec, nativeProject, nativeHome, hk } = runners;
  const upArgs = [
    "up",
    "-d",
    "--path",
    nativeProject,
    ...timingArgs(spec, "warm", pairNum),
  ];
  const upLoad0 = load1();
  const { res: upRes, first200: f200 } = await runUpAndPoll200({
    port: spec.nativePort,
    timeoutSeconds: 300,
    runUp: () => hk(upArgs, undefined, 300),
  });
  const markerOk =
    f200 !== null && (await verifyMarker(spec.nativePort, opts.activeMarker));
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "native",
      command: "warm-up",
      tracePhase: "warm",
      result: upRes,
      markerOk,
      loadBefore: upLoad0,
      loadAfter: load1(),
      first200Seconds: f200,
    })
  );
  const snap = snapshotLaneProcesses({
    engine: "native",
    nativeHome,
  });
  await runners.observeProject();

  const psLoad0 = load1();
  const psRes = await hk(
    ["ps", "--path", nativeProject, ...timingArgs(spec, "ps", pairNum)],
    undefined,
    60
  );
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "native",
      command: "ps",
      tracePhase: "ps",
      result: psRes,
      loadBefore: psLoad0,
      loadAfter: load1(),
    })
  );

  const execLoad0 = load1();
  const execRes = await hk(
    ["exec", "--path", nativeProject, spec.execService, "--", ...EXEC_READ],
    undefined,
    60
  );
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "native",
      command: "exec",
      result: execRes,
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
      spec,
      pair: pairNum,
      engine: "native",
      command: "logs",
      result: logsRes,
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
      hk(
        [
          "restart",
          "--path",
          nativeProject,
          "--json",
          ...timingArgs(spec, "restart", pairNum),
        ],
        undefined,
        300
      ),
    poll: pollHttp200,
  });
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "native",
      command: "restart",
      tracePhase: "restart",
      result: rstRes,
      loadBefore: rstLoad0,
      loadAfter: load1(),
      first200Seconds: rst200,
      markerOk:
        rst200 !== null &&
        (await verifyMarker(spec.nativePort, opts.activeMarker)),
    })
  );

  await runners.observeProject();
  const dnLoad0 = load1();
  const dnRes = await hk(
    ["down", "--path", nativeProject, ...timingArgs(spec, "down", pairNum)],
    undefined,
    180
  );
  const closed = await verifyPortClosed(spec.nativePort);
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "native",
      command: "down",
      tracePhase: "down",
      result: dnRes,
      closed,
      loadBefore: dnLoad0,
      loadAfter: load1(),
    })
  );
  log(
    `${spec.id} pair ${pairNum} native: up=${upRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(f200)}) ps=${psRes.wallSeconds.toFixed(2)}s exec=${execRes.wallSeconds.toFixed(2)}s logs=${logsRes.wallSeconds.toFixed(2)}s restart=${rstRes.wallSeconds.toFixed(2)}s down=${dnRes.wallSeconds.toFixed(2)}s`
  );
  return snap;
}

async function runComposePairArm(opts: {
  readonly runners: ShapeRunners;
  readonly pairNum: number;
  readonly activeMarker: string;
  readonly samples: CommandSample[];
}): Promise<LaneSamplePoint> {
  const { runners, pairNum, samples } = opts;
  const { spec, nativeHome, dc } = runners;
  const upLoad0 = load1();
  const { res: upRes, first200: f200 } = await runUpAndPoll200({
    port: spec.composePort,
    timeoutSeconds: 300,
    runUp: () => dc(["up", "-d"], 300),
  });
  const markerOk =
    f200 !== null && (await verifyMarker(spec.composePort, opts.activeMarker));
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "compose",
      command: "warm-up",
      result: upRes,
      markerOk,
      loadBefore: upLoad0,
      loadAfter: load1(),
      first200Seconds: f200,
    })
  );
  const snap = snapshotLaneProcesses({
    engine: "compose",
    nativeHome,
  });

  const psLoad0 = load1();
  const psRes = await dc(["ps"], 60);
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "compose",
      command: "ps",
      result: psRes,
      loadBefore: psLoad0,
      loadAfter: load1(),
    })
  );

  const execLoad0 = load1();
  const execArgs =
    composeMode === "hack-compose"
      ? ["exec", spec.execService, "--", ...EXEC_READ]
      : ["exec", "-T", spec.execService, ...EXEC_READ];
  const execRes = await dc(execArgs, 60);
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "compose",
      command: "exec",
      result: execRes,
      loadBefore: execLoad0,
      loadAfter: load1(),
    })
  );

  const logsLoad0 = load1();
  const logsArgs =
    composeMode === "hack-compose"
      ? ["logs", "--compose", "--no-follow", "--tail", "50"]
      : ["logs", "--no-color", "--tail", "50"];
  const logsRes = await dc(logsArgs, 60);
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "compose",
      command: "logs",
      result: logsRes,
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
      spec,
      pair: pairNum,
      engine: "compose",
      command: "restart",
      result: rstRes,
      loadBefore: rstLoad0,
      loadAfter: load1(),
      first200Seconds: rst200,
      markerOk:
        rst200 !== null &&
        (await verifyMarker(spec.composePort, opts.activeMarker)),
    })
  );

  const dnLoad0 = load1();
  const dnRes = await dc(["down"], 180);
  const closed = await verifyPortClosed(spec.composePort);
  samples.push(
    makeSample({
      spec,
      pair: pairNum,
      engine: "compose",
      command: "down",
      result: dnRes,
      closed,
      loadBefore: dnLoad0,
      loadAfter: load1(),
    })
  );
  log(
    `${spec.id} pair ${pairNum} compose: up=${upRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(f200)}) ps=${psRes.wallSeconds.toFixed(2)}s exec=${execRes.wallSeconds.toFixed(2)}s logs=${logsRes.wallSeconds.toFixed(2)}s restart=${rstRes.wallSeconds.toFixed(2)}s down=${dnRes.wallSeconds.toFixed(2)}s`
  );
  return snap;
}

async function prepareDown(
  runners: ShapeRunners,
  engine: BenchEngine
): Promise<void> {
  const { hk, dc, nativeProject, spec } = runners;
  const native = engine === "native";
  const result = native
    ? await hk(["down", "--path", nativeProject], undefined, 180)
    : await dc(["down"], 180);
  requireCommand(`${spec.id} ${engine} preparation down`, result);
  if (!(await verifyPortClosed(native ? spec.nativePort : spec.composePort))) {
    throw new Error(
      `${spec.id} ${engine} preparation down did not close its endpoint`
    );
  }
}

async function runSleepWakeCycles(
  runners: ShapeRunners,
  samples: CommandSample[],
  activeMarker: string
): Promise<void> {
  if (skipSleep || sleepRuns <= 0) {
    return;
  }
  const { spec, nativeProject, hk } = runners;
  const initial = await runUpAndPoll200({
    port: spec.nativePort,
    runUp: () => hk(["up", "-d", "--path", nativeProject], undefined, 300),
  });
  requireCommand("sleep preparation", initial.res);
  if (
    initial.first200 === null ||
    !(await verifyMarker(spec.nativePort, activeMarker))
  ) {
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
        spec,
        pair: i,
        engine: "native",
        command: "sleep",
        result: slRes,
        slept,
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
        spec,
        pair: i,
        engine: "native",
        command: "wake",
        result: wkRes,
        markerOk:
          wk200 !== null && (await verifyMarker(spec.nativePort, activeMarker)),
        loadBefore: wkLoad0,
        loadAfter: load1(),
        first200Seconds: slept ? wk200 : null,
      })
    );
    log(
      `${spec.id} sleep/wake ${i}: sleep=${slRes.wallSeconds.toFixed(2)}s wake=${wkRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(wk200)})`
    );
  }
  await prepareDown(runners, "native");
}

async function runStoppedPoolCycles(
  runners: ShapeRunners,
  samples: CommandSample[],
  activeMarker: string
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
        spec,
        pair: i,
        engine: "native",
        command: "pool-stop",
        result: stopRes,
        closed: await verifyPortClosed(spec.nativePort),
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
        spec,
        pair: i,
        engine: "native",
        command: "stopped-pool-up",
        result: upRes,
        markerOk:
          up200 !== null && (await verifyMarker(spec.nativePort, activeMarker)),
        loadBefore: upLoad0,
        loadAfter: load1(),
        first200Seconds: up200,
      })
    );
    log(
      `${spec.id} stopped-pool ${i}: pool-stop=${stopRes.wallSeconds.toFixed(2)}s up=${upRes.wallSeconds.toFixed(2)}s (200=${formatSeconds(up200)})`
    );
    await prepareDown(runners, "native");
  }
}

function buildShapeComparisonRows(opts: {
  readonly samples: readonly CommandSample[];
  readonly nativeProjectEngine: ProjectEngine;
  readonly nativeIdleProjectMem: MemoryWindowSummary;
  readonly nativeAfterDown: MemoryWindowSummary;
  readonly composeAfterDown: MemoryWindowSummary;
  readonly composeIdleProjectMem: MemoryWindowSummary;
  readonly nativePeakFp: number | null;
  readonly composePeakFp: number | null;
  readonly activeLoopCpuNative: number | null;
  readonly activeLoopCpuCompose: number | null;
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
      nativeValue: captureTimings ? null : n,
      composeValue: captureTimings ? null : c,
    };
  };
  const pool = opts.nativeProjectEngine === "shared-pool";
  return [
    {
      ...timeRow(
        "First HTTP 200 (unmatched caches, one observation)",
        "first-start",
        true
      ),
      nativeValue: null,
      composeValue: null,
    },
    timeRow("Warm `up -d` -> first HTTP 200", "warm-up", true),
    timeRow("Warm `up -d` command return", "warm-up", false),
    timeRow("`ps`", "ps"),
    timeRow("`exec` (read the fixture identity)", "exec"),
    timeRow("`logs` (`--no-follow --tail 50`)", "logs"),
    timeRow("`restart` command return", "restart"),
    timeRow("`restart` -> verified new application boot", "restart", true),
    timeRow("`down`", "down"),
    {
      metric: "Sleep command return / Wake -> same application boot (native)",
      nativeText: pool
        ? `${formatSeconds(med("native", "sleep"))} / ${formatSeconds(med("native", "wake", true))}`
        : "n/a",
      composeText: "n/a",
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Stopped-pool `up` -> HTTP 200 / pool stop (native)",
      nativeText: pool
        ? `${formatSeconds(med("native", "stopped-pool-up", true))} / ${formatSeconds(med("native", "pool-stop"))}`
        : "n/a",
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
      metric: "Largest sampled footprint at warm startup",
      nativeText: formatBytes(opts.nativePeakFp),
      composeText: `${formatBytes(opts.composePeakFp)} (shared VM)`,
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Idle VM memory after down (footprint / RSS)",
      nativeText: `${formatBytes(opts.nativeAfterDown.medianFootprintBytes)} / ${formatBytes(opts.nativeAfterDown.medianRssBytes)}`,
      composeText: `${formatBytes(opts.composeAfterDown.medianFootprintBytes)} / ${formatBytes(opts.composeAfterDown.medianRssBytes)} (shared VM)`,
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
      metric: `Observed VM CPU across both arms (${pairs} pairs, includes idle)`,
      nativeText: formatSeconds(opts.activeLoopCpuNative),
      composeText: `${formatSeconds(opts.activeLoopCpuCompose)} (shared VM)`,
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Allocated native homes / logical Compose image estimates",
      nativeText: formatBytes(opts.nativeDisk.totalBytes),
      composeText: formatBytes(opts.composeDisk.engineImagesBytes),
      nativeValue: null,
      composeValue: null,
    },
    {
      metric: "Allocated project copy",
      nativeText: formatBytes(opts.nativeDisk.projectBytes),
      composeText: formatBytes(opts.composeDisk.projectBytes),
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
  if (statusRes.exitCode !== 0) {
    return null;
  }
  try {
    const parsed: unknown = JSON.parse(statusRes.stdout);
    return typeof parsed === "object" &&
      parsed !== null &&
      "engine_socket" in parsed &&
      typeof parsed.engine_socket === "string" &&
      parsed.engine_socket.startsWith("unix:///")
      ? parsed.engine_socket.slice("unix://".length)
      : null;
  } catch {
    return null;
  }
}

async function runAlternatingPairs(opts: {
  readonly runners: ShapeRunners;
  readonly activeMarkerNative: string;
  readonly activeMarkerCompose: string;
  readonly samples: CommandSample[];
}) {
  const { runners, samples } = opts;
  const { spec, nativeHome } = runners;
  const schedule = buildAlternatingSchedule(pairs);
  const before = loopCounters(nativeHome);
  const nativeStarts: LaneSamplePoint[] = [];
  const composeStarts: LaneSamplePoint[] = [];

  for (let idx = 0; idx < schedule.length; idx += 1) {
    const pairNum = idx + 1;
    for (const engine of schedule[idx] ?? ["native", "compose"]) {
      await waitForLoadGate(`${spec.id} pair ${pairNum} ${engine}`);
      await pause(2000);
      if (engine === "native") {
        const point = await runNativePairArm({
          runners,
          pairNum,
          activeMarker: opts.activeMarkerNative,
          samples,
        });
        nativeStarts.push(point);
      } else {
        const point = await runComposePairArm({
          runners,
          pairNum,
          activeMarker: opts.activeMarkerCompose,
          samples,
        });
        composeStarts.push(point);
      }
    }
  }

  const after = loopCounters(nativeHome);
  const nativeCpu = summarizeCpuWindow([
    before.native,
    ...nativeStarts,
    after.native,
  ]);
  const composeCpu = summarizeCpuWindow([
    before.compose,
    ...composeStarts,
    after.compose,
  ]);
  const native = summarizeMemorySamples(nativeStarts);
  const compose = summarizeMemorySamples(composeStarts);
  return {
    nativePeakRss: native.peakRssBytes,
    nativePeakFp: native.peakFootprintBytes,
    composePeakRss: compose.peakRssBytes,
    composePeakFp: compose.peakFootprintBytes,
    observations: { before, nativeStarts, composeStarts, after },
    wallSeconds: nativeCpu.windowSeconds,
    activeLoopCpuNative: nativeCpu.cpuDeltaSeconds,
    activeLoopCpuCompose: composeCpu.cpuDeltaSeconds,
  };
}

const ociBuilder = values["oci-builder"];
function nativeSetupInputs(): string[] {
  const engine = values["engine-archive"] ?? values["docker-archive"];
  const network = values["network-tools-directory"];
  const builder = values.builder;
  const offline = [engine, network, builder, ociBuilder].some(
    (arg) => arg !== undefined
  );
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
    builder === "" ||
    ociBuilder === "" ||
    (!(builder || ociBuilder) &&
      selectedShapes.some((id) => ALL_SHAPES[id].hasBuild))
  ) {
    fail(
      "offline setup needs --builder (pool) or --oci-builder (Direct VM) for image builds"
    );
  }
  if (ociBuilder && !selectedShapes.some((id) => ALL_SHAPES[id].hasBuild)) {
    fail("--oci-builder requires a shape that builds an image");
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
const ociSetup = ociBuilder
  ? [
      "runtime",
      "prepare-oci-builder",
      "--archive",
      resolve(ociBuilder),
      "--json",
    ]
  : undefined;

async function runNativeSetup(
  spec: ShapeSpec,
  hk: ShapeRunners["hk"],
  nTool: ShapeRunners["nTool"]
): Promise<void> {
  log(`${spec.id}: preparing isolated native home`);
  const setupRes = await hk(
    ["native", "setup", ...setupInputs, "--json"],
    undefined,
    600
  );
  requireCommand("native setup", setupRes);
  if (ociSetup && spec.hasBuild) {
    const prepared = await nTool(ociSetup, 120);
    requireCommand("Direct VM builder setup", prepared);
    if (!preparedBuilder(prepared.stdout)) {
      throw new Error("The executor did not confirm Direct VM builder setup");
    }
  }
}

function preparedBuilder(stdout: string): boolean {
  try {
    const result: unknown = JSON.parse(stdout);
    return (
      typeof result === "object" &&
      result !== null &&
      "prepared" in result &&
      result.prepared === true
    );
  } catch {
    return false;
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
      spec: opts.spec,
      pair: 0,
      engine: opts.engine,
      command: "first-start",
      result: res,
      tracePhase: opts.engine === "native" ? "first" : undefined,
      loadBefore,
      loadAfter: load1(),
      first200Seconds: f200,
    })
  );
  log(
    `${opts.spec.id} first-start ${opts.engine}: ret=${res.wallSeconds.toFixed(2)}s first200=${formatSeconds(f200)} rc=${res.exitCode}`
  );
}

async function runShapeBenchmark(spec: ShapeSpec) {
  checkpoint();
  log(`=== Starting shape: ${spec.label} ===`);
  const shapeOut = join(outDir, spec.id);
  mkdirSync(shapeOut);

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

  const projectSlug = benchmarkProjectSlug(spec);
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
  const composeEnv = buildComposeEnv(`${projectSlug}-c`);

  const hk: ShapeRunners["hk"] = (args, extraEnv, timeoutSeconds = 600) =>
    runCmd({
      argv: [hackBin, ...args],
      cwd: nativeProject,
      env: extraEnv ? { ...nativeEnv, ...extraEnv } : nativeEnv,
      timeoutSeconds,
    });
  const nTool: ShapeRunners["nTool"] = (args, timeoutSeconds, privateInput) =>
    runCmd({
      argv: [nativeTool, "--candidate-root", nativeHome, ...args],
      cwd: nativeRoot,
      env: nativeEnv,
      timeoutSeconds: timeoutSeconds ?? 600,
      privateInput,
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
          argv: [hackBin, ...hackComposeArgs(composeProject, args)],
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
    nativeProject,
    nativeHome,
    observeProject: observeBenchmarkProject({
      nativeProject,
      nativeHome,
      nativeTool,
      port: spec.nativePort,
      services: spec.services,
      initializer: spec.initializer,
      probe: async (args, input) => {
        const result = await nTool(args, 40, input);
        requireCommand("Direct VM observation", result);
        try {
          return JSON.parse(result.stdout) as unknown;
        } catch {
          throw new Error("Invalid Direct VM status");
        }
      },
    }),
    hk,
    nTool,
    dc,
  };

  // Setup only stages files. No engine has started and no down is valid yet.
  await runNativeSetup(spec, hk, nTool);
  const configImagesResult = await runCmd({
    argv: ["docker", "compose", ...composeFiles, "config", "--images"],
    cwd: composeProject,
    env: composeEnv,
    timeoutSeconds: 60,
  });
  requireCommand("Compose config", configImagesResult);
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
      runUp: () =>
        hk(
          [
            "up",
            "-d",
            "--path",
            nativeProject,
            ...timingArgs(spec, "first", 0),
          ],
          undefined,
          600
        ),
      samples,
    });

    const nativeProjectEngine = await runners.observeProject();
    const pool = nativeProjectEngine === "shared-pool";
    const nativeEngineSocket = pool
      ? await resolveNativeEngineSocket(nTool)
      : null;
    const detectedVmmEngine = detectNativeEngine(nativeHome);
    const activeMarkerNative = await writeMarker(spec.nativePort);

    const nativeIdleProjectMem = await measureMemoryWindow({
      engine: "native",
      nativeHome,
      settleSec: settleSeconds,
      windowSec: idleSeconds,
    });
    const nativeDirs = { nativeHome, cliHome, projectDir: nativeProject };
    const nativeDisk = await measureNativeDisk({
      ...nativeDirs,
      engineSocket: nativeEngineSocket,
    });
    await prepareDown(runners, "native");
    const nativeAfterDown = await measureMemoryWindow({
      engine: "native",
      nativeHome,
      settleSec: settleSeconds,
      windowSec: Math.min(idleSeconds, 30),
    });
    const nativeDiskAfterDown = await measureNativeDisk({
      ...nativeDirs,
      engineSocket: null,
    });

    await runFirstStartArm({
      spec,
      engine: "compose",
      port: spec.composePort,
      runUp: () =>
        dc(
          spec.hasBuild && composeMode === "docker-compose"
            ? ["up", "-d", "--build"]
            : ["up", "-d"],
          600
        ),
      samples,
    });
    const activeMarkerCompose = await writeMarker(spec.composePort);
    const composeIdleProjectMem = await measureMemoryWindow({
      engine: "compose",
      nativeHome,
      settleSec: settleSeconds,
      windowSec: idleSeconds,
    });
    const composeInputs = {
      composeEnv,
      projectDir: composeProject,
      composeImages,
    };
    const composeDisk = measureComposeDisk(composeInputs);
    await prepareDown(runners, "compose");
    const composeAfterDown = await measureMemoryWindow({
      engine: "compose",
      nativeHome,
      settleSec: settleSeconds,
      windowSec: Math.min(idleSeconds, 30),
    });
    const composeDiskAfterDown = measureComposeDisk(composeInputs);

    const loop = await runAlternatingPairs({
      runners,
      activeMarkerNative,
      activeMarkerCompose,
      samples,
    });

    if (pool) {
      await runSleepWakeCycles(runners, samples, activeMarkerNative);
      await runStoppedPoolCycles(runners, samples, activeMarkerNative);
    } else {
      log(`${spec.id}: Direct VM has no shared pool to sleep, wake or stop`);
    }

    const flagged = samples.filter((sample) => sample.flagged);
    if (flagged.length > 0) {
      throw new Error(
        `${spec.id} load exceeded for ${flagged.length} samples, see samples.jsonl`
      );
    }

    const rows = buildShapeComparisonRows({
      samples,
      nativeProjectEngine,
      nativeIdleProjectMem,
      nativeAfterDown,
      composeAfterDown,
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
      subtitle: `${captureTimings ? "Diagnostic traces only. " : ""}Project engine: \`${nativeProjectEngine}\`, VM provider: \`${detectedVmmEngine}\`, Compose mode: \`${composeMode}\`, pairs: ${pairs} (ABBA, load gate < ${maxLoad}), generated files: ${nativeCopy.generatedFiles}.`,
      rows,
    });

    return {
      shape: spec.id,
      label: spec.label,
      detectedVmmEngine,
      nativeProjectEngine,
      generatedFiles: nativeCopy.generatedFiles,
      samples,
      paired: captureTimings ? null : summarizePairs(samples),
      memory: {
        nativeIdleProject: nativeIdleProjectMem,
        nativeAfterDown,
        nativeIdlePoolOnly: pool ? nativeAfterDown : null,
        composeIdleProject: composeIdleProjectMem,
        composeAfterDown,
        nativeActiveLoopPeakRssBytes: loop.nativePeakRss,
        nativeActiveLoopPeakFootprintBytes: loop.nativePeakFp,
        composeActiveLoopPeakRssBytes: loop.composePeakRss,
        composeActiveLoopPeakFootprintBytes: loop.composePeakFp,
      },
      cpu: {
        windowSeconds: loop.wallSeconds,
        observations: loop.observations,
        nativeActiveLoopSeconds: loop.activeLoopCpuNative,
        composeActiveLoopSeconds: loop.activeLoopCpuCompose,
      },
      disk: {
        native: nativeDisk,
        compose: composeDisk,
        nativeAfterDown: nativeDiskAfterDown,
        composeAfterDown: composeDiskAfterDown,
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

async function readVersion(
  label: string,
  argv: string[],
  env: Env
): Promise<string> {
  const result = await runCmd({
    argv,
    env,
    cwd: REPO_ROOT,
    timeoutSeconds: 30,
  });
  const firstLine = result.stdout.trim().split("\n")[0];
  if (result.exitCode !== 0 || !firstLine) {
    throw new Error(
      `${label} version unavailable (rc=${result.exitCode}). Check the executable and selected Docker context.`
    );
  }
  return firstLine;
}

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
      ociBuilderSetup: ociSetup,
      captureTimings,
      restartTimings,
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

  if (!Bun.which("docker")) {
    fail(
      "Docker CLI not found on PATH. Install Docker with Compose or correct PATH."
    );
  }
  const composeEnv = buildComposeEnv();
  const dockerVersion = await readVersion(
    "Docker server",
    ["docker", "version", "--format", "{{.Server.Version}}"],
    composeEnv
  );
  const composeVersion = await readVersion(
    "Docker Compose",
    ["docker", "compose", "version", "--short"],
    composeEnv
  );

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
    if (
      [
        "result.json",
        "REPORT.md",
        "inconclusive.json",
        "samples.jsonl",
        "console.log",
        ...selectedShapes,
      ].some((file) => existsSync(join(outDir, file)))
    ) {
      throw new Error("choose a fresh output directory for each benchmark");
    }
    ownedRoot = createRunRoot(workParent);
    workRoot = ownedRoot.path;
    // Never append to a previous run or accept a stale timings file.
    writeFileSync(join(outDir, "samples.jsonl"), "", {
      flag: "wx",
      mode: 0o600,
    });
    const hackVersion = await readVersion(
      "Hack",
      [hackBin, "--version"],
      buildNativeEnv({ homeRoot: workRoot })
    );

    const shapeResults: Awaited<ReturnType<typeof runShapeBenchmark>>[] = [];
    for (const shapeId of selectedShapes) {
      shapeResults.push(await runShapeBenchmark(ALL_SHAPES[shapeId]));
      checkpoint();
    }

    const reportJson = {
      ...plan,
      config: { ...plan.config, workRoot },
      limitations: [
        "Idle memory is the sampled footprint of matching processes. Lifetime peak counters are retained separately. Loop CPU spans both arms and excludes transient processes.",
        "First start uses a new native home and retained Compose caches. No cold-start ratio.",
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
      "Reported times are medians of matched observations. The ratio column divides those medians. See result.json for the distribution of within-pair ratios.",
      "",
      "Resource observations use incompatible native-home and shared-VM boundaries. Ratios are inconclusive; shared images and caches are retained.",
      "",
      ...shapeResults.map((r) => r.markdown),
    ].join("\n");
    writeFileSync(join(outDir, "REPORT.md"), `${reportMd}\n`);
    process.stdout.write(`${join(outDir, "REPORT.md")}\n`);
  } catch (error) {
    if (!ownedRoot) {
      throw error;
    }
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
