import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  expect,
  test,
} from "bun:test";
import { mkdir, mkdtemp, realpath, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expectedNativeComposeProject } from "../src/lib/native-compose-generation.ts";
import { readProjectsRegistry } from "../src/lib/projects-registry.ts";
import type { RuntimeProject } from "../src/lib/runtime-projects.ts";
import { restoreEnv } from "./helpers/env.ts";

import { registerScopedModuleMock } from "./helpers/scoped-module-mock.ts";

let dockerAvailable = false;
let currentIds: string[] = [];
let inspectExitCode = 0;
const memberStates = new Map<string, string>();
const inspectHealth = new Map<string, string>();
const listedHealth = new Map<string, string>();
const memberExitCodes = new Map<string, number>();
const inspectCalls: string[][] = [];
let onInspect: (() => void) | undefined;
let tempDir: string | null = null;
let originalHackHome: string | undefined;
let markerBeforeRegistrationFile: string | null = null;

const projectFileMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/fs.ts",
  overrides: {
    pathExists: async (file: string) => {
      let exists = false;
      try {
        await stat(file);
        exists = true;
      } catch {
        exists = false;
      }
      if (file === markerBeforeRegistrationFile) {
        await Bun.write(join(file, "..", "hack.project.json"), "{}\n");
        markerBeforeRegistrationFile = null;
      }
      return exists;
    },
  },
});

const shellMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/shell.ts",
  overrides: {
    exec: async (command: readonly string[]) => {
      if (command[1] === "ps") {
        return {
          stdout: currentIds
            .map((id) => JSON.stringify(makePsRow({ id })))
            .join("\n"),
          stderr: "",
          exitCode: 0,
        };
      }
      if (command[1] === "inspect") {
        expect(command[2]).toBe("--format");
        expect(command[3]).not.toContain(".Env");
        expect(command[3]).not.toContain(".Log");
        expect(command[3]).not.toContain(".Error");
        expect(command[3]).toContain(".State.StartedAt");
        expect(command[3]).toContain(".HostConfig.Memory");
        expect(command[3]).toContain('index .HostConfig "Tmpfs"');
        const ids = [...command.slice(4)];
        inspectCalls.push(ids);
        onInspect?.();
        const returnedIds = inspectExitCode === 0 ? ids : ids.slice(0, 1);
        return {
          stdout: returnedIds
            .map((id) => JSON.stringify(makeInspectRow({ id })))
            .join("\n"),
          stderr:
            inspectExitCode === 0 ? "" : "one inspected container disappeared",
          exitCode: inspectExitCode,
        };
      }
      throw new Error(`unexpected command: ${command.join(" ")}`);
    },
    findExecutableInPath: (executableName: string) =>
      executableName === "docker" && !dockerAvailable ? null : executableName,
  },
});

const {
  autoRegisterRuntimeHackProjects,
  createRuntimeInspectCache,
  getRuntimeInspectCacheDiagnostics,
  readRuntimeProjects,
  serializeRuntimeProject,
} = await import("../src/lib/runtime-projects.ts");

beforeAll(() => {
  shellMock.activate();
  projectFileMock.activate();
});

beforeEach(async () => {
  originalHackHome = process.env.HACK_HOME;
  tempDir = await realpath(
    await mkdtemp(join(tmpdir(), "hack-runtime-projects-"))
  );
  process.env.HACK_HOME = join(tempDir, "hack-home");
  markerBeforeRegistrationFile = null;
  dockerAvailable = false;
  currentIds = [];
  inspectExitCode = 0;
  memberStates.clear();
  memberExitCodes.clear();
  inspectHealth.clear();
  listedHealth.clear();
  inspectCalls.length = 0;
  onInspect = undefined;
});

afterEach(async () => {
  restoreEnv("HACK_HOME", originalHackHome);
  if (tempDir) {
    await rm(tempDir, { recursive: true, force: true });
    tempDir = null;
  }
});

afterAll(() => {
  shellMock.deactivate();
  projectFileMock.deactivate();
});

test("readRuntimeProjects reports docker absence instead of throwing", async () => {
  const result = await readRuntimeProjects({ includeGlobal: false });

  expect(result.ok).toBe(false);
  expect(result.runtime).toEqual([]);
  expect(result.error).toBe("docker is not installed or not on PATH");
});

