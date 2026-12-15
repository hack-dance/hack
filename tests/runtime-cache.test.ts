import { afterAll, beforeAll, beforeEach, expect, test } from "bun:test";

import { HACK_PROJECT_DIR_PRIMARY } from "../src/constants.ts";
import type { ProjectMeta } from "../src/lib/project-meta.ts";
import {
  type ProjectView,
  serializeProjectSummary,
  serializeProjectView,
} from "../src/lib/project-views.ts";
import type { RegisteredProject } from "../src/lib/projects-registry.ts";
import {
  type AutostartGlobal,
  getDefaultAutostartGlobal,
} from "../src/lib/projects-registry.ts";
import type { RuntimeProject } from "../src/lib/runtime-projects.ts";
import { registerScopedModuleMock } from "./helpers/scoped-module-mock.ts";

const runtimeQueue: Array<{
  readonly ok: boolean;
  readonly runtime: readonly RuntimeProject[];
  readonly error: string | null;
  readonly checkedAtMs: number;
}> = [];
const identityQueue: Array<
  | {
      readonly ok: true;
      readonly identity: {
        readonly dockerHost: string | null;
        readonly socketPath: string | null;
        readonly socketInode: number | null;
        readonly engineId: string | null;
        readonly engineName: string | null;
        readonly engineVersion: string | null;
      };
    }
  | { readonly ok: false; readonly error: string }
> = [];
const autoRegisterCalls: RuntimeProject[][] = [];
const runtimeReadCalls: Array<{
  readonly forceInspect?: boolean;
  readonly includeGlobal: boolean;
  readonly inspectCache?: { readonly pendingHealth: Set<string> };
}> = [];
let runtimeReadOverride: (() => Promise<(typeof runtimeQueue)[number]>) | null =
  null;
let autoRegisterError: Error | null = null;

const runtimeProjectsMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/runtime-projects.ts",
  overrides: {
    readRuntimeProjects: async (opts: {
      readonly forceInspect?: boolean;
      readonly includeGlobal: boolean;
    }) => {
      runtimeReadCalls.push(opts);
      if (runtimeReadOverride) {
        return await runtimeReadOverride();
      }
      return (
        runtimeQueue.shift() ?? {
          ok: true,
          runtime: [],
          error: null,
          checkedAtMs: Date.now(),
        }
      );
    },
    createRuntimeInspectCache: () => ({
      entries: new Map(),
      pendingHealth: new Set(),
      diagnostics: {
        inspectCalls: 0,
        inspectIds: 0,
        cacheHits: 0,
        cacheMisses: 0,
        fullRefreshes: 0,
      },
    }),
    getRuntimeInspectCacheDiagnostics: () => ({
      inspectCalls: 0,
      inspectIds: 0,
      cacheHits: 0,
      cacheMisses: 0,
      fullRefreshes: 0,
    }),
    autoRegisterRuntimeHackProjects: async (opts: {
      readonly runtime: RuntimeProject[];
    }) => {
      if (autoRegisterError) {
        const error = autoRegisterError;
        autoRegisterError = null;
        throw error;
      }
      autoRegisterCalls.push(opts.runtime);
    },
    filterRuntimeProjects: (opts: {
      readonly runtime: readonly RuntimeProject[];
      readonly includeGlobal: boolean;
    }) =>
      opts.includeGlobal
        ? opts.runtime
        : opts.runtime.filter((project) => !project.isGlobal),
  },
});

const runtimeHealthMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/daemon/runtime-health.ts",
  overrides: {
    readRuntimeIdentity: async () =>
      identityQueue.shift() ?? {
        ok: true,
        identity: {
          dockerHost: null,
          socketPath: null,
          socketInode: null,
          engineId: "default",
          engineName: null,
          engineVersion: null,
        },
      },
    buildRuntimeFingerprint: (opts: {
      readonly identity: { readonly engineId: string | null };
    }) => opts.identity.engineId ?? "unknown",
  },
});

const { createRuntimeCache } = await import("../src/daemon/runtime-cache.ts");

beforeAll(() => {
  runtimeProjectsMock.activate();
  runtimeHealthMock.activate();
});

