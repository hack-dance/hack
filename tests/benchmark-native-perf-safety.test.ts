import { describe, expect, test } from "bun:test";
import { randomUUID } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import {
  type CommandSample,
  sampleFailure,
  summarizeCommandSamples,
  summarizePairs,
} from "../scripts/lib/native-perf-bench.ts";
import {
  acquireRunLock,
  createRunRoot,
  settleRun,
} from "../scripts/lib/native-perf-ownership.ts";
import {
  benchmarkOutputVerified,
  hackComposeArgs,
  portIsClosed,
  restartWithProbe,
  startWithProbe,
  verifiedResponder,
  verifiedSleep,
} from "../scripts/lib/native-perf-probes.ts";
import { observeBenchmarkProject } from "../scripts/lib/native-perf-project.ts";
import { saveNativeProjectRun } from "../src/backends/native-project-run.ts";
import { nativeSetupInspection } from "./helpers/native-setup-inspection.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

describe("benchmark ownership and evidence", () => {
  test("every required observation can invalidate a zero exit, with no raw diagnostics", () => {
    const result = {
      exitCode: 0,
      stdout: "private text",
      stderr: "private failure",
    };
    expect(sampleFailure({ result, closed: true })).toBeUndefined();
    for (const evidence of [
      { closed: false },
      { first200Seconds: null },
      { markerOk: false },
      { slept: false },
      { traced: false },
      { outputVerified: false },
    ]) {
      expect(sampleFailure({ result, ...evidence })).toBeDefined();
    }
    const down = sampleFailure({
      result: { ...result, exitCode: 1, stderr: "" },
      closed: true,
    });
    expect(down).toContain("rc=1");
    expect(down).not.toContain("private");
    expect(
      sampleFailure({
        result: { ...result, exitCode: 9, stdout: "timed out: private" },
      })
    ).toContain("timeout");
  });
  test("timed commands need the running services, copied input and current boot in their output", () => {
    const boot = randomUUID();
    const identity = "sample-16400";
    const services = ["db", "web"];
    const verified = (command: string, stdout: string, docker = false) =>
      benchmarkOutputVerified({
        command,
        stdout,
        services,
        identity,
        boot,
        docker,
      });
    const hack =
      "SERVICE  ADDRESS     STATE\ndb       no address  healthy\nweb      localhost   running\n\n2 services\n";
    const docker =
      "NAME  IMAGE  COMMAND  SERVICE  CREATED  STATUS  PORTS\nwp-db-1  postgres  db  db  5 seconds ago  Up 4 seconds (healthy)  5432/tcp\nwp-web-1  bun  serve web  web  3 seconds ago  Up 2 seconds\n";
    expect(verified("ps", hack)).toBe(true);
    expect(verified("ps", docker, true)).toBe(true);
    const quoted = docker.replace("serve web  web", '"serve  web"  web');
    expect(verified("ps", quoted, true)).toBe(true);
    expect(
      verified(
        "ps",
        quoted.replace("Up 2 seconds", "Up Less than a second"),
        true
      )
    ).toBe(true);
    expect(
      verified("ps", docker.replace("Up 2 seconds", "Up About a minute"), true)
    ).toBe(true);
    for (const state of [
      "Up",
      "Up invalid",
      "Up 5 seconds (unhealthy)",
      "Up 5 seconds (health: starting)",
    ]) {
      expect(verified("ps", docker.replace("Up 2 seconds", state), true)).toBe(
        false
      );
    }
    // An exited service can print apparent service/status columns in its command.
    const spoofed = docker.replace(
      "serve web  web  3 seconds ago  Up 2 seconds",
      '"serve  web  3 seconds ago  Up 2 seconds  now"  other  3 seconds ago  Exited (1)'
    );
    expect(verified("ps", spoofed, true)).toBe(false);
    expect(verified("ps", `${docker}other  bun  broken  db\n`, true)).toBe(
      false
    );
    for (const bad of [
      hack.replace("running", "running  exited"),
      hack.replace("healthy", "unhealthy"),
      hack.replace("running", "exited (1)"),
      hack.replace("web ", "other "),
      hack.replace("web ", "db  "),
    ]) {
      expect(verified("ps", bad)).toBe(false);
    }
    expect(
      verified(
        "ps",
        docker.replace("serve web  web", "serve web  missing"),
        true
      )
    ).toBe(false);
    expect(
      verified(
        "ps",
        docker.replace("Up 2 seconds", "Up 2 seconds (Paused)"),
        true
      )
    ).toBe(false);
    expect(verified("ps", docker, false)).toBe(false);
    expect(verified("exec", `${identity}\n`)).toBe(true);
    expect(verified("exec", `other-${identity}\n`)).toBe(false);
    expect(verified("exec", `${identity}\nextra\n`)).toBe(false);
    const line = `hack-bench-boot ${boot}`;
    expect(verified("logs", `db | ready\nweb    | ${line}\n`)).toBe(true);
    expect(verified("logs", `web-1  | ${line}\n`, true)).toBe(true);
    expect(verified("logs", `db | ${line}`)).toBe(false);
    expect(verified("logs", `web | ${line}-old`)).toBe(false);
    expect(verified("logs", `web | hack-bench-boot ${randomUUID()}`)).toBe(
      false
    );
    for (const command of ["exec", "logs", "ps"]) {
      expect(verified(command, "")).toBe(false);
    }
    expect(verified("down", "")).toBeUndefined();
  });
  test("Hack Compose logs bind timestamps and container names to the selected web boot", () => {
    const boot = randomUUID();
    const project = "hackperf-wp-a1b2-c";
    const marker = `hack-bench-boot ${boot}`;
    const stamp = "2026-12-20T06:53:29.123456789Z";
    const verified = (stdout: string, selected?: string, docker = false) =>
      benchmarkOutputVerified({
        command: "logs",
        services: ["web"],
        identity: "sample",
        docker,
        hackComposeProject: selected,
        stdout,
        boot,
      });
    const full = `${project}-web-1  | ${stamp} ${marker}`;
    for (const line of [
      full,
      `web-1  | ${stamp} ${marker}`,
      `web  | 2026-12-20T06:53:29-05:00 ${marker}`,
      `web-1  | ${marker}`,
    ]) {
      expect(verified(`db  | ready\r\n${line}\r\n`, project)).toBe(true);
    }
    for (const line of [
      full.replace(project, "other"),
      full.replace("web-1", "db-1"),
      full.replace("web-1", "web-2"),
      full.replace(boot, randomUUID()),
      full.replace(boot, ""),
      full.replace(stamp, "untrusted"),
      full.replace(stamp, `${stamp} db | `),
      `${full} extra`,
    ]) {
      expect(verified(line, project)).toBe(false);
    }
    for (const docker of [true, false]) {
      expect(verified(full, undefined, docker)).toBe(false);
      expect(verified(`web  | ${stamp} ${marker}`, undefined, docker)).toBe(
        false
      );
    }
    expect(
      benchmarkOutputVerified({
        command: "logs",
        services: ["web"],
        identity: "sample",
        docker: false,
        hackComposeProject: project,
        stdout: full.replace(boot, "short"),
        boot: "short",
      })
    ).toBe(false);
  });
  test("the Compose project path stays outside the guest command", () => {
    expect(
      hackComposeArgs("checkout", [
        "exec",
        "web",
        "--",
        "cat",
        "/app/benchmark-identity",
      ])
    ).toEqual([
      "exec",
      "--path",
      "checkout",
      "web",
      "--",
      "cat",
      "/app/benchmark-identity",
    ]);
  });
  test.each([
    "ps",
    "exec",
    "logs",
  ])("a missing or failed %s proof excludes both arms from the table and JSON", (command) => {
    const native: CommandSample = {
      pair: 1,
      engine: "native",
      command,
      ok: true,
      exitCode: 0,
      wallSeconds: 1,
      cliCpuSeconds: 0.1,
      loadBefore: 1,
      loadAfter: 1,
      flagged: false,
      outputVerified: true,
    };
    const compose = { ...native, engine: "compose" } as const;
    for (const outputVerified of [undefined, false]) {
      const samples = [
        native,
        { ...compose, outputVerified },
        { ...native, pair: 2 },
        { ...compose, pair: 2 },
      ];
      expect(summarizeCommandSamples(samples, "native", command).n).toBe(1);
      expect(summarizeCommandSamples(samples, "compose", command).n).toBe(1);
      expect(
        summarizePairs(samples)
          .filter((row) => row.command === command)
          .map((row) => row.pairIds)
      ).toEqual([[2], [2]]);
    }
  });
  test("paired comparisons use only the intersection of qualified round ids", () => {
    const sample: CommandSample = {
      pair: 1,
      engine: "native",
      command: "warm-up",
      ok: true,
      flagged: false,
      exitCode: 0,
      wallSeconds: 1,
      first200Seconds: 2,
      applicationVerified: true,
      cliCpuSeconds: 0,
      loadBefore: 0,
      loadAfter: 0,
    };
    const observations: CommandSample[] = [
      { ...sample, flagged: true },
      { ...sample, engine: "compose" },
      { ...sample, pair: 2 },
      { ...sample, pair: 2, engine: "compose", flagged: true },
      { ...sample, pair: 3, first200Seconds: null },
      { ...sample, pair: 3, engine: "compose" },
      { ...sample, pair: 4, ok: false },
      { ...sample, pair: 4, engine: "compose" },
    ];
    expect(
      summarizeCommandSamples(observations, "native", "warm-up", true).n
    ).toBe(0);
    expect(
      summarizeCommandSamples(observations, "compose", "warm-up", true).n
    ).toBe(0);
    const valid: CommandSample[] = [
      ...observations,
      { ...sample, pair: 5 },
      { ...sample, pair: 5, engine: "compose", first200Seconds: 4 },
    ];
    expect(
      summarizeCommandSamples(valid, "native", "warm-up", true).samples
    ).toEqual([2]);
    expect(
      summarizeCommandSamples(valid, "compose", "warm-up", true).samples
    ).toEqual([4]);
    expect(
      summarizeCommandSamples(
        [{ ...sample, command: "wake" }],
        "native",
        "wake",
        true
      ).n
    ).toBe(1);
    expect(observations).toHaveLength(8);
    const matched = summarizePairs([
      ...valid.map((item) => ({ ...item, applicationVerified: true })),
      { ...sample, pair: 6, shape: "web-postgres" },
      { ...sample, pair: 6, engine: "compose", shape: "multi-service" },
    ]);
    const http = matched.find(
      (row) => row.command === "warm-up" && row.field === "first200Seconds"
    );
    expect(http?.pairIds).toEqual([5]);
    expect(http?.composeOverNative.median).toBe(2);
    expect(matched.find((row) => row.field === "wallSeconds")?.pairIds).toEqual(
      [3, 5]
    );
    expect(
      matched.find((row) => row.field === "cliCpuSeconds")?.composeOverNative.n
    ).toBe(0);
    expect(matched.some((row) => row.command === "first-start")).toBe(false);
  });
  test("the table and JSON reject mismatched, ambiguous or unproved HTTP pairs", () => {
    const native: CommandSample = {
      shape: "web-postgres",
      pair: 1,
      engine: "native",
      command: "restart",
      ok: true,
      flagged: false,
      exitCode: 0,
      wallSeconds: 1,
      first200Seconds: 2,
      applicationVerified: true,
      cliCpuSeconds: 0,
      loadBefore: 0,
      loadAfter: 0,
    };
    const compose = {
      ...native,
      engine: "compose",
      first200Seconds: 3,
    } as const;
    const invalid: CommandSample[][] = [
      [native, { ...compose, shape: "multi-service" }],
      [native, compose, { ...compose, flagged: true }],
      [native, native, compose],
      [native, { ...compose, exitCode: 1 }],
      [native, { ...compose, applicationVerified: undefined }],
      [native, { ...compose, first200Seconds: -1 }],
    ];
    for (const bad of invalid) {
      const samples = [...bad, { ...native, pair: 2 }, { ...compose, pair: 2 }];
      const http = summarizePairs(samples).find(
        (row) => row.command === "restart" && row.field === "first200Seconds"
      );
      expect(
        summarizeCommandSamples(samples, "native", "restart", true).samples
      ).toEqual([2]);
      expect(
        summarizeCommandSamples(samples, "compose", "restart", true).samples
      ).toEqual([3]);
      expect(http?.pairIds).toEqual([2]);
    }
  });
  test("wake evidence requires an observed running-to-paused transition on the same run and containers", () => {
    const snapshot = (
      phase: string,
      state: string,
      run = "owned-run",
      container = "owned-container"
    ) =>
      JSON.stringify({
        ok: true,
        data: {
          backend: "native",
          status: "observed",
          phase,
          run,
          items: [{ service: "web", state, container }],
        },
      });
    const before = snapshot("ready-observed", "running");
    expect(
      verifiedSleep({
        before,
        after: snapshot("sleeping", "paused"),
        services: ["web"],
      })
    ).toBe(true);
    for (const after of [
      snapshot("ready-observed", "running"),
      snapshot("sleeping", "running"),
      snapshot("sleeping", "paused", "other-run"),
      snapshot("sleeping", "paused", "owned-run", "other-container"),
      "{}",
      "timeout",
    ]) {
      expect(verifiedSleep({ before, after, services: ["web"] })).toBe(false);
    }
    expect(
      verifiedSleep({
        before,
        after: snapshot("sleeping", "paused"),
        services: ["web", "db"],
      })
    ).toBe(false);
  });
  test("wake accepts its retained publisher only with the same verified boot", async () => {
    const boot = {
      status: 200,
      identity: "owned",
      expected: "owned",
      boot: "sleeping-app",
      requiredBoot: "sleeping-app",
    };
    const opts = {
      closed: async () => false,
      poll: async () => (verifiedResponder(boot) ? 0.01 : null),
      start: async () => 0,
      succeeded: (result: number) => result === 0,
    };
    await expect(startWithProbe(opts)).rejects.toThrow("already listening");
    expect(
      (await startWithProbe({ ...opts, requiredBoot: "sleeping-app" })).first200
    ).toBe(0.01);
    expect(verifiedResponder({ ...boot, boot: "restarted-app" })).toBe(false);
    expect(verifiedResponder({ ...boot, identity: "foreign" })).toBe(false);
  });
  test("restart observes a new boot before the command returns", async () => {
    const started = Promise.withResolvers<void>();
    const ready = Promise.withResolvers<void>();
    const events: string[] = [];
    const result = await restartWithProbe({
      port: 18_441,
      previousBoot: "old",
      restart: async () => {
        events.push("restart");
        started.resolve();
        await ready.promise;
        events.push("return");
        return { exitCode: 0, wallSeconds: 2 };
      },
      poll: async ({ previousBoot, port }) => {
        await started.promise;
        const responder = {
          status: 200,
          identity: "fixture",
          expected: "fixture",
          previousBoot,
        };
        for (const boot of ["old", "new"]) {
          if (verifiedResponder({ ...responder, boot })) {
            events.push(`${port}:${boot}`);
            ready.resolve();
            return 0.5;
          }
        }
        ready.resolve();
        return null;
      },
    });
    expect(events).toEqual(["restart", "18441:new", "return"]);
    expect(result.first200).toBe(0.5);
    expect(result.res.wallSeconds).toBe(2);
  });
  test("restart with no baseline or a failed command cannot qualify readiness", async () => {
    const opts = {
      port: 18_442,
      previousBoot: "old",
      restart: async () => ({ exitCode: 1 }),
      poll: async () => 0.1,
    };
    expect((await restartWithProbe(opts)).first200).toBeNull();
    const result = await restartWithProbe({
      ...opts,
      previousBoot: undefined,
      restart: async () => ({ exitCode: 0 }),
    });
    expect(result).toEqual({ res: { exitCode: 0 }, first200: null });
  });
  test("failed restart aborts and drains its outstanding probe", async () => {
    let drained = false;
    const result = await restartWithProbe({
      port: 18_442,
      previousBoot: "old",
      restart: async () => ({ exitCode: 1 }),
      poll: async ({ signal }) => {
        await new Promise<void>((resolve) => {
          signal.addEventListener("abort", () => resolve(), { once: true });
        });
        drained = true;
        return null;
      },
    });
    expect(result.first200).toBeNull();
    expect(drained).toBe(true);
  });
  test("flagged and missing readiness samples never become successful timing fallbacks", () => {
    const sample: CommandSample = {
      pair: 1,
      engine: "native",
      command: "restart",
      ok: true,
      flagged: true,
      exitCode: 0,
      wallSeconds: 0.1,
      first200Seconds: null,
      cliCpuSeconds: 0,
      loadBefore: 100,
      loadAfter: 100,
    };
    expect(summarizeCommandSamples([sample], "native", "restart").n).toBe(0);
    const unflagged = { ...sample, flagged: false };
    expect(
      summarizeCommandSamples(
        [unflagged, { ...unflagged, engine: "compose" }],
        "native",
        "restart"
      ).median
    ).toBe(0.1);
    expect(
      summarizeCommandSamples([unflagged], "native", "restart", true).n
    ).toBe(0);
  });

  test("exclusive roots preserve existing children and reject replaced locks", async () => {
    const parent = mkdtempSync(
      join(process.platform === "darwin" ? "/private/tmp" : "/tmp", "bp-")
    );
    try {
      mkdirSync(join(parent, "wp"));
      writeFileSync(join(parent, "wp/sentinel"), "keep");
      const root = createRunRoot(parent);
      const other = createRunRoot(parent);
      expect(root.path).not.toBe(other.path);
      const lockPath = join(parent, "lock");
      const lock = acquireRunLock(lockPath);
      renameSync(lockPath, join(parent, "original-lock"));
      writeFileSync(lockPath, `foreign pid: ${process.pid}`);
      expect(() => lock.release()).toThrow("ownership changed");
      expect(readFileSync(lockPath, "utf8")).toContain("foreign");
      await settleRun({
        teardowns: [],
        removeState: root.remove,
        releaseLock: () => {},
      });
      expect(existsSync(other.path)).toBe(true);
      expect(readFileSync(join(parent, "wp/sentinel"), "utf8")).toBe("keep");
    } finally {
      rmSync(parent, { recursive: true, force: true });
    }
  });

  test("failed teardown attempts remaining work and retains state and lock", async () => {
    const calls: string[] = [];
    await expect(
      settleRun({
        teardowns: [
          async () => {
            calls.push("failed");
            throw new Error("fake engine failure");
          },
          async () => {
            calls.push("settled");
          },
        ],
        removeState: () => {
          calls.push("remove");
        },
        releaseLock: () => {
          calls.push("release");
        },
      })
    ).rejects.toThrow("retained");
    expect(calls).toEqual(["failed", "settled"]);
  });

  test("non-200 listeners and hung responders do not prove closure", async () => {
    const server = Bun.serve({
      port: 0,
      fetch: () => new Response("wrong", { status: 503 }),
    });
    const port = server.port;
    if (!port) {
      throw new Error("missing test port");
    }
    try {
      expect(await portIsClosed(port)).toBe(false);
    } finally {
      await server.stop(true);
    }
    expect(await portIsClosed(port)).toBe(true);
  });

  test("readiness rejects wrong identity, missing evidence and the old boot", () => {
    const valid = {
      status: 200,
      identity: "owned",
      expected: "owned",
      boot: "new",
      previousBoot: "old",
    };
    expect(verifiedResponder(valid)).toBe(true);
    for (const change of [
      { status: 503 },
      { identity: "other" },
      { boot: null },
      { boot: "old" },
    ]) {
      expect(verifiedResponder({ ...valid, ...change })).toBe(false);
    }
  });
});

