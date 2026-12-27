import { afterEach, expect, test } from "bun:test";
import { randomUUID } from "node:crypto";
import {
  link,
  lstat,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rename,
  rm,
  symlink,
} from "node:fs/promises";
import { join } from "node:path";
import { Writable } from "node:stream";
import { nativeProjectDown } from "../src/backends/native-project-down.ts";
import { nativeProjectExec } from "../src/backends/native-project-exec.ts";
import { beginNativeProjectFinalization } from "../src/backends/native-project-finalization.ts";
import {
  followNativeProjectLogs,
  nativeProjectAllLogs,
  nativeProjectLogServices,
  nativeProjectLogs,
  nativeProjectPs,
} from "../src/backends/native-project-observe.ts";
import { nativeRestartWasDetached } from "../src/backends/native-project-restart.ts";
import {
  loadNativeProjectRun,
  nativeRestartOperationLock,
  saveNativeProjectRun,
} from "../src/backends/native-project-run.ts";
import {
  type NativeProjectStartOptions,
  startNativeProject,
} from "../src/backends/native-project-start.ts";
import type { invokeNativeRuntime } from "../src/backends/native-runtime-client.ts";
import { errorResultFromUnknown } from "../src/lib/cli-result.ts";
import {
  mkdirOwnedFixture,
  writeOwnedFixture,
} from "./helpers/owned-fixture.ts";

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

const canary = "synthetic-private-value";
const planId = "b".repeat(64);

async function fixture(build?: {
  readonly spec: unknown;
  readonly probe: unknown;
  readonly second?: unknown;
  readonly inactive?: boolean;
}) {
  const root = await realpath(await mkdtemp("/tmp/hdv-"));
  roots.push(root);
  const projectRoot = join(root, "checkout"),
    projectDir = join(projectRoot, ".hack");
  const runtime = {
    binary: join(root, "hack-native"),
    home: join(root, "native"),
  };
  await mkdirOwnedFixture(projectDir, true);
  await mkdirOwnedFixture(runtime.home);
  const scope = {
    projectRoot,
    projectDir,
    nativeHome: runtime.home,
    branch: null,
  };
  const composeFile = join(projectDir, "docker-compose.yml");
  await writeOwnedFixture(
    composeFile,
    "services:\n  web:\n    image: example\n"
  );
  const calls: string[] = [];
  const buildInputs: unknown[] = [];
  const normalized: string[] = [];
  const feeds: Uint8Array[] = [];
  const state = {
    boot: null as string | null,
    routed: false,
    eligible: true,
    fail: "",
    changed: false,
    exit: false,
    downReply: {} as { killTimeouts?: unknown; completed?: readonly string[] },
  };
  const invoke: typeof invokeNativeRuntime = async (request) => {
    const [engine, kind, action] = request.args;
    if (engine !== "direct-vmm" || kind !== "project" || !action) {
      throw new Error("unexpected pool dispatch");
    }
    expect(request.args.join(" ")).not.toContain(canary);
    if (!request.privateInput) {
      throw new Error("missing private delivery");
    }
    feeds.push(request.privateInput);
    calls.push(action);
    const payload = JSON.parse(new TextDecoder().decode(request.privateInput));
    expect(payload.scope.project).toBe(projectRoot);
    expect(payload.scope.namespace).toBe("a".repeat(64));
    expect(payload.scope.run).toMatch(/^[a-f0-9]{32}$/);
    if (state.fail === action) {
      throw new Error("operation failed");
    }
    if (build && payload.input) {
      buildInputs.push(payload.input.builds);
      if (action === "check" && !build.inactive) {
        return payload.input.builds
          ? (build.second ?? { eligible: true })
          : build.probe;
      }
    }
    if (action === "check") {
      return { eligible: state.eligible };
    }
    if (action === "enroll") {
      return { enrolled: true };
    }
    if (action === "up" && !state.boot) {
      expect(payload.input.environment.web.EXAMPLE).toBe(canary);
      expect(payload.input.shared_source).toBe(true);
      state.boot = randomUUID();
    }
    if (action === "exec") {
      expect(payload.argv).toEqual(["echo", canary]);
      expect(payload.boot).toBe(state.boot);
      return {
        service: "web",
        exit_code: 9,
        stdout_bytes: [0, 255, 13],
        stderr_bytes: [],
        truncated: false,
      };
    }
    if (action === "logs") {
      expect(payload.tail).toBe(10);
      return {
        services: [
          {
            service: payload.service,
            stdout: "line\n",
            stderr: "",
            stdout_truncated: true,
            stderr_truncated: false,
            stdout_dropped_bytes: 8,
            stderr_dropped_bytes: 0,
          },
        ],
      };
    }
    if (action === "down") {
      state.boot = null;
    }
    if (action === "restart") {
      expect(payload.boot).toBe(state.boot);
    }
    const live = Boolean(state.boot);
    return {
      phase: live ? "running" : "idle",
      boot: state.changed && live ? randomUUID() : state.boot,
      plan: live ? planId : null,
      running: live,
      ready: live,
      services: ["web"],
      completed: [],
      containers: live
        ? [
            {
              id: "web",
              pid: 50,
              state: state.exit ? "exited" : "running",
              exit_code: state.exit ? 1 : 0,
              memory_current_bytes: 1024,
            },
          ]
        : [],
      forwards: live
        ? [
            {
              service_id: "web",
              host_port: 8200,
              guest_port: 80,
              published: true,
            },
          ]
        : [],
      routes:
        live && state.routed
          ? [{ service: "web", hostname: "web.hack", port: 8200, target: 80 }]
          : [],
      graceful: true,
      ...(action === "down" ? state.downReply : {}),
    };
  };
  const controller = new AbortController();
  const base = { scope, runtime, invoke };
  const opts: NativeProjectStartOptions = {
    scope,
    runtime,
    composeFile,
    sharedSource: true,
    signal: controller.signal,
    before: async () => ({
      cleanup: async () => {
        calls.push("clean");
      },
    }),
    dependencies: {
      directAvailable: async () => true,
      invoke,
      staticReview: async () => undefined,
      prepare: async () => ({
        normalizedComposeJson: JSON.stringify({
          services:
            build && !build.inactive
              ? { web: { build: build.spec } }
              : {
                  web: { image: "example" },
                  ...(build?.inactive
                    ? { tool: { build: build.spec, profiles: ["tools"] } }
                    : {}),
                },
        }),
        originalSha256: "c".repeat(64),
        effectiveEnvName: null,
        environmentFiles: [],
        managedEnvironment: { web: { EXAMPLE: canary } },
        lifecycleHostEnvironment: {},
        serviceNames: ["web"],
      }),
      review: async (opts) => {
        normalized.push(opts.input.normalizedComposeJson);
        return await opts.run({
          namespace: "a".repeat(64),
          planId,
          projectArgs: ["--normalized-file", join(root, "normalized")],
          report: {
            plan: {
              enrollment_compatible: true,
              services: {
                web: {
                  active: true,
                  ...(state.routed
                    ? {
                        routing: { hostnames: ["web.hack"], port: 80 },
                        healthcheck: { native_http: { path: "/" } },
                      }
                    : {}),
                },
              },
            },
          },
        });
      },
    },
  };
  const boot = async () => {
    const ready = Promise.withResolvers<void>();
    const done = startNativeProject({
      ...opts,
      onReady: (_, endpoints) => {
        expect(endpoints).toEqual(["127.0.0.1:8200"]);
        ready.resolve();
      },
    });
    await Promise.race([
      ready.promise,
      done.then(() => {
        throw new Error("start ended before readiness");
      }),
    ]);
    return { done };
  };
  return {
    opts,
    boot,
    base,
    state,
    controller,
    calls,
    feeds,
    buildInputs,
    normalized,
  };
}