beforeEach(() => {
  runtimeQueue.length = 0;
  identityQueue.length = 0;
  autoRegisterCalls.length = 0;
  runtimeReadCalls.length = 0;
  runtimeReadOverride = null;
  autoRegisterError = null;
});

afterAll(() => {
  runtimeProjectsMock.deactivate();
  runtimeHealthMock.deactivate();
});

test("coalesced health events retain each distinct inspection target", async () => {
  const cache = createRuntimeCache({});
  const first = "a".repeat(64);
  const second = "b".repeat(64);
  cache.noteHealthChange(first);
  cache.noteHealthChange(second);
  cache.noteHealthChange(first);
  await cache.refresh({ reason: "event", forceInspect: false });
  expect(runtimeReadCalls[0]?.forceInspect).toBe(false);
  expect(runtimeReadCalls[0]?.inspectCache?.pendingHealth).toEqual(
    new Set([first, second])
  );
});

test("runtime cache refresh records healthy snapshot", async () => {
  const runtime: RuntimeProject[] = [
    {
      project: "alpha",
      workingDir: null,
      services: new Map([
        [
          "app",
          {
            service: "app",
            containers: [
              {
                id: "alpha-app-1",
                project: "alpha",
                service: "app",
                state: "running",
                status: "Up 10 seconds",
                name: "alpha-app-1",
                ports: "",
                workingDir: "/tmp/alpha/.hack",
                image: "imbios/bun-node:latest",
                labels: null,
                mounts: [],
                networks: [],
              },
            ],
          },
        ],
      ]),
      isGlobal: false,
    },
  ];
  runtimeQueue.push({
    ok: true,
    runtime,
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-a",
      engineName: null,
      engineVersion: null,
    },
  });

  const cache = createRuntimeCache({});
  await cache.refresh({ reason: "test" });

  const snapshot = cache.getSnapshot();
  expect(snapshot?.runtime).toEqual(runtime);
  expect(snapshot?.health.ok).toBe(true);
  expect(snapshot?.health.error).toBe(null);
  expect(autoRegisterCalls.length).toBe(1);
});

test("getProjectsPayload keeps working when resolveProjectMeta fails for one project", async () => {
  const createdAt = new Date().toISOString();

  const projects: RegisteredProject[] = [
    {
      id: "ok",
      name: "ok",
      repoRoot: "/tmp/ok",
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      projectDir: "/tmp/ok/.hack",
      createdAt,
    },
    {
      id: "bad",
      name: "bad",
      repoRoot: "/tmp/bad",
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      projectDir: "/tmp/bad/.hack",
      createdAt,
    },
    {
      id: "native",
      name: "native",
      repoRoot: "/tmp/native",
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      projectDir: "/tmp/native/.hack",
      createdAt,
    },
    {
      id: "native-format",
      name: "native-format",
      repoRoot: "/tmp/native-format",
      projectDirName: HACK_PROJECT_DIR_PRIMARY,
      projectDir: "/tmp/native-format/.hack",
      createdAt,
    },
  ];

  const makeView = (name: string): ProjectView => ({
    name,
    devHost: null,
    repoRoot: null,
    projectDir: null,
    definedServices: null,
    extensionsEnabled: null,
    features: null,
    serviceHosts: null,
    runtimeConfigured: null,
    runtimeStatus: "unknown",
    runtime: null,
    branchRuntime: [],
    sessions: [],
    lifecycle: null,
    ownership: null,
    worktrees: null,
    kind: "registered",
    status: "unknown",
  });

  const metaCalls: string[] = [];
  const blocked: ProjectView = {
    ...makeView("native"),
    status: "unavailable",
    runtimeStatus: "unavailable",
    inputDiagnostic: {
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: "Native project is not supported yet.",
    },
  };
  // HACK-3022: a readable native-format project is listed with its state and
  // no refusal; metadata (read from Compose-format files) is still skipped.
  const nativeFormat: ProjectView = {
    ...makeView("native-format"),
    projectFormat: "native",
    definedServices: ["web"],
    status: "running",
    runtimeStatus: "running",
  };
  const cache = createRuntimeCache({
    deps: {
      readProjectsRegistry: async () => ({ version: 1, projects }),
      buildProjectViews: async () => [
        makeView("ok"),
        makeView("bad"),
        blocked,
        nativeFormat,
      ],
      serializeProjectView: (view) => ({ name: view.name, kind: view.kind }),
      resolveProjectMeta: async (opts) => {
        metaCalls.push(opts.projectName);
        if (opts.projectName === "bad") {
          throw new Error("boom");
        }
        const meta: ProjectMeta = {
          git: {
            isRepo: false,
            head: null,
            branch: null,
            detached: null,
            dirty: null,
            localBranchCount: null,
            worktrees: null,
            error: null,
          },
          hackBranches: { path: "", parseError: null, branches: [] },
          env: {
            contractPath: "",
            contractExists: false,
            contractParseError: null,
            vars: [],
            missingRequired: [],
          },
          sessions: { sessions: [] },
          composeBuild: { services: [] },
          ownership: null,
          configError: null,
        };
        return meta;
      },
    },
  });

  await cache.refresh({ reason: "test" });

  const payload = await cache.getProjectsPayload({
    filter: null,
    includeGlobal: true,
    includeUnregistered: true,
    includeMeta: true,
  });

  expect(payload.projects.length).toBe(4);
  expect(payload.projects[0]).toMatchObject({
    name: "ok",
    meta: {
      git: {
        isRepo: false,
        head: null,
        branch: null,
        detached: null,
        dirty: null,
        localBranchCount: null,
        worktrees: null,
        error: null,
      },
      hackBranches: { path: "", parseError: null, branches: [] },
      env: {
        contractPath: "",
        contractExists: false,
        contractParseError: null,
        vars: [],
        missingRequired: [],
      },
      sessions: { sessions: [] },
      composeBuild: { services: [] },
    },
  });
  expect(payload.projects[1]).toMatchObject({
    name: "bad",
    meta: null,
  });
  expect(payload.projects[2]).toMatchObject({ name: "native", meta: null });
  expect(payload.projects[3]).toMatchObject({
    name: "native-format",
    meta: null,
  });
  expect(metaCalls).toEqual(["ok", "bad"]);
});

