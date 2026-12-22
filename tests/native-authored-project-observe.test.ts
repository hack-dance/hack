import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rename,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseNativeAuthoredReceipt } from "../src/backends/native-authored-graph-protocol.ts";
import { nativeAuthoredProjectPs } from "../src/backends/native-authored-project-observe.ts";
import {
  loadNativeAuthoredProjectRun,
  nativeAuthoredProjectNamespace,
  saveNativeAuthoredProjectRun,
  withNativeAuthoredProjectAdmission,
  withNativeAuthoredProjectStatus,
} from "../src/backends/native-authored-project-run.ts";
import { NativeRuntimeRequestError } from "../src/backends/native-runtime-client.ts";
import { daemonSocketsFitInDir } from "../src/daemon/paths.ts";
import { captureCompletedJobFixtureCommand } from "./e2e/scenarios/native-compose-adoption-job-worktrees.ts";
import { authoredDirectEncoder } from "./helpers/authored-direct-record.ts";
import {
  nativeSetupInspection,
  nativeSetupScriptReply,
} from "./helpers/native-setup-inspection.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

const compiler = requireTestConfigCompiler();

let active = 0,
  unknown = false;
const roots: string[] = [];
afterEach(async () => {
  if (active) {
    unknown = true;
  }
  if (!unknown) {
    await Promise.all(
      roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
    );
  }
});
async function owned(body: () => Promise<void>) {
  if (unknown) {
    throw new Error(
      "Prior status case lifetime is unconfirmed; fixtures retained."
    );
  }
  active++;
  try {
    await body();
  } finally {
    active--;
  }
}
async function fixture(
  saved = true,
  branch: string | null = null,
  nativeCode?: string,
  routing?: { readonly hostnames: readonly string[]; readonly port: number }
) {
  const projectRoot = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-ps-"))
  );
  roots.push(projectRoot);
  const projectDir = join(projectRoot, ".hack"),
    nativeHome = join(projectRoot, "candidate");
  await mkdir(projectDir, { mode: 0o700 });
  await mkdir(nativeHome, { mode: 0o700 });
  // Invalid authored bytes deliberately prove ps does not parse or compile them.
  await Bun.write(
    join(projectDir, "hack.project.json"),
    "not valid authored JSON"
  );
  const scope = { projectRoot, projectDir, nativeHome, branch };
  const provenance = {
    version: 1,
    kind: "native",
    namespace: nativeAuthoredProjectNamespace(scope),
    run: "a".repeat(32),
    input: {
      semantic_hash: "b".repeat(64),
      local_resolution_hash: "c".repeat(64),
      environment_policy_hash: "d".repeat(64),
      selected_profiles: [],
    },
  };
  const review = {
    provenance,
    review_id: createHash("sha256")
      .update("hack.native-graph-review/v1\0")
      .update(JSON.stringify(provenance))
      .digest("hex"),
  };
  const receipt = parseNativeAuthoredReceipt({
    version: 2,
    kind: "native-graph-runtime",
    owner: "e".repeat(32),
    boot: "00000000-0000-0000-0000-000000000001",
    review,
    phase: "ready-observed",
    readiness: { web: "healthy" },
    resources: {
      "network:default": {
        kind: "network",
        key: "default",
        name: `hkn-${provenance.run}-network-0`,
        id: "1".repeat(64),
        image: null,
        phase: "created",
        outbound: true,
      },
      "container:web": {
        kind: "container",
        key: "web",
        name: `hkn-${provenance.run}-container-0`,
        id: "2".repeat(64),
        image: `sha256:${"3".repeat(64)}`,
        phase: "started",
        networks: ["default"],
        ...(routing ? { routing } : {}),
      },
    },
  });
  if (saved) {
    await saveNativeAuthoredProjectRun({
      ...scope,
      record: { version: 2, kind: "native-authored-project-run", receipt },
    });
  }
  const reply = {
    version: 2,
    kind: "native-graph-control-reply",
    run: provenance.run,
    review: review.review_id,
    result: {
      outcome: "observed",
      snapshot: {
        receipt,
        observations: { web: { state: "running", health: "healthy" } },
      },
    },
  };
  const runtime = { binary: join(nativeHome, "native"), home: nativeHome };
  const attempts = join(nativeHome, "status-attempts");
  await Bun.write(
    runtime.binary,
    `#!${process.execPath}\nimport { appendFileSync } from 'node:fs';\nconst expected=${JSON.stringify(["--candidate-root", nativeHome, "graph", "native", "control", "--run-id", provenance.run, "--action", "observe", "--json"])};if(JSON.stringify(process.argv.slice(2))!==JSON.stringify(expected))process.exit(97);appendFileSync(${JSON.stringify(attempts)},'status\\n');${nativeCode === undefined ? `console.log(${JSON.stringify(JSON.stringify(reply))});` : `process.stderr.write(${JSON.stringify(JSON.stringify({ code: nativeCode, ...(nativeCode === "native_graph_foreground" ? { cause_code: "runtime_not_running" } : {}) }))});process.exit(1);`}\n`
  );
  await chmod(runtime.binary, 0o700);
  const mapping = join(
    projectDir,
    ".internal",
    "native-authored-runs",
    `${createHash("sha256").update(JSON.stringify(branch)).digest("hex")}.json`
  );
  return { scope, runtime, receipt, reply, mapping, attempts };
}

