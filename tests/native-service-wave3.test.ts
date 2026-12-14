import { afterEach, describe, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { nativeProjectPs } from "../src/backends/native-project-observe.ts";
import { saveNativeProjectRun } from "../src/backends/native-project-run.ts";
import {
  closeNativeServicePool,
  invokeNativeRuntime,
} from "../src/backends/native-runtime-client.ts";
import { withCommandTimings } from "../src/lib/command-timings.ts";
import { TIMING_SCHEMA, type TimingRecord } from "../src/lib/timing-record.ts";

const roots: string[] = [];

afterEach(async () => {
  for (const root of roots.splice(0)) {
    closeNativeServicePool(root);
    await rm(root, { recursive: true, force: true });
  }
});

const RUN = {
  run: "a".repeat(32),
  owner: "b".repeat(32),
  namespace: "c".repeat(64),
  planId: "d".repeat(64),
};
const CONTAINER_ID = "e".repeat(64);
const GENERATION = "f".repeat(64);
const FAKE_BUILD_ID = "a1".repeat(32);

function makeSnapshot(extra: Record<string, unknown> = {}) {
  return {
    receipt: {
      ...RUN,
      plan_id: RUN.planId,
      phase: "ready-observed",
      relay_startup: {},
      resources: {
        "container:web": {
          kind: "container",
          key: "web",
          id: CONTAINER_ID,
          phase: "started",
        },
      },
    },
    journal_incomplete: false,
    observations: { "container:web": { state: "running", health: "healthy" } },
    ...extra,
  };
}

async function createObserveFixture() {
  const projectRoot = await realpath(await mkdtemp(join(tmpdir(), "nw3-obs-")));
  roots.push(projectRoot);
  const projectDir = join(projectRoot, ".hack");
  const nativeHome = join(projectRoot, "home");
  await mkdir(projectDir);
  await mkdir(nativeHome);
  const scope = { projectRoot, projectDir, nativeHome, branch: null };
  await saveNativeProjectRun({ ...scope, run: RUN });
  return { scope, runtime: { binary: "/not-invoked", home: nativeHome } };
}

function encodeFrame(value: unknown): Buffer {
  const payload = Buffer.from(JSON.stringify(value), "utf8");
  const header = Buffer.alloc(4);
  header.writeUInt32BE(payload.length, 0);
  return Buffer.concat([header, payload]);
}

async function startFakeRuntimeService(opts: {
  readonly ops: readonly string[];
  readonly supportsTimings?: boolean;
  readonly onRequest: (req: Record<string, unknown>) => unknown;
  readonly onTimings?: (req: Record<string, unknown>) => readonly string[];
}) {
  const home = await realpath(await mkdtemp(join("/tmp", "nw3-")));
  roots.push(home);
  const serviceDir = join(home, ".hack-local", "run", "service");
  await mkdir(serviceDir, { recursive: true, mode: 0o700 });
  await chmod(join(home, ".hack-local"), 0o700);
  await chmod(join(home, ".hack-local", "run"), 0o700);
  await chmod(serviceDir, 0o700);
  const socketPath = join(serviceDir, "hack-runtime.sock");
  // Embed the runtime build id marker so readSelectedBinaryBuildId matches.
  const fakeBinary = join(home, "never-spawn.sh");
  await writeFile(
    fakeBinary,
    `#!/bin/sh\n# HACK_RUNTIME_BUILD_ID_V1=${FAKE_BUILD_ID}\nexit 99\n`,
    { mode: 0o700 }
  );
  await chmod(fakeBinary, 0o700);

  const seen: Record<string, unknown>[] = [];
  const server = createServer((socket) => {
    let buffer = Buffer.alloc(0);
    socket.on("data", (chunk: Buffer) => {
      buffer = Buffer.concat([buffer, chunk]);
      while (buffer.length >= 4) {
        const len = buffer.readUInt32BE(0);
        if (buffer.length < 4 + len) {
          break;
        }
        const body = buffer.subarray(4, 4 + len);
        buffer = buffer.subarray(4 + len);
        const req = JSON.parse(body.toString("utf8")) as Record<
          string,
          unknown
        >;
        seen.push(req);
        if (req.op === "hello") {
          socket.write(
            encodeFrame({
              id: req.id,
              ok: true,
              result: {
                schema: "hack.runtime.service.hello.v1",
                frame: 1,
                service: { build_id: FAKE_BUILD_ID },
                ...(opts.supportsTimings ? { timings: true } : {}),
                ops: opts.ops.map((name) => ({ name, versions: [1] })),
              },
            })
          );
          continue;
        }
        const result = opts.onRequest(req);
        const timings = opts.onTimings?.(req);
        socket.write(
          encodeFrame({
            id: req.id,
            ok: true,
            result,
            ...(timings ? { timings } : {}),
          })
        );
      }
    });
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, () => {
      resolve();
    });
  });
  await chmod(socketPath, 0o600);

  return {
    home,
    binary: fakeBinary,
    seen,
    close: async () => {
      closeNativeServicePool(home);
      await new Promise<void>((resolve) => {
        server.close(() => resolve());
      });
    },
  };
}

