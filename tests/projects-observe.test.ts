import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  stat,
  utimes,
  writeFile,
} from "node:fs/promises";
import { join, resolve } from "node:path";
import { GLOBAL_DAEMON_DIR_NAME } from "../src/constants.ts";
import { DAEMON_CLI_VERSION } from "../src/daemon/client.ts";
import { daemonSocketsFitInDir } from "../src/daemon/paths.ts";
import { machineData } from "./helpers/machine-output.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

let root = "";
let state = "";
let bin = "";
let registry = "";
let cwd = "";
const entrypoint = resolve(import.meta.dir, "..", "index.ts");

async function project(name: string, native = false) {
  const repoRoot = join(root, name);
  const projectDir = join(repoRoot, ".hack");
  await mkdir(projectDir, { recursive: true });
  if (native) {
    await writeFile(join(projectDir, "hack.project.json"), "{}\n");
  } else {
    await writeFile(
      join(projectDir, "hack.config.json"),
      JSON.stringify({ name })
    );
    await writeFile(
      join(projectDir, "docker-compose.yml"),
      "services:\n  web:\n    image: example/web:1\n"
    );
  }
  return {
    id: `id-${name}`,
    name,
    repoRoot,
    projectDir,
    projectDirName: ".hack",
    createdAt: "2026-01-01T00:00:00.000Z",
    lastSeenAt: "2026-01-01T00:00:00.000Z",
  };
}