test.each([
  undefined,
  "runtime_not_running",
  "native_graph_foreground",
])("authored observation crosses the real bounded runtime transport (%s)", (nativeCode) =>
  owned(async () => {
    const f = await fixture(true, null, nativeCode);
    const result = await nativeAuthoredProjectPs(f);
    expect(result.status).toBe(
      nativeCode === undefined ? "observed" : "runtime_not_running"
    );
    expect(result.items).toHaveLength(nativeCode === undefined ? 1 : 0);
    expect(await Bun.file(f.attempts).text()).toBe("status\n");
  }));

test("HACK-3013: a routed service's item carries the route address; others carry none", () =>
  owned(async () => {
    const routed = await fixture(true, null, undefined, {
      hostnames: ["fixture.hack.local"],
      port: 3000,
    });
    expect(
      (await nativeAuthoredProjectPs({ ...routed, httpsPort: 8443 })).items
    ).toEqual([
      {
        service: "web",
        address: "https://fixture.hack.local:8443",
        container: "2".repeat(64),
        state: "running",
        health: "healthy",
        exitCode: null,
      },
    ]);
    expect(
      (await nativeAuthoredProjectPs({ ...routed, httpsPort: 443 })).items[0]
        ?.address
    ).toBe("https://fixture.hack.local");
    // No port on this machine: the services are reported, no address is made up.
    for (const httpsPort of [undefined, null]) {
      expect(
        (await nativeAuthoredProjectPs({ ...routed, httpsPort })).items[0]
      ).not.toHaveProperty("address");
    }
    const plain = await fixture();
    expect(
      (await nativeAuthoredProjectPs({ ...plain, httpsPort: 8443 })).items[0]
    ).not.toHaveProperty("address");
  }));

test("HACK-3048: a route with two hosts shows the host hack open gives when the run serves it, and its first host otherwise", () =>
  owned(async () => {
    // A project on its own domain: the OAuth alias sorts after the project host.
    const routed = await fixture(true, null, undefined, {
      hostnames: ["fixture.acme.test", "fixture.hack.gy"],
      port: 3000,
    });
    const address = async (preferredHostname?: string) =>
      (
        await nativeAuthoredProjectPs({
          ...routed,
          httpsPort: 8443,
          ...(preferredHostname === undefined ? {} : { preferredHostname }),
        })
      ).items[0]?.address;
    expect(await address("fixture.hack.gy")).toBe(
      "https://fixture.hack.gy:8443"
    );
    expect(await address("fixture.acme.test")).toBe(
      "https://fixture.acme.test:8443"
    );
    // The configuration changed since the run started, or was not read: the
    // address is a host the run serves, never one it does not.
    expect(await address("other.hack.gy")).toBe(
      "https://fixture.acme.test:8443"
    );
    expect(await address()).toBe("https://fixture.acme.test:8443");
  }));

test("clean absence and retained start are distinct, readonly and invoke nothing", () =>
  owned(async () => {
    const f = await fixture(false);
    const before = await readdir(f.scope.projectDir);
    let calls = 0;
    const invoke = async () => {
      calls++;
      throw new Error("Unexpected runtime");
    };
    expect(await nativeAuthoredProjectPs({ ...f, invoke })).toMatchObject({
      status: "not_started",
      items: [],
    });
    expect(await readdir(f.scope.projectDir)).toEqual(before);
    await withNativeAuthoredProjectAdmission(f.scope, async (admission) => {
      await admission.reserve({ review: f.receipt.review });
    });
    expect(await nativeAuthoredProjectPs({ ...f, invoke })).toMatchObject({
      status: "pending",
      items: [],
      run: null,
    });
    expect(calls).toBe(0);
  }));

test.each([
  false,
  true,
])("status retains absence/pending selection when a ready mapping appears (pending=%s)", (pending) =>
  owned(async () => {
    const f = await fixture(false);
    if (pending) {
      await withNativeAuthoredProjectAdmission(f.scope, async (admission) => {
        await admission.reserve({ review: f.receipt.review });
      });
    }
    await expect(
      withNativeAuthoredProjectStatus(f.scope, async (selected) => {
        expect(selected.ready).toBeNull();
        expect(selected.pending).toBe(pending);
        await saveNativeAuthoredProjectRun({
          ...f.scope,
          record: {
            version: 2,
            kind: "native-authored-project-run",
            receipt: f.receipt,
          },
        });
      })
    ).rejects.toThrow();
  }));

test.each([
  { state: "running", health: "unhealthy" },
  { state: "created" },
  { state: "exited", code: 17 },
  null,
])("status reports fresh member observation %j rather than saved readiness", (observation) =>
  owned(async () => {
    const f = await fixture();
    let calls = 0;
    const result = await nativeAuthoredProjectPs({
      ...f,
      invoke: async (request) => {
        calls++;
        expect(request.args).toEqual([
          "graph",
          "native",
          "control",
          "--run-id",
          f.receipt.review.provenance.run,
          "--action",
          "observe",
          "--json",
        ]);
        expect(request.boundNativeStatusDrain).toBe(true);
        expect(request.privateInput).toBeUndefined();
        return {
          ...f.reply,
          result: {
            outcome: "observed",
            snapshot: {
              receipt: f.receipt,
              observations: { web: observation },
            },
          },
        };
      },
    });
    expect(calls).toBe(1);
    expect(result.items[0]?.state).toBe(observation?.state ?? "absent");
    expect(result.items[0]?.health).toBe(
      observation?.state === "running" ? observation.health : null
    );
    expect(result.items[0]?.exitCode).toBe(
      observation?.state === "exited" ? observation.code : null
    );
  }));