describe("nativeProjectPs embedded owner_status", () => {
  test("consumes embedded owner_status in one call without a second owner-status RPC", async () => {
    const fixture = await createObserveFixture();
    const calls: { args: readonly string[]; includeOwnerStatus?: boolean }[] =
      [];
    const result = await nativeProjectPs({
      ...fixture,
      invoke: async (request) => {
        calls.push({
          args: request.args,
          includeOwnerStatus: request.includeOwnerStatus,
        });
        return makeSnapshot({
          owner_status: {
            kind: "value",
            value: {
              ok: true,
              run: RUN.run,
              plan: RUN.planId,
              phase: "ready-observed",
              foreground_alive: true,
              runtime_verified: true,
            },
          },
        });
      },
    });
    expect(calls).toHaveLength(1);
    expect(calls[0]?.args[1]).toBe("status");
    expect(calls[0]?.includeOwnerStatus).toBe(true);
    expect(result.status).toBe("observed");
    expect(result.phase).toBe("ready-observed");
  });

  test("maps embedded owner error to owner_unconfirmed without extra RPC", async () => {
    const fixture = await createObserveFixture();
    let count = 0;
    const result = await nativeProjectPs({
      ...fixture,
      invoke: async () => {
        count += 1;
        return makeSnapshot({ owner_status: { kind: "error" } });
      },
    });
    expect(count).toBe(1);
    expect(result.status).toBe("owner_unconfirmed");
  });

  test("maps embedded owner graph_status_changed to runtime_busy", async () => {
    const fixture = await createObserveFixture();
    let count = 0;
    const result = await nativeProjectPs({
      ...fixture,
      invoke: async () => {
        count += 1;
        return makeSnapshot({
          owner_status: {
            kind: "value",
            value: { ok: false, code: "graph_status_changed" },
          },
        });
      },
    });
    expect(count).toBe(1);
    expect(result.status).toBe("runtime_busy");
  });

  test("falls back to separate owner-status call when owner_status is absent", async () => {
    const fixture = await createObserveFixture();
    const subcommands: string[] = [];
    const result = await nativeProjectPs({
      ...fixture,
      invoke: async (request) => {
        subcommands.push(request.args[1] ?? "");
        if (request.args[1] === "status") {
          return makeSnapshot();
        }
        return {
          ok: true,
          run: RUN.run,
          plan: RUN.planId,
          phase: "ready-observed",
          foreground_alive: true,
          runtime_verified: false,
        };
      },
    });
    expect(subcommands).toEqual(["status", "owner-status"]);
    expect(result.status).toBe("runtime_degraded");
  });
});

