import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  collectComposeKillTimeouts,
  extractKillTimeoutsFromTerminals,
  parseDockerStopKillTimeouts,
  readNativeAuthoredKillTimeouts,
  readNativeShutdownKillTimeouts,
} from "../src/lib/down-kill-timeouts.ts";
import { nativeAuthoredDownData } from "../src/lib/native-authored-down-result.ts";
import { writeLifecycleKillTimeouts } from "../src/ui/lifecycle-closing.ts";

const tempDirs: string[] = [];

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) {
      await rm(dir, { recursive: true, force: true });
    }
  }
});

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function restoreEnv(key: string, value: string | undefined): void {
  if (value === undefined) {
    Reflect.deleteProperty(process.env, key);
  } else {
    process.env[key] = value;
  }
}

function dockerEventLine(opts: {
  readonly id: string;
  readonly action: string;
  readonly service: string;
  readonly signal?: string;
  readonly timeNano: number;
}): string {
  return JSON.stringify({
    Type: "container",
    Action: opts.action,
    id: opts.id,
    Actor: {
      ID: opts.id,
      Attributes: {
        "com.docker.compose.project": "demo-app",
        "com.docker.compose.service": opts.service,
        ...(opts.signal !== undefined ? { signal: opts.signal } : {}),
      },
    },
    time: Math.floor(opts.timeNano / 1_000_000_000),
    timeNano: opts.timeNano,
  });
}

test("parseDockerStopKillTimeouts correlates graceful stop signal to SIGKILL and ignores polite exits", () => {
  const baseNano = 1_775_000_000_000_000_000;
  const stdout = [
    "not-json-noise",
    // Polite service: SIGTERM -> stop -> die (no SIGKILL)
    dockerEventLine({
      id: "ctr-web",
      action: "kill",
      service: "web",
      signal: "15",
      timeNano: baseNano,
    }),
    dockerEventLine({
      id: "ctr-web",
      action: "stop",
      service: "web",
      timeNano: baseNano + 120_000_000,
    }),
    dockerEventLine({
      id: "ctr-web",
      action: "die",
      service: "web",
      timeNano: baseNano + 125_000_000,
    }),
    // Stubborn service: SIGTERM -> 10045 ms later SIGKILL -> stop -> die
    dockerEventLine({
      id: "ctr-worker-1",
      action: "kill",
      service: "worker",
      signal: "15",
      timeNano: baseNano,
    }),
    dockerEventLine({
      id: "ctr-worker-1",
      action: "kill",
      service: "worker",
      signal: "9",
      timeNano: baseNano + 10_045_000_000,
    }),
    dockerEventLine({
      id: "ctr-worker-1",
      action: "stop",
      service: "worker",
      timeNano: baseNano + 10_060_000_000,
    }),
    // Second replica of worker with shorter wait should not overwrite max wait
    dockerEventLine({
      id: "ctr-worker-2",
      action: "kill",
      service: "worker",
      signal: "SIGTERM",
      timeNano: baseNano,
    }),
    dockerEventLine({
      id: "ctr-worker-2",
      action: "kill",
      service: "worker",
      signal: "SIGKILL",
      timeNano: baseNano + 5_000_000_000,
    }),
    // Direct SIGKILL without a prior graceful stop signal is ignored
    dockerEventLine({
      id: "ctr-direct-kill",
      action: "kill",
      service: "cache",
      signal: "9",
      timeNano: baseNano + 2_000_000_000,
    }),
    // Earlier SIGTERM followed by die + start does not falsely pair with a later SIGKILL
    dockerEventLine({
      id: "ctr-restarted",
      action: "kill",
      service: "api",
      signal: "15",
      timeNano: baseNano,
    }),
    dockerEventLine({
      id: "ctr-restarted",
      action: "die",
      service: "api",
      timeNano: baseNano + 50_000_000,
    }),
    dockerEventLine({
      id: "ctr-restarted",
      action: "start",
      service: "api",
      timeNano: baseNano + 100_000_000,
    }),
    dockerEventLine({
      id: "ctr-restarted",
      action: "kill",
      service: "api",
      signal: "9",
      timeNano: baseNano + 3_000_000_000,
    }),
    // Another stubborn service named alpha to verify alphabetical sorting
    dockerEventLine({
      id: "ctr-alpha",
      action: "kill",
      service: "alpha",
      signal: "15",
      timeNano: baseNano,
    }),
    dockerEventLine({
      id: "ctr-alpha",
      action: "kill",
      service: "alpha",
      signal: "9",
      timeNano: baseNano + 2_150_000_000,
    }),
  ].join("\n");

  expect(parseDockerStopKillTimeouts({ stdout })).toEqual([
    { service: "alpha", waitMs: 2150 },
    { service: "worker", waitMs: 10_045 },
  ]);

  expect(
    parseDockerStopKillTimeouts({
      stdout,
      service: "worker",
      containerIds: ["ctr-worker-2"],
    })
  ).toEqual([{ service: "worker", waitMs: 5000 }]);
});