test.each([
  "run",
  "owner",
  "member",
  "source",
  "storage",
  "malformed",
] as const)("status refuses %s reply drift without fallback", (fault) =>
  owned(async () => {
    const f = await fixture();
    const snapshot = f.reply.result.snapshot;
    const invalid = {
      run: { ...f.reply, run: "4".repeat(32) },
      owner: {
        ...f.reply,
        result: {
          outcome: "observed",
          snapshot: {
            ...snapshot,
            receipt: { ...f.receipt, owner: "4".repeat(32) },
          },
        },
      },
      member: {
        ...f.reply,
        result: {
          outcome: "observed",
          snapshot: {
            ...snapshot,
            observations: { foreign: { state: "dead" } },
          },
        },
      },
      source: {
        ...f.reply,
        result: {
          outcome: "observed",
          snapshot: { ...snapshot, receipt: { ...f.receipt, source: {} } },
        },
      },
      storage: {
        ...f.reply,
        result: {
          outcome: "observed",
          snapshot: { ...snapshot, receipt: { ...f.receipt, data: {} } },
        },
      },
      malformed: {
        ...f.reply,
        result: {
          outcome: "observed",
          snapshot: {
            ...snapshot,
            observations: {
              web: {
                state: "running",
                health: "healthy",
                private: "private-status-canary",
              },
            },
          },
        },
      },
    };
    const reply: unknown = invalid[fault];
    let calls = 0;
    await expect(
      nativeAuthoredProjectPs({
        ...f,
        invoke: async () => {
          calls++;
          return reply;
        },
      })
    ).rejects.toThrow(
      "Native authored run artifact is unsafe, changed, or owned by another run"
    );
    expect(calls).toBe(1);
  }));

test.each([
  "rebirth",
  "content",
  "binary",
  "recovery",
])("status refuses %s drift across its awaited request", (fault) =>
  owned(async () => {
    const f = await fixture();
    await expect(
      nativeAuthoredProjectPs({
        ...f,
        invoke: async () => {
          if (fault === "rebirth") {
            await rename(f.mapping, `${f.mapping}.original`);
            await Bun.write(
              f.mapping,
              await Bun.file(`${f.mapping}.original`).text()
            );
            await chmod(f.mapping, 0o600);
          }
          if (fault === "content") {
            await Bun.write(f.mapping, "{}");
          }
          if (fault === "binary") {
            await Bun.write(f.runtime.binary, "changed");
          }
          if (fault === "recovery") {
            await Bun.write(`${f.mapping}.recovery.json`, "{}");
          }
          return f.reply;
        },
      })
    ).rejects.toThrow();
  }));

test.each([
  false,
  true,
])("primary mutation recovery marker refuses before/during status (during=%s)", (during) =>
  owned(async () => {
    const f = await fixture();
    const marker = `${f.mapping.slice(0, -".json".length)}.recovery`;
    if (!during) {
      await mkdir(marker, { mode: 0o700 });
    }
    let calls = 0;
    await expect(
      nativeAuthoredProjectPs({
        ...f,
        invoke: async () => {
          calls++;
          await mkdir(marker, { mode: 0o700 });
          return f.reply;
        },
      })
    ).rejects.toThrow();
    expect(calls).toBe(during ? 1 : 0);
  }));

test.each([
  "absent",
  "pending",
  "observed",
] as const)("final held-status return cannot publish after cancellation (%s)", (state) =>
  owned(async () => {
    const f = await fixture(state === "observed");
    if (state === "pending") {
      await withNativeAuthoredProjectAdmission(f.scope, async (admission) => {
        await admission.reserve({ review: f.receipt.review });
      });
    }
    const controller = new AbortController();
    let completed = false;
    await expect(
      nativeAuthoredProjectPs({
        ...f,
        signal: controller.signal,
        invoke: async () => f.reply,
        withStatus: async (scope, action) => {
          const result = await withNativeAuthoredProjectStatus(scope, action);
          completed = true;
          controller.abort();
          return result;
        },
      })
    ).rejects.toThrow("status is unconfirmed");
    expect(completed).toBe(true);
  }));

test("branch isolation and captured options cannot retarget a pending read", () =>
  owned(async () => {
    const f = await fixture(true, "feature");
    expect(
      await nativeAuthoredProjectPs({
        ...f,
        scope: { ...f.scope, branch: null },
        invoke: async () => {
          throw new Error("No base run");
        },
      })
    ).toHaveProperty("status", "not_started");
    const observing = nativeAuthoredProjectPs({
      ...f,
      invoke: async () => {
        f.scope.branch = "other";
        f.runtime.home = "/changed";
        return f.reply;
      },
    });
    expect(await observing).toHaveProperty("status", "observed");
  }));