const builderProbe = { eligible: false, oci_builds: true };

test("Direct negotiates local builds before enrollment and never delivers a build in argv", async () => {
  for (const spec of ["../api", { context: "../api" }]) {
    const { opts, boot, calls, buildInputs, normalized, controller, feeds } =
      await fixture({ spec, probe: builderProbe });
    const { done } = await boot();
    try {
      await startNativeProject({ ...opts, directRestart: true });
      expect(calls).toEqual(["check", "check", "enroll", "up", "restart"]);
      const map = {
        web: {
          context: "api",
          dockerfile: "Dockerfile",
          target: null,
          args: {},
          policy: "missing",
        },
      };
      expect(buildInputs).toEqual([undefined, map, map, map, map]);
      const expected = JSON.stringify({
        services: { web: { image: `sha256:${"0".repeat(64)}` } },
      });
      expect(normalized).toEqual([expected, expected]);
      expect(feeds.every((bytes) => bytes.every((b) => b === 0))).toBe(true);
    } finally {
      controller.abort();
      await done;
    }
  }
});

test("only a fresh project can select the pool after an explicit compatibility result", async () => {
  for (const setup of [
    { spec: "../api", probe: { eligible: false }, calls: ["check"] },
    {
      spec: "../api",
      probe: builderProbe,
      second: { eligible: false },
      calls: ["check", "check"],
    },
    {
      spec: { context: "../api", args: { COLOR: "blue" } },
      probe: builderProbe,
      calls: [],
    },
  ]) {
    const { opts, calls } = await fixture(setup);
    expect(
      await startNativeProject({ ...opts, requirePoolSetup: async () => 17 })
    ).toBe(17);
    expect(calls).toEqual(setup.calls);
    expect(await loadNativeProjectRun(opts.scope)).toBeNull();
  }
});

test("a malformed builder response or failed check never authorizes another engine", async () => {
  for (const message of [
    { probe: { eligible: true } },
    { probe: { eligible: false, oci_builds: "yes" } },
    { probe: { eligible: false, unknown: true } },
    { probe: builderProbe, second: builderProbe },
    { probe: builderProbe, second: {} },
  ]) {
    const { opts, calls } = await fixture({ spec: "../api", ...message });
    await expect(
      startNativeProject({ ...opts, requirePoolSetup: async () => 17 })
    ).rejects.toThrow();
    expect(calls).toEqual("second" in message ? ["check", "check"] : ["check"]);
    expect(await loadNativeProjectRun(opts.scope)).toBeNull();
  }
});

test("inactive builds remain unchanged and never negotiate an OCI builder", async () => {
  const { boot, calls, normalized, buildInputs, controller } = await fixture({
    spec: "../api",
    probe: builderProbe,
    inactive: true,
  });
  const { done } = await boot();
  try {
    expect(calls).toEqual(["check", "enroll", "up"]);
    expect(buildInputs).toEqual([undefined, undefined, undefined]);
    expect(JSON.parse(normalized[0] ?? "{}").services.tool).toEqual({
      build: "../api",
      profiles: ["tools"],
    });
  } finally {
    controller.abort();
    await done;
  }
});