test("collectComposeKillTimeouts queries exact RFC3339 bounds, excludes earlier stop timeouts, and fails closed on errors", async () => {
  const seenCommands: string[][] = [];
  const seenEnvironments: { context?: string; appPresent: boolean }[] = [];
  const sinceMs = 1_775_000_000_250;
  const untilMs = 1_775_000_010_750;
  const baseNano = 1_775_000_000_300_000_000;
  const earlierNano = 1_774_999_998_500_000_000;
  const entries = await collectComposeKillTimeouts({
    composeProject: "demo-app",
    sinceMs,
    untilMs,
    env: { DOCKER_CONTEXT: "selected", APP_STOP_FIXTURE: "project-only" },
    executeDocker: async (cmd, options) => {
      seenCommands.push([...cmd]);
      seenEnvironments.push({
        context: options.env?.DOCKER_CONTEXT,
        appPresent: options.env?.APP_STOP_FIXTURE !== undefined,
      });
      return {
        exitCode: 0,
        stdout: [
          // Historical timeout from a previous `hack down` before `sinceMs` must be excluded.
          dockerEventLine({
            id: "ctr-prior",
            action: "kill",
            service: "stale-worker",
            signal: "15",
            timeNano: earlierNano,
          }),
          dockerEventLine({
            id: "ctr-prior",
            action: "kill",
            service: "stale-worker",
            signal: "9",
            timeNano: earlierNano + 1_000_000_000,
          }),
          // In-window timeout from this `hack down` is kept.
          dockerEventLine({
            id: "ctr-1",
            action: "kill",
            service: "worker",
            signal: "15",
            timeNano: baseNano,
          }),
          dockerEventLine({
            id: "ctr-1",
            action: "kill",
            service: "worker",
            signal: "9",
            timeNano: baseNano + 10_012_000_000,
          }),
        ].join("\n"),
      };
    },
  });

  expect(entries).toEqual([{ service: "worker", waitMs: 10_012 }]);
  expect(seenEnvironments).toEqual([
    { context: "selected", appPresent: false },
  ]);
  expect(seenCommands).toEqual([
    [
      "docker",
      "events",
      "--since",
      new Date(sinceMs).toISOString(),
      "--until",
      new Date(untilMs).toISOString(),
      "--filter",
      "type=container",
      "--filter",
      "label=com.docker.compose.project=demo-app",
      "--format",
      "{{json .}}",
    ],
  ]);

  const fallbackOnError = await collectComposeKillTimeouts({
    composeProject: "demo-app",
    sinceMs: 1_775_000_000_000,
    untilMs: 1_775_000_010_000,
    executeDocker: async () => {
      throw new Error("docker unavailable");
    },
  });
  expect(fallbackOnError).toEqual([]);
});