test("dead owner refuses and cancellation waits for the owned request", () =>
  owned(async () => {
    const f = await fixture();
    let calls = 0;
    await expect(
      nativeAuthoredProjectPs({
        ...f,
        invoke: async () => {
          calls++;
          throw new Error("Owner unavailable");
        },
      })
    ).rejects.toThrow();
    expect(calls).toBe(1);
    const controller = new AbortController(),
      entered = Promise.withResolvers<void>(),
      finish = Promise.withResolvers<void>();
    let settled = false;
    const attempt = nativeAuthoredProjectPs({
      ...f,
      signal: controller.signal,
      invoke: async (request) => {
        expect(request.signal).toBe(controller.signal);
        entered.resolve();
        await finish.promise;
        throw new Error("Canceled owner");
      },
    }).catch(() => {
      settled = true;
    });
    await entered.promise;
    controller.abort();
    await Promise.resolve();
    expect(settled).toBe(false);
    finish.resolve();
    await attempt;
    expect(settled).toBe(true);
  }));

test("a stopped runtime is a status for a ready generation; other refusals still refuse", () =>
  owned(async () => {
    const f = await fixture();
    let calls = 0;
    const stopped = await nativeAuthoredProjectPs({
      ...f,
      invoke: async () => {
        calls++;
        throw new NativeRuntimeRequestError({
          message: "stopped",
          nativeCode: "runtime_not_running",
        });
      },
    });
    expect(stopped).toEqual({
      backend: "native",
      status: "runtime_not_running",
      run: f.receipt.review.provenance.run,
      phase: null,
      items: [],
    });
    expect(calls).toBe(1);
    await expect(
      nativeAuthoredProjectPs({
        ...f,
        invoke: () =>
          Promise.reject(
            new NativeRuntimeRequestError({
              message: "protocol",
              nativeCode: "engine_protocol",
            })
          ),
      })
    ).rejects.toThrow();
    // Cancellation still wins over a stopped-runtime reply.
    const controller = new AbortController();
    await expect(
      nativeAuthoredProjectPs({
        ...f,
        signal: controller.signal,
        invoke: () => {
          controller.abort();
          return Promise.reject(
            new NativeRuntimeRequestError({
              message: "stopped",
              nativeCode: "runtime_not_running",
            })
          );
        },
      })
    ).rejects.toThrow();
  }));

test.each([
  "graph_status_changed",
  "native_graph_foreground",
])("journal transition is a presentation status (%s)", (nativeCode) =>
  owned(async () => {
    const f = await fixture();
    const status = await nativeAuthoredProjectPs({
      ...f,
      invoke: async ({ args }) => {
        expect(args).toContain("observe");
        expect(args).not.toContain("status");
        throw new NativeRuntimeRequestError({
          message: "changed",
          nativeCode,
          nativeCauseCode:
            nativeCode === "native_graph_foreground"
              ? "graph_status_changed"
              : undefined,
        });
      },
    });
    expect(status.status).toBe("runtime_busy");
    expect(status.phase).toBeNull();
    expect(status.items).toEqual([]);
  }));

test.each(
  ["rebirth", "content", "binary", "recovery"].flatMap((fault) =>
    ["runtime_not_running", "native_graph_foreground"].map((nativeCode) => ({
      fault,
      nativeCode,
    }))
  )
)("a stopped-runtime reply still refuses $fault drift ($nativeCode)", ({
  fault,
  nativeCode,
}) =>
  owned(async () => {
    const f = await fixture();
    let calls = 0;
    const outcome = nativeAuthoredProjectPs({
      ...f,
      invoke: async () => {
        calls++;
        if (fault === "rebirth") {
          await rename(f.mapping, `${f.mapping}.original`);
          await Bun.write(
            f.mapping,
            await Bun.file(`${f.mapping}.original`).text()
          );
          await chmod(f.mapping, 0o600);
        }
        if (fault === "content") {
          await Bun.write(f.mapping, "{}");
        }
        if (fault === "binary") {
          await Bun.write(f.runtime.binary, "changed");
        }
        if (fault === "recovery") {
          await Bun.write(`${f.mapping}.recovery.json`, "{}");
        }
        // The runtime reports itself stopped only after the saved selection
        // or executable changed; the recheck must refuse, not report a status.
        throw new NativeRuntimeRequestError({
          message: "stopped",
          nativeCode,
          nativeCauseCode:
            nativeCode === "native_graph_foreground"
              ? "runtime_not_running"
              : undefined,
        });
      },
    });
    await expect(outcome).rejects.toThrow("changed");
    await expect(outcome).rejects.not.toBeInstanceOf(NativeRuntimeRequestError);
    expect(calls).toBe(1);
  }));

const macTest = process.platform === "darwin" ? test : test.skip;