test("runtime inspect cache reuses unchanged IDs and reconciles replacements", async () => {
  dockerAvailable = true;
  const firstId = "aaaaaaaaaaaa";
  const replacedId = "bbbbbbbbbbbb";
  const replacementId = "cccccccccccc";
  currentIds = [firstId, replacedId];
  const inspectCache = createRuntimeInspectCache();

  await readRuntimeProjects({
    includeGlobal: true,
    inspectCache,
    forceInspect: true,
  });
  await readRuntimeProjects({
    includeGlobal: true,
    inspectCache,
    forceInspect: false,
  });
  currentIds = [firstId, replacementId];
  await readRuntimeProjects({
    includeGlobal: true,
    inspectCache,
    forceInspect: false,
  });
  await readRuntimeProjects({
    includeGlobal: true,
    inspectCache,
    forceInspect: true,
  });

  expect(inspectCalls).toEqual([
    [firstId, replacedId],
    [replacementId],
    [firstId, replacementId],
  ]);
  expect([...inspectCache.entries.keys()]).toEqual([firstId, replacementId]);
  expect(getRuntimeInspectCacheDiagnostics({ cache: inspectCache })).toEqual({
    inspectCalls: 3,
    inspectIds: 5,
    cacheHits: 3,
    cacheMisses: 3,
    fullRefreshes: 2,
  });
});

test("runtime inspection keeps valid stdout when another container disappears", async () => {
  dockerAvailable = true;
  currentIds = ["aaaaaaaaaaaa", "missing00000"];
  inspectExitCode = 1;

  const result = await readRuntimeProjects({ includeGlobal: true });

  expect(result.ok).toBe(true);
  const app = result.runtime[0]?.services.get("service-aaaaaaaaaaaa");
  expect(app?.containers[0]?.image).toBe("image:aaaaaaaaaaaa");
  expect(app?.containers[0]?.networks[0]?.name).toBe("hack-dev");
  const [runtime] = result.runtime;
  expect(runtime && serializeRuntimeProject(runtime)).toMatchObject({
    services: [
      { containers: [{ started_at: "2026-01-01T00:00:00.000000111Z" }] },
      { containers: [{ started_at: null }] },
    ],
  });
});

test("runtime auto-registration skips native/mixed roots and still registers legacy peers", async () => {
  if (!tempDir) {
    throw new Error("Missing temp directory");
  }
  const roots = ["native", "mixed-primary", "mixed-legacy", "legacy"];
  const runtime: RuntimeProject[] = [];
  for (const name of roots) {
    const projectRoot = join(tempDir, name);
    const projectDirName = name === "mixed-legacy" ? ".dev" : ".hack";
    const projectDir = join(projectRoot, projectDirName);
    await mkdir(projectDir, { recursive: true });
    if (name !== "native") {
      await Bun.write(
        join(projectDir, "docker-compose.yml"),
        `name: ${name}\nservices:\n  web: {}\n`
      );
      await Bun.write(
        join(projectDir, "hack.config.json"),
        JSON.stringify({ name })
      );
    }
    if (name !== "legacy") {
      await mkdir(join(projectRoot, ".hack", "hack.project.json"), {
        recursive: true,
      });
    }
    runtime.push({
      project: name,
      workingDir: projectDir,
      services: new Map(),
      isGlobal: false,
    });
  }

  await autoRegisterRuntimeHackProjects({ runtime });

  const registry = await readProjectsRegistry();
  expect(registry.projects.map((project) => project.name)).toEqual(["legacy"]);
  expect(registry.projects[0]?.repoRoot).toBe(join(tempDir, "legacy"));
});

test("runtime auto-registration skips an input family that changes before registration", async () => {
  if (!tempDir) {
    throw new Error("Missing temp directory");
  }
  const projectDir = join(tempDir, "changed", ".hack");
  const composeFile = join(projectDir, "docker-compose.yml");
  await Bun.write(composeFile, "name: changed\nservices:\n  web: {}\n");
  markerBeforeRegistrationFile = composeFile;

  await autoRegisterRuntimeHackProjects({
    runtime: [
      {
        project: "changed",
        workingDir: projectDir,
        services: new Map(),
        isGlobal: false,
      },
    ],
  });

  expect(await Bun.file(join(projectDir, "hack.project.json")).exists()).toBe(
    true
  );
  expect((await readProjectsRegistry()).projects).toEqual([]);
});