test("a benchmark checks the Direct VM boot, services and published endpoint outside the timer", async () => {
  const root = createRunRoot("/tmp");
  const nativeProject = join(root.path, "p");
  const nativeHome = join(root.path, "n");
  const scope = {
    projectRoot: nativeProject,
    projectDir: join(nativeProject, ".hack"),
    nativeHome,
    branch: null,
  };
  const boot = randomUUID();
  const run = {
    run: "a".repeat(32),
    owner: "b".repeat(32),
    namespace: "c".repeat(64),
    planId: "d".repeat(64),
    aws: null,
    profiles: [],
    effectiveEnvName: null,
  };
  const direct = { ...run, direct: { phase: "running", boot } } as const;
  const port = {
    published: true,
    host_port: 17_561,
    guest_port: 3000,
    service_id: "web",
  };
  const healthy = {
    phase: "running",
    boot,
    plan: run.planId,
    ready: true,
    running: true,
    services: ["web", "deps"],
    containers: [
      {
        id: "web",
        pid: 42,
        state: "running",
        exit_code: 0,
        memory_current_bytes: 8,
      },
      {
        id: "deps",
        pid: 43,
        state: "exited",
        exit_code: 0,
        memory_current_bytes: 0,
      },
    ],
    completed: ["deps"],
    forwards: [port],
    routes: [],
  };
  const fixture = {
    nativeProject,
    nativeHome,
    nativeTool: join(root.path, "native-tool"),
    services: ["web"],
    initializer: "deps",
    port: port.host_port,
  };
  try {
    mkdirSync(nativeHome, { mode: 0o700 });
    mkdirSync(scope.projectDir, { recursive: true, mode: 0o700 });
    let sample: unknown = healthy;
    const observe = observeBenchmarkProject({
      ...fixture,
      probe: (args, input) => {
        expect(args).toEqual(["direct-vmm", "project", "ps", "--json"]);
        expect(JSON.parse(new TextDecoder().decode(input))).toMatchObject({
          scope: {
            project: nativeProject,
            run: run.run,
            owner: run.owner,
            namespace: run.namespace,
          },
          boot,
        });
        return Promise.resolve(sample);
      },
    });
    await expect(observe()).rejects.toThrow("Missing benchmark project");
    await saveNativeProjectRun({ ...scope, run: direct });
    expect(await observe()).toBe("direct-vmm");
    for (const change of [
      { ready: false },
      { boot: randomUUID() },
      { plan: "1".repeat(64) },
      { completed: [] },
      { services: ["web"], completed: [], containers: [healthy.containers[0]] },
      {
        services: ["web", "other"],
        completed: ["other"],
        containers: [
          healthy.containers[0],
          { ...healthy.containers[1], id: "other" },
        ],
      },
      { forwards: [{ ...port, published: false }] },
      { forwards: [{ ...port, host_port: 17_562 }] },
      { forwards: [{ ...port, service_id: "deps" }] },
    ]) {
      sample = { ...healthy, ...change };
      await expect(observe()).rejects.toThrow();
    }
    const race = observeBenchmarkProject({
      ...fixture,
      probe: async () => {
        await saveNativeProjectRun({
          ...scope,
          expected: direct,
          run: { ...run, direct: { phase: "idle", boot: null } },
        });
        return healthy;
      },
    });
    await expect(race()).rejects.toThrow("Cannot verify");
    await expect(observe()).rejects.toThrow("not running");
    renameSync(nativeProject, join(root.path, "retired"));
    mkdirSync(scope.projectDir, { recursive: true, mode: 0o700 });
    await saveNativeProjectRun({ ...scope, run });
    await expect(observe()).rejects.toThrow("changed engines");
    expect(
      await observeBenchmarkProject({
        ...fixture,
        probe: () => {
          throw new Error("unexpected Direct probe");
        },
      })()
    ).toBe("shared-pool");
  } finally {
    root.remove();
  }
});