test("extractKillTimeoutsFromTerminals and native run readers extract kill_timeout_ms safely", async () => {
  expect(
    extractKillTimeoutsFromTerminals({
      "container:worker": {
        exit_code: 137,
        oom_killed: false,
        kill_timeout_ms: 10_030,
      },
      "container:web": {
        exit_code: 0,
        oom_killed: false,
      },
      "container:api": {
        exit_code: 137,
        oom_killed: false,
        kill_timeout_ms: 2015.4,
      },
      "network:default": {
        kill_timeout_ms: 5000,
      },
    })
  ).toEqual([
    { service: "api", waitMs: 2015 },
    { service: "worker", waitMs: 10_030 },
  ]);

  const nativeHome = await makeTempDir("hack-native-kill-timeouts-");
  const runId = "a".repeat(32);
  const archiveRunId = "b".repeat(32);

  // Legacy native Compose shutdown.json
  const shutdownDir = join(nativeHome, ".hack-local", "run", "graphs", runId);
  await mkdir(shutdownDir, { recursive: true });
  await writeFile(
    join(shutdownDir, "shutdown.json"),
    JSON.stringify({
      containers: {
        "container:worker": { exit_code: 137, kill_timeout_ms: 10_050 },
        "container:web": { exit_code: 0 },
      },
    })
  );
  expect(
    await readNativeShutdownKillTimeouts({ nativeHome, run: runId })
  ).toEqual([{ service: "worker", waitMs: 10_050 }]);

  // Native-authored live state.json + archived state.json fallback
  const authoredDir = join(
    nativeHome,
    ".hack-local",
    "run",
    "native-graphs",
    runId
  );
  await mkdir(authoredDir, { recursive: true });
  await writeFile(
    join(authoredDir, "state.json"),
    JSON.stringify({
      terminal: {
        "container:db": { exit_code: 137, kill_timeout_ms: 10_120 },
      },
    })
  );
  expect(
    await readNativeAuthoredKillTimeouts({ nativeHome, run: runId })
  ).toEqual([{ service: "db", waitMs: 10_120 }]);

  const archiveDir = join(
    nativeHome,
    ".hack-local",
    "run",
    "native-graph-archive",
    archiveRunId
  );
  await mkdir(archiveDir, { recursive: true });
  await writeFile(
    join(archiveDir, "state.json"),
    JSON.stringify({
      terminal: {
        "container:queue": { exit_code: 137, kill_timeout_ms: 5008 },
      },
    })
  );
  expect(
    await readNativeAuthoredKillTimeouts({ nativeHome, run: archiveRunId })
  ).toEqual([{ service: "queue", waitMs: 5008 }]);

  // Invalid run IDs and symlinked files are rejected
  expect(
    await readNativeShutdownKillTimeouts({ nativeHome, run: "../escape" })
  ).toEqual([]);
  const symlinkRunId = "c".repeat(32);
  const symlinkDir = join(
    nativeHome,
    ".hack-local",
    "run",
    "graphs",
    symlinkRunId
  );
  await mkdir(symlinkDir, { recursive: true });
  await symlink(
    join(shutdownDir, "shutdown.json"),
    join(symlinkDir, "shutdown.json")
  );
  expect(
    await readNativeShutdownKillTimeouts({ nativeHome, run: symlinkRunId })
  ).toEqual([]);
});

test("writeLifecycleKillTimeouts and nativeAuthoredDownData render killTimeouts", () => {
  let rendered = "";
  writeLifecycleKillTimeouts([], {
    write: (text) => {
      rendered += text;
    },
  });
  expect(rendered).toBe("");

  writeLifecycleKillTimeouts(
    [
      { service: "api", waitMs: 2500 },
      { service: "worker", waitMs: 10_045 },
    ],
    {
      write: (text) => {
        rendered += text;
      },
    }
  );
  expect(rendered).toContain("kill timeout");
  expect(rendered).toContain("api (2.5s), worker (10.0s)");
  expect(rendered).toContain("did not exit on its stop signal");
  expect(rendered).toContain("stop_grace_period / shutdown.grace");

  const withoutTimeouts = nativeAuthoredDownData({
    projectName: "demo",
    branch: null,
    outcome: "stopped",
    running: ["web"],
    durationMs: 120,
  });
  expect("killTimeouts" in withoutTimeouts).toBe(false);

  const withTimeouts = nativeAuthoredDownData({
    projectName: "demo",
    branch: null,
    outcome: "stopped",
    running: ["web", "worker"],
    killTimeouts: [{ service: "worker", waitMs: 10_045 }],
    durationMs: 10_200,
  });
  expect(withTimeouts.killTimeouts).toEqual([
    { service: "worker", waitMs: 10_045 },
  ]);

  const notEnded = nativeAuthoredDownData({
    projectName: "demo",
    branch: null,
    outcome: "nothing_retained",
    running: [],
    killTimeouts: [{ service: "worker", waitMs: 10_045 }],
    durationMs: 20,
  });
  expect("killTimeouts" in notEnded).toBe(false);
});