test("runtime cache retains last runtime on failure", async () => {
  const runtime: RuntimeProject[] = [
    {
      project: "alpha",
      workingDir: null,
      services: new Map(),
      isGlobal: false,
    },
  ];
  runtimeQueue.push({
    ok: true,
    runtime,
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-a",
      engineName: null,
      engineVersion: null,
    },
  });
  runtimeQueue.push({
    ok: false,
    runtime: [],
    error: "docker down",
    checkedAtMs: Date.now(),
  });

  const cache = createRuntimeCache({});
  await cache.refresh({ reason: "prime" });
  await cache.refresh({ reason: "fail" });

  const snapshot = cache.getSnapshot();
  expect(snapshot?.runtime).toEqual(runtime);
  expect(snapshot?.health.ok).toBe(false);
  expect(snapshot?.health.error).toBe("docker down");
});

test("runtime cache detects runtime resets via fingerprint", async () => {
  const runtime: RuntimeProject[] = [
    {
      project: "alpha",
      workingDir: null,
      services: new Map(),
      isGlobal: false,
    },
  ];
  runtimeQueue.push({
    ok: true,
    runtime,
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-a",
      engineName: null,
      engineVersion: null,
    },
  });
  runtimeQueue.push({
    ok: true,
    runtime,
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-b",
      engineName: null,
      engineVersion: null,
    },
  });
  runtimeQueue.push({
    ok: true,
    runtime,
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-b",
      engineName: "docker-desktop",
      engineVersion: "27.0.0",
    },
  });

  const cache = createRuntimeCache({});
  await cache.refresh({ reason: "prime" });
  await cache.refresh({ reason: "reset" });

  const snapshot = cache.getSnapshot();
  expect(snapshot?.health.resetCount).toBe(1);
  expect(snapshot?.health.lastResetAtMs).not.toBeNull();
  expect(snapshot?.health.lastResetSummary).toContain("engine id");
  expect(snapshot?.health.lastResetChanges).toEqual(["engine_id"]);
  expect(snapshot?.health.lastRepairAction).toBe("refresh_runtime_snapshot");
  expect(snapshot?.health.lastRepairOutcome).toBe("stabilized");
  expect(snapshot?.health.nextStep).toBe(null);
  expect(autoRegisterCalls.length).toBe(3);
});

