import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { join, resolve } from "node:path";
import {
  type NativeProjectRun,
  saveNativeProjectRun,
} from "../src/backends/native-project-run.ts";
import {
  classifyNativeAlreadyRunning,
  nativeScopedCommand,
} from "../src/commands/native-up-already-running.ts";
import { DAEMON_CLI_VERSION } from "../src/daemon/client.ts";
import { daemonSocketsFitInDir } from "../src/daemon/paths.ts";
import { nativeSetupShellReply } from "./helpers/native-setup-inspection.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-2102. `hack up -d` on a native project that is already up used to exit
 * 1 within a fraction of a second with `E_STARTUP_INCOMPLETE: Native detached
 * startup was not confirmed`: the background `up` it launched refused the
 * running graph and exited, and the launcher reported only that it never
 * heard "ready". On Compose the same command is a successful no-op.
 *
 * These cases run the source CLI against a stub runtime that reports a saved
 * run as a live, ready graph. Nothing here starts a VM or a real runtime.
 */

const roots: string[] = [];
const entrypoint = resolve("index.ts");
const SPAWN_TIMEOUT_MS = 60_000;
const IMAGE = `sha256:${"e".repeat(64)}`;
const run: NativeProjectRun = {
  run: "a".repeat(32),
  owner: "b".repeat(32),
  namespace: "c".repeat(64),
  planId: "d".repeat(64),
  profiles: [],
  effectiveEnvName: null,
  aws: null,
};

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

type Observation = {
  readonly state: string;
  readonly health?: string;
  readonly code?: number;
  readonly readiness?: "started" | "healthy" | "completed";
};

/** A project with a saved run whose graph the stub runtime reports as given. */
async function fixture(opts: {
  readonly phase: string;
  readonly services: Readonly<Record<string, Observation>>;
  /** What `graph owner-status` answers; omitted, the request fails. */
  readonly owner?: Record<string, unknown>;
  readonly savedRun?: boolean;
  readonly record?: NativeProjectRun;
  readonly branch?: string;
}) {
  const root = await realpath(await mkdtemp("/tmp/h-up-"));
  roots.push(root);
  const project = join(root, "project");
  const projectDir = join(project, ".hack");
  const nativeHome = join(root, "native-home");
  const stub = join(root, "stub");
  await mkdir(projectDir, { recursive: true });
  await mkdir(nativeHome, { mode: 0o700 });
  await mkdir(stub);
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    JSON.stringify({
      services: Object.fromEntries(
        Object.keys(opts.services).map((name) => [name, { image: IMAGE }])
      ),
    })
  );
  await writeFile(
    join(projectDir, "hack.config.json"),
    JSON.stringify({ name: "running-fixture" })
  );
  const binary = join(root, "native-runtime");
  await writeFile(
    binary,
    `#!/bin/sh
case "$1" in --internal-timings=*) shift;; esac
${nativeSetupShellReply()}
printf '%s\\n' "$*" >> '${stub}/calls'
if [ "$3" = direct-vmm ] && [ "$4" = project ]; then
  # Read the private request before replying, even when the writer is delayed.
  [ "$#" = 6 ] && [ "$5" = ps ] && [ "$6" = --json ] || exit 1
  [ "$(wc -c)" -gt 0 ] || exit 1
fi
if [ -f '${stub}/'"$3-$4"'.out' ]; then cat '${stub}/'"$3-$4"'.out'; exit 0; fi
printf '%s' '{"code":"runtime_not_running"}' >&2
exit 1
`,
    { mode: 0o700 }
  );
  await writeFile(
    join(stub, "graph-status.out"),
    JSON.stringify({
      journal_incomplete: false,
      receipt: {
        run: run.run,
        owner: run.owner,
        namespace: run.namespace,
        plan_id: run.planId,
        phase: opts.phase,
        readiness: Object.fromEntries(
          Object.entries(opts.services).map(([name, item]) => [
            name,
            item.readiness ?? "started",
          ])
        ),
        // A foreground-owned graph: its owner can be asked for its status.
        relay_startup: {},
        resources: Object.fromEntries(
          Object.keys(opts.services).map((name) => [
            `container:${name}`,
            {
              kind: "container",
              key: name,
              id: "f".repeat(64),
              phase: "started",
            },
          ])
        ),
      },
      observations: Object.fromEntries(
        Object.entries(opts.services).map(([name, observation]) => [
          `container:${name}`,
          observation.state === "running"
            ? { ...observation, health: observation.health ?? "none" }
            : observation,
        ])
      ),
    })
  );
  if (opts.owner) {
    await writeFile(
      join(stub, "graph-owner-status.out"),
      JSON.stringify(opts.owner)
    );
  }
  if (opts.savedRun !== false) {
    await saveNativeProjectRun({
      projectRoot: project,
      projectDir,
      nativeHome,
      branch: opts.branch ?? null,
      run: opts.record ?? run,
    });
  }
  const registryDir = join(root, "user-home", ".hack");
  expect(
    daemonSocketsFitInDir({
      dir: join(registryDir, "daemon"),
      platform: "darwin",
    })
  ).toBe(true);
  await mkdir(registryDir, { recursive: true, mode: 0o700 });
  await writeFile(
    join(registryDir, "projects.json"),
    JSON.stringify({
      version: 1,
      projects: [
        {
          id: "1".repeat(12),
          name: "running-fixture",
          repoRoot: project,
          projectDirName: ".hack",
          projectDir,
          createdAt: "2026-01-01T00:00:00.000Z",
        },
      ],
    })
  );
  return {
    root,
    project,
    nativeHome,
    projectDir,
    env: privateCliEnv({
      root,
      env: {
        HACK_RUNTIME_BACKEND: "native",
        HACK_NATIVE_BINARY: binary,
        HACK_NATIVE_HOME: nativeHome,
        HACK_NATIVE_SHARED_SOURCE: "1",
        HACK_NO_INTERACTIVE: "1",
        HACK_LOGGER: "console",
        XDG_CONFIG_HOME: join(root, "xdg-config"),
        XDG_STATE_HOME: join(root, "xdg-state"),
        XDG_CACHE_HOME: join(root, "xdg-cache"),
        XDG_DATA_HOME: join(root, "xdg-data"),
      },
    }),
    calls: async () =>
      (await readFile(join(stub, "calls"), "utf8").catch(() => ""))
        .split("\n")
        .filter(Boolean)
        .map((line) => line.split(" ").slice(2, 4).join(" ")),
  };
}