macTest.each([
  { json: true, nativeCode: "runtime_not_running" },
  { json: false, nativeCode: "runtime_not_running" },
  { json: true, nativeCode: "native_graph_foreground" },
  { json: false, nativeCode: "native_graph_foreground" },
])(
  "source CLI native authored ps reports a stopped runtime (%j)",
  ({ json, nativeCode }) =>
    owned(async () => {
      const f = await fixture(true, null, nativeCode);
      const result = await captureCompletedJobFixtureCommand({
        argv: [
          process.execPath,
          resolve(import.meta.dir, "../index.ts"),
          "--path",
          f.scope.projectRoot,
          "ps",
          ...(json ? ["--json"] : []),
        ],
        cwd: f.scope.projectRoot,
        env: privateCliEnv({
          root: f.scope.projectRoot,
          env: {
            HACK_RUNTIME_BACKEND: "native",
            HACK_NATIVE_BINARY: f.runtime.binary,
            HACK_NATIVE_HOME: f.runtime.home,
            HACK_CONFIG_COMPILER_BINARY: "/must-not-compile",
            HACK_LOGGER: "console",
            HACK_EXECUTION_MODE: "non_interactive",
          },
        }),
        captures: join(f.scope.projectRoot, "captures"),
        timeoutMs: 15_000,
        onUnconfirmed: () => {
          unknown = true;
        },
      }).catch((error: unknown) => {
        unknown = true;
        throw error;
      });
      expect({
        exitCode: result.exitCode,
        output: result.combined,
      }).toMatchObject({ exitCode: 0 });
      expect(await Bun.file(f.attempts).text()).toBe("status\n");
      expect(result.combined).not.toMatch(/^\s+at /m);
      if (json) {
        expect(JSON.parse(result.stdout)).toEqual({
          ok: true,
          data: {
            backend: "native",
            status: "runtime_not_running",
            run: f.receipt.review.provenance.run,
            phase: null,
            items: [],
          },
        });
      } else {
        expect(result.combined).toContain(
          "Native runtime is not running; no services are running."
        );
      }
    }),
  20_000
);
macTest.each([
  { json: true, profile: undefined },
  { json: false, profile: undefined },
  { json: true, profile: "" },
  { json: true, profile: "dev" },
])(
  "source CLI native authored ps %j preserves omitted versus explicit profile selection",
  ({ json, profile }) =>
    owned(async () => {
      const f = await fixture();
      const result = await captureCompletedJobFixtureCommand({
        argv: [
          process.execPath,
          resolve(import.meta.dir, "../index.ts"),
          "--path",
          f.scope.projectRoot,
          "ps",
          ...(json ? ["--json"] : []),
          ...(profile === undefined ? [] : ["--profile", profile]),
        ],
        cwd: f.scope.projectRoot,
        env: {
          PATH: "/usr/bin:/bin",
          HOME: f.scope.projectRoot,
          HACK_HOME: join(f.scope.projectRoot, "home"),
          HACK_RUNTIME_BACKEND: "native",
          HACK_NATIVE_BINARY: f.runtime.binary,
          HACK_NATIVE_HOME: f.runtime.home,
          HACK_CONFIG_COMPILER_BINARY: "/must-not-compile",
          HACK_LOGGER: "console",
          HACK_EXECUTION_MODE: "non_interactive",
          CI: "1",
        },
        captures: join(f.scope.projectRoot, "captures"),
        timeoutMs: 15_000,
        onUnconfirmed: () => {
          unknown = true;
        },
      }).catch((error: unknown) => {
        unknown = true;
        throw error;
      });
      if (profile !== undefined) {
        expect(result.exitCode).toBe(1);
        expect(result.combined).toContain("E_NATIVE_PROJECT_UNSUPPORTED");
        expect(await Bun.file(f.attempts).exists()).toBe(false);
        return;
      }
      expect({
        exitCode: result.exitCode,
        output: result.combined,
      }).toMatchObject({ exitCode: 0 });
      expect(await Bun.file(f.attempts).text()).toBe("status\n");
      if (json) {
        expect(JSON.parse(result.stdout)).toMatchObject({
          ok: true,
          data: {
            status: "observed",
            items: [{ service: "web", state: "running", health: "healthy" }],
          },
        });
      } else {
        expect(result.stdout).toContain("web");
        expect(result.stdout).toContain("healthy");
      }
    }),
  20_000
);

async function directFixture(branch: string | null) {
  const f = await fixture(true, branch);
  const poolRecord = await Bun.file(f.mapping).text();
  const encode = await authoredDirectEncoder(f.scope);
  const run = {
    run: "a".repeat(32),
    owner: "b".repeat(32),
    namespace: nativeAuthoredProjectNamespace(f.scope),
    planId: "c".repeat(64),
    direct: { phase: "running", boot: "3971f4bb-91c5-476a-8d7a-bbd2136581b2" },
    hostProcesses: { state: "ready", receipt: "d".repeat(64) },
    aws: null,
    effectiveEnvName: null,
    profiles: ["ui"],
    detached: true,
  };
  const save = (selected: unknown) =>
    writeFile(f.mapping, encode(selected), { mode: 0o600 });
  await save(run);
  const view = {
    phase: "running",
    running: true,
    ready: true,
    boot: run.direct.boot,
    plan: run.planId,
    services: ["web"],
    completed: [],
    forwards: [],
    routes: [],
    containers: [
      {
        id: "web",
        pid: 62,
        state: "running",
        exit_code: 0,
        memory_current_bytes: 16,
      },
    ],
  };
  return { ...f, run, view, save, encode, poolRecord };
}