async function runDownWithStubDocker(opts: {
  readonly emitKillTimeout: boolean;
  readonly extraArgs?: readonly string[];
}): Promise<{
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}> {
  const root = await makeTempDir("hack-down-kill-timeout-cli-");
  const homeDir = join(root, "home");
  const projectRoot = join(root, "repo");
  const hackDir = join(projectRoot, ".hack");
  const binDir = join(root, "bin");
  await mkdir(homeDir, { recursive: true });
  await mkdir(hackDir, { recursive: true });
  await mkdir(binDir, { recursive: true });

  await writeFile(
    join(hackDir, "hack.config.json"),
    JSON.stringify({ name: "demo-app" }, null, 2)
  );
  await writeFile(
    join(hackDir, "docker-compose.yml"),
    [
      "services:",
      "  web:",
      "    image: alpine:3.20",
      "  worker:",
      "    image: alpine:3.20",
      "",
    ].join("\n")
  );

  const eventsFile = join(root, "docker-events.jsonl");
  const stateFile = join(root, "down-called.flag");

  const dockerStub = join(binDir, "docker");
  await writeFile(
    dockerStub,
    `#!${process.execPath}
import { existsSync, readFileSync, writeFileSync } from "node:fs";

const args = process.argv.slice(2);
const eventsFile = ${JSON.stringify(eventsFile)};
const stateFile = ${JSON.stringify(stateFile)};
const hackDir = ${JSON.stringify(hackDir)};
const emitKillTimeout = ${JSON.stringify(opts.emitKillTimeout)};

function eventLine(e) {
  return JSON.stringify({
    Type: "container",
    Action: e.action,
    id: e.id,
    Actor: {
      ID: e.id,
      Attributes: {
        "com.docker.compose.project": "demo-app",
        "com.docker.compose.service": e.service,
        ...(e.signal !== undefined ? { signal: e.signal } : {}),
      },
    },
    time: Math.floor(e.timeNano / 1_000_000_000),
    timeNano: e.timeNano,
  });
}

if (args[0] === "info") {
  console.log("stub-daemon-id");
  process.exit(0);
}
if (args[0] === "events") {
  // A failed event query silently omits killTimeouts. The positive cases
  // must therefore reach this point with only the selected Docker client.
  if (process.env.APP_STOP_FIXTURE !== undefined ||
      process.env.DOCKER_CONFIG !== ${JSON.stringify(join(homeDir, ".docker"))}) {
    process.exit(97);
  }
  if (existsSync(eventsFile)) {
    process.stdout.write(readFileSync(eventsFile, "utf8"));
  }
  process.exit(0);
}
if (args[0] === "compose") {
  if (args.includes("down")) {
    const startMs = Date.now() + 10;
    await Bun.sleep(260);
    const startNano = startMs * 1_000_000;
    const priorNano = (startMs - 5000) * 1_000_000;
    const lines = emitKillTimeout
      ? [
          // Historical timeout before this hack down window must be excluded.
          eventLine({ id: "ctr-prior", action: "kill", service: "prior-worker", signal: "15", timeNano: priorNano }),
          eventLine({ id: "ctr-prior", action: "kill", service: "prior-worker", signal: "9", timeNano: priorNano + 1_000_000_000 }),
          // Polite service exits on SIGTERM.
          eventLine({ id: "ctr-web", action: "kill", service: "web", signal: "15", timeNano: startNano }),
          eventLine({ id: "ctr-web", action: "die", service: "web", timeNano: startNano + 20_000_000 }),
          // Stubborn service hits the kill timeout inside this down window.
          eventLine({ id: "ctr-worker", action: "kill", service: "worker", signal: "15", timeNano: startNano }),
          eventLine({ id: "ctr-worker", action: "kill", service: "worker", signal: "9", timeNano: startNano + 220_000_000 }),
          eventLine({ id: "ctr-worker", action: "stop", service: "worker", timeNano: startNano + 230_000_000 }),
        ]
      : [
          eventLine({ id: "ctr-web", action: "kill", service: "web", signal: "15", timeNano: startNano }),
          eventLine({ id: "ctr-web", action: "die", service: "web", timeNano: startNano + 20_000_000 }),
        ];
    writeFileSync(eventsFile, lines.join("\\n") + "\\n");
    writeFileSync(stateFile, "down\\n");
    process.exit(0);
  }
  if (args.includes("ps")) {
    if (!existsSync(stateFile)) {
      console.log('{"Service":"web","State":"running","Name":"demo-app-web-1"}');
      console.log('{"Service":"worker","State":"running","Name":"demo-app-worker-1"}');
    }
    process.exit(0);
  }
  process.exit(0);
}
if (args[0] === "ps") {
  if (!existsSync(stateFile)) {
    console.log(\`ctr-web\\tdemo-app\\tweb\\t\${hackDir}\\trunning\`);
    console.log(\`ctr-worker\\tdemo-app\\tworker\\t\${hackDir}\\trunning\`);
  }
  process.exit(0);
}
if (args[0] === "network" && args[1] === "ls") {
  process.exit(0);
}
process.exit(0);
`
  );
  await chmod(dockerStub, 0o755);

  const originalHome = process.env.HOME;
  const originalHackHome = process.env.HACK_HOME;
  const originalPath = process.env.PATH;
  const originalLogger = process.env.HACK_LOGGER;
  const originalNoColor = process.env.NO_COLOR;
  const originalAutostart = process.env.HACK_DAEMON_AUTOSTART_DISABLE;
  const originalAppValue = process.env.APP_STOP_FIXTURE;
  const originalDockerConfig = process.env.DOCKER_CONFIG;
  const originalStdoutWrite = process.stdout.write;
  const originalStderrWrite = process.stderr.write;

  let stdout = "";
  let stderr = "";
  process.env.HOME = homeDir;
  process.env.HACK_HOME = join(homeDir, ".hack");
  process.env.PATH = `${binDir}:${originalPath ?? ""}`;
  process.env.HACK_LOGGER = "console";
  process.env.NO_COLOR = "1";
  process.env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  process.env.APP_STOP_FIXTURE = "inherited";
  process.env.DOCKER_CONFIG = join(homeDir, ".docker");
  process.stdout.write = ((chunk: string | Uint8Array) => {
    stdout +=
      typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    return true;
  }) as typeof process.stdout.write;
  process.stderr.write = ((chunk: string | Uint8Array) => {
    stderr +=
      typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    return true;
  }) as typeof process.stderr.write;

  try {
    const { runCli } = await import("../src/cli/run.ts");
    const exitCode = await runCli([
      "down",
      "--path",
      projectRoot,
      ...(opts.extraArgs ?? []),
    ]);
    return { exitCode, stdout, stderr };
  } finally {
    process.stdout.write = originalStdoutWrite;
    process.stderr.write = originalStderrWrite;
    restoreEnv("HOME", originalHome);
    restoreEnv("HACK_HOME", originalHackHome);
    restoreEnv("PATH", originalPath);
    restoreEnv("HACK_LOGGER", originalLogger);
    restoreEnv("NO_COLOR", originalNoColor);
    restoreEnv("HACK_DAEMON_AUTOSTART_DISABLE", originalAutostart);
    restoreEnv("APP_STOP_FIXTURE", originalAppValue);
    restoreEnv("DOCKER_CONFIG", originalDockerConfig);
  }
}