test("a direct project reopens with the same owner and fresh boot without a pool call", async () => {
  const { opts, base, boot, calls, feeds, controller } = await fixture();
  let previous: Awaited<ReturnType<typeof loadNativeProjectRun>> = null;
  for (let cycle = 0; cycle < 2; cycle++) {
    const { done } = await boot();
    try {
      const run = await loadNativeProjectRun(base.scope);
      expect(run?.direct?.phase).toBe("running");
      if (previous) {
        expect(run?.owner).toBe(previous.owner);
        expect(run?.run).not.toBe(previous.run);
        expect(run?.direct?.boot).not.toBe(previous.direct?.boot);
      }
      previous = run;
      expect((await nativeProjectPs(base)).status).toBe("observed");
      const logs = await nativeProjectLogs({
        ...base,
        follow: false,
        tail: 10,
        service: "web",
      });
      expect(logs).toMatchObject({
        stdout: "line\n",
        truncated: true,
        bytesDropped: 8,
      });
      const exec = await nativeProjectExec({
        ...base,
        service: "web",
        argv: ["echo", canary],
      });
      expect(exec.exitCode).toBe(9);
      expect(Array.from(exec.stdout)).toEqual([0, 255, 13]);
      expect(await startNativeProject({ ...opts, directRestart: true })).toBe(
        0
      );
      expect(await startNativeProject(opts)).toBe(0);
      expect(
        (await nativeProjectDown({ ...base, finalizationTimeoutMs: 1500 }))
          .status
      ).toBe("stopped");
      expect(await done).toBe(0);
      expect((await nativeProjectPs(base)).status).toBe("not_started");
      expect((await nativeProjectDown(base)).status).toBe("not_started");
    } catch (error) {
      controller.abort();
      await done.catch(() => undefined);
      throw error;
    }
  }
  expect(calls.filter((s) => s === "enroll")).toHaveLength(1);
  expect(calls.filter((s) => s === "up")).toHaveLength(4);
  expect(calls.filter((s) => s === "restart")).toHaveLength(2);
  expect(calls.filter((s) => s === "clean")).toHaveLength(2);
  expect(feeds.every((data) => data.every((b) => b === 0))).toBe(true);
}, 15_000);

test.each([
  false,
  true,
])("a routed Direct repeat needs its HTTPS lease before dispatch (restart %s)", async (directRestart) => {
  const { opts, state, calls } = await fixture();
  state.boot = randomUUID();
  state.routed = true;
  const run = {
    run: "d".repeat(32),
    owner: "e".repeat(32),
    namespace: "a".repeat(64),
    planId,
    profiles: [],
    effectiveEnvName: null,
    aws: null,
    direct: { phase: "running", boot: state.boot },
  } as const;
  await saveNativeProjectRun({ ...opts.scope, run });
  const advertised: string[] = [];
  await expect(
    startNativeProject({
      ...opts,
      directRestart,
      https: {
        caddyBinary: join(opts.runtime.home, "caddy"),
        caddySha256: "f".repeat(64),
        httpsPort: 19_443,
      },
      onReady: (_, endpoints) => {
        advertised.push(...endpoints);
      },
    })
  ).rejects.toThrow("HTTPS");
  expect(calls).toEqual([]);
  expect(advertised).toEqual([]);
  expect(await loadNativeProjectRun(opts.scope)).toEqual(run);
});

test("a failed direct boot rolls back without forgetting ownership or switching engines", async () => {
  const { opts, base, state, calls } = await fixture();
  state.fail = "up";
  await expect(startNativeProject(opts)).rejects.toThrow("operation failed");
  expect(calls).toEqual(["check", "enroll", "up", "down", "clean"]);
  expect((await loadNativeProjectRun(base.scope))?.direct?.phase).toBe("idle");
  await expect(
    startNativeProject({ ...opts, targets: ["web"] })
  ).rejects.toThrow();
  expect(calls).toHaveLength(5);
});

const timeout = { service: "web", waitMs: 725 };
test.each([
  { kind: "confirmed", reply: { killTimeouts: [timeout] } },
  { kind: "absent", reply: {} },
  { kind: "empty", reply: { killTimeouts: [] } },
  { kind: "invalid", reply: { killTimeouts: [{ ...timeout, waitMs: 0 }] } },
  {
    kind: "over budget",
    reply: { killTimeouts: [{ ...timeout, waitMs: 45_001 }] },
  },
  {
    kind: "completed",
    reply: { completed: ["web"], killTimeouts: [timeout] },
  },
  { kind: "duplicate", reply: { killTimeouts: [timeout, timeout] } },
  { kind: "foreign", reply: { killTimeouts: [{ ...timeout, service: "db" }] } },
])("Direct down handles $kind timeout evidence once", async (scenario) => {
  const { base, state, boot, controller, calls } = await fixture();
  state.downReply = scenario.reply;
  const { done } = await boot();
  try {
    const result = await nativeProjectDown(base);
    expect(result.status).toBe("stopped");
    if (scenario.kind === "confirmed") {
      expect(result).toMatchObject({ killTimeouts: [timeout] });
    } else {
      expect(result).not.toHaveProperty("killTimeouts");
    }
    expect(await done).toBe(0);
    const idle = await nativeProjectDown(base);
    expect(idle.status).toBe("not_started");
    expect(idle).not.toHaveProperty("killTimeouts");
    expect(calls.filter((action) => action === "down")).toHaveLength(1);
  } finally {
    controller.abort();
    await done.catch(() => undefined);
  }
});

