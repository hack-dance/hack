import { mkdir, readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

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

async function command(args: string[]): Promise<string> {
  const child = Bun.spawn(args, { stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => child.kill("SIGKILL"), 60_000);
  try {
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    if (code !== 0) {
      throw new Error(
        `${args[0]} ${args[1]} exited ${code}: ${stderr.slice(-4096)}`
      );
    }
    return stdout.trim();
  } finally {
    clearTimeout(timer);
  }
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

async function cpuTicks(pid: number): Promise<number> {
  const text = await readFile(`/proc/${pid}/stat`, "utf8");
  const fields = text
    .slice(text.lastIndexOf(") ") + 2)
    .trim()
    .split(/\s+/);
  const ticks = Number(fields[11]) + Number(fields[12]);
  if (!Number.isFinite(ticks)) {
    throw new Error("Cannot parse process CPU time");
  }
  return ticks;
}

async function treePids(root: number): Promise<number[]> {
  const found = new Set<number>();
  const pending = [root];
  while (pending.length > 0) {
    const pid = pending.pop();
    if (pid === undefined || found.has(pid)) {
      continue;
    }
    found.add(pid);
    const children = await readFile(
      `/proc/${pid}/task/${pid}/children`,
      "utf8"
    );
    pending.push(...children.trim().split(/\s+/).filter(Boolean).map(Number));
  }
  return [...found];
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

async function measureContainers(
  compose: string[],
  frequency: number,
  expected: Readonly<Record<string, string>>
) {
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
  const pids: number[] = [];
  for (const container of inspected) {
    if (
      !(
        record(container) &&
        record(container.State) &&
        record(container.Config) &&
        record(container.Config.Labels)
      )
    ) {
      throw new Error("Invalid Docker container state");
    }
    const service = container.Config.Labels["com.docker.compose.service"];
    if (
      typeof service !== "string" ||
      JSON.stringify(container.Config.Cmd) !==
        JSON.stringify(["/bin/sh", "-c", expected[service]])
    ) {
      throw new Error(
        "Compose changed the benchmark command; comparison is invalid"
      );
    }
    pids.push(...(await treePids(number(container.State.Pid))));
  }
  const rss: number[] = [];
  for (const pid of pids) {
    const status = await readFile(`/proc/${pid}/status`, "utf8");
    const value = Number(status.match(/^VmRSS:\s+(\d+) kB$/m)?.[1]);
    if (!Number.isFinite(value)) {
      throw new Error("Missing container RSS");
    }
    rss.push(value);
  }
  const beforeTicks = await Promise.all(pids.map(cpuTicks));
  const idleStart = performance.now();
  await Bun.sleep(1000);
  const afterTicks = await Promise.all(pids.map(cpuTicks));
  const idleMs = performance.now() - idleStart;
  const delta = afterTicks.reduce(
    (total, ticks, index) => total + ticks - (beforeTicks[index] ?? ticks),
    0
  );
  return {
    container_process_rss_kib: rss,
    rss_sum_kib_not_unique: rss.reduce((total, value) => total + value, 0),
    idle: {
      elapsed_ms: idleMs,
      cpu_ms: (delta * 1000) / frequency,
      cpu_percent: (delta * 100_000) / frequency / idleMs,
    },
  };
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