beforeEach(async () => {
  // The fake daemon listens under HACK_HOME. Keep the root short even when
  // TMPDIR is long so the client never searches the shared runtime directory.
  root = await mkdtemp("/tmp/hack-projects-observe-");
  root = await realpath(root);
  state = join(root, "state");
  expect(
    daemonSocketsFitInDir({
      dir: join(state, GLOBAL_DAEMON_DIR_NAME),
      platform: "darwin",
    })
  ).toBe(true);
  bin = join(root, "bin");
  await mkdir(state);
  await mkdir(bin);
  registry = join(state, "projects.json");
  const compose = await project("compose-app");
  const native = await project("native-app", true);
  const unregistered = await project("unregistered-app");
  cwd = compose.repoRoot;
  await writeFile(
    registry,
    JSON.stringify({ version: 1, projects: [compose, native] })
  );
  await utimes(registry, new Date("2026-01-01"), new Date("2026-01-01"));
  const docker = join(bin, "docker");
  const labels = {
    "com.docker.compose.project": unregistered.name,
    "com.docker.compose.service": "web",
    "com.docker.compose.project.working_dir": unregistered.projectDir,
  };
  await writeFile(
    docker,
    `#!${process.execPath}
const args = process.argv.slice(2);
// One append per call: the CLI may run two docker commands at once.
require("node:fs").appendFileSync(process.env.CALLS, JSON.stringify(args) + "\\n");
const labels = ${JSON.stringify(labels)};
const rows = [{ ID: "fixture-container", State: "running", Status: "Up", Names: "fixture-web" }];
if (process.env.MIXED === "1") {
  rows.push({ ID: "fixture-replica", State: "exited", Status: "Exited (1)", Names: "fixture-web-2" });
}
if (args[0] === "ps") {
  if (process.env.OFFLINE === "1") process.exit(1);
  const Labels = Object.entries(labels).map(([key, value]) => key + "=" + value).join(",");
  for (const row of rows) console.log(JSON.stringify({ ...row, Labels }));
} else if (args[0] === "inspect" && args[1] === "--format") {
  if (process.env.EMPTY_INSPECT === "1") process.exit(0);
  for (const id of args.slice(3)) {
    const row = rows.find(item => item.ID === id);
    if (!row) process.exit(1);
    console.log(JSON.stringify({
      Id: id,
      Config: { Labels: labels },
      State: { Status: row.State, ExitCode: row.State === "exited" ? 1 : 0, Health: null },
    }));
  }
} else if (args[0] === "info") console.log("Docker Desktop");
else if (args[0] === "context") console.log("desktop-linux");
else process.exit(99);
`
  );
  await chmod(docker, 0o755);
  for (const name of [
    "hack",
    "open",
    "systemctl",
    "launchctl",
    "native-runtime",
  ]) {
    await writeFile(
      join(bin, name),
      `#!${process.execPath}\nawait Bun.write(process.env.FORBIDDEN, "unexpected effect"); process.exit(99);\n`
    );
    await chmod(join(bin, name), 0o755);
  }
  privateCliEnv({ root });
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function run(
  args: string[],
  extra: Record<string, string> = {},
  opts: { readonly standard?: boolean } = {}
) {
  // Same define as the standard Apple Silicon CLI without its native payload.
  // This makes the implicit Compose decision deterministic on every test host.
  const command = [
    process.execPath,
    ...(opts.standard ? ["--define", '__HACK_STANDARD_NATIVE__=""'] : []),
    entrypoint,
    "projects",
    ...args,
  ];
  const child = Bun.spawn(command, {
    cwd,
    env: privateCliEnv({
      root,
      env: {
        PATH: bin,
        DOCKER_HOST: `unix://${join(root, "docker.sock")}`,
        HACK_HOME: state,
        HACK_GLOBAL_CONFIG_PATH: join(state, "hack.config.json"),
        CALLS: join(root, "calls"),
        FORBIDDEN: join(root, "forbidden"),
        ...extra,
      },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { code, stdout, stderr };
}

async function dockerCalls(): Promise<string[][]> {
  return (await readFile(join(root, "calls"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
}

async function tree(path: string): Promise<unknown> {
  const info = await lstat(path);
  if (!info.isDirectory()) {
    return {
      mode: info.mode,
      bytes: (await readFile(path)).toString("base64"),
    };
  }
  const children = await readdir(path);
  return await Promise.all(
    children.sort().map(async (name) => [name, await tree(join(path, name))])
  );
}

test("observe default preserves HOME and Hack home and never contacts Docker", async () => {
  const before = await readFile(registry);
  const time = (await stat(registry)).mtimeMs;
  const homes = [await tree(state), await tree(join(root, "user-home"))];
  for (const flags of [
    [],
    ["--summary"],
    ["--project", "native-app"],
    ["--all"],
  ]) {
    const result = await run(["--json", "--observe", ...flags]);
    expect(result.code).toBe(0);
    const payload = machineData(result.stdout, "hack.projects.observe.v1");
    expect(payload.observe).toBe(true);
    expect(payload.runtime_requested).toBe(false);
    expect(payload.runtime_error).toBeNull();
    expect(payload.runtime_checked_at).toBeNull();
    const native = payload.projects.find(
      (row: { name: string }) => row.name === "native-app"
    );
    // HACK-3022: a native-format project on the Compose engine is observed
    // from the Compose runtime, which this default does not read.
    expect(native.backend).toBe("compose");
    expect(native.state).toBe("unknown");
    expect(native.state_reason).toBe("observation-unavailable");
    expect(native.status).toBe("unknown");
    expect(native.started_at).toBeNull();
    expect(native.services).toEqual([]);
    expect(
      payload.projects.some(
        (row: { name: string }) => row.name === "unregistered-app"
      )
    ).toBe(false);
    expect(await readFile(registry)).toEqual(before);
    expect((await stat(registry)).mtimeMs).toBe(time);
    expect([await tree(state), await tree(join(root, "user-home"))]).toEqual(
      homes
    );
  }
  expect(await stat(join(root, "calls")).catch(() => null)).toBeNull();
  expect(await stat(join(root, "forbidden")).catch(() => null)).toBeNull();
  expect(await stat(join(state, "daemon")).catch(() => null)).toBeNull();
});

test("observe runtime explicitly opts in to Docker reads without registering discoveries", async () => {
  const before = await readFile(registry);
  const time = (await stat(registry)).mtimeMs;
  const homes = [await tree(state), await tree(join(root, "user-home"))];
  for (const flags of [[], ["--summary"]]) {
    const result = await run([
      "--json",
      "--observe",
      "--runtime",
      "--all",
      ...flags,
    ]);
    expect(result.code).toBe(0);
    const payload = machineData(result.stdout, "hack.projects.observe.v1");
    expect(payload.runtime_requested).toBe(true);
    // R2's observer has run even without a native selection. Re-projecting
    // here would replace its result with native-observer-required (and discard
    // live service evidence when a native selection is available).
    expect(
      payload.projects.find(
        (row: { name: string }) => row.name === "compose-app"
      )
    ).toMatchObject({
      engine: "compose",
      engine_source: "default",
      provider: "Docker Desktop",
    });
    expect(
      payload.projects.find(
        (row: { name: string }) => row.name === "native-app"
      )
    ).toMatchObject({
      // No container carries its instance name: stopped, with no services
      // declared in its file to report.
      backend: "compose",
      state: "unknown",
      state_reason: null,
      status: "stopped",
      services: [],
    });
    expect(
      payload.projects.find(
        (row: { name: string }) => row.name === "unregistered-app"
      ).state
    ).toBe("running");
    expect(await readFile(registry)).toEqual(before);
    expect((await stat(registry)).mtimeMs).toBe(time);
    expect([await tree(state), await tree(join(root, "user-home"))]).toEqual(
      homes
    );
  }
  const calls = await dockerCalls();
  expect(calls.length).toBeGreaterThan(0);
  expect(
    calls.every(
      (args: string[]) =>
        ["ps", "inspect"].includes(args[0] ?? "") ||
        JSON.stringify(args) ===
          JSON.stringify(["info", "--format", "{{.OperatingSystem}}"]) ||
        JSON.stringify(args) === JSON.stringify(["context", "show"])
    )
  ).toBe(true);
  expect(await stat(join(root, "forbidden")).catch(() => null)).toBeNull();
});

test("observe keeps a listed service unknown when inspect returns no evidence", async () => {
  const result = await run(["--json", "--observe", "--runtime", "--all"], {
    EMPTY_INSPECT: "1",
  });
  expect(result.code, result.stderr).toBe(0);
  const payload = machineData(result.stdout, "hack.projects.observe.v1");
  expect(payload.runtime_ok).toBe(true);
  expect(
    payload.projects.find(
      (row: { name: string }) => row.name === "unregistered-app"
    )
  ).toMatchObject({
    state: "unknown",
    services: [{ name: "web", state: "unknown", ready: null, health: null }],
  });
  expect(await dockerCalls()).toContainEqual([
    "inspect",
    "--format",
    expect.any(String),
    "fixture-container",
  ]);
});

test("observe keeps native rows and unknown Compose services when Docker is unavailable", async () => {
  const before = await readFile(registry);
  const time = (await stat(registry)).mtimeMs;
  const result = await run(["--json", "--observe", "--runtime"], {
    OFFLINE: "1",
  });
  expect(result.code).toBe(0);
  const payload = machineData(result.stdout, "hack.projects.observe.v1");
  expect(payload.runtime_ok).toBe(false);
  const compose = payload.projects.find(
    (row: { name: string }) => row.name === "compose-app"
  );
  expect(compose.backend).toBe("compose");
  expect(compose.state).toBe("unknown");
  expect(compose.services).toEqual([
    {
      name: "web",
      state: "unknown",
      ready: null,
      completed: null,
      health: null,
      exit_code: null,
      started_at: null,
    },
  ]);
  expect(payload.projects).toHaveLength(2);
  expect(await readFile(registry)).toEqual(before);
  expect((await stat(registry)).mtimeMs).toBe(time);
});

test("mixed running and exited replicas keep service and project degraded", async () => {
  for (const flags of [[], ["--summary"]]) {
    const result = await run(
      ["--json", "--observe", "--runtime", "--all", ...flags],
      { MIXED: "1" }
    );
    expect(result.code).toBe(0);
    const row = machineData(
      result.stdout,
      "hack.projects.observe.v1"
    ).projects.find(
      (project: { name: string }) => project.name === "unregistered-app"
    );
    expect(row.services[0].state).toBe("degraded");
    expect(row.state).toBe("degraded");
  }
});

test("observe never creates a missing registry or registers the current checkout", async () => {
  await rm(registry);
  const result = await run(["--json", "--observe"]);
  expect(result.code).toBe(0);
  expect(
    machineData(result.stdout, "hack.projects.observe.v1").projects
  ).toEqual([]);
  expect(await stat(registry).catch(() => null)).toBeNull();
});

test("observe rejects text and metadata before touching registration", async () => {
  const before = await readFile(registry);
  const time = (await stat(registry)).mtimeMs;
  for (const args of [
    ["--observe"],
    ["--observe", "--json", "--meta"],
    ["--runtime", "--json"],
  ]) {
    expect((await run(args)).code).not.toBe(0);
    expect(await readFile(registry)).toEqual(before);
    expect((await stat(registry)).mtimeMs).toBe(time);
  }
});

test("observe does not query an available daemon cache", async () => {
  const daemonDir = join(state, "daemon");
  await mkdir(daemonDir);
  let requests = 0;
  const server = Bun.serve({
    unix: join(daemonDir, "hackd.sock"),
    fetch() {
      requests += 1;
      return Response.json({ projects: [{ name: "stale-cache" }] });
    },
  });
  try {
    const result = await run(["--json", "--observe"]);
    expect(result.code).toBe(0);
    expect(
      machineData(result.stdout, "hack.projects.observe.v1").projects
    ).toHaveLength(2);
    expect(requests).toBe(0);
  } finally {
    await server.stop(true);
  }
});

test("published plain projects JSON retains its unwrapped shape", async () => {
  const result = await run(["--json", "--no-daemon"]);
  expect(result.code).toBe(0);
  const payload = JSON.parse(result.stdout);
  expect(payload.projects).toBeArray();
  expect(payload).not.toHaveProperty("ok");
  expect(payload).not.toHaveProperty("data");
  expect(payload).not.toHaveProperty("schema");
});

test("plain projects lists missing checkouts even with a live namesake or stale daemon snapshot", async () => {
  cwd = root;
  const live = await project("twin");
  const removed = { ...(await project("gone")), name: live.name };
  await rm(removed.repoRoot, { recursive: true });
  await writeFile(
    registry,
    JSON.stringify({ version: 1, projects: [removed, live] })
  );
  const daemonDir = join(state, "daemon");
  await mkdir(daemonDir);
  let requests = 0;
  const server = Bun.serve({
    unix: join(daemonDir, "hackd.sock"),
    fetch(request) {
      if (new URL(request.url).pathname === "/v1/status") {
        return Response.json({ version: DAEMON_CLI_VERSION });
      }
      requests++;
      return Response.json({
        projects: [removed, live].map((p) => ({
          project_id: p.id,
          repo_root: p.repoRoot,
          name: p.name,
          status: "running",
        })),
      });
    },
  });
  try {
    for (const flags of [[], ["--no-daemon", "--summary"]]) {
      const result = await run(["--json", ...flags], { OFFLINE: "1" });
      expect(result.code, result.stderr).toBe(0);
      const rows = JSON.parse(result.stdout).projects;
      expect(rows).toContainEqual(
        expect.objectContaining({ project_id: removed.id, status: "missing" })
      );
      expect(rows).toContainEqual(
        expect.objectContaining({ project_id: live.id, status: "unknown" })
      );
    }
    expect(requests).toBeGreaterThan(0);
  } finally {
    await server.stop(true);
  }
});

test("a cached missing project directory under a live root avoids another engine read", async () => {
  cwd = root;
  const live = await project("no-config");
  await rm(live.projectDir, { recursive: true });
  await writeFile(registry, JSON.stringify({ version: 1, projects: [live] }));
  const daemonDir = join(state, "daemon");
  await mkdir(daemonDir);
  const server = Bun.serve({
    unix: join(daemonDir, "hackd.sock"),
    fetch: (request) =>
      new URL(request.url).pathname === "/v1/status"
        ? Response.json({ version: DAEMON_CLI_VERSION })
        : Response.json({
            projects: [
              {
                project_id: live.id,
                name: live.name,
                repo_root: live.repoRoot,
                status: "missing",
              },
            ],
          }),
  });
  try {
    const result = await run(["--json"]);
    expect(result.code, result.stderr).toBe(0);
    expect(JSON.parse(result.stdout).projects[0]).toMatchObject({
      project_id: live.id,
      status: "missing",
    });
    expect(await Bun.file(join(root, "calls")).exists()).toBe(false);
  } finally {
    await server.stop(true);
  }
});

test("a cached Compose row gets the provider label from one read of the engine", async () => {
  const registered = JSON.parse(await readFile(registry, "utf8")).projects;
  const daemonDir = join(state, "daemon");
  await mkdir(daemonDir);
  const server = Bun.serve({
    unix: join(daemonDir, "hackd.sock"),
    fetch: (request) =>
      new URL(request.url).pathname === "/v1/status"
        ? Response.json({ version: DAEMON_CLI_VERSION })
        : Response.json({
            projects: registered.map(
              (p: { id: string; name: string; repoRoot: string }) => ({
                project_id: p.id,
                name: p.name,
                repo_root: p.repoRoot,
                status: "running",
                engine: p.name === "compose-app" ? "compose" : "native",
              })
            ),
          }),
  });
  try {
    const result = await run(["--json"]);
    expect(result.code, result.stderr).toBe(0);
    const rows = JSON.parse(result.stdout).projects;
    expect(
      rows.find((row: { name: string }) => row.name === "compose-app").provider
    ).toBe("Docker Desktop");
    expect(
      rows.find((row: { name: string }) => row.name === "native-app").provider
    ).toBeNull();
    const calls = (await dockerCalls()).map((args) => args[0]).sort();
    expect(calls).toEqual(["context", "info"]);
  } finally {
    await server.stop(true);
  }
});

test("a named standard listing rejects another engine's daemon observation", async () => {
  cwd = root;
  const app = await project("named", true);
  await writeFile(
    join(app.projectDir, "hack.project.json"),
    JSON.stringify({ schema_version: 1, name: app.name, services: {} })
  );
  await writeFile(registry, JSON.stringify({ version: 1, projects: [app] }));
  const daemonDir = join(state, GLOBAL_DAEMON_DIR_NAME);
  await mkdir(daemonDir);
  const filters: (string | null)[] = [];
  let engine = "native";
  const server = Bun.serve({
    unix: join(daemonDir, "hackd.sock"),
    fetch(request) {
      const url = new URL(request.url);
      if (url.pathname === "/v1/status") {
        return Response.json({ version: DAEMON_CLI_VERSION });
      }
      if (url.pathname !== "/v1/projects") {
        return new Response(null, { status: 404 });
      }
      filters.push(url.searchParams.get("filter"));
      return Response.json({
        projects: [
          {
            project_id: app.id,
            name: app.name,
            repo_root: app.repoRoot,
            status: "running",
            engine,
            engine_source: "default",
            backend: engine,
            services: [{ name: "daemon-only" }],
          },
        ],
      });
    },
  });
  try {
    const args = ["--project", app.name, "--json"];
    // Neither a machine default nor a matching named pin invalidates this row.
    const all = await run(["--json"], {}, { standard: true });
    expect(all.code, all.stderr).toBe(0);
    expect(JSON.parse(all.stdout).projects).toMatchObject([
      { engine: "native", services: [{ name: "daemon-only" }] },
    ]);
    const pinned = await run(
      args,
      { HACK_RUNTIME_BACKEND: "native" },
      { standard: true }
    );
    expect(pinned.code, pinned.stderr).toBe(0);
    expect(JSON.parse(pinned.stdout).projects).toMatchObject([
      {
        engine: "native",
        engine_source: "environment",
        services: [{ name: "daemon-only" }],
      },
    ]);
    expect(filters).toEqual([null, app.name]);
    expect(await Bun.file(join(root, "calls")).exists()).toBe(false);

    // A daemon without an invocation reason can still supply matching state.
    engine = "compose";
    const match = await run(args, {}, { standard: true });
    expect(match.code, match.stderr).toBe(0);
    expect(filters).toEqual([null, app.name, app.name]);
    expect(JSON.parse(match.stdout).projects).toMatchObject([
      {
        engine: "compose",
        engine_reason: "bundle_missing",
        provider: "Docker Desktop",
        services: [{ name: "daemon-only" }],
      },
    ]);
    const calls = join(root, "calls");
    const providerCalls = (await readFile(calls, "utf8"))
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line)[0])
      .sort();
    expect(providerCalls).toEqual(["context", "info"]);

    engine = "native";
    const result = await run(args, {}, { standard: true });
    expect(result.code, result.stderr).toBe(0);
    expect(filters).toEqual([null, app.name, app.name, app.name]);
    expect(JSON.parse(result.stdout).projects).toMatchObject([
      {
        project_id: app.id,
        repo_root: app.repoRoot,
        engine: "compose",
        engine_source: "default",
        engine_reason: "bundle_missing",
        provider: "Docker Desktop",
        backend: "compose",
        services: [],
      },
    ]);
    expect(result.stdout).not.toContain("daemon-only");
    expect(await readFile(calls, "utf8")).toContain('["ps","-a"');
  } finally {
    await server.stop(true);
  }
}, 30_000);