test("a changed direct boot blocks observation and shutdown, and an exited service is degraded", async () => {
  const { base, state, boot, controller, calls } = await fixture();
  const { done } = await boot();
  try {
    state.changed = true;
    await expect(nativeProjectPs(base)).rejects.toThrow();
    await expect(nativeProjectDown(base)).rejects.toThrow();
    expect(calls).not.toContain("down");
    state.changed = false;
    state.exit = true;
    expect((await nativeProjectPs(base)).status).toBe("runtime_degraded");
    await nativeProjectDown(base);
    expect(await done).toBe(0);
  } finally {
    state.changed = false;
    controller.abort();
    await done.catch(() => undefined);
  }
});

test("restart on a new home needs no detached owner and never discards an old selection", async () => {
  const { base } = await fixture();
  const scope = {
    ...base.scope,
    nativeHome: join(base.scope.projectRoot, "absent-home"),
  };
  expect(await nativeRestartWasDetached(scope)).toBe(false);
  await mkdirOwnedFixture(
    join(scope.projectDir, ".internal", "native-runs"),
    true
  );
  await expect(nativeRestartWasDetached(scope)).rejects.toThrow();
});

async function helperFixture() {
  const f = await fixture();
  const { projectRoot, projectDir } = f.base.scope;
  const hackDir = join(projectRoot, "home");
  const store = join(hackDir, "shared-helpers");
  const instance = join(store, ".instances", "lab");
  const ledger = `${instance}.acquired.json`;
  const operation = `${instance}.operation`;
  const epoch = `${instance}.session-epoch`;
  const generation = `${instance}.shutdown-generation`;
  const journal = join(projectDir, ".internal", "lifecycle", "state.json");
  const claim = join(store, "tools-8000", "tools.claim.json");
  await mkdirOwnedFixture(join(store, ".instances"), true);
  await mkdirOwnedFixture(join(store, "tools-8000"));
  await mkdirOwnedFixture(join(projectDir, ".internal", "lifecycle"), true);
  await writeOwnedFixture(operation, "up");
  await writeOwnedFixture(epoch, "session");
  await writeOwnedFixture(
    ledger,
    JSON.stringify([{ name: "tools", port: 8000 }])
  );
  await writeOwnedFixture(
    claim,
    JSON.stringify({
      version: 1,
      helper: "tools",
      port: 8000,
      ownership: "adopted",
      holders: ["lab"],
    })
  );
  const row = {
    projectName: "lab",
    composeProject: "lab",
    sessionName: "lab--lifecycle",
    backend: "supervisor",
    branch: null,
    ownershipToken: "initial",
    cleanupEpoch: "original",
    updatedAt: "2020-01-01T00:00:00Z",
    processes: [],
  };
  const publish = (entries: unknown[]) =>
    writeOwnedFixture(journal, JSON.stringify({ entries }));
  await publish([row]);
  const events: string[] = [];
  const down = {
    ...f.base,
    finalizationTimeoutMs: 3000,
    directLifecycle: {
      projectName: "lab",
      composeProject: "lab",
      hackDir,
      stopSession: async (assertFresh: () => Promise<void>) => {
        await assertFresh();
        events.push("retire");
        await publish([]);
      },
    },
    hooks: {
      configured: true,
      run: async ({ phase }: { phase: "before" | "after" }) => {
        events.push(phase);
      },
    },
    beforeCleanup: async () => {
      throw new Error("legacy helper shutdown");
    },
    retireHostProcesses: async () => {
      throw new Error("legacy cleanup");
    },
  };
  return {
    ...f,
    down,
    events,
    claim,
    ledger,
    operation,
    generation,
    epoch,
    journal,
    publish,
    row,
  };
}

async function expectIncompleteRelease(
  f: Awaited<ReturnType<typeof helperFixture>>
) {
  const result = await nativeProjectDown(f.down).catch((error: unknown) =>
    errorResultFromUnknown({ error })
  );
  expect(result).toMatchObject({
    ok: false,
    error: {
      code: "E_LIFECYCLE_FAILED",
      message: expect.stringContaining("release incomplete"),
    },
  });
}

test.each([
  "absent",
  "incomplete",
])("starting Direct retries a stopped guest with an %s frontend receipt", async (receipt) => {
  const f = await helperFixture();
  const { scope } = f.base;
  const run = {
    run: "a".repeat(32),
    owner: "b".repeat(32),
    namespace: "a".repeat(64),
    planId,
    direct: { phase: "starting", boot: null },
    profiles: [],
    aws: null,
    effectiveEnvName: null,
  } as const;
  await saveNativeProjectRun({ ...scope, run });
  if (receipt === "incomplete") {
    await beginNativeProjectFinalization({ scope, run });
  }
  f.state.boot = randomUUID();
  const alias = `${f.claim}.alias`;
  await link(f.claim, alias);
  await expectIncompleteRelease(f);
  expect(f.state.boot).toBeNull();
  expect(await loadNativeProjectRun(scope)).toEqual(run);
  expect(f.events).toEqual(["retire"]);
  await rm(alias);
  const marker = await readFile(f.operation, "utf8");
  expect(marker).toStartWith("stopping:direct-v1:");
  for (const path of [f.epoch, f.generation]) {
    const original = await readFile(path);
    await writeOwnedFixture(path, "replacement");
    await expect(nativeProjectDown(f.down)).rejects.toThrow(
      "ownership changed"
    );
    expect(await readFile(f.operation, "utf8")).toBe(marker);
    expect(await Bun.file(f.claim).exists()).toBe(true);
    await writeOwnedFixture(path, original);
  }
  expect(f.calls.filter((action) => action === "down")).toHaveLength(1);
  expect((await nativeProjectDown(f.down)).status).toBe("stopped");
  expect((await loadNativeProjectRun(scope))?.direct?.phase).toBe("idle");
  for (const path of [f.operation, f.ledger, f.claim]) {
    expect(await Bun.file(path).exists()).toBe(false);
  }
  const calls = [...f.calls];
  expect((await nativeProjectDown(f.down)).status).toBe("not_started");
  expect(f.calls).toEqual(calls);
  expect(f.events).toEqual(["retire"]);
});