test("hack down --json and human output report services that hit the kill timeout", async () => {
  const jsonRun = await runDownWithStubDocker({
    emitKillTimeout: true,
    extraArgs: ["--json"],
  });
  expect(jsonRun.exitCode).toBe(0);
  const payload = JSON.parse(jsonRun.stdout);
  expect(payload.ok).toBe(true);
  expect(payload.data.action).toBe("down");
  expect(payload.data.killTimeouts).toEqual([
    { service: "worker", waitMs: 220 },
  ]);

  const humanRun = await runDownWithStubDocker({ emitKillTimeout: true });
  expect(humanRun.exitCode).toBe(0);
  const combined = `${humanRun.stdout}\n${humanRun.stderr}`;
  expect(combined).toContain("kill timeout");
  expect(combined).toContain("worker (0.2s)");
  expect(combined).not.toContain("prior-worker");
  expect(combined).toContain("did not exit on its stop signal");
}, 30_000);

test("hack down --json omits killTimeouts when all services exit cleanly on their stop signal", async () => {
  const jsonRun = await runDownWithStubDocker({
    emitKillTimeout: false,
    extraArgs: ["--json"],
  });
  expect(jsonRun.exitCode).toBe(0);
  const payload = JSON.parse(jsonRun.stdout);
  expect(payload.ok).toBe(true);
  expect("killTimeouts" in payload.data).toBe(false);

  const humanRun = await runDownWithStubDocker({ emitKillTimeout: false });
  expect(humanRun.exitCode).toBe(0);
  const combined = `${humanRun.stdout}\n${humanRun.stderr}`;
  expect(combined).not.toContain("kill timeout");
}, 30_000);