const LIVE_OWNER = {
  ok: true,
  run: run.run,
  plan: run.planId,
  phase: "ready-observed",
  foreground_alive: true,
  runtime_verified: true,
};

async function runCli(
  f: Awaited<ReturnType<typeof fixture>>,
  args: readonly string[],
  opts: {
    readonly scopeArgs?: readonly string[];
    readonly timeoutMs?: number;
    readonly command?: "up" | "ps" | "status" | "open";
  } = {}
) {
  const child = Bun.spawn(
    [
      process.execPath,
      entrypoint,
      ...(opts.scopeArgs ?? ["--path", f.project]),
      opts.command ?? "up",
      ...args,
    ],
    {
      cwd: f.root,
      env: f.env,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: opts.timeoutMs ?? SPAWN_TIMEOUT_MS - 5000,
    }
  );
  const [stdout, stderr, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { stdout, stderr, code, output: stdout + stderr };
}

const up = runCli;

async function directFixture({
  routed,
  starting,
  declaration = routed ? "map" : "none",
  inactive = false,
}: {
  readonly routed: boolean;
  readonly starting?: boolean;
  readonly declaration?: "none" | "map" | "list" | "numbered";
  readonly inactive?: boolean;
}) {
  const boot = "01234567-1234-4567-89ab-123456789abc";
  const f = await fixture({
    phase: "ready-observed",
    services: { web: { state: "running" } },
    record: {
      ...run,
      direct: starting
        ? { phase: "starting", boot: null }
        : { phase: "running", boot },
    },
  });
  const labels = {
    caddy: "web.hack.local",
    "caddy.reverse_proxy": "{{upstreams 80}}",
  };
  const compose = JSON.stringify({
    services: {
      web: {
        image: IMAGE,
        ...(declaration === "map" ? { labels } : {}),
        ...(declaration === "list"
          ? {
              labels: [
                "caddy=web.hack.local",
                "caddy.reverse_proxy={{upstreams 80}}",
              ],
            }
          : {}),
        ...(declaration === "numbered"
          ? {
              labels: [
                "caddy_1=web.hack.local",
                "caddy_1.reverse_proxy={{upstreams 80}}",
              ],
            }
          : {}),
      },
      ...(inactive
        ? { tools: { image: IMAGE, profiles: ["tools"], labels } }
        : {}),
    },
  });
  await writeFile(join(f.projectDir, "docker-compose.yml"), compose);
  await writeFile(
    join(f.root, "stub", "project-plan.out"),
    JSON.stringify({
      plan_id: run.planId,
      start_refusals: [],
      plan: {
        namespace: run.namespace,
        compose_sha256: createHash("sha256").update(compose).digest("hex"),
        enrollment_compatible: true,
        services: {
          web: {
            active: true,
            ...(declaration !== "none"
              ? { routing: { hostnames: ["web.hack.local"], port: 80 } }
              : {}),
          },
        },
      },
    })
  );
  await writeFile(
    join(f.root, "stub", "direct-vmm-project.out"),
    JSON.stringify({
      phase: "running",
      boot,
      plan: run.planId,
      running: true,
      ready: true,
      services: ["web"],
      completed: [],
      containers: [
        {
          id: "web",
          pid: 1,
          state: "running",
          exit_code: 0,
          memory_current_bytes: 0,
        },
      ],
      forwards: [
        { service_id: "web", guest_port: 80, host_port: 8200, published: true },
      ],
      routes: routed
        ? [
            {
              service: "web",
              hostname: "web.hack.local",
              target: 80,
              port: 8200,
            },
          ]
        : [],
    })
  );
  return {
    ...f,
    env: {
      ...f.env,
      HACK_NATIVE_CADDY_BINARY: join(f.root, "caddy"),
      HACK_NATIVE_CADDY_SHA256: "f".repeat(64),
      HACK_NATIVE_HTTPS_PORT: "19443",
    },
  };
}

test(
  "detached Direct up refuses a missing HTTPS lease before sending up to the VM",
  async () => {
    const f = await directFixture({ routed: true });
    const result = await up(f, ["-d", "--offline"]);
    expect(result.output).toContain(
      "Hack could not verify the running Direct VM's HTTPS routes."
    );
    const [first, ...review] = await f.calls();
    expect(first).toBe("direct-vmm project");
    expect(new Set(review)).toEqual(new Set(["project plan"]));
    expect(result.code).toBe(1);
    expect(result.output).not.toContain("already running");
    expect(result.output).not.toContain("web.hack.local");
  },
  SPAWN_TIMEOUT_MS
);

test.each(["map", "list", "numbered"] as const)(
  "detached Direct up checks a newly declared route (%s) before answering",
  async (declaration) => {
    const f = await directFixture({ routed: false, declaration });
    const result = await up(f, ["-d", "--offline"]);
    expect(result.code).toBe(1);
    if (declaration === "numbered") {
      expect(result.output).toContain(
        "Native service labels are unsupported: caddy_1"
      );
      expect(await f.calls()).toEqual(["direct-vmm project"]);
      return;
    }
    expect(result.output).toContain(
      "Hack could not verify the running Direct VM's HTTPS routes."
    );
    const [first, ...review] = await f.calls();
    expect(first).toBe("direct-vmm project");
    expect(new Set(review)).toEqual(new Set(["project plan"]));
  },
  SPAWN_TIMEOUT_MS
);

test.each([true, false])(
  "detached Direct up can still answer from an unrouted boot (inactive route %s)",
  async (inactive) => {
    const f = await directFixture({ routed: false, inactive });
    const result = await up(f, ["--json"]);
    expect(result.code).toBe(0);
    expect(JSON.parse(result.stdout).data.alreadyRunning).toBe(true);
    expect(await f.calls()).toEqual(["direct-vmm project"]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "routed Direct up checks refresh usage first and leaves notices to the launch path",
  async () => {
    const f = await directFixture({ routed: true, inactive: true });
    const refresh = await up(f, ["-d", "--refresh-images"]);
    expect(refresh.code).not.toBe(0);
    expect(refresh.output).toContain("Stop the running project with hack down");
    expect(await f.calls()).toEqual(["direct-vmm project"]);
    const drift = { ...f, env: { ...f.env, COMPOSE_PROFILES: "tools" } };
    const refused = await up(drift, ["-d", "--offline"]);
    expect(refused.output).toContain(
      "Hack could not verify the running Direct VM's HTTPS routes."
    );
    // The owner reports its retained selection once during ordinary startup.
    expect(refused.stderr.match(/this instance's retained run/g)).toHaveLength(
      1
    );
    expect(refused.stderr).not.toContain("--remove-data");
    const plain = await directFixture({ routed: false, inactive: true });
    const answer = await up(
      { ...plain, env: { ...plain.env, COMPOSE_PROFILES: "tools" } },
      ["--json"]
    );
    expect(answer.code).toBe(0);
    expect(answer.stderr.match(/this instance's retained run/g)).toHaveLength(
      1
    );
    expect(answer.stderr).not.toContain("--remove-data");
  },
  SPAWN_TIMEOUT_MS
);

test(
  "Direct status cannot present configured URLs while the VM is starting",
  async () => {
    const f = await directFixture({ routed: true, starting: true });
    const status = await runCli(f, ["--json"], {
      command: "status",
      scopeArgs: ["--project", "running-fixture"],
    });
    expect(status.code).toBe(0);
    const data = JSON.parse(status.stdout).data;
    expect(data.status).toBe("pending");
    expect(data.routes).toBeUndefined();
    expect(await f.calls()).not.toContain("direct-vmm project");
  },
  SPAWN_TIMEOUT_MS
);

test(
  "Direct status and open never report an unverified frontend as serving",
  async () => {
    const f = await directFixture({ routed: true });
    const status = await runCli(f, ["--json"], {
      command: "status",
      scopeArgs: ["--project", "running-fixture"],
    });
    expect(status.code).toBe(0);
    const data = JSON.parse(status.stdout).data;
    expect(data.items[0].state).toBe("running");
    expect(data.routes).toBeUndefined();
    const ps = await runCli(f, ["--json"], { command: "ps" });
    expect(ps.code).toBe(0);
    expect(JSON.parse(ps.stdout).data.items[0].state).toBe("running");
    for (const output of [ps.stdout, status.stdout]) {
      expect(output).not.toContain(run.owner);
      expect(output).not.toContain(f.nativeHome);
      expect(output).not.toContain("web.hack.local");
    }
    const opened = await runCli(f, ["web", "--json"], { command: "open" });
    expect(opened.code).toBe(0);
    const response = JSON.parse(opened.stdout);
    expect(response.url).toContain(":19443");
    expect(response.serving).toBe(false);
    expect(response.loopback_url).toBeUndefined();
    expect(await f.calls()).toEqual([
      "direct-vmm project",
      "direct-vmm project",
      "direct-vmm project",
    ]);
  },
  SPAWN_TIMEOUT_MS
);

test.each([
  ["live", "running"],
  ["cached", "running"],
  ["starting", "starting"],
  ["idle", "stopped"],
  ["degraded", "degraded"],
  ["refused", "unknown"],
] as const)(
  "mixed status verifies the per-project Direct boot before showing routes (%s)",
  async (mode, state) => {
    const f = await directFixture({
      routed: true,
      starting: mode === "starting",
    });
    const file = join(f.root, "stub", "direct-vmm-project.out");
    if (mode === "refused") {
      await writeFile(file, "{}");
    } else if (mode === "idle" || mode === "degraded") {
      const live = JSON.parse(await readFile(file, "utf8"));
      const idle = {
        phase: "idle",
        boot: null,
        running: false,
        containers: [],
        routes: [],
        forwards: [],
      };
      await writeFile(
        file,
        JSON.stringify({
          ...live,
          ready: false,
          ...(mode === "idle" ? idle : {}),
        })
      );
    }
    await writeFile(
      join(f.projectDir, "hack.config.json"),
      JSON.stringify({ name: "running-fixture", runtime: { engine: "native" } })
    );
    const env: Record<string, string> = { ...f.env };
    Reflect.deleteProperty(env, "HACK_RUNTIME_BACKEND");
    const dir = join(f.root, "user-home", ".hack", "daemon");
    await mkdir(dir, { mode: 0o700 });
    let requests = 0;
    const server =
      mode === "cached"
        ? Bun.serve({
            unix: join(dir, "hackd.sock"),
            fetch(request) {
              const path = new URL(request.url).pathname;
              if (path === "/v1/status") {
                return Response.json({ version: DAEMON_CLI_VERSION });
              }
              if (path !== "/v1/projects") {
                return new Response(null, { status: 404 });
              }
              requests++;
              return Response.json({
                projects: [
                  {
                    project_id: "1".repeat(12),
                    repo_root: f.project,
                    project_dir: f.projectDir,
                    name: "running-fixture",
                    engine: "native",
                    engine_source: "project",
                    backend: "native",
                    status: "running",
                    state: "running",
                    services: [{ name: "web", state: "running" }],
                    service_hosts: { web: ["web.hack.local"] },
                  },
                ],
              });
            },
          })
        : null;
    try {
      const status = await runCli({ ...f, env }, ["--json"], {
        command: "status",
        scopeArgs: [],
      });
      expect(status.code, status.stderr).toBe(0);
      const payload = JSON.parse(status.stdout);
      expect(payload.engine).toBe("compose");
      expect(payload.projects).toHaveLength(1);
      expect(payload.projects[0]).toMatchObject({
        engine: "native",
        engine_source: "project",
        state,
      });
      expect(requests).toBe(mode === "cached" ? 1 : 0);
      expect(payload.projects[0].routes).toEqual([]);
      expect(status.stdout).not.toContain("19443");
      expect(status.stdout).not.toContain(run.owner);
      expect(status.stdout).not.toContain(f.nativeHome);
      expect(await f.calls()).toEqual(
        mode === "starting" ? [] : ["direct-vmm project"]
      );
    } finally {
      await server?.stop(true);
    }
  },
  SPAWN_TIMEOUT_MS
);

test.each([true, false])(
  "Direct ps keeps observed forwards but omits unconfirmed HTTPS addresses (routed %s)",
  async (routed) => {
    const f = await directFixture({ routed, declaration: "map" });
    const result = await runCli(f, [], { command: "ps" });
    expect(result.code).toBe(0);
    expect(result.stdout).toContain("127.0.0.1:8200");
    expect(result.stdout).not.toContain("web.hack.local");
    expect(result.stdout).not.toContain("19443");
    expect(await f.calls()).toEqual(["direct-vmm project"]);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "hack up -d on a native project that is already up and ready succeeds without starting anything",
  async () => {
    const f = await fixture({
      phase: "ready-observed",
      services: {
        web: { state: "running", health: "healthy" },
        db: { state: "running" },
        seed: { state: "exited", code: 0, readiness: "completed" },
      },
      owner: LIVE_OWNER,
    });
    const human = await up(f, ["-d"]);
    expect(human.output).not.toContain("E_STARTUP_INCOMPLETE");
    expect(human.code).toBe(0);
    expect(human.stdout).toBe(
      `Project is already running. Configuration changes were not applied; run hack restart --path ${f.project} to apply edits.\n`
    );
    const json = await up(f, ["--detach", "--json"]);
    expect(json.code).toBe(0);
    expect(JSON.parse(json.stdout)).toEqual({
      ok: true,
      data: {
        action: "up",
        alreadyRunning: true,
        project: "running-fixture",
        branch: null,
        composeProject: "running-fixture",
        services: {
          started: ["db", "web"],
          completed: ["seed"],
          warming: [],
          stopped: [],
          failed: [],
        },
        readiness: "ready",
        durationMs: expect.any(Number),
        timings: expect.arrayContaining([
          expect.objectContaining({ step: "command.total" }),
        ]),
      },
    });
    const invalid = await up(f, [
      "-d",
      "--timings-file",
      join(f.root, "missing", "timeline.jsonl"),
    ]);
    expect(invalid.code).toBe(0);
    expect(
      invalid.stderr.match(/Could not create the timings file\./g)
    ).toEqual(["Could not create the timings file."]);
    // Only read-only observations: nothing was started, stopped or reviewed.
    for (const call of await f.calls()) {
      expect(["graph status", "graph owner-status"]).toContain(call);
    }
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a running project with a service that is down says which, and what to run, instead of 'not confirmed'",
  async () => {
    const f = await fixture({
      phase: "ready-observed",
      services: {
        web: { state: "running", health: "healthy" },
        db: { state: "exited", code: 0, readiness: "started" },
        worker: { state: "running", health: "unhealthy" },
      },
      owner: LIVE_OWNER,
    });
    const human = await up(f, ["-d"]);
    expect(human.code).toBe(1);
    expect(human.stdout).toBe("");
    // HACK-2541: the shared start blocker, with the scoped restart on its own line.
    expect(human.stderr).toEndWith(
      `! project  already running with services not at their required state (db, worker)\n  this start needs the running instance restarted. run:\n  hack restart --path=${f.project}\n`
    );
    expect(human.stderr).not.toContain("E_STARTUP_INCOMPLETE");
    expect(human.stderr).not.toContain("was not confirmed");
    const json = await up(f, ["-d", "--json"]);
    expect(json.code).toBe(1);
    // JSON keeps the closed code and the original message.
    expect(JSON.parse(json.stdout)).toMatchObject({
      ok: false,
      error: {
        code: "E_STARTUP_INCOMPLETE",
        message: `Native project is already running, but these services have not reached their required state: db, worker. To start them again, run hack restart --path ${f.project}. Nothing was started or stopped.`,
      },
    });
    for (const call of await f.calls()) {
      expect(["graph status", "graph owner-status"]).toContain(call);
    }
  },
  SPAWN_TIMEOUT_MS
);

test("only a live, ready graph whose owner answers counts as already running", () => {
  const item = (service: string, observation: Observation) => ({
    service,
    container: "f".repeat(64),
    phase: "started",
    state: observation.state,
    health: observation.health ?? null,
    exitCode: observation.code ?? null,
    readiness: observation.readiness,
  });
  const observed = {
    backend: "native" as const,
    status: "observed" as const,
    run: run.run,
    phase: "ready-observed",
    items: [item("web", { state: "running" })],
  };
  expect(classifyNativeAlreadyRunning(observed)).toEqual({
    kind: "running",
    started: ["web"],
    completed: [],
    warming: [],
    readiness: "ready",
  });
  expect(
    classifyNativeAlreadyRunning({
      ...observed,
      items: [
        item("web", {
          state: "running",
          health: "none",
          readiness: "started",
        }),
      ],
    })
  ).toEqual({
    kind: "running",
    started: ["web"],
    completed: [],
    warming: [],
    readiness: "ready",
  });
  // A run that returned at started: a service still waiting on its health
  // check is warming, so a second `up` says "already running" instead of
  // refusing it as not up. A service that exited is still down.
  const started = { ...observed, phase: "started-observed" };
  expect(
    classifyNativeAlreadyRunning({
      ...started,
      items: [
        item("web", {
          state: "running",
          health: "starting",
          readiness: "healthy",
        }),
        item("db", {
          state: "running",
          health: "healthy",
          readiness: "healthy",
        }),
      ],
    })
  ).toEqual({
    kind: "running",
    started: ["db"],
    completed: [],
    warming: ["web"],
    readiness: "warming",
  });
  expect(
    classifyNativeAlreadyRunning({
      ...started,
      items: [
        item("web", {
          state: "running",
          health: "starting",
          readiness: "healthy",
        }),
      ],
    })
  ).toEqual({
    kind: "running",
    started: [],
    completed: [],
    warming: ["web"],
    readiness: "warming",
  });
  expect(
    classifyNativeAlreadyRunning({
      ...started,
      items: [item("web", { state: "exited", code: 1, readiness: "healthy" })],
    })
  ).toEqual({ kind: "partial", down: ["web"], resumable: false });
  // A completion job still running in a warming run is warming, not down.
  expect(
    classifyNativeAlreadyRunning({
      ...started,
      items: [
        item("migrate", { state: "running", readiness: "completed" }),
        item("db", {
          state: "running",
          health: "healthy",
          readiness: "healthy",
        }),
      ],
    })
  ).toMatchObject({
    kind: "running",
    warming: ["migrate"],
    readiness: "warming",
  });
  // The same service in a ready run is down, not warming: today's rule.
  expect(
    classifyNativeAlreadyRunning({
      ...observed,
      items: [
        item("web", {
          state: "running",
          health: "starting",
          readiness: "healthy",
        }),
      ],
    })
  ).toEqual({ kind: "partial", down: ["web"], resumable: false });
  // Anything short of a confirmed ready graph launches as before, so a start
  // that is genuinely unconfirmed still reports its own reason.
  for (const other of [
    { ...observed, status: "owner_unconfirmed" as const },
    { ...observed, status: "runtime_degraded" as const },
    { ...observed, status: "runtime_not_running" as const, items: [] },
    { ...observed, status: "runtime_busy" as const, items: [] },
    { ...observed, status: "pending" as const, run: null, items: [] },
    { ...observed, status: "not_started" as const, run: null, items: [] },
    { ...observed, phase: "stopped-data-retained" },
    { ...observed, phase: "starting" },
    { ...observed, items: [] },
  ]) {
    expect(classifyNativeAlreadyRunning(other)).toEqual({ kind: "launch" });
  }
  expect(
    classifyNativeAlreadyRunning({
      ...observed,
      items: [
        item("web", { state: "running", health: "starting" }),
        item("api", { state: "running", health: "healthy" }),
        item("job", { state: "exited", code: 2 }),
        item("gone", { state: "absent" }),
        item("clean-exit", { state: "exited", code: 0, readiness: "started" }),
        item("unknown-role", { state: "exited", code: 0 }),
        item("unfinished-job", { state: "running", readiness: "completed" }),
        item("unknown-health", { state: "running", readiness: "healthy" }),
        item("no-probe", {
          state: "running",
          health: "none",
          readiness: "healthy",
        }),
      ],
    })
  ).toEqual({
    kind: "partial",
    resumable: false,
    down: [
      "clean-exit",
      "gone",
      "job",
      "no-probe",
      "unfinished-job",
      "unknown-health",
      "unknown-role",
      "web",
    ],
  });
});

test("a ready graph of completed one-shots is a successful no-op", async () => {
  const f = await fixture({
    phase: "ready-observed",
    services: { seed: { state: "exited", code: 0, readiness: "completed" } },
    owner: LIVE_OWNER,
  });
  const result = await up(f, ["-d", "--json"]);
  expect(result.code).toBe(0);
  expect(JSON.parse(result.stdout).data.services).toEqual({
    started: [],
    completed: ["seed"],
    warming: [],
    stopped: [],
    failed: [],
  });
});

test(
  "explicit env/profile flags must match the retained selection, including legacy unknown selections",
  async () => {
    const {
      effectiveEnvName: _env,
      profiles: _profiles,
      aws: _aws,
      ...legacy
    } = run;
    const cases = [
      ...["base", "default", "BASE", "", "DEFAULT"].map((env) => ({
        record: run,
        args: ["--env", env],
        accepted: true,
      })),
      {
        record: { ...run, effectiveEnvName: "staging" },
        args: ["--env", " staging "],
        accepted: true,
      },
      { record: run, args: ["--profile", "worker"], accepted: false },
      {
        record: { ...run, effectiveEnvName: "qa" },
        args: ["--env", "staging"],
        accepted: false,
      },
      { record: legacy, args: ["--profile", "worker"], accepted: false },
      { record: legacy, args: ["--env", "staging"], accepted: false },
      {
        record: {
          ...run,
          profiles: ["api", "worker"],
          effectiveEnvName: "staging",
        },
        args: ["--env", "staging", "--profile", "worker,api"],
        accepted: true,
      },
    ];
    for (const item of cases) {
      const f = await fixture({
        phase: "ready-observed",
        services: { web: { state: "running" } },
        owner: LIVE_OWNER,
        record: item.record,
      });
      const result = await up(f, ["-d", "--json", ...item.args], {
        timeoutMs: 5000,
      });
      expect(result.code).toBe(item.accepted ? 0 : 1);
      if (item.accepted) {
        expect(JSON.parse(result.stdout).data.alreadyRunning).toBe(true);
      } else {
        expect(result.output).toContain(
          "different or unknown environment/profile selection"
        );
        expect(result.output).not.toContain('"alreadyRunning": true');
      }
      for (const call of await f.calls()) {
        expect(["graph status", "graph owner-status"]).toContain(call);
      }
    }
  },
  SPAWN_TIMEOUT_MS
);

test("project and branch selection are preserved in the one working recovery command", async () => {
  const f = await fixture({
    phase: "ready-observed",
    services: {
      web: { state: "running" },
      db: { state: "running", health: "unhealthy" },
    },
    owner: LIVE_OWNER,
    branch: "preview",
  });
  const result = await up(f, ["-d", "--branch", "preview"], {
    scopeArgs: ["--project", "running-fixture"],
  });
  expect(result.code).toBe(1);
  expect(result.stderr).toEndWith(
    "  hack restart --project=running-fixture --branch=preview\n"
  );
  const same = await up(f, ["-d", "--branch", "preview"]);
  expect(same.code).toBe(1);
  expect(same.stderr).toEndWith(
    `  hack restart --path=${f.project} --branch=preview\n`
  );
  const json = await up(f, ["-d", "--json", "--branch", "preview"], {
    scopeArgs: ["--project", "running-fixture"],
  });
  expect(JSON.parse(json.stdout).error.message).toContain(
    "run hack restart --project running-fixture --branch preview."
  );
});

test("a partial-run refusal omits the restart command when the selection cannot be printed", async () => {
  const f = await fixture({
    phase: "ready-observed",
    services: {
      web: { state: "running" },
      db: { state: "running", health: "unhealthy" },
    },
    owner: LIVE_OWNER,
  });
  // A path that looks like a pasted environment assignment is never printed.
  const assigned = join(f.root, "A=1");
  await symlink(f.project, assigned);
  const result = await up(f, ["-d"], { scopeArgs: ["--path", "A=1"] });
  expect(result.code).toBe(1);
  expect(result.stderr).toEndWith(
    "! project  already running with services not at their required state (db)\n"
  );
  expect(result.stderr).not.toContain("hack restart");
});

test("single-line recovery command keeps a line break in the path argument", () => {
  expect(
    nativeScopedCommand({
      action: "down",
      selection: { path: "/tmp/project\nwith-break" },
      singleLine: true,
    })
  ).toStartWith("sh -c");
});

test("recovery command quotes every explicit selector as one shell argument", () => {
  expect(
    nativeScopedCommand({
      action: "restart",
      selection: { path: "/tmp/project with space", branch: "preview" },
    })
  ).toBe("hack restart --path '/tmp/project with space' --branch preview");
  expect(
    nativeScopedCommand({
      action: "restart",
      selection: { project: "fixture's project" },
    })
  ).toBe("hack restart --project 'fixture'\\''s project'");
});

test("an already-running observation never blocks while reading a FIFO Compose name", async () => {
  const f = await fixture({
    phase: "ready-observed",
    services: { web: { state: "running" } },
    owner: LIVE_OWNER,
  });
  const compose = join(f.projectDir, "docker-compose.yml");
  await rm(compose);
  expect(Bun.spawnSync(["mkfifo", compose]).exitCode).toBe(0);
  const result = await up(f, ["-d"], { timeoutMs: 3000 });
  expect(result.code).toBe(0);
  expect(result.stdout).toContain("Project is already running.");
});