test.each([
  "shared-helpers",
  ".instances",
  "tools-8000",
])("Direct refuses an internal helper alias at %s", async (name) => {
  const f = await helperFixture();
  const { done } = await f.boot();
  const store = join(f.down.directLifecycle.hackDir, "shared-helpers");
  const path = name === "shared-helpers" ? store : join(store, name);
  const moved = `${path}-moved`;
  try {
    await rename(path, moved);
    await symlink(moved, path);
    if (name === "tools-8000") {
      await expectIncompleteRelease(f);
    } else {
      await expect(nativeProjectDown(f.down)).rejects.toThrow(
        "ownership changed"
      );
      expect(f.calls).not.toContain("down");
    }
    expect(await Bun.file(f.claim).exists()).toBe(true);
    await rm(path);
    await rename(moved, path);
    await nativeProjectDown(f.down);
    expect(await done).toBe(0);
    expect(await Bun.file(f.claim).exists()).toBe(false);
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test("an idle Direct retry needs the same controller, completed owner and helper ledger, without redoing down hooks", async () => {
  const f = await helperFixture();
  const { done } = await f.boot();
  try {
    const alias = `${f.claim}.alias`;
    await link(f.claim, alias);
    await expectIncompleteRelease(f);
    expect(await done).toBe(0);
    expect(f.events).toEqual(["before", "retire"]);
    const run = await loadNativeProjectRun(f.base.scope);
    expect(run?.direct?.phase).toBe("idle");
    expect(await readFile(f.operation, "utf8")).toStartWith(
      "stopping:direct-v1:"
    );
    await rm(alias);
    for (const [file, value] of [
      [f.operation, "newer"],
      [f.epoch, "newer"],
      [f.generation, "newer"],
      [f.ledger, "[]"],
    ] as const) {
      const original = await readFile(file);
      await writeOwnedFixture(file, value);
      await expect(nativeProjectDown(f.down)).rejects.toThrow(
        "ownership changed"
      );
      expect(await Bun.file(f.claim).exists()).toBe(true);
      await writeOwnedFixture(file, original);
    }
    await f.publish([{ ...f.row, cleanupEpoch: "adopted" }]);
    await expect(nativeProjectDown(f.down)).rejects.toThrow(
      "lifecycle session"
    );
    await rm(f.journal);
    await expect(nativeProjectDown(f.down)).rejects.toThrow(
      "lifecycle session"
    );
    await f.publish([]);
    const folder = join(
      f.base.runtime.home,
      ".hack-local",
      "frontend-finalization"
    );
    const [hash] = await readdir(folder);
    if (!(hash && run)) {
      throw new Error("no lifetime");
    }
    const completion = join(folder, hash, run.run, "completed.json");
    const recovery = join(folder, hash, run.run, "recovered.json");
    await rename(completion, `${completion}.saved`);
    await expect(nativeProjectDown(f.down)).rejects.toThrow("finalization");
    expect(await Bun.file(f.claim).exists()).toBe(true);
    await rename(`${completion}.saved`, recovery);
    expect((await nativeProjectDown(f.down)).status).toBe("not_started");
    for (const file of [f.claim, f.ledger, f.operation]) {
      expect(await Bun.file(file).exists()).toBe(false);
    }
    const calls = [...f.calls];
    expect((await nativeProjectDown(f.down)).status).toBe("not_started");
    expect(f.calls).toEqual(calls);
    expect(f.events).toEqual(["before", "retire"]);
    expect(f.calls.filter((action) => action === "down")).toHaveLength(1);
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test.each([
  "epoch",
  "controller",
  "lock",
])("a replaced Direct %s during a before hook prevents any stop", async (change) => {
  const f = await helperFixture();
  const { done } = await f.boot();
  const { lock } = await nativeRestartOperationLock(f.base.scope);
  try {
    const before = async () => {
      if (change === "epoch") {
        await writeOwnedFixture(f.epoch, "newer");
      } else if (change === "controller") {
        await f.publish([{ ...f.row, ownershipToken: "replacement" }]);
      } else {
        await rename(lock, `${lock}.original`);
        await mkdirOwnedFixture(lock);
      }
    };
    await expect(nativeProjectDown({ ...f.down, before })).rejects.toThrow();
    if (change === "lock") {
      expect((await lstat(lock)).isDirectory()).toBe(true);
    }
    expect(await readFile(f.operation, "utf8")).toBe("up");
    expect(f.calls).not.toContain("down");
    expect(f.events).not.toContain("retire");
    expect(await Bun.file(f.claim).exists()).toBe(true);
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test("a foreground session release is accepted only with an empty journal and the owner's acknowledgement", async () => {
  const f = await helperFixture();
  const { done } = await f.boot();
  try {
    const invoke: typeof invokeNativeRuntime = async (request) => {
      const reply = await f.base.invoke(request);
      if (request.args[2] === "down") {
        await f.publish([]);
      }
      return reply;
    };
    expect((await nativeProjectDown({ ...f.down, invoke })).status).toBe(
      "stopped"
    );
    expect(await done).toBe(0);
    expect(f.events).toEqual(["before", "after"]);
    expect(await Bun.file(f.claim).exists()).toBe(false);
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

function captureLogs() {
  let text = "";
  const output = new Writable({
    write(chunk, _, done) {
      text += chunk.toString();
      done();
    },
  });
  return {
    output,
    text: () => text,
    events: () =>
      text
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line)),
  };
}

type LogStep = {
  stdout: string;
  stderr?: string;
  pid?: number;
  exited?: boolean;
  dropped?: number;
  truncated?: boolean;
};

async function followSteps(steps: LogStep[], tail = 1) {
  const f = await fixture();
  const { done } = await f.boot();
  const stdout = captureLogs();
  const stderr = captureLogs();
  let count = 0;
  let index = 0;
  const actions: string[] = [];
  const invoke: typeof invokeNativeRuntime = async (request) => {
    const step = steps[index];
    if (!(step && request.privateInput)) {
      throw new Error("unexpected extra sample");
    }
    const action = request.args[2];
    actions.push(request.args.join(" "));
    if (action === "ps") {
      f.state.exit = Boolean(step.exited);
      const view = await f.base.invoke(request);
      if (++count % 2 === 0) {
        index++;
      }
      if (
        step.pid &&
        view &&
        typeof view === "object" &&
        "containers" in view &&
        Array.isArray(view.containers)
      ) {
        view.containers[0].pid = step.pid;
      }
      return view;
    }
    const payload = JSON.parse(new TextDecoder().decode(request.privateInput));
    if (
      action !== "logs" ||
      payload.tail !== 0 ||
      payload.service !== "web" ||
      payload.boot !== f.state.boot
    ) {
      throw new Error("unbound log request");
    }
    return {
      services: [
        {
          service: "web",
          stdout: step.stdout,
          stderr: step.stderr ?? "",
          stdout_truncated: step.truncated ?? false,
          stderr_truncated: false,
          stdout_dropped_bytes: step.dropped ?? 0,
          stderr_dropped_bytes: 0,
        },
      ],
    };
  };
  try {
    expect(await nativeProjectLogServices(f.base)).toEqual(["web"]);
    const code = await followNativeProjectLogs({
      ...f.base,
      invoke,
      service: "web",
      tail,
      json: true,
      stdout: stdout.output,
      stderr: stderr.output,
    });
    expect(actions).toEqual(
      steps.flatMap(() => [
        "direct-vmm project ps --json",
        "direct-vmm project logs --json",
        "direct-vmm project ps --json",
      ])
    );
    return { code, events: stdout.events(), stderr: stderr.text() };
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
}

test("Direct follow preserves repeated lines, the last partial line and a split UTF-8 scalar across snapshots", async () => {
  const first = "old\nagain\n";
  const end = { stdout: `${first}again\n`, stderr: "value 🌎", exited: true };
  const { code, events, stderr } = await followSteps([
    { stdout: first, stderr: "value \ufffd" },
    end,
    end,
  ]);
  expect(code).toBe(0);
  expect(stderr).toBe("");
  expect(events.map((e) => e.type)).toEqual([
    "start",
    "log",
    "log",
    "log",
    "end",
  ]);
  expect(events.slice(1, 4).map((e) => e.entry.message)).toEqual([
    "again",
    "again",
    "value 🌎 [partial]",
  ]);
  expect(events[3].entry).toMatchObject({
    service: "web",
    stream: "stderr",
    partial: true,
  });
  expect(events.at(-1).reason).toBe("native_log_service_stopped");
}, 10_000);

test("Direct follow tail zero suppresses prior lines and emits one restart notice for a changed process", async () => {
  const end = { stdout: "new\n", pid: 72, exited: true };
  const { code, events } = await followSteps(
    [{ stdout: "old\n" }, end, end],
    0
  );
  expect(code).toBe(0);
  expect(events.map((e) => e.type)).toEqual(["start", "notice", "log", "end"]);
  expect(events[1].reason).toBe("native_log_restarted");
  expect(events[2].entry.message).toBe("new");
}, 10_000);

test("Direct follow tail zero never replays trailing replacement characters on exit", async () => {
  const end = { stdout: "old \ufffd", stderr: "\ufffd\ufffd", exited: true };
  const { code, events } = await followSteps([end, end], 0);
  expect(code).toBe(0);
  expect(events.map((event) => event.type)).toEqual(["start", "end"]);
});

test("a split character alone on the last line counts toward the requested tail", async () => {
  const end = { stdout: "earlier\n🌎\n", exited: true };
  const { code, events } = await followSteps(
    [{ stdout: "earlier\n\ufffd" }, end, end],
    1
  );
  expect(code).toBe(0);
  expect(
    events.filter((e) => e.type === "log").map((e) => e.entry.message)
  ).toEqual(["🌎"]);
});

test("Direct follow tail zero suppresses an unchanged suffix but keeps a completed scalar and new replacement bytes", async () => {
  const prior = { stdout: "old \ufffd", stderr: "before \ufffd" };
  const end = {
    stdout: "old \ufffdnew\n",
    stderr: "before 🌎\n\ufffd",
    exited: true,
  };
  const { code, events } = await followSteps([prior, prior, end, end], 0);
  expect(code).toBe(0);
  expect(
    events.filter((e) => e.type === "log").map((e) => e.entry.message)
  ).toEqual(["new", "🌎", "\ufffd [partial]"]);
}, 10_000);

test.each([
  { stdout: "replacement\n", stderr: "old\n" },
  { stdout: "old\nreplacement\n", stderr: "replacement\n" },
  { stdout: "old\nreplacement\n", stderr: "old\n", dropped: 1 },
  { stdout: "old\nreplacement\n", stderr: "old\n", truncated: true },
])("Direct follow refuses missing history before printing either changed stream %j", async (next) => {
  const { code, events, stderr } = await followSteps([
    { stdout: "old\n", stderr: "old\n" },
    next,
  ]);
  expect(code).toBe(1);
  expect(JSON.stringify(events)).not.toContain("replacement");
  expect(events.at(-1).reason).toBe("native_log_history_gap");
  expect(stderr).toContain("hack logs --no-follow");
});

test("Direct follow checks every service before emitting a batch, with one start and end", async () => {
  const f = await fixture();
  const { done } = await f.boot();
  try {
    const stdout = captureLogs();
    const stderr = captureLogs();
    const actions: string[] = [];
    let sample = 0;
    const invoke: typeof invokeNativeRuntime = async (request) => {
      if (request.args[2] === "ps") {
        actions.push("ps");
        const view = await f.base.invoke(request);
        if (
          !(
            view &&
            typeof view === "object" &&
            "containers" in view &&
            Array.isArray(view.containers)
          )
        ) {
          throw new Error("expected status");
        }
        return {
          ...view,
          services: ["web", "api"],
          containers: [
            ...view.containers,
            { ...view.containers[0], id: "api", pid: 80 },
          ],
        };
      }
      if (request.args[2] !== "logs" || !request.privateInput) {
        throw new Error("unexpected request");
      }
      const { service } = JSON.parse(
        new TextDecoder().decode(request.privateInput)
      );
      actions.push(service);
      const gap = sample > 0 && service === "web";
      const stdout = sample > 0 ? "first\nsecond\n" : "first\n";
      if (service === "web") {
        sample++;
      }
      return {
        services: [
          {
            service,
            stdout,
            stderr: "",
            stdout_dropped_bytes: 0,
            stderr_dropped_bytes: 0,
            stdout_truncated: gap,
            stderr_truncated: false,
          },
        ],
      };
    };
    const code = await followNativeProjectLogs({
      ...f.base,
      invoke,
      json: true,
      stdout: stdout.output,
      stderr: stderr.output,
    });
    expect(code).toBe(1);
    expect(actions).toEqual([
      "ps",
      "api",
      "web",
      "ps",
      "ps",
      "api",
      "web",
      "ps",
    ]);
    const events = stdout.events();
    expect(events.map((e) => e.type)).toEqual(["start", "log", "log", "end"]);
    expect(events[0].services).toEqual(["api", "web"]);
    expect(events.slice(1, 3).map((e) => e.entry.service)).toEqual([
      "api",
      "web",
    ]);
    expect(stdout.text()).not.toContain("second");
    expect(events.at(-1).reason).toBe("native_log_history_gap");
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test("named follow on first use keeps the stream and option errors without choosing a VM", async () => {
  const { base, calls } = await fixture();
  const home = join(base.scope.projectRoot, "unprepared");
  const stdout = captureLogs();
  const stderr = captureLogs();
  const opts = {
    ...base,
    runtime: { ...base.runtime, home },
    scope: { ...base.scope, nativeHome: home },
    service: "web",
    tail: 5,
    json: true,
    stdout: stdout.output,
    stderr: stderr.output,
  };
  for (const invalid of [
    { service: "bad/name" },
    { tail: -1 },
    { since: "invalid" },
  ]) {
    await expect(
      followNativeProjectLogs({ ...opts, ...invalid })
    ).rejects.toThrow(/Native --(follow|tail|since) requires/);
  }
  expect(stdout.text()).toBe("");
  expect(await followNativeProjectLogs(opts)).toBe(1);
  expect(stdout.events().map((event) => event.type)).toEqual(["start", "end"]);
  expect(stdout.events().at(-1).reason).toBe("native_log_failed");
  expect(stderr.text()).not.toBe("");
  expect(stdout.text() + stderr.text()).not.toContain(home);

  const before = stdout.text();
  await expect(
    followNativeProjectLogs({ ...opts, service: undefined })
  ).rejects.toThrow();
  await mkdirOwnedFixture(
    join(base.scope.projectDir, ".internal", "native-runs"),
    true
  );
  await expect(followNativeProjectLogs(opts)).rejects.toThrow();
  expect(stdout.text()).toBe(before);
  expect(calls).toEqual([]);
});

test("Direct follow rejects unsupported selectors before reading a service or writing stdout", async () => {
  const f = await fixture();
  const { done } = await f.boot();
  try {
    const stdout = captureLogs();
    const before = f.calls.slice();
    for (const options of [
      { since: "1h" },
      { timestamps: true },
      { tail: 1001 },
      { tail: -1 },
      { service: "." },
    ]) {
      await expect(
        followNativeProjectLogs({
          ...f.base,
          ...options,
          json: true,
          stdout: stdout.output,
        })
      ).rejects.toThrow("Direct VM follow");
    }
    expect(stdout.text()).toBe("");
    expect(f.calls).toEqual(before);
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test("a closed Direct log consumer aborts a pending guest read without a partial event", async () => {
  const f = await fixture();
  const { done } = await f.boot();
  try {
    const stdout = captureLogs();
    const stderr = captureLogs();
    let aborted = false;
    const invoke: typeof invokeNativeRuntime = (request) => {
      if (request.args[2] !== "logs" || !request.signal) {
        return f.base.invoke(request);
      }
      const signal = request.signal;
      return new Promise((_, reject) => {
        signal.addEventListener(
          "abort",
          () => {
            aborted = true;
            reject(signal.reason);
          },
          { once: true }
        );
        stdout.output.destroy();
      });
    };
    expect(
      await followNativeProjectLogs({
        ...f.base,
        service: "web",
        json: true,
        invoke,
        stdout: stdout.output,
        stderr: stderr.output,
      })
    ).toBe(0);
    expect(aborted).toBe(true);
    expect(stdout.text()).toBe("");
    expect(stderr.text()).toBe("");
    expect(stdout.output.listenerCount("close")).toBe(0);
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test("Direct refuses oversized replies and inexact dropped-byte counts", async () => {
  const f = await fixture();
  const { done } = await f.boot();
  try {
    for (const override of [
      { stdout: "🌎".repeat(46_081) },
      { stderr_dropped_bytes: Number.MAX_SAFE_INTEGER },
    ]) {
      const invoke: typeof invokeNativeRuntime = async (request) => {
        const reply = await f.base.invoke(request);
        if (
          request.args[2] === "logs" &&
          reply &&
          typeof reply === "object" &&
          "services" in reply &&
          Array.isArray(reply.services)
        ) {
          Object.assign(reply.services[0], override);
        }
        return reply;
      };
      await expect(
        nativeProjectLogs({
          ...f.base,
          invoke,
          service: "web",
          tail: 10,
          follow: false,
        })
      ).rejects.toThrow("did not confirm");
    }
    const invoke: typeof invokeNativeRuntime = async (request) => {
      const reply = await f.base.invoke(request);
      return request.args[2] === "exec" && reply && typeof reply === "object"
        ? { ...reply, stderr_bytes: new Array(30_208).fill(0) }
        : reply;
    };
    await expect(
      nativeProjectExec({
        ...f.base,
        invoke,
        service: "web",
        argv: ["echo", canary],
      })
    ).rejects.toThrow("did not confirm");
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test("Direct finite logs refuse a changed service list or a container that appeared during the read", async () => {
  const f = await fixture();
  const { done } = await f.boot();
  try {
    for (const scenario of [
      "new-service",
      "previously-absent",
      "changed-boot",
    ]) {
      let after = false;
      const invoke: typeof invokeNativeRuntime = async (request) => {
        const value = await f.base.invoke(request);
        if (request.args[2] === "logs") {
          after = true;
          return value;
        }
        if (
          !value ||
          typeof value !== "object" ||
          !("containers" in value) ||
          !Array.isArray(value.containers)
        ) {
          throw new Error("expected status");
        }
        if (scenario === "changed-boot") {
          return after ? { ...value, boot: randomUUID() } : value;
        }
        const services =
          after || scenario === "previously-absent" ? ["web", "api"] : ["web"];
        const containers = after
          ? [
              ...value.containers,
              { ...value.containers[0], id: "api", pid: 80 },
            ]
          : value.containers;
        return { ...value, services, containers };
      };
      await expect(
        nativeProjectAllLogs({ ...f.base, invoke, tail: 10 })
      ).rejects.toThrow("did not confirm");
      expect(after).toBe(true);
    }
  } finally {
    f.controller.abort();
    await done.catch(() => undefined);
  }
});

test("a Direct restart caps a long start budget without shortening a later up", async () => {
  const f = await fixture();
  const { done } = await f.boot();
  const budgets: [string, number, number | undefined][] = [];
  const invoke: typeof invokeNativeRuntime = async (request) => {
    const action = request.args[2];
    if (action === "up" || action === "restart") {
      const payload = JSON.parse(
        new TextDecoder().decode(request.privateInput)
      );
      budgets.push([action, payload.timeout_ms, request.timeoutMs]);
    }
    return await f.base.invoke(request);
  };
  try {
    for (const startTimeoutSeconds of [60, 300, 301, 600]) {
      const opts = {
        ...f.opts,
        startTimeoutSeconds,
        dependencies: { ...f.opts.dependencies, invoke },
      };
      expect(await startNativeProject({ ...opts, directRestart: true })).toBe(
        0
      );
      expect(await startNativeProject(opts)).toBe(0);
    }
    expect(budgets).toEqual([
      ["restart", 60_000, 70_000],
      ["up", 60_000, 70_000],
      ["restart", 300_000, 310_000],
      ["up", 300_000, 310_000],
      ["restart", 300_000, 310_000],
      ["up", 301_000, 311_000],
      ["restart", 300_000, 310_000],
      ["up", 600_000, 610_000],
    ]);
  } finally {
    f.controller.abort();
    await done;
  }
});