describe("runtime-service wave 3 ops", () => {
  test("routes graph status with includeOwnerStatus to graph.status_with_owner", async () => {
    const service = await startFakeRuntimeService({
      ops: ["hello", "graph.status", "graph.status_with_owner"],
      onRequest: (req) => ({
        ok: true,
        value: {
          op_seen: req.op,
          args_seen: req.args,
        },
      }),
    });
    try {
      const value = await invokeNativeRuntime({
        runtime: { binary: service.binary, home: service.home },
        cwd: service.home,
        args: ["graph", "status", "--run-id", RUN.run, "--json"],
        includeOwnerStatus: true,
        timeoutMs: 5000,
      });
      expect(value).toEqual({
        op_seen: "graph.status_with_owner",
        args_seen: { run_id: RUN.run },
      });
    } finally {
      await service.close();
    }
  });

  test("routes graph exec --environment-stdin with privateInput to graph.exec_private", async () => {
    const secretPayload = Buffer.from(
      JSON.stringify({
        version: 1,
        plan: RUN.planId,
        run: RUN.run,
        lifetime_seconds: 65,
        services: { web: { DATABASE_URL: "postgres://local/test" } },
      }),
      "utf8"
    );
    const service = await startFakeRuntimeService({
      ops: ["hello", "graph.exec", "graph.exec_private"],
      onRequest: () => ({
        ok: true,
        value: {
          exit_code: 0,
          stdout_base64: Buffer.from("ok\n").toString("base64"),
          stderr_base64: "",
          truncated: false,
        },
      }),
    });
    try {
      const value = await invokeNativeRuntime({
        runtime: { binary: service.binary, home: service.home },
        cwd: service.home,
        serviceExecResponse: true,
        privateInput: secretPayload,
        args: [
          "graph",
          "exec",
          "--run-id",
          RUN.run,
          "--service",
          "web",
          "--timeout-seconds",
          "30",
          "--json",
          "--expect-plan",
          RUN.planId,
          "--expect-container",
          CONTAINER_ID,
          "--expect-generation",
          GENERATION,
          "--environment-stdin",
          "--",
          "true",
        ],
        timeoutMs: 5000,
      });
      expect(value).toEqual({
        exit_code: 0,
        stdout_base64: Buffer.from("ok\n").toString("base64"),
        stderr_base64: "",
        truncated: false,
      });
      const execReq = service.seen.find((r) => r.op === "graph.exec_private");
      expect(execReq).toBeDefined();
      expect(execReq?.private).toEqual({
        environment_stdin_base64: secretPayload.toString("base64"),
      });
    } finally {
      await service.close();
    }
  });

  test("service RPC forwards timings context when advertised and ingests validated spans", async () => {
    const service = await startFakeRuntimeService({
      ops: ["hello", "graph.cleanup"],
      supportsTimings: true,
      onRequest: () => ({
        ok: true,
        value: {
          ok: true,
          run: RUN.run,
          phase: "stopped-data-retained",
        },
      }),
      onTimings: (req) => {
        const ctx = req.timings as
          | { readonly trace: string; readonly parent: string }
          | undefined;
        if (!ctx) {
          return [];
        }
        return [
          JSON.stringify({
            schema: TIMING_SCHEMA,
            trace: ctx.trace,
            span: "1111111111111111",
            parent: ctx.parent,
            proc: "owner",
            clock: "host",
            origin_unix_us: 1_700_000_000_000_000,
            origin_mono_us: 1000,
            step: "graph.cleanup.stop",
            start_us: 10,
            dur_us: 500,
            outcome: "ok",
            attrs: {},
          }),
          // Mismatched trace must be ignored.
          JSON.stringify({
            schema: TIMING_SCHEMA,
            trace: "1".repeat(32),
            span: "2222222222222222",
            parent: ctx.parent,
            proc: "owner",
            clock: "host",
            origin_unix_us: 1_700_000_000_000_000,
            origin_mono_us: 1000,
            step: "graph.cleanup.bridges",
            start_us: 10,
            dur_us: 50,
            outcome: "ok",
            attrs: {},
          }),
        ];
      },
    });
    let published: readonly TimingRecord[] = [];
    try {
      await withCommandTimings(
        undefined,
        async () => {
          await invokeNativeRuntime({
            runtime: { binary: service.binary, home: service.home },
            cwd: service.home,
            args: ["graph", "cleanup", "--run-id", RUN.run, "--json"],
            timeoutMs: 5000,
          });
        },
        (records) => {
          published = records;
        }
      );
      const cleanupReq = service.seen.find((r) => r.op === "graph.cleanup");
      expect(cleanupReq?.timings).toBeDefined();
      const steps = published.map((record) => record.step);
      expect(steps).toContain("runtime.request");
      expect(steps).toContain("graph.cleanup.stop");
      expect(steps).not.toContain("graph.cleanup.bridges");
    } finally {
      await service.close();
    }
  });

  test("service RPC omits timings context when hello does not advertise timings", async () => {
    const service = await startFakeRuntimeService({
      ops: ["hello", "graph.cleanup"],
      onRequest: () => ({
        ok: true,
        value: {
          ok: true,
          run: RUN.run,
          phase: "stopped-data-retained",
        },
      }),
    });
    try {
      await withCommandTimings(undefined, async () => {
        await invokeNativeRuntime({
          runtime: { binary: service.binary, home: service.home },
          cwd: service.home,
          args: ["graph", "cleanup", "--run-id", RUN.run, "--json"],
          timeoutMs: 5000,
        });
      });
      const cleanupReq = service.seen.find((r) => r.op === "graph.cleanup");
      expect(cleanupReq?.timings).toBeUndefined();
    } finally {
      await service.close();
    }
  });
});
