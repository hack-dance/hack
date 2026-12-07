import { mkdir, readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const DEFAULT_COMMAND_TIMEOUT_MS = 60_000;
const DEFAULT_MAX_STDOUT_BYTES = 4 * 1024 * 1024;
const DEFAULT_MAX_STDERR_BYTES = 64 * 1024;
const DEFAULT_POST_EXIT_DRAIN_MS = 500;
const KILL_REAP_GRACE_MS = 1000;

const WHITESPACE_RE = /\s+/;
const DIGITS_RE = /^\d+$/;
const CONTAINER_ID_RE = /^[0-9a-f]{64}$/i;
const VM_RSS_RE = /^VmRSS:\s+(\d+) kB$/m;

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function escapeComposeCommand(script: string): string {
  return script.replaceAll("$", () => "$$");
}

function number(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    throw new Error("Missing finite benchmark metric");
  }
  return value;
}

/** Options controlling bounded subprocess execution and pipe draining. */
export interface BoundedCommandOptions {
  readonly maxStderrBytes?: number;
  readonly maxStdoutBytes?: number;
  readonly postExitDrainMs?: number;
  readonly timeoutMs?: number;
}

interface BoundedStreamResult {
  readonly cancelled: boolean;
  readonly text: string;
  readonly truncated: boolean;
}