test(
  "authored Direct status, ps, open and detached up never claim an unverified listener",
  () =>
    owned(async () => {
      const f = await directFixture(null);
      const { projectRoot, projectDir } = f.scope;
      const home = await realpath(await mkdtemp("/tmp/had-"));
      roots.push(home);
      const hackHome = join(home, ".hack");
      expect(
        daemonSocketsFitInDir({
          dir: join(hackHome, "daemon"),
          platform: "darwin",
        })
      ).toBe(true);
      await mkdir(hackHome, { mode: 0o700 });
      const name = "authored-route";
      const hostname = `${name}.hack.local`;
      await writeFile(
        join(hackHome, "projects.json"),
        JSON.stringify({
          version: 1,
          projects: [
            {
              id: "1".repeat(12),
              name,
              repoRoot: projectRoot,
              projectDir,
              projectDirName: ".hack",
              devHost: "stale.hack.local",
              createdAt: "2026-01-01T00:00:00.000Z",
            },
          ],
        })
      );
      await writeFile(
        join(projectDir, "hack.project.json"),
        JSON.stringify({
          schema_version: 1,
          name,
          runtime: { engine: "native" },
          profiles: ["ui"],
          services: {
            web: {
              profiles: ["ui"],
              image: `sha256:${"d".repeat(64)}`,
              command: { exec: ["/bin/true"] },
            },
          },
          routes: {
            http: { web: { service: "web", port: 80, hostname: "project" } },
          },
        })
      );
      const live = {
        ...f.view,
        forwards: [
          {
            service_id: "web",
            guest_port: 80,
            host_port: 8180,
            published: false,
          },
        ],
        routes: [{ service: "web", hostname, target: 80, port: 8180 }],
      };
      await writeFile(
        f.runtime.binary,
        `#!${process.execPath}
import { appendFileSync } from "node:fs";
${nativeSetupScriptReply()}
const args = process.argv.slice(2);
if (args[0]?.startsWith("--internal-timings=")) args.shift();
if (args.length !== 6 || args[0] !== "--candidate-root" || args.slice(2).join(" ") !== "direct-vmm project ps --json" || !(await Bun.stdin.text())) process.exit(97);
appendFileSync(${JSON.stringify(f.attempts)}, "ps\\n");
console.log(${JSON.stringify(JSON.stringify(live))});
`
      );
      const read = async (command: string, mixed = false) => {
        const result = await captureCompletedJobFixtureCommand({
          argv: [
            process.execPath,
            resolve(import.meta.dir, "../index.ts"),
            command,
            "--json",
          ],
          cwd: mixed ? home : projectRoot,
          env: privateCliEnv({
            root: home,
            home,
            env: {
              HACK_HOME: hackHome,
              HACK_RUNTIME_BACKEND: mixed ? undefined : "native",
              HACK_NATIVE_BINARY: f.runtime.binary,
              HACK_NATIVE_HOME: f.runtime.home,
              HACK_CONFIG_COMPILER_BINARY: compiler,
              HACK_NATIVE_CADDY_BINARY: join(home, "caddy"),
              HACK_NATIVE_CADDY_SHA256: "c".repeat(64),
              HACK_NATIVE_HTTPS_PORT: "19443",
            },
          }),
          captures: join(home, mixed ? "mixed" : command),
          timeoutMs: 15_000,
          onUnconfirmed: () => {
            unknown = true;
          },
        });
        expect(result.stdout).not.toContain(f.run.owner);
        expect(result.stdout).not.toContain(f.scope.nativeHome);
        if (command === "up") {
          expect(result.exitCode).toBe(1);
          expect(result.combined).toContain("E_STARTUP_INCOMPLETE");
          expect(result.combined).not.toContain("alreadyRunning");
          return;
        }
        if (process.platform !== "darwin" && !mixed && command !== "open") {
          // Explicit native-format ps and status refuse before dispatch here.
          expect(result.exitCode).toBe(1);
          expect(result.combined).toContain("E_NATIVE_PROJECT_UNSUPPORTED");
          return;
        }
        expect(result.exitCode, result.stderr).toBe(0);
        return JSON.parse(result.stdout);
      };
      for (const command of ["status", "ps"]) {
        const response = await read(command);
        if (process.platform === "darwin") {
          const { data } = response;
          expect(data.items).toMatchObject([
            { service: "web", state: "running" },
          ]);
          expect(data.items[0].address).toBeUndefined();
          expect(data.routes ?? []).toEqual([]);
        }
      }
      const open = await read("open");
      const mixed = await read("status", true);
      expect(await Bun.file(f.attempts).text()).toBe(
        "ps\n".repeat(process.platform === "darwin" ? 4 : 2)
      );
      expect(open).toMatchObject({
        url: `https://${hostname}:19443`,
        serving: false,
      });
      expect(open.loopback_url).toBeUndefined();
      expect(mixed.projects).toMatchObject([
        { state: "running", engine: "native", routes: [] },
      ]);
      if (process.platform === "darwin") {
        const before = await Bun.file(f.mapping).text();
        await read("up");
        expect(await Bun.file(f.attempts).text()).toBe("ps\n".repeat(5));
        expect(await Bun.file(f.mapping).text()).toBe(before);
      }
    }),
  90_000
);