test("runtime cache gives a clear next step when reset repair cannot restore prior runtime", async () => {
  const runtime: RuntimeProject[] = [
    {
      project: "alpha",
      workingDir: null,
      services: new Map([
        [
          "app",
          {
            service: "app",
            containers: [
              {
                id: "alpha-app-1",
                project: "alpha",
                service: "app",
                state: "running",
                status: "Up 10 seconds",
                name: "alpha-app-1",
                ports: "",
                workingDir: "/tmp/alpha/.hack",
                image: "imbios/bun-node:latest",
                labels: null,
                mounts: [],
                networks: [],
              },
            ],
          },
        ],
      ]),
      isGlobal: false,
    },
  ];
  runtimeQueue.push({
    ok: true,
    runtime,
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-a",
      engineName: null,
      engineVersion: null,
    },
  });
  runtimeQueue.push({
    ok: true,
    runtime: [],
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-b",
      engineName: null,
      engineVersion: null,
    },
  });
  runtimeQueue.push({
    ok: true,
    runtime: [],
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-b",
      engineName: null,
      engineVersion: null,
    },
  });

  const cache = createRuntimeCache({});
  await cache.refresh({ reason: "prime" });
  await cache.refresh({ reason: "reset" });

  const snapshot = cache.getSnapshot();
  expect(snapshot?.health.lastRepairOutcome).toBe("manual_action_required");
  expect(snapshot?.health.nextStep).toContain("hack up");
});

test("getPsPayload matches normalized compose project names", async () => {
  const runtime: RuntimeProject[] = [
    {
      project: "sampledotted",
      workingDir: "/tmp/sample-dotted/.hack",
      services: new Map([
        [
          "app",
          {
            service: "app",
            containers: [
              {
                id: "container-app",
                project: "sampledotted",
                service: "app",
                state: "running",
                status: "Up 3 minutes",
                name: "sampledotted-app-1",
                ports: "3000/tcp",
                workingDir: "/tmp/sample-dotted/.hack",
                image: "imbios/bun-node:latest",
                labels: null,
                mounts: [],
                networks: [],
              },
            ],
          },
        ],
      ]),
      isGlobal: false,
    },
  ];
  runtimeQueue.push({
    ok: true,
    runtime,
    error: null,
    checkedAtMs: Date.now(),
  });
  identityQueue.push({
    ok: true,
    identity: {
      dockerHost: null,
      socketPath: null,
      socketInode: null,
      engineId: "engine-a",
      engineName: null,
      engineVersion: null,
    },
  });

  const cache = createRuntimeCache({});
  await cache.refresh({ reason: "ps" });

  const payload = cache.getPsPayload({
    composeProject: "sample.dotted",
    project: "sample.dotted",
    branch: null,
  });
  expect(payload.items).toEqual([
    {
      Service: "app",
      Name: "sampledotted-app-1",
      Status: "Up 3 minutes",
      Ports: "3000/tcp",
    },
  ]);
});

test("runtime cache coalesces concurrent refreshes and preserves forced reconciliation", async () => {
  let releaseFirstRead = (): void => {};
  const firstReadGate = new Promise<void>((resolve) => {
    releaseFirstRead = resolve;
  });
  let releaseSecondRead = (): void => {};
  const secondReadGate = new Promise<void>((resolve) => {
    releaseSecondRead = resolve;
  });
  let readCount = 0;
  runtimeReadOverride = async () => {
    readCount += 1;
    if (readCount === 1) {
      await firstReadGate;
    } else if (readCount === 2) {
      await secondReadGate;
    }
    return {
      ok: true,
      runtime: [],
      error: null,
      checkedAtMs: Date.now(),
    };
  };

  const cache = createRuntimeCache({});
  const first = cache.refresh({ reason: "event", forceInspect: false });
  await waitFor({ predicate: () => readCount === 1 });
  const followers = Array.from({ length: 100 }, () =>
    cache.refresh({ reason: "event", forceInspect: false })
  );
  const forcedFollower = cache.refresh({
    reason: "interval",
    forceInspect: true,
  });
  let forcedFollowerSettled = false;
  void forcedFollower.finally(() => {
    forcedFollowerSettled = true;
  });
  releaseFirstRead();
  await waitFor({ predicate: () => readCount === 2 });
  await Bun.sleep(0);

  expect(forcedFollowerSettled).toBe(false);
  releaseSecondRead();
  await forcedFollower;
  await Promise.all([first, ...followers]);

  expect(readCount).toBe(2);
  expect(runtimeReadCalls.map((call) => call.forceInspect)).toEqual([
    false,
    true,
  ]);
});