async function readBoundedStream(
  stream: ReadableStream<Uint8Array>,
  maxBytes: number,
  signal: AbortSignal
): Promise<BoundedStreamResult> {
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let totalBytes = 0;
  let truncated = false;
  let cancelled = false;

  let resolveAbort: (() => void) | undefined;
  const abortPromise = new Promise<"aborted">((resolve) => {
    resolveAbort = () => resolve("aborted");
  });

  const onAbort = () => {
    cancelled = true;
    resolveAbort?.();
    reader.cancel().catch(() => {
      // Ignore cancellation errors when closing stalled pipes.
    });
  };
  if (signal.aborted) {
    onAbort();
  } else {
    signal.addEventListener("abort", onAbort, { once: true });
  }

  try {
    while (!signal.aborted) {
      let step: Awaited<ReturnType<typeof reader.read>> | "aborted";
      try {
        step = await Promise.race([reader.read(), abortPromise]);
      } catch {
        cancelled = true;
        break;
      }
      if (step === "aborted" || step.done || step.value === undefined) {
        break;
      }
      const chunk = step.value;
      const remaining = maxBytes - totalBytes;
      if (chunk.byteLength > remaining) {
        if (remaining > 0) {
          chunks.push(chunk.subarray(0, remaining));
          totalBytes += remaining;
        }
        truncated = true;
        await reader.cancel().catch(() => {
          // Ignore cancellation errors after hitting output cap.
        });
        break;
      }
      chunks.push(chunk);
      totalBytes += chunk.byteLength;
    }
  } finally {
    signal.removeEventListener("abort", onAbort);
    reader.releaseLock();
  }

  const combined = new Uint8Array(totalBytes);
  let offset = 0;
  for (const chunk of chunks) {
    combined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return {
    text: new TextDecoder().decode(combined),
    truncated,
    cancelled,
  };
}

/**
 * Run a subprocess with bounded wall-clock timeout, bounded stdout/stderr
 * buffering, and cancellation of stalled pipe drains if a descendant holds
 * stdout/stderr open past exit or timeout.
 */
export async function runBoundedCommand(
  args: string[],
  options: BoundedCommandOptions = {}
): Promise<string> {
  const timeoutMs = options.timeoutMs ?? DEFAULT_COMMAND_TIMEOUT_MS;
  const maxStdoutBytes = options.maxStdoutBytes ?? DEFAULT_MAX_STDOUT_BYTES;
  const maxStderrBytes = options.maxStderrBytes ?? DEFAULT_MAX_STDERR_BYTES;
  const postExitDrainMs = options.postExitDrainMs ?? DEFAULT_POST_EXIT_DRAIN_MS;
  const label = [args[0] ?? "command", args[1]].filter(Boolean).join(" ");

  const child = Bun.spawn(args, { stdout: "pipe", stderr: "pipe" });
  const drainController = new AbortController();
  let timedOut = false;

  const stdoutPromise = readBoundedStream(
    child.stdout,
    maxStdoutBytes,
    drainController.signal
  );
  const stderrPromise = readBoundedStream(
    child.stderr,
    maxStderrBytes,
    drainController.signal
  );

  let postExitTimer: ReturnType<typeof setTimeout> | undefined;
  let reapTimer: ReturnType<typeof setTimeout> | undefined;
  const timeoutTimer = setTimeout(() => {
    timedOut = true;
    try {
      child.kill("SIGKILL");
    } catch {
      // Child may already have exited before the timer fired.
    }
    drainController.abort();
  }, timeoutMs);

  let onDrainAbort: (() => void) | undefined;
  try {
    const exitCode = await Promise.race([
      child.exited,
      new Promise<number | null>((resolveExit) => {
        onDrainAbort = () => {
          reapTimer = setTimeout(() => resolveExit(null), KILL_REAP_GRACE_MS);
        };
        drainController.signal.addEventListener("abort", onDrainAbort, {
          once: true,
        });
      }),
    ]);

    if (!drainController.signal.aborted) {
      postExitTimer = setTimeout(() => {
        drainController.abort();
      }, postExitDrainMs);
    }

    const [stdoutResult, stderrResult] = await Promise.all([
      stdoutPromise,
      stderrPromise,
    ]);

    if (timedOut) {
      throw new Error(
        `${label} timed out after ${timeoutMs}ms: ${stderrResult.text.slice(-4096)}`
      );
    }
    if (stdoutResult.truncated) {
      throw new Error(`${label} stdout exceeded ${maxStdoutBytes} bytes`);
    }
    if (exitCode !== 0) {
      throw new Error(
        `${label} exited ${exitCode}: ${stderrResult.text.slice(-4096)}`
      );
    }
    return stdoutResult.text.trim();
  } finally {
    clearTimeout(timeoutTimer);
    if (postExitTimer !== undefined) {
      clearTimeout(postExitTimer);
    }
    if (reapTimer !== undefined) {
      clearTimeout(reapTimer);
    }
    if (onDrainAbort !== undefined) {
      drainController.signal.removeEventListener("abort", onDrainAbort);
    }
  }
}

function command(args: string[]): Promise<string> {
  return runBoundedCommand(args);
}

function summary(samples: number[]) {
  const sorted = [...samples].sort((left, right) => left - right);
  return {
    min: sorted[0],
    median: sorted[Math.floor(sorted.length / 2)],
    max: sorted.at(-1),
    samples,
  };
}

/** Parsed Linux `/proc/<pid>/stat` CPU ticks and process start-time incarnation. */
export interface ProcStatSample {
  readonly cpuTicks: number;
  readonly startTicks: string;
}

/** Parse `utime + stime` and `starttime` (field 22) from Linux `/proc/<pid>/stat`. */
export function parseProcStat(text: string): ProcStatSample {
  const commEnd = text.lastIndexOf(") ");
  if (commEnd === -1) {
    throw new Error("Cannot parse process stat comm field");
  }
  const fields = text
    .slice(commEnd + 2)
    .trim()
    .split(WHITESPACE_RE);
  const utime = Number(fields[11]);
  const stime = Number(fields[12]);
  const startTicks = fields[19] ?? "";
  if (
    !(
      Number.isFinite(utime) &&
      Number.isFinite(stime) &&
      DIGITS_RE.test(startTicks)
    )
  ) {
    throw new Error("Cannot parse process CPU time or start ticks");
  }
  return {
    cpuTicks: utime + stime,
    startTicks,
  };
}

/** Return true only for default/local Unix socket Docker daemon endpoints. */
export function isLocalDockerEndpoint(endpoint: string): boolean {
  const trimmed = endpoint.trim();
  return trimmed === "" || trimmed.startsWith("unix://");
}

/**
 * Verify that a local `/proc/<pid>` entry belongs to the inspected Docker
 * container by matching both its 64-hex container ID in `/proc/<pid>/cgroup`
 * and its exact argv in `/proc/<pid>/cmdline`.
 */
export function verifyContainerProcIdentity(options: {
  readonly cgroupText: string;
  readonly cmdlineRaw: string;
  readonly containerId: string;
  readonly expectedCmd: readonly string[];
}): { readonly ok: true } | { readonly ok: false; readonly reason: string } {
  if (!CONTAINER_ID_RE.test(options.containerId)) {
    return { ok: false, reason: "invalid Docker container ID format" };
  }
  if (!options.cgroupText.includes(options.containerId)) {
    return {
      ok: false,
      reason:
        "local /proc/<pid>/cgroup does not match inspected Docker container ID (daemon may be remote or in another PID namespace)",
    };
  }
  const argv = options.cmdlineRaw.endsWith("\0")
    ? options.cmdlineRaw.slice(0, -1).split("\0")
    : options.cmdlineRaw.split("\0");
  if (JSON.stringify(argv) !== JSON.stringify(options.expectedCmd)) {
    return {
      ok: false,
      reason:
        "local /proc/<pid>/cmdline does not match inspected container command",
    };
  }
  return { ok: true };
}

async function verifyLocalDockerDaemon(): Promise<
  { readonly ok: true } | { readonly ok: false; readonly reason: string }
> {
  const envHost = process.env.DOCKER_HOST?.trim() ?? "";
  if (envHost && !isLocalDockerEndpoint(envHost)) {
    return {
      ok: false,
      reason: `DOCKER_HOST is not a local Unix socket (${envHost})`,
    };
  }
  if (!envHost) {
    try {
      const endpoint = await command([
        "docker",
        "context",
        "inspect",
        "--format",
        "{{.Endpoints.docker.Host}}",
      ]);
      if (!isLocalDockerEndpoint(endpoint)) {
        return {
          ok: false,
          reason: `active Docker context endpoint is not a local Unix socket (${endpoint})`,
        };
      }
    } catch {
      return {
        ok: false,
        reason: "unable to verify active Docker context endpoint is local",
      };
    }
  }
  return { ok: true };
}

async function readProcStat(pid: number): Promise<ProcStatSample> {
  return parseProcStat(await readFile(`/proc/${pid}/stat`, "utf8"));
}

async function treePids(
  root: number,
  containerId: string
): Promise<Array<{ readonly pid: number; readonly startTicks: string }>> {
  const found = new Map<number, string>();
  const pending = [root];
  while (pending.length > 0) {
    const pid = pending.pop();
    if (pid === undefined || found.has(pid)) {
      continue;
    }
    const cgroup = await readFile(`/proc/${pid}/cgroup`, "utf8");
    if (!cgroup.includes(containerId)) {
      throw new Error(
        `descendant /proc/${pid}/cgroup does not belong to container ${containerId}`
      );
    }
    const stat = await readProcStat(pid);
    found.set(pid, stat.startTicks);
    const children = await readFile(
      `/proc/${pid}/task/${pid}/children`,
      "utf8"
    );
    pending.push(
      ...children.trim().split(WHITESPACE_RE).filter(Boolean).map(Number)
    );
  }
  return [...found.entries()].map(([pid, startTicks]) => ({ pid, startTicks }));
}

async function healthy(url: string, body: string): Promise<boolean> {
  try {
    const response = await fetch(url, {
      signal: AbortSignal.timeout(1000),
      keepalive: false,
    });
    return response.status === 200 && (await response.text()) === body;
  } catch {
    return false;
  }
}

async function waitForHttp(url: string, body: string) {
  const deadline = performance.now() + 15_000;
  while (!(await healthy(url, body))) {
    if (performance.now() >= deadline) {
      throw new Error("Compose HTTP readiness failed");
    }
    await Bun.sleep(5);
  }
}

async function measureHttp(url: string, body: string) {
  const samples: number[] = [];
  for (let request = 0; request < 20; request++) {
    const before = performance.now();
    if (!(await healthy(url, body))) {
      throw new Error("Compose HTTP correctness failed");
    }
    samples.push(performance.now() - before);
  }
  return summary(samples);
}

interface VerifiedContainerTarget {
  readonly containerId: string;
  readonly expectedCmd: readonly string[];
  readonly rootPid: number;
}

interface ContainerProcMetrics {
  readonly container_process_rss_kib: number[] | null;
  readonly idle: {
    readonly cpu_ms: number;
    readonly cpu_percent: number;
    readonly elapsed_ms: number;
  } | null;
  readonly proc_metrics_omitted_reason?: string;
  readonly rss_sum_kib_not_unique: number | null;
}

function omittedProcMetrics(reason: string): ContainerProcMetrics {
  return {
    proc_metrics_omitted_reason: reason,
    container_process_rss_kib: null,
    rss_sum_kib_not_unique: null,
    idle: null,
  };
}

async function sampleVerifiedContainerProcMetrics(
  targets: readonly VerifiedContainerTarget[],
  frequency: number
): Promise<ContainerProcMetrics> {
  const daemonCheck = await verifyLocalDockerDaemon();
  if (!daemonCheck.ok) {
    return omittedProcMetrics(daemonCheck.reason);
  }

  const tracked: Array<{ readonly pid: number; readonly startTicks: string }> =
    [];
  try {
    for (const target of targets) {
      const [cgroupText, cmdlineRaw] = await Promise.all([
        readFile(`/proc/${target.rootPid}/cgroup`, "utf8"),
        readFile(`/proc/${target.rootPid}/cmdline`, "utf8"),
      ]);
      const identity = verifyContainerProcIdentity({
        containerId: target.containerId,
        expectedCmd: target.expectedCmd,
        cgroupText,
        cmdlineRaw,
      });
      if (!identity.ok) {
        return omittedProcMetrics(identity.reason);
      }
      tracked.push(...(await treePids(target.rootPid, target.containerId)));
    }

    const rss: number[] = [];
    const beforeSamples: ProcStatSample[] = [];
    for (const proc of tracked) {
      const [status, beforeStat] = await Promise.all([
        readFile(`/proc/${proc.pid}/status`, "utf8"),
        readProcStat(proc.pid),
      ]);
      if (beforeStat.startTicks !== proc.startTicks) {
        return omittedProcMetrics(
          `process incarnation changed for PID ${proc.pid} before RSS/CPU sampling`
        );
      }
      const value = Number(status.match(VM_RSS_RE)?.[1]);
      if (!Number.isFinite(value)) {
        return omittedProcMetrics(`missing VmRSS for PID ${proc.pid}`);
      }
      rss.push(value);
      beforeSamples.push(beforeStat);
    }

    const idleStart = performance.now();
    await Bun.sleep(1000);
    const afterSamples = await Promise.all(
      tracked.map((proc) => readProcStat(proc.pid))
    );
    const idleMs = performance.now() - idleStart;

    let delta = 0;
    for (let index = 0; index < tracked.length; index++) {
      const proc = tracked[index];
      const before = beforeSamples[index];
      const after = afterSamples[index];
      if (!(proc && before && after)) {
        return omittedProcMetrics("incomplete process stat sample");
      }
      if (after.startTicks !== proc.startTicks) {
        return omittedProcMetrics(
          `process incarnation changed for PID ${proc.pid} during idle CPU sample`
        );
      }
      if (after.cpuTicks < before.cpuTicks) {
        return omittedProcMetrics(
          `CPU tick counter regressed for PID ${proc.pid}`
        );
      }
      delta += after.cpuTicks - before.cpuTicks;
    }

    return {
      container_process_rss_kib: rss,
      rss_sum_kib_not_unique: rss.reduce((total, value) => total + value, 0),
      idle: {
        elapsed_ms: idleMs,
        cpu_ms: (delta * 1000) / frequency,
        cpu_percent: (delta * 100_000) / frequency / idleMs,
      },
    };
  } catch (error) {
    const reason =
      error instanceof Error
        ? error.message
        : "unable to verify local /proc metrics for Docker containers";
    return omittedProcMetrics(reason);
  }
}

async function measureContainers(
  compose: string[],
  frequency: number,
  expected: Readonly<Record<string, string>>
): Promise<ContainerProcMetrics> {
  const containers = (await command([...compose, "ps", "-q"])).split("\n");
  if (containers.length !== 2) {
    throw new Error("Expected exactly two Compose containers");
  }
  const inspected: unknown = JSON.parse(
    await command(["docker", "inspect", ...containers])
  );
  if (!Array.isArray(inspected)) {
    throw new Error("Invalid Docker inspect response");
  }
  const targets: VerifiedContainerTarget[] = [];
  for (const container of inspected) {
    if (
      !(
        record(container) &&
        typeof container.Id === "string" &&
        record(container.State) &&
        record(container.Config) &&
        record(container.Config.Labels)
      )
    ) {
      throw new Error("Invalid Docker container state");
    }
    const service = container.Config.Labels["com.docker.compose.service"];
    const expectedScript =
      typeof service === "string" ? expected[service] : undefined;
    if (expectedScript === undefined) {
      throw new Error(
        "Compose changed the benchmark command; comparison is invalid"
      );
    }
    const expectedCmd = ["/bin/sh", "-c", expectedScript];
    if (JSON.stringify(container.Config.Cmd) !== JSON.stringify(expectedCmd)) {
      throw new Error(
        "Compose changed the benchmark command; comparison is invalid"
      );
    }
    targets.push({
      containerId: container.Id,
      expectedCmd,
      rootPid: number(container.State.Pid),
    });
  }
  return sampleVerifiedContainerProcMetrics(targets, frequency);
}

async function cleanupCompose(compose: string[], project: string) {
  await command([...compose, "down", "--remove-orphans"]);
  if (
    await command([
      "docker",
      "ps",
      "-aq",
      "--filter",
      `label=com.docker.compose.project=${project}`,
    ])
  ) {
    throw new Error("Benchmark Compose containers remain after cleanup");
  }
}

async function main() {
  if (process.platform !== "linux" || process.arch !== "x64") {
    throw new Error("This qualification harness requires Linux x86_64");
  }
  const { values } = parseArgs({
    options: {
      vmm: { type: "string" },
      config: { type: "string" },
      libkrun: { type: "string" },
      image: { type: "string" },
      out: { type: "string" },
      trials: { type: "string", default: "5" },
    },
  });
  if (
    !(
      values.vmm &&
      values.config &&
      values.libkrun &&
      values.image &&
      values.out
    )
  ) {
    throw new Error(
      "Use --vmm --config --libkrun --image <pinned Alpine digest> --out [--trials 5]"
    );
  }
  const trials = Number(values.trials);
  if (
    !Number.isSafeInteger(trials) ||
    trials < 3 ||
    trials > 15 ||
    !values.image.includes("@sha256:")
  ) {
    throw new Error(
      "Require 3..15 trials and a digest-pinned, locally cached Alpine image"
    );
  }
  const output = resolve(values.out);
  await mkdir(output);
  const project = `hack-kvm-bench-${process.pid}`;
  const composePath = resolve(output, "compose.json");
  const compose = ["docker", "compose", "-p", project, "-f", composePath];
  const body = "ok-hack-vmm-51\n";
  const web = `trap 'kill $PID 2>/dev/null; wait $PID 2>/dev/null; exit 0' TERM INT;
mkdir -p /www && printf '%s' '${body}' > /www/health;
if command -v httpd >/dev/null 2>&1; then
  httpd -f -p 0.0.0.0:8080 -h /www &
else
  cat <<'SERVEEOF' > /www/serve.sh
#!/bin/sh
CR=$(printf '\\r')
while IFS= read -r line; do
  [ -z "$line" ] || [ "$line" = "$CR" ] && break
done
printf 'HTTP/1.1 200 OK\\r\\nContent-Length: ${Buffer.byteLength(body)}\\r\\nConnection: close\\r\\n\\r\\n'
cat /www/health
SERVEEOF
  chmod +x /www/serve.sh && nc -lk -p 8080 -e /www/serve.sh &
fi;
PID=$!; wait $PID`;
  const worker =
    "trap 'exit 0' TERM INT; while true; do sleep 60 & wait $!; done";
  const service = {
    image: values.image,
    platform: "linux/amd64",
    pull_policy: "never",
    mem_limit: "64m",
    cpus: 1,
  };
  await Bun.write(
    composePath,
    JSON.stringify(
      {
        services: {
          web: {
            ...service,
            command: ["/bin/sh", "-c", escapeComposeCommand(web)],
            ports: ["127.0.0.1::8080"],
          },
          worker: {
            ...service,
            command: ["/bin/sh", "-c", escapeComposeCommand(worker)],
          },
        },
      },
      null,
      2
    )
  );
  const frequency = Number(await command(["getconf", "CLK_TCK"]));
  const samples: Record<string, unknown>[] = [];
  async function dockerTrial() {
    let failure: { error: unknown } | undefined;
    const started = performance.now();
    try {
      await command([...compose, "up", "-d", "--pull", "never"]);
      const port = await command([...compose, "port", "web", "8080"]);
      const url = `http://${port}/health`;
      await waitForHttp(url, body);
      const startMs = performance.now() - started;
      const http = await measureHttp(url, body);
      const exec: number[] = [];
      for (let probe = 0; probe < 10; probe++) {
        const before = performance.now();
        if (
          (await command([
            ...compose,
            "exec",
            "-T",
            "web",
            "/bin/sh",
            "-c",
            "echo ok-exec",
          ])) !== "ok-exec"
        ) {
          throw new Error("Compose exec correctness failed");
        }
        exec.push(performance.now() - before);
      }
      const metrics = await measureContainers(compose, frequency, {
        web,
        worker,
      });
      const stopStart = performance.now();
      await command([...compose, "stop", "-t", "2"]);
      const stopMs = performance.now() - stopStart;
      const ids = (await command([...compose, "ps", "-aq"])).split("\n");
      const stopped: unknown = JSON.parse(
        await command(["docker", "inspect", ...ids])
      );
      if (
        !(
          Array.isArray(stopped) &&
          stopped.length === 2 &&
          stopped.every(
            (container: unknown) =>
              record(container) &&
              record(container.State) &&
              container.State.Running === false &&
              container.State.ExitCode === 0
          )
        )
      ) {
        throw new Error("Compose did not stop both containers gracefully");
      }
      samples.push({
        kind: "compose",
        start_ms: startMs,
        http,
        exec: summary(exec),
        stop_ms: stopMs,
        ...metrics,
        boundary:
          "Compose client + prewarmed shared Docker engine; per-service 1 CPU/64 MiB. RSS sum double-counts shared pages; excludes shared dockerd/containerd.",
      });
    } catch (error) {
      failure = { error };
    }
    try {
      await cleanupCompose(compose, project);
    } catch (cleanupError) {
      if (failure) {
        throw new AggregateError(
          [failure.error, cleanupError],
          "Compose trial and cleanup both failed"
        );
      }
      throw cleanupError;
    }
    if (failure) {
      throw failure.error;
    }
  }
  async function nativeTrial() {
    const text = await command([
      resolve(values.vmm ?? ""),
      "bench-stack",
      "--config",
      resolve(values.config ?? ""),
      "--libkrun",
      resolve(values.libkrun ?? ""),
      "--erofs-device",
      "/dev/vda",
      "--json",
    ]);
    const result: unknown = JSON.parse(text);
    await Bun.write(resolve(output, `native-${samples.length}.json`), text);
    if (
      !(
        record(result) &&
        result.ready === true &&
        result.http_status_code === 200 &&
        result.http_sample_body === body.trimEnd() &&
        result.ps_after_stop_count === 0 &&
        result.worker_exit_code === 0
      )
    ) {
      throw new Error("Native correctness or shutdown failed");
    }
    samples.push({ kind: "kvm", result });
  }
  for (let trial = 0; trial < trials; trial++) {
    for (const run of trial % 2 === 0
      ? [nativeTrial, dockerTrial]
      : [dockerTrial, nativeTrial]) {
      await run();
      await Bun.write(
        resolve(output, "samples.json"),
        JSON.stringify(
          {
            trials,
            provenance: {
              docker_image: values.image,
              native_config: resolve(values.config ?? ""),
              native_rootfs_source_digest_verified: false,
            },
            samples,
          },
          null,
          2
        )
      );
    }
  }
  console.log(JSON.stringify({ trials, output, sample_count: samples.length }));
}

if (import.meta.main) {
  await main();
}