test.skipIf(process.platform !== "darwin" || process.arch !== "arm64")(
  "authored Direct detached up can confirm a running VM before shared pool setup",
  () =>
    owned(async () => {
      const f = await directFixture("linked");
      const { projectRoot, projectDir } = f.scope;
      const home = await realpath(await mkdtemp("/tmp/had-up-"));
      roots.push(home);
      const hackHome = join(home, ".hack");
      expect(
        daemonSocketsFitInDir({
          dir: join(hackHome, "daemon"),
          platform: "darwin",
        })
      ).toBe(true);
      await mkdir(hackHome, { mode: 0o700 });
      const file = join(projectDir, "hack.project.json");
      const project = {
        schema_version: 1,
        name: "authored-detached",
        runtime: { engine: "native" },
        profiles: ["ui"],
        services: {
          web: {
            profiles: ["ui"],
            image: `sha256:${"d".repeat(64)}`,
            command: { exec: ["/bin/true"] },
          },
        },
      };
      await writeFile(file, JSON.stringify(project));
      const saved = await Bun.file(f.mapping).text();
      let attempt = 0;
      const run = async (
        state: string,
        opts: { direct?: boolean; flags?: string[]; plain?: boolean } = {}
      ) => {
        const inspection = {
          ...nativeSetupInspection(state),
          direct_projects: opts.direct ?? true,
          setup_only: false,
        };
        await writeFile(f.attempts, "");
        await writeFile(
          f.runtime.binary,
          `#!${process.execPath}
import { appendFileSync } from "node:fs";
const args = process.argv.slice(2);
if (args[0]?.startsWith("--internal-timings=")) args.shift();
const op = args.slice(2).join(" ");
const log = (name) => appendFileSync(${JSON.stringify(f.attempts)}, name + "\\n");
if (op === "runtime setup inspect --json") {
  log("inspect");
  console.log(${JSON.stringify(JSON.stringify(inspection))});
} else if (op === "direct-vmm project ps --json" && (await Bun.stdin.text())) {
  log("ps");
  console.log(${JSON.stringify(JSON.stringify(f.view))});
} else {
  log("unexpected");
  process.exit(97);
}
`
        );
        const reply = await captureCompletedJobFixtureCommand({
          argv: [
            process.execPath,
            resolve(import.meta.dir, "../index.ts"),
            "up",
            opts.plain ? "-d" : "--json",
            "--branch",
            "linked",
            ...(opts.flags ?? []),
          ],
          cwd: projectRoot,
          env: privateCliEnv({
            root: home,
            home,
            env: {
              HACK_HOME: hackHome,
              HACK_RUNTIME_BACKEND: "native",
              HACK_NATIVE_BINARY: f.runtime.binary,
              HACK_NATIVE_HOME: f.runtime.home,
              HACK_CONFIG_COMPILER_BINARY: compiler,
            },
          }),
          captures: join(home, `case-${++attempt}`),
          timeoutMs: 15_000,
          onUnconfirmed: () => {
            unknown = true;
          },
        });
        expect(reply.combined).not.toContain(f.run.owner);
        return {
          exit: reply.exitCode,
          result: opts.plain ? reply.stdout : JSON.parse(reply.stdout),
          calls: await Bun.file(f.attempts).text(),
        };
      };
      const setup = {
        exit: 1,
        result: { error: { code: "E_NATIVE_SETUP_REQUIRED" } },
        calls: "inspect\n",
      };
      expect(await run("partial_resumable")).toMatchObject(setup);
      for (const name of ["hack-vmm", "hack-image-store", "hack-vm-agent"]) {
        await writeFile(join(f.runtime.home, name), "fixture");
      }
      expect(await run("partial_resumable", { direct: false })).toMatchObject(
        setup
      );
      expect(await run("upgrade_available")).toMatchObject(setup);
      for (const state of [
        "invalid_preserved",
        "pin_mismatch",
        "unsafe_home",
      ]) {
        expect(await run(state)).toMatchObject({
          exit: 1,
          result: { error: { code: "E_STARTUP_INCOMPLETE" } },
          calls: "inspect\n",
        });
      }
      expect(await run("partial_resumable", { flags: ["web"] })).toMatchObject(
        setup
      );
      for (const state of ["partial_resumable", "not_set_up"]) {
        expect(await run(state)).toMatchObject({
          exit: 0,
          result: { data: { alreadyRunning: true, branch: "linked" } },
          calls: "inspect\nps\n",
        });
      }
      expect(await run("partial_resumable", { plain: true })).toMatchObject({
        exit: 0,
        result: expect.stringContaining("Project is already running."),
        calls: "inspect\nps\n",
      });
      f.view.ready = false;
      expect(await run("partial_resumable")).toMatchObject({
        ...setup,
        calls: "inspect\nps\n",
      });
      f.view.ready = true;
      for (const state of ["partial_resumable", "ready"]) {
        expect(await run(state, { flags: ["--refresh-images"] })).toMatchObject(
          {
            exit: 1,
            result: { error: { code: "E_USAGE" } },
            calls: "inspect\nps\n",
          }
        );
      }
      expect(
        await run("partial_resumable", { flags: ["--profile", "different"] })
      ).toMatchObject({
        exit: 1,
        result: { error: { code: "E_STARTUP_INCOMPLETE" } },
        calls: "inspect\nps\n",
      });
      await writeFile(
        file,
        JSON.stringify({
          ...project,
          routes: {
            http: { web: { service: "web", port: 80, hostname: "project" } },
          },
        })
      );
      expect(await run("partial_resumable")).toMatchObject({
        exit: 1,
        result: { error: { code: "E_STARTUP_INCOMPLETE" } },
        calls: "inspect\nps\n",
      });
      expect(await Bun.file(f.mapping).text()).toBe(saved);
      await rename(f.mapping, `${f.mapping}.saved`);
      expect(await run("not_set_up")).toMatchObject(setup);
      await writeFile(f.mapping, f.poolRecord, { mode: 0o600 });
      expect(await run("partial_resumable")).toMatchObject(setup);
      expect(await Bun.file(f.mapping).text()).toBe(f.poolRecord);
    }),
  240_000
);