test("runtime auto-registration registers a running native-format project by its saved instance name (HACK-3022)", async () => {
  if (!tempDir) {
    throw new Error("Missing temp directory");
  }
  const nativeRoot = async (name: string, file: string) => {
    const root = join(tempDir ?? "", name);
    await mkdir(join(root, ".hack"), { recursive: true });
    await Bun.write(
      join(root, ".hack", file),
      JSON.stringify({ schema_version: 1, name, services: { web: {} } })
    );
    return root;
  };
  const instance = async (root: string, project?: string) => ({
    project:
      project ??
      (await expectedNativeComposeProject({
        projectRoot: root,
        instance: null,
      })),
    workingDir: join(root, ".hack/.internal/native-compose/i/generations/g"),
    services: new Map(),
    isGlobal: false,
  });
  // Written by hand and started with `hack up`: never registered by init.
  const handWritten = await nativeRoot("hand-written", "hack.config.json");
  // A generated name that is not this folder's instance is not followed.
  const elsewhere = await nativeRoot("elsewhere", "hack.config.json");
  // The registry admits only `.hack/hack.config.json` native-format projects.
  const projectFile = await nativeRoot("project-file", "hack.project.json");

  await autoRegisterRuntimeHackProjects({
    runtime: [
      await instance(handWritten),
      await instance(elsewhere, `hack-nc-${"0".repeat(32)}`),
      await instance(projectFile),
    ],
  });

  const registry = await readProjectsRegistry();
  expect(registry.projects.map((project) => project.name)).toEqual([
    "hand-written",
  ]);
  expect(registry.projects[0]).toMatchObject({
    repoRoot: handWritten,
    projectDir: join(handWritten, ".hack"),
  });
});

function makePsRow(opts: { readonly id: string }): Record<string, string> {
  return {
    ID: opts.id,
    State: memberStates.get(opts.id) ?? "running",
    Status: "Up 10 seconds",
    ...(listedHealth.has(opts.id)
      ? { HealthStatus: listedHealth.get(opts.id) ?? "" }
      : {}),
    Names: `container-${opts.id}`,
    Ports: "3000/tcp",
    Labels: [
      "com.docker.compose.project=alpha",
      `com.docker.compose.service=service-${opts.id}`,
      "com.docker.compose.project.working_dir=/tmp/alpha/.hack",
    ].join(","),
  };
}

function makeInspectRow(opts: {
  readonly id: string;
}): Record<string, unknown> {
  return {
    Memory: opts.id === "aaaaaaaaaaaa" ? 536_870_912 : 0,
    Id: opts.id.padEnd(64, "0"),
    State: {
      Status: memberStates.get(opts.id) ?? "running",
      ExitCode: memberExitCodes.get(opts.id) ?? 0,
      StartedAt: "2026-01-01T00:00:00.000000111Z",
      Health: { Status: inspectHealth.get(opts.id) ?? "healthy" },
    },
    Config: {
      Image: `image:${opts.id}`,
      Labels: {
        "com.docker.compose.project": "alpha",
        "com.docker.compose.service": `service-${opts.id}`,
        "com.docker.compose.project.working_dir": "/tmp/alpha/.hack",
      },
    },
    Mounts: [
      { Type: "tmpfs", Source: "", Destination: "/app/tmp" },
      { Type: "bind", Source: "", Destination: "/invalid" },
    ],
    Tmpfs: { "/app/tmp": "", "/app/cache": "size=1024" },
    NetworkSettings: {
      Networks: {
        "hack-dev": {
          IPAddress: "172.20.0.2",
          Gateway: "172.20.0.1",
          Aliases: [`container-${opts.id}`],
        },
      },
    },
  };
}

test("cached static metadata never becomes fresh service health or start evidence", async () => {
  dockerAvailable = true;
  currentIds = ["aaaaaaaaaaaa"];
  const cache = createRuntimeInspectCache();
  const first = await readRuntimeProjects({
    includeGlobal: true,
    inspectCache: cache,
    forceInspect: true,
  });
  const cached = await readRuntimeProjects({
    includeGlobal: true,
    inspectCache: cache,
    forceInspect: false,
  });
  const member = (result: typeof first) =>
    [...(result.runtime[0]?.services.values() ?? [])][0]?.containers[0];
  expect(member(first)?.observation?.health).toBe("healthy");
  expect(member(first)?.mounts).toEqual([
    expect.objectContaining({
      type: "tmpfs",
      source: "",
      destination: "/app/tmp",
    }),
    expect.objectContaining({
      type: "tmpfs",
      source: "",
      destination: "/app/cache",
      mode: "size=1024",
    }),
  ]);
  expect(member(first)?.configuredMemoryLimitBytes).toBe(536_870_912);
  expect(member(first)?.observation?.exitCode).toBeNull();
  expect(member(cached)?.observation).toBeNull();
  expect(inspectCalls).toHaveLength(1);
});