test("runtime cache reports queued refresh failures to coalesced callers", async () => {
  let releaseFirstRead = (): void => {};
  const firstReadGate = new Promise<void>((resolve) => {
    releaseFirstRead = resolve;
  });
  let readCount = 0;
  runtimeReadOverride = async () => {
    readCount += 1;
    if (readCount === 1) {
      await firstReadGate;
      return {
        ok: true,
        runtime: [],
        error: null,
        checkedAtMs: Date.now(),
      };
    }
    throw new Error("forced refresh failed");
  };

  const cache = createRuntimeCache({});
  const first = cache.refresh({ reason: "event", forceInspect: false });
  await waitFor({ predicate: () => readCount === 1 });
  const forcedFollower = cache.refresh({
    reason: "interval",
    forceInspect: true,
  });
  releaseFirstRead();
  const [firstResult, followerResult] = await Promise.allSettled([
    first,
    forcedFollower,
  ]);

  expect(firstResult.status).toBe("rejected");
  if (
    followerResult.status !== "rejected" ||
    !(followerResult.reason instanceof Error)
  ) {
    throw new Error(
      "Expected the coalesced caller to receive the refresh error"
    );
  }
  expect(followerResult.reason.message).toBe("forced refresh failed");
  expect(runtimeReadCalls.map((call) => call.forceInspect)).toEqual([
    false,
    true,
  ]);
});

test("runtime cache clears an unsuccessful refresh task", async () => {
  autoRegisterError = new Error("registration failed");
  const cache = createRuntimeCache({});

  await expect(cache.refresh({ reason: "first" })).rejects.toThrow(
    "registration failed"
  );
  expect(cache.getDiagnostics().refreshInFlight).toBe(false);
  await cache.refresh({ reason: "retry" });

  expect(runtimeReadCalls).toHaveLength(2);
  expect(cache.getSnapshot()?.health.ok).toBe(true);
});

async function waitFor(opts: {
  readonly predicate: () => boolean;
  readonly timeoutMs?: number;
}): Promise<void> {
  const timeoutMs = opts.timeoutMs ?? 500;
  const startedAtMs = Date.now();
  while (!opts.predicate()) {
    if (Date.now() - startedAtMs > timeoutMs) {
      throw new Error(`Timed out after ${timeoutMs}ms`);
    }
    await Bun.sleep(1);
  }
}

test("summary payload keeps project identity and omits detailed runtime payloads", async () => {
  const view: ProjectView = {
    name: "summary-fixture",
    devHost: "fixture.hack",
    repoRoot: "/fixture",
    projectDir: "/fixture/.hack",
    definedServices: ["web"],
    extensionsEnabled: null,
    features: null,
    serviceHosts: null,
    runtimeConfigured: true,
    runtimeStatus: "stopped",
    runtime: null,
    branchRuntime: [],
    sessions: [],
    lifecycle: null,
    ownership: null,
    worktrees: null,
    kind: "registered",
    status: "stopped",
  };
  const cache = createRuntimeCache({
    deps: {
      readProjectsRegistry: async () => ({ version: 1, projects: [] }),
      buildProjectViews: async () => [view],
      serializeProjectView: () => {
        throw new Error("full serializer must not run for summary");
      },
    },
  });
  const payload = await cache.getProjectsPayload({
    filter: null,
    includeGlobal: false,
    includeUnregistered: false,
    includeMeta: false,
    summary: true,
    profile: true,
  });
  expect(payload.detail_level).toBe("summary");
  expect(payload.projects[0]).toMatchObject({
    name: "summary-fixture",
    defined_service_count: 1,
    container_count: 0,
    running_container_count: 0,
  });
  expect(payload.projects[0]).not.toHaveProperty("runtime");
  expect(payload.projects[0]).not.toHaveProperty("lifecycle");
  expect(payload.profiling?.source).toBe("daemon");
  expect(cache.getDiagnostics().lastRefreshPhasesMs).toHaveProperty(
    "auto_register_ms"
  );
});