test("setup validation runs before creating output or launching commands", () => {
  const root = mkdtempSync(
    join(process.platform === "darwin" ? "/private/tmp" : "/tmp", "bp-")
  );
  try {
    const env = privateCliEnv({ root });
    const parent = join(root, "work");
    mkdirSync(parent);
    const offline = [
      "--engine-archive",
      "engine",
      "--network-tools-directory",
      "net",
    ];
    for (const args of [
      [],
      ["--engine-archive", "engine"],
      ["--network-tools-directory", "net"],
      ["--builder", "builder"],
      ["--oci-builder", "archive"],
      [...offline, "--oci-builder", "archive", "--shape", "web-postgres"],
      [...offline, "--oci-builder", ""],
      ["--oci-builder", "archive", "--accept-downloads"],
      [...offline, "--accept-downloads"],
      [...offline, "--docker-archive", "other"],
      [...offline, "--shape", "multi-service"],
      [...offline, "--shape", "all"],
      ["--accept-downloads", "--builder", "builder"],
    ]) {
      const result = Bun.spawnSync(
        [
          process.execPath,
          resolve(import.meta.dir, "../scripts/benchmark-native-perf.ts"),
          "--out",
          join(parent, "out"),
          "--work-root",
          parent,
          "--lock-file",
          join(parent, "lock"),
          ...args,
        ],
        { env, timeout: 5000 }
      );
      expect(result.exitCode).toBe(2);
      expect(result.stderr.toString()).toMatch(
        args.includes("web-postgres")
          ? /--oci-builder requires a shape that builds an image/
          : /--(accept-downloads|engine-archive|builder)/
      );
      expect(readdirSync(parent)).toEqual([]);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

for (const scenario of [
  "missing-engine",
  "setup-failure",
  "builder-unconfirmed",
  "builder-ready",
  "failure",
  "teardown-failure",
  "signal",
] as const) {
  test(`real harness with fake engines: ${scenario}, sentinel preservation and lock ordering`, async () => {
    const parent = mkdtempSync(
      join(process.platform === "darwin" ? "/private/tmp" : "/tmp", "bp-")
    );
    try {
      const events = join(parent, "events");
      const lock = join(parent, "lock");
      for (const child of [
        "wp",
        "ms",
        "web-postgres-compose",
        "multi-service-compose",
      ]) {
        mkdirSync(join(parent, child));
        writeFileSync(join(parent, child, "sentinel"), "preserve");
      }
      const bin = join(parent, "bin");
      mkdirSync(bin);
      const env = privateCliEnv({
        root: parent,
        env: { PATH: `${bin}:/usr/bin:/bin:/usr/sbin:/sbin` },
      });
      const executor = join(parent, "selected-native");
      writeFileSync(
        executor,
        `#!${process.execPath}
import { appendFileSync, existsSync } from "node:fs";
const args = process.argv.slice(2);
if (args.includes("prepare-oci-builder")) {
  appendFileSync(${JSON.stringify(events)}, "builder " + JSON.stringify(args) + "\\n");
  console.log(JSON.stringify({ prepared: ${scenario === "builder-ready"} }));
  process.exit(0);
}
if (args.includes("setup")) {
  if (args.includes("inspect")) {
    console.log(${JSON.stringify(JSON.stringify(nativeSetupInspection("not_set_up")))});
  } else {
    appendFileSync(${JSON.stringify(events)}, "executor " + JSON.stringify(args) + "\\n");
    console.log('{"status":"installed","files":[]}');
  }
  process.exit(0);
}
if (process.argv.includes("down")) {
  appendFileSync(${JSON.stringify(events)}, "executor down lock=" + existsSync(${JSON.stringify(lock)}) + "\\n");
}
`
      );
      chmodSync(executor, 0o700);
      const fake = join(bin, "fake");
      writeFileSync(
        fake,
        `#!${process.execPath}
import { appendFileSync, existsSync, readFileSync, statSync } from "node:fs";
const args = process.argv.slice(2);
const record = (s) => appendFileSync(${JSON.stringify(events)}, s + " lock=" + existsSync(${JSON.stringify(lock)}) + "\\n");
if (!args.includes("--version") && process.env.HACK_RUNTIME_BACKEND === "native") {
  record("cli " + args[0] + " selected=" + (process.env.HACK_NATIVE_BINARY === ${JSON.stringify(executor)}));
  const root = process.cwd().slice(0, -2);
  record("isolated=" + (root.startsWith(${JSON.stringify(join(parent, "hnp-"))}) && process.env.HACK_NATIVE_HOME === root + "/n" && process.env.HOME === root + "/u"));
}
if (args[0] === "native" && args[1] === "setup") {
  record(args.join(" "));
  const multi = existsSync("api/Dockerfile");
  const files = multi
    ? ["api/Dockerfile", "api/src/server.ts", "api/src/generated/pkg-09/mod-029.ts",
       "shared/generated/manifest.json", "web/server.ts", "web/benchmark-original.ts",
       "worker/worker.ts", "migrate/migrate.ts"]
    : ["bun.lock", "package.json", "src/server.ts", "src/benchmark-original.ts"];
  const other = multi ? "../../multi-service-compose/project" : "../../web-postgres-compose/project";
  files.push("benchmark-identity");
  const ids = new Set();
  for (const dir of [".",other]) {
    const identity=readFileSync(dir+"/benchmark-identity","utf8").trim();
    const server=readFileSync(dir+(multi?"/web/server.ts":"/src/server.ts"),"utf8");
    if(identity && server.includes(JSON.stringify(identity)) && server.includes("hack-bench-boot ")) ids.add(identity);
    const readable = files.every(name => {
      const parts = name.split("/");
      if ((statSync(dir+"/"+name).mode & 0o777) !== 0o644) return false;
      parts.pop();
      while ((statSync(dir+"/"+parts.join("/")).mode & 0o777) === 0o755) {
        if (!parts.length) return true;
        parts.pop();
      }
      return false;
    });
    record("workload-readable=" + readable);
  }
  record("isolated-identities=" + (ids.size === 2));
  record("parent-private=" + (["../..", "..", ".hack"].every(name => (statSync(name).mode & 0o777) === 0o700)));
  if (${scenario === "setup-failure"}) process.exit(7);
  // Exercise the real setup parser and forwarding contract without a VM.
  record("home " + process.env.HACK_NATIVE_HOME);
  const cli = Bun.spawnSync([process.execPath, ${JSON.stringify(resolve(import.meta.dir, "../index.ts"))}, ...args], { stdout: "inherit", stderr: "inherit", timeout: 10_000 });
  process.exit(cli.exitCode);
}
if (args.includes("up")) {
  record("up");
  if (${JSON.stringify(scenario)} === "signal") { process.kill(process.ppid, "SIGTERM"); await Bun.sleep(100); record("up settled"); }
  console.log("connection refused and unrelated private text");
  process.exit(1);
}
if (args.includes("down")) { record("down"); process.exit(${scenario === "teardown-failure" ? 1 : 0}); }
if (args.includes("--version")) console.log("fake");
`
      );
      chmodSync(fake, 0o700);
      const docker = join(bin, "docker");
      writeFileSync(
        docker,
        `#!${process.execPath}
import { appendFileSync, existsSync } from "node:fs";
const args = process.argv.slice(2);
if (process.env.HOME !== ${JSON.stringify(env.HOME)} || process.env.DOCKER_CONFIG !== ${JSON.stringify(env.DOCKER_CONFIG)}) {
  throw new Error("docker escaped the private benchmark fixture");
}
appendFileSync(${JSON.stringify(events)}, "docker " + args.join(" ") + " lock=" + existsSync(${JSON.stringify(lock)}) + "\\n");
if (args.includes("version")) {
  if (${scenario === "missing-engine"}) process.exit(3);
  console.log("1.2.3");
}
if (args.includes("--images")) console.log("shared:tag");
if (args.includes("inspect")) process.exit(1);
`
      );
      chmodSync(docker, 0o700);
      let base = 0;
      for (let attempt = 0; attempt < 30; attempt += 1) {
        const candidate = 20_000 + Math.floor(Math.random() * 10_000);
        const closed = await Promise.all(
          [0, 1, 2, 3].map((offset) => portIsClosed(candidate + offset))
        );
        if (closed.every(Boolean)) {
          base = candidate;
          break;
        }
      }
      if (base === 0) {
        throw new Error("unable to allocate isolated fixture ports");
      }
      const engine = join(parent, "engine archive");
      const network = join(parent, "network");
      const builder = join(parent, "buildx");
      const archive = join(parent, "buildkit archive");
      const oci = scenario.startsWith("builder-");
      const setup =
        scenario === "signal"
          ? ["--accept-downloads"]
          : [
              scenario === "failure" ? "--docker-archive" : "--engine-archive",
              engine,
              "--network-tools-directory",
              network,
              ...(scenario === "failure" || oci ? [] : ["--builder", builder]),
            ];
      const child = Bun.spawn(
        [
          "/bin/sh",
          "-c",
          'umask 077; exec "$@"',
          "benchmark",
          process.execPath,
          resolve(import.meta.dir, "../scripts/benchmark-native-perf.ts"),
          "--hack",
          fake,
          "--native-tool",
          executor,
          "--work-root",
          parent,
          "--out",
          join(parent, "out"),
          "--lock-file",
          lock,
          "--allow-existing-vm",
          ...setup,
          ...(oci ? ["--oci-builder", archive] : []),
          "--shape",
          scenario === "setup-failure" || oci
            ? "multi-service"
            : "web-postgres",
          "--compose-mode",
          "hack-compose",
          "--port-base",
          String(base),
          "--max-load",
          "100000",
        ],
        {
          env,
          stdout: "pipe",
          stderr: "pipe",
          timeout: 15_000,
        }
      );
      const [, stderr, exitCode] = await Promise.all([
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
        child.exited,
      ]);
      expect(exitCode).not.toBe(0);
      expect(stderr).not.toContain("command not found");
      const log = readFileSync(events, "utf8");
      expect(log).toContain("docker version ");
      if (scenario === "missing-engine") {
        expect(stderr).toContain("Docker server version unavailable (rc=3)");
        expect(log).not.toContain("cli native");
        expect(existsSync(lock)).toBe(false);
        expect(existsSync(join(parent, "out"))).toBe(false);
        return;
      }
      const expected = setup.map((arg) =>
        arg === "--docker-archive" ? "--engine-archive" : arg
      );
      const setupEvent = `native setup ${expected.join(" ")} --json lock=true`;
      expect(log).toContain("cli native selected=true lock=true");
      expect(log.split(setupEvent)).toHaveLength(2);
      expect(log).not.toContain("isolated=false");
      expect(log.match(/workload-readable=true/g) ?? []).toHaveLength(2);
      expect(log).toContain("isolated-identities=true");
      expect(log).toContain("parent-private=true");
      if (scenario === "setup-failure") {
        expect(stderr).toContain("native setup failed (rc=7,");
        expect(log).not.toContain("cli up");
        expect(log).not.toContain("down lock=");
      } else {
        const home = log.match(/^home (.+) lock=true$/m)?.[1];
        if (!home) {
          throw new Error("setup did not record its isolated native home");
        }
        const forwarded = JSON.parse(
          log.match(/^executor (\[.+\])$/m)?.[1] ?? "[]"
        ) as string[];
        expect(forwarded).toEqual([
          "--candidate-root",
          home,
          "runtime",
          "setup",
          "--no-interactive",
          "--json",
          ...expected,
        ]);
        if (oci) {
          const request = JSON.stringify([
            "--candidate-root",
            home,
            "runtime",
            "prepare-oci-builder",
            "--archive",
            archive,
            "--json",
          ]);
          expect(log.split(`builder ${request}`)).toHaveLength(2);
          expect(log.indexOf(setupEvent)).toBeLessThan(
            log.indexOf("builder [")
          );
        }
        if (scenario === "builder-unconfirmed") {
          expect(stderr).toContain("did not confirm Direct VM builder setup");
          expect(log).not.toContain("cli up");
          expect(log).not.toContain("down lock=");
        } else {
          expect(log).toContain("cli up selected=true lock=true");
          expect(log.indexOf(oci ? "builder [" : setupEvent)).toBeLessThan(
            log.indexOf("cli up")
          );
          expect(log).toContain("cli down selected=true lock=true");
          expect(log).toContain("executor down lock=true");
        }
      }
      expect(log).not.toContain("selected=false");
      expect(log).not.toContain("image rm");
      expect(log).not.toContain("--rmi");
      if (scenario === "failure" || scenario === "teardown-failure") {
        const raw = readFileSync(join(parent, "out/samples.jsonl"), "utf8");
        expect(JSON.parse(raw)).toMatchObject({
          shape: "web-postgres",
          command: "first-start",
          engine: "native",
          ok: false,
          exitCode: 1,
          first200Seconds: null,
        });
        expect(raw).toContain("connection refused");
        expect(raw).not.toContain("private text");
        expect(stderr).not.toContain("private text");
        expect(existsSync(join(parent, "out/result.json"))).toBe(false);
      }
      if (scenario === "signal") {
        expect(log.indexOf("up settled lock=true")).toBeLessThan(
          log.indexOf("down lock=true")
        );
        expect(log).toContain("up settled lock=true");
      }
      expect(existsSync(lock)).toBe(scenario === "teardown-failure");
      const retained = readdirSync(parent).filter((name) =>
        name.startsWith("hnp-")
      );
      expect(retained.length).toBe(scenario === "teardown-failure" ? 1 : 0);
      if (scenario === "teardown-failure") {
        const composeFile = join(
          parent,
          retained[0] ?? "missing",
          "web-postgres-compose/project/.hack/docker-compose.yml"
        );
        const model = Bun.YAML.parse(readFileSync(composeFile, "utf8")) as {
          services: {
            web: { ports: string[]; environment: { DATABASE_URL: string } };
          };
          networks: { "hack-dev": { external: boolean; name: string } };
        };
        expect(model.services.web.ports).toEqual([
          `127.0.0.1:${base + 1}:3000`,
        ]);
        expect(model.services.web.environment.DATABASE_URL).toBe(
          "postgres://app:app@db:5432/app"
        );
        expect(model.networks["hack-dev"].external).toBe(false);
        expect(model.networks["hack-dev"].name).toContain("hackperf-wp-");
      }

      expect(
        JSON.parse(readFileSync(join(parent, "out/inconclusive.json"), "utf8"))
          .status
      ).toBe("inconclusive");
      for (const name of [
        "wp",
        "ms",
        "web-postgres-compose",
        "multi-service-compose",
      ]) {
        expect(readFileSync(join(parent, name, "sentinel"), "utf8")).toBe(
          "preserve"
        );
      }
    } finally {
      rmSync(parent, { recursive: true, force: true });
    }
  }, 20_000);
}