test("failed reinspection keeps static identity but clears old current-state evidence", async () => {
  dockerAvailable = true;
  currentIds = ["aaaaaaaaaaaa", "bbbbbbbbbbbb"];
  const cache = createRuntimeInspectCache();
  await readRuntimeProjects({
    includeGlobal: true,
    inspectCache: cache,
    forceInspect: true,
  });
  inspectExitCode = 1;
  const result = await readRuntimeProjects({
    includeGlobal: true,
    inspectCache: cache,
    forceInspect: true,
  });
  const services = result.runtime[0]?.services;
  expect(
    services?.get("service-aaaaaaaaaaaa")?.containers[0]?.observation?.health
  ).toBe("healthy");
  const second = services?.get("service-bbbbbbbbbbbb")?.containers[0];
  expect(second?.image).toBe("image:bbbbbbbbbbbb");
  expect(second?.observation).toBeNull();
});

test("event refresh reinspects changed and terminated IDs without polling unchanged running peers", async () => {
  dockerAvailable = true;
  const job = "aaaaaaaaaaaa";
  const api = "bbbbbbbbbbbb";
  currentIds = [job, api];
  const cache = createRuntimeInspectCache();
  await readRuntimeProjects({
    includeGlobal: true,
    inspectCache: cache,
    forceInspect: true,
  });
  memberStates.set(job, "exited");
  const finished = await readRuntimeProjects({
    includeGlobal: true,
    inspectCache: cache,
    forceInspect: false,
  });
  const completed = finished.runtime[0]?.services.get(`service-${job}`)
    ?.containers[0];
  expect(completed?.observation?.exitCode).toBe(0);
  expect(
    finished.runtime[0]?.services.get(`service-${api}`)?.containers[0]
      ?.observation
  ).toBeNull();
  memberExitCodes.set(job, 2);
  const failed = await readRuntimeProjects({
    includeGlobal: true,
    inspectCache: cache,
    forceInspect: false,
  });
  expect(
    failed.runtime[0]?.services.get(`service-${job}`)?.containers[0]
      ?.observation?.exitCode
  ).toBe(2);
  expect(inspectCalls).toEqual([[job, api], [job], [job]]);
});

test("event refresh follows health changes on a running ID without polling stable peers", async () => {
  dockerAvailable = true;
  const web = "aaaaaaaaaaaa";
  const peer = "bbbbbbbbbbbb";
  currentIds = [web, peer];
  const cache = createRuntimeInspectCache();
  const refresh = async () => {
    const result = await readRuntimeProjects({
      includeGlobal: true,
      inspectCache: cache,
      forceInspect: false,
    });
    return result.runtime[0]?.services.get(`service-${web}`)?.containers[0]
      ?.observation;
  };
  inspectHealth.set(web, "starting");
  expect((await refresh())?.health).toBe("starting");
  // Older clients may omit HealthStatus on ps, even during startup.
  expect((await refresh())?.health).toBe("starting");
  inspectHealth.set(web, "healthy");
  expect((await refresh())?.health).toBe("healthy");
  expect(await refresh()).toBeNull();

  listedHealth.set(web, "unhealthy");
  inspectHealth.set(web, "unhealthy");
  expect((await refresh())?.health).toBe("unhealthy");
  listedHealth.set(web, "healthy");
  expect((await refresh())?.health).toBe("unhealthy");
  inspectHealth.set(web, "healthy");
  expect((await refresh())?.health).toBe("healthy");
  expect(await refresh()).toBeNull();
  expect(inspectCalls).toEqual([
    [web, peer],
    [web],
    [web],
    [web],
    [web],
    [web],
  ]);
});

test("a new health signal on the same running ID requests a fresh inspect", async () => {
  dockerAvailable = true;
  const id = "aaaaaaaaaaaa";
  currentIds = [id];
  const inspectCache = createRuntimeInspectCache();
  const options = { includeGlobal: true, inspectCache, forceInspect: false };
  await readRuntimeProjects(options);
  listedHealth.set(id, "starting");
  inspectHealth.set(id, "starting");
  const result = await readRuntimeProjects(options);
  const current = result.runtime[0]?.services.get(`service-${id}`)
    ?.containers[0];
  expect(current?.observation?.health).toBe("starting");
  expect(inspectCalls).toEqual([[id], [id]]);
});