test.each([
  null,
  "linked",
])("authored Direct status binds the selected checkout and retained idle run (%s)", (branch) =>
  owned(async () => {
    const f = await directFixture(branch);
    const calls: string[][] = [];
    const ps = () =>
      nativeAuthoredProjectPs({
        ...f,
        includeReadiness: true,
        invoke: async (request) => {
          calls.push([...request.args]);
          const payload = JSON.parse(
            new TextDecoder().decode(request.privateInput)
          );
          expect(payload.scope).toEqual({
            project: f.scope.projectRoot,
            branch,
            run: f.run.run,
            owner: f.run.owner,
            namespace: f.run.namespace,
          });
          expect(payload.boot).toBe(f.view.boot);
          return f.view;
        },
      });
    const expected = ["direct-vmm", "project", "ps", "--json"];
    expect(await ps()).toMatchObject({
      status: "observed",
      phase: "ready-observed",
      items: [{ service: "web", state: "running", readiness: "started" }],
    });
    expect(calls).toEqual([expected]);
    f.view.containers = [];
    expect((await ps()).status).toBe("runtime_degraded");
    await f.save({ ...f.run, direct: { phase: "idle", boot: null } });
    Object.assign(f.view, {
      phase: "idle",
      running: false,
      ready: false,
      boot: null,
    });
    expect(await ps()).toMatchObject({
      status: "not_started",
      run: null,
      items: [],
    });
    expect(calls).toEqual([expected, expected, expected]);
    await expect(loadNativeAuthoredProjectRun(f.scope)).rejects.toThrow();
  }));

test("authored Direct observation rejects a wrong home, mixed owner, changed boot or replaced record without probing the pool", () =>
  owned(async () => {
    const f = await directFixture("linked");
    let calls = 0;
    const ps = (replace = false) =>
      nativeAuthoredProjectPs({
        ...f,
        invoke: async (request) => {
          calls++;
          expect(request.args).toEqual([
            "direct-vmm",
            "project",
            "ps",
            "--json",
          ]);
          if (replace) {
            await rename(f.mapping, `${f.mapping}.previous`);
            await f.save(f.run);
          }
          return {
            ...f.view,
            boot: replace
              ? f.view.boot
              : "e51fa40d-f7aa-4066-91aa-603e55d0c350",
          };
        },
      });
    const text = f.encode(f.run);
    for (const invalid of [
      text.replace('"authored":true', '"authored":false'),
      text.replace('"homeIdentity":{"dev":', '"homeIdentity":{"dev":999'),
      text.replace('"version":1', '"version":1,"version":1'),
      f.encode({ ...f.run, hostProcesses: { state: "pending" } }),
      f.encode({ ...f.run, profiles: ["ui", "ui"] }),
      f.encode({ ...f.run, namespace: "f".repeat(64) }),
    ]) {
      await writeFile(f.mapping, invalid);
      await expect(ps()).rejects.toThrow();
    }
    expect(calls).toBe(0);
    await f.save(f.run);
    await expect(ps()).rejects.toThrow();
    await expect(ps(true)).rejects.toThrow();
    expect(calls).toBe(2);
    await mkdir(f.mapping.replace(/\.json$/, ".lock"), { mode: 0o700 });
    await expect(ps()).rejects.toThrow();
    expect(calls).toBe(2);
  }));

test("authored Direct status rejects ambiguous service rows, foreign boots and a less private home", () =>
  owned(async () => {
    const f = await directFixture(null);
    const forward = {
      service_id: "web",
      host_port: 8080,
      guest_port: 80,
      published: true,
    };
    let calls = 0;
    const ps = (changes: Record<string, unknown>, loosen = false) =>
      nativeAuthoredProjectPs({
        ...f,
        invoke: async (request) => {
          calls++;
          expect(request.args).toEqual([
            "direct-vmm",
            "project",
            "ps",
            "--json",
          ]);
          if (loosen) {
            await chmod(f.scope.nativeHome, 0o755);
          }
          return { ...f.view, ...changes };
        },
      });
    const wrongBoot = "e51fa40d-f7aa-4066-91aa-603e55d0c350";
    const invalid = [
      { phase: "stopping", ready: false, boot: wrongBoot },
      { phase: "starting", ready: false, boot: null },
      { completed: ["web", "web"] },
      { containers: [...f.view.containers, ...f.view.containers] },
      { forwards: [forward, { ...forward, host_port: 8081 }] },
      { forwards: [forward, { ...forward, guest_port: 81 }] },
      {
        forwards: [forward],
        routes: [
          { service: "web", hostname: "web.test\n", target: 80, port: 8080 },
        ],
      },
      { containers: [{ ...f.view.containers[0], pid: 4_294_967_296 }] },
    ];
    for (const changes of invalid) {
      await expect(ps(changes)).rejects.toThrow();
    }
    expect(calls).toBe(invalid.length);
    expect((await ps({ forwards: [forward] })).status).toBe("observed");
    await expect(ps({}, true)).rejects.toThrow();
    await chmod(f.scope.nativeHome, 0o700);
    await f.save({ ...f.run, direct: { phase: "idle", boot: null } });
    await expect(ps({ ready: false, boot: null })).rejects.toThrow();
    expect(calls).toBe(invalid.length + 3);
  }));