test("daemon full and summary preserve the shared backend/service observation", async () => {
  const observation = {
    backend: "native",
    state: "running",
    state_reason: null,
    started_at: null,
    services: [
      {
        name: "api",
        state: "running",
        ready: true,
        completed: null,
        health: "healthy",
        exit_code: null,
        started_at: null,
      },
    ],
  } as const;
  const view: ProjectView = {
    name: "native-fixture",
    devHost: null,
    repoRoot: "/fixture",
    projectDir: "/fixture/.hack",
    definedServices: ["api"],
    extensionsEnabled: null,
    features: null,
    serviceHosts: null,
    runtimeConfigured: true,
    runtimeStatus: "unknown",
    runtime: null,
    branchRuntime: [],
    sessions: [],
    lifecycle: null,
    ownership: null,
    worktrees: null,
    kind: "registered",
    status: "unknown",
    observation,
  };
  const cache = createRuntimeCache({
    deps: {
      readProjectsRegistry: async () => ({ version: 1, projects: [] }),
      buildProjectViews: async (opts) => {
        expect(opts.observeNative).toBe(true);
        return [view];
      },
    },
  });
  for (const summary of [false, true]) {
    const payload = await cache.getProjectsPayload({
      filter: null,
      includeGlobal: false,
      includeUnregistered: false,
      includeMeta: false,
      summary,
    });
    const cli = summary
      ? serializeProjectSummary(view)
      : serializeProjectView(view);
    expect(payload.projects[0]).toEqual(cli);
    expect(payload.projects[0]).toMatchObject(observation);
  }
});

test("an event refresh retains known job completion and publishes a subsequent crash", async () => {
  function runtime(code: number): RuntimeProject {
    const member = (service: string, state: string) => ({
      id: service,
      project: "event-fixture",
      service,
      state,
      status: state,
      name: service,
      ports: "",
      workingDir: "/fixture/.hack",
      image: null,
      labels: null,
      mounts: [],
      networks: [],
      observation: {
        state,
        health: null,
        exitCode: state === "exited" ? code : null,
        startedAt: null,
      },
    });
    return {
      project: "event-fixture",
      workingDir: "/fixture/.hack",
      isGlobal: false,
      services: new Map([
        ["api", { service: "api", containers: [member("api", "running")] }],
        ["task", { service: "task", containers: [member("task", "exited")] }],
      ]),
    };
  }
  const cache = createRuntimeCache({
    deps: {
      readProjectsRegistry: async () => ({ version: 1, projects: [] }),
      buildProjectViews: async (opts) => [
        {
          name: "event-fixture",
          devHost: null,
          repoRoot: "/fixture",
          projectDir: "/fixture/.hack",
          definedServices: ["api", "task"],
          serviceReadiness: { api: "started", task: "completed" },
          extensionsEnabled: null,
          features: null,
          serviceHosts: null,
          runtimeConfigured: true,
          runtimeStatus: opts.runtimeOk ? "running" : "unknown",
          runtime: opts.runtime[0] ?? null,
          branchRuntime: [],
          sessions: [],
          lifecycle: null,
          ownership: null,
          worktrees: null,
          kind: "registered",
          status: "running",
        },
      ],
    },
  });
  for (const [index, code] of [0, 0, 2].entries()) {
    runtimeQueue.push({
      ok: true,
      runtime: [runtime(code)],
      error: null,
      checkedAtMs: Date.now(),
    });
    await cache.refresh({ reason: "docker-event", forceInspect: index === 0 });
    const payload = await cache.getProjectsPayload({
      filter: null,
      includeGlobal: false,
      includeUnregistered: false,
      includeMeta: false,
    });
    expect(payload.projects[0]?.state).toBe(
      code === 0 ? "running" : "degraded"
    );
    expect(payload.projects[0]?.services).toMatchObject([
      { name: "api" },
      { name: "task", completed: code === 0, exit_code: code },
    ]);
  }
  expect(runtimeReadCalls.map((call) => call.forceInspect)).toEqual([
    true,
    false,
    false,
  ]);
});