test("a health event rechecks its ID even when ps omits health and a second event arrives mid-inspect", async () => {
  dockerAvailable = true;
  const web = "a".repeat(64);
  const peer = "b".repeat(64);
  currentIds = [web, peer];
  const inspectCache = createRuntimeInspectCache();
  const refresh = async () => {
    const result = await readRuntimeProjects({
      includeGlobal: true,
      inspectCache,
      forceInspect: false,
    });
    return result.runtime[0]?.services.get(`service-${web}`)?.containers[0]
      ?.observation?.health;
  };
  expect(await refresh()).toBe("healthy");
  inspectCache.pendingHealth.add(web);
  onInspect = () => {
    onInspect = undefined;
    inspectCache.pendingHealth.add(web);
  };
  expect(await refresh()).toBe("healthy");
  inspectHealth.set(web, "unhealthy");
  expect(await refresh()).toBe("unhealthy");
  inspectHealth.set(web, "healthy");
  expect(await refresh()).toBe("healthy");
  expect(await refresh()).toBeUndefined();
  expect(inspectCalls).toEqual([[web, peer], [web], [web], [web]]);
  inspectCache.pendingHealth.add(web);
  currentIds = [peer];
  await refresh();
  expect(inspectCache.pendingHealth.size).toBe(0);
  expect(inspectCache.entries.has(web)).toBe(false);
});

test("a partial first inspect keeps ps labels but cannot prove running, even without HealthStatus", async () => {
  dockerAvailable = true;
  const first = "aaaaaaaaaaaa";
  const web = "bbbbbbbbbbbb";
  currentIds = [first, web];
  inspectHealth.set(first, "starting");
  const inspectCache = createRuntimeInspectCache();
  const { buildProjectViews } = await import("../src/lib/project-views.ts");
  const read = async (cached = true) => {
    const result = await readRuntimeProjects({
      includeGlobal: true,
      ...(cached ? { inspectCache, forceInspect: false } : {}),
    });
    const [view] = await buildProjectViews({
      registryProjects: [],
      runtime: result.runtime,
      runtimeOk: result.ok,
      filter: null,
      includeUnregistered: true,
    });
    return view?.observation?.services.find(
      (row) => row.name === `service-${web}`
    );
  };
  inspectExitCode = 1;
  for (const cached of [false, true]) {
    expect(await read(cached)).toMatchObject({
      state: "unknown",
      ready: null,
      health: null,
    });
  }
  listedHealth.set(web, "starting");
  expect((await read())?.state).toBe("unknown");
  expect(inspectCache.entries.has(web)).toBe(false);
  listedHealth.delete(web);
  expect((await read())?.state).toBe("unknown");
  inspectExitCode = 0;
  for (const malformed of ["none", "STARTING", "unknown", ""]) {
    inspectHealth.set(web, malformed);
    expect(await read()).toMatchObject({
      state: "unknown",
      ready: null,
      health: null,
    });
  }
  inspectHealth.set(web, "healthy");
  expect(await read()).toMatchObject({ state: "running", health: "healthy" });
  expect(inspectCache.pendingHealth.size).toBe(0);
});

test("an incomplete health recheck cannot promote a starting service to running", async () => {
  dockerAvailable = true;
  const first = "aaaaaaaaaaaa";
  const web = "bbbbbbbbbbbb";
  currentIds = [first, web];
  const inspectCache = createRuntimeInspectCache();
  const { buildProjectViews } = await import("../src/lib/project-views.ts");
  const refresh = async () => {
    const result = await readRuntimeProjects({
      includeGlobal: true,
      inspectCache,
      forceInspect: false,
    });
    const [view] = await buildProjectViews({
      registryProjects: [],
      runtime: result.runtime,
      runtimeOk: result.ok,
      filter: null,
      includeUnregistered: true,
    });
    return {
      container: result.runtime[0]?.services.get(`service-${web}`)
        ?.containers[0],
      service: view?.observation?.services.find(
        (s) => s.name === `service-${web}`
      ),
      state: view?.observation?.state,
    };
  };

  inspectHealth.set(first, "starting");
  inspectHealth.set(web, "starting");
  expect((await refresh()).service?.state).toBe("starting");
  inspectExitCode = 1; // Only the first requested container returns evidence.
  for (const listed of ["", "", "unhealthy"]) {
    listedHealth.set(web, listed);
    const missing = await refresh();
    expect(missing.container?.state).toBe("running");
    expect(missing.container?.image).toBe(`image:${web}`);
    expect(missing.container?.observation).toBeNull();
    expect(missing.service).toMatchObject({
      state: "unknown",
      health: null,
      ready: null,
      started_at: null,
    });
    expect(missing.state).toBe("unknown");
  }
  inspectExitCode = 0;
  listedHealth.set(web, "healthy");
  inspectHealth.set(web, "healthy");
  inspectHealth.set(first, "healthy");
  const recovered = await refresh();
  expect(recovered.service?.health).toBe("healthy");
  expect(recovered.state).toBe("running");
  expect(inspectCalls).toEqual(Array.from({ length: 5 }, () => [first, web]));
});