test("project polling observes fresh autostart progress without a runtime refresh", async () => {
  const project: RegisteredProject = {
    id: "example-id",
    name: "example",
    repoRoot: "/example/project",
    projectDir: "/example/project/.hack",
    projectDirName: ".hack",
    createdAt: "2026-01-01T00:00:00Z",
    autostart: {
      branch: null,
      paused: false,
      lastResult: null,
      lastAttemptBootId: "private-boot-id",
    },
  };
  let global: AutostartGlobal = {
    ...getDefaultAutostartGlobal(),
    loginRun: {
      runId: "private-run-id",
      bootId: "private-boot-id",
      inProgress: true,
      waitingForEngine: false,
      startedAt: "2026-01-01T00:00:00Z",
      pending: [project.id],
      started: [],
      failed: [],
    },
  };
  let ready = true;
  const view: ProjectView = {
    projectId: project.id,
    name: project.name,
    devHost: null,
    repoRoot: project.repoRoot,
    projectDir: project.projectDir,
    ownership: null,
    definedServices: [],
    extensionsEnabled: null,
    features: null,
    serviceHosts: null,
    runtimeConfigured: true,
    runtimeStatus: "stopped",
    runtime: null,
    branchRuntime: [],
    sessions: [],
    lifecycle: null,
    worktrees: null,
    kind: "registered",
    status: "stopped",
  };
  const cache = createRuntimeCache({
    deps: {
      readProjectsRegistry: async () => ({
        version: 1,
        projects: [project],
        autostartGlobal: global,
      }),
      readAutostartServiceReady: async () => ready,
      buildProjectViews: async () => [view],
    },
  });
  const options = {
    filter: null,
    includeGlobal: false,
    includeUnregistered: false,
    includeMeta: false,
  };
  const first = await cache.getProjectsPayload(options);
  expect(first.projects[0]?.autostart).toMatchObject({
    enabled: true,
    state: "starting",
  });
  expect(first.autostart_global).toMatchObject({
    service_ready: true,
    login_run: { in_progress: true, pending: [project.id] },
  });
  const runtimeReads = runtimeReadCalls.length;
  global = {
    paused: true,
    loginRun: {
      ...global.loginRun,
      inProgress: false,
      pending: [],
      started: [project.id],
    },
  };
  ready = false;
  const second = await cache.getProjectsPayload({ ...options, summary: true });
  expect(runtimeReadCalls.length).toBe(runtimeReads);
  expect(second.projects[0]?.autostart).toMatchObject({
    enabled: true,
    state: "paused",
    paused_reason: null,
  });
  expect(second.autostart_global).toMatchObject({
    paused: true,
    service_ready: false,
    login_run: { in_progress: false, pending: [], started: [project.id] },
  });
  expect(JSON.stringify(second)).not.toContain("private-");
});

test("nextRefresh wakes on a completed refresh, its deadline or an abort", async () => {
  const cache = createRuntimeCache({});
  const never = new AbortController().signal;

  let woke = false;
  const before = cache.refreshGeneration();
  const waiting = cache
    .nextRefresh({
      after: before,
      signal: never,
      deadlineMs: Date.now() + 60_000,
    })
    .then(() => {
      woke = true;
    });
  await Bun.sleep(5);
  expect(woke).toBe(false);
  await cache.refresh({ reason: "test" });
  await waiting;
  expect(woke).toBe(true);
  expect(cache.refreshGeneration()).toBe(before + 1);

  // A refresh already newer than `after` resolves at once.
  const quick = Date.now();
  await cache.nextRefresh({
    after: before,
    signal: never,
    deadlineMs: Date.now() + 60_000,
  });
  expect(Date.now() - quick).toBeLessThan(1000);

  const started = Date.now();
  await cache.nextRefresh({
    after: cache.refreshGeneration(),
    signal: never,
    deadlineMs: Date.now() + 20,
  });
  expect(Date.now() - started).toBeLessThan(5000);

  const controller = new AbortController();
  const aborted = cache.nextRefresh({
    after: cache.refreshGeneration(),
    signal: controller.signal,
    deadlineMs: Date.now() + 60_000,
  });
  controller.abort();
  await aborted;
  const already = new AbortController();
  already.abort();
  await cache.nextRefresh({
    after: cache.refreshGeneration(),
    signal: already.signal,
    deadlineMs: Date.now() + 60_000,
  });
});
