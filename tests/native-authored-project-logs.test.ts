import { afterEach, expect, spyOn, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rename,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseNativeAuthoredReceipt } from "../src/backends/native-authored-graph-protocol.ts";
import {
  nativeAuthoredLogsOptions,
  nativeAuthoredProjectLogs,
  parseNativeAuthoredLogs,
} from "../src/backends/native-authored-project-logs.ts";

test("zero tail is admitted for authored follow but remains invalid for finite snapshots", () => {
  expect(nativeAuthoredLogsOptions("web", 0, true)).toBe(true);
  expect(nativeAuthoredLogsOptions("web", 0, false)).toBe(false);
  expect(nativeAuthoredLogsOptions("web", -1, true)).toBe(false);
  expect(nativeAuthoredLogsOptions("web", 1001, true)).toBe(false);
});

import {
  nativeAuthoredProjectNamespace,
  saveNativeAuthoredProjectRun,
  withNativeAuthoredProjectStatus,
} from "../src/backends/native-authored-project-run.ts";
import {
  invokeNativeRuntime,
  NATIVE_EXIT_DRAIN_BOUND_MS,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { tryNativeAuthoredCommand } from "../src/lib/native-authored-command.ts";
import type { NativeComposeCommandOptions } from "../src/lib/native-compose-command.ts";
import { captureCompletedJobFixtureCommand } from "./e2e/scenarios/native-compose-adoption-job-worktrees.ts";
import { unsupportedEverywhere } from "./helpers/native-authored-platform.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const roots: string[] = [];
let uncertain = false;
let active = 0;
afterEach(async () => {
  if (active) {
    uncertain = true;
  }
  if (!uncertain) {
    await Promise.all(
      roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
    );
  }
});
async function owned(body: () => Promise<void>) {
  if (uncertain) {
    throw new Error("Prior logs lifetime is unconfirmed; evidence retained.");
  }
  active++;
  try {
    await body();
  } catch (error: unknown) {
    uncertain = true;
    throw error;
  } finally {
    active--;
  }
}
async function fixture(saved = true) {
  if (uncertain) {
    throw new Error(
      "Prior synthetic lifetime is unconfirmed; evidence retained."
    );
  }
  const projectRoot = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-logs-"))
  );
  roots.push(projectRoot);
  const projectDir = join(projectRoot, ".hack"),
    nativeHome = join(projectRoot, "candidate");
  await mkdir(projectDir, { mode: 0o700 });
  await mkdir(nativeHome, { mode: 0o700 });
  const scope = { projectRoot, projectDir, nativeHome, branch: null };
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
      outcome: "logs",
      logs: {
        receipt,
        service: "web",
        container: "2".repeat(64),
        stdout: "literal stdout\n",
        stderr: "literal stderr\n",
        truncated: true,
      },
    },
  };
  const runtime = { binary: join(nativeHome, "native"), home: nativeHome };
  await Bun.write(
    runtime.binary,
    `#!${process.execPath}\nconsole.log(${JSON.stringify(JSON.stringify(reply))});\n`
  );
  await chmod(runtime.binary, 0o700);
  const mapping = join(
    projectDir,
    ".internal/native-authored-runs",
    `${createHash("sha256").update("null").digest("hex")}.json`
  );
  const args = [
    "graph",
    "native",
    "logs",
    "--run-id",
    provenance.run,
    "--service",
    "web",
    "--tail",
    "17",
    "--json",
  ];
  return { scope, runtime, receipt, reply, mapping, args };
}
test("finite authored logs invoke the exact live-owner argv and preserve both bounded streams", async () => {
  return owned(async () => {
    const f = await fixture();
    let calls = 0;
    const result = await nativeAuthoredProjectLogs({
      ...f,
      service: "web",
      tail: 17,
      invoke: async (input) => {
        calls++;
        expect(input.args).toEqual(f.args);
        expect(input.boundNativeAuthoredLogsDrain).toBe(true);
        expect(input.privateInput).toBeUndefined();
        expect(input.timeoutMs).toBe(15_000);
        return f.reply;
      },
    });
    expect(calls).toBe(1);
    expect(result).toEqual({
      backend: "native",
      run: "a".repeat(32),
      service: "web",
      container: "2".repeat(64),
      stdout: "literal stdout\n",
      stderr: "literal stderr\n",
      truncated: true,
    });
    expect(
      await nativeAuthoredProjectLogs({ ...f, service: "web", tail: 17 })
    ).toEqual(result);
  });
});
test.each([
  "absent",
  "foreign",
  "canceled",
])("%s selection invokes nothing", async (kind) => {
  return owned(async () => {
    const f = await fixture(kind !== "absent");
    let calls = 0;
    const controller = new AbortController();
    if (kind === "canceled") {
      controller.abort();
    }
    await expect(
      nativeAuthoredProjectLogs({
        ...f,
        service: kind === "foreign" ? "other" : "web",
        signal: controller.signal,
        invoke: async () => {
          calls++;
          return f.reply;
        },
      })
    ).rejects.toThrow();
    expect(calls).toBe(0);
  });
});
test.each([
  "mapping",
  "executable",
])("%s replacement while reading withholds output", async (kind) => {
  return owned(async () => {
    const f = await fixture();
    await expect(
      nativeAuthoredProjectLogs({
        ...f,
        service: "web",
        invoke: async () => {
          const path = kind === "mapping" ? f.mapping : f.runtime.binary;
          const bytes = await readFile(path);
          await rename(path, `${path}.old`);
          await Bun.write(path, bytes);
          if (kind === "executable") {
            await chmod(path, 0o700);
          }
          return f.reply;
        },
      })
    ).rejects.toThrow();
  });
});
test("the runtime per-stream tail of one long line stays within the stream bound", async () => {
  return owned(async () => {
    const f = await fixture();
    const value = structuredClone(f.reply);
    // The runtime keeps the newest 16,382 bytes of a 20,000-byte line (16,386
    // JSON bytes), interleaved with a short stderr tail.
    const bounded = `${"x".repeat(16_382)}\n`;
    value.result.logs.stdout = bounded;
    value.result.logs.stderr = "warn one\nwarn two\n";
    expect(parseNativeAuthoredLogs(value, f.receipt, "web")).toMatchObject({
      stdout: bounded,
      stderr: "warn one\nwarn two\n",
      truncated: true,
    });
    value.result.logs.stdout = `x${bounded}`;
    expect(() => parseNativeAuthoredLogs(value, f.receipt, "web")).toThrow();
  });
});
test.each([
  "container",
  "service",
  "owner",
  "run",
  "review",
  "extra",
  "overflow",
  "legacy",
])("reply %s cannot substitute log authority", async (kind) => {
  return owned(async () => {
    const f = await fixture();
    const value = structuredClone(f.reply);
    if (kind === "container") {
      value.result.logs.container = "f".repeat(64);
    }
    if (kind === "service") {
      value.result.logs.service = "other";
    }
    if (kind === "owner") {
      value.result.logs.receipt = {
        ...value.result.logs.receipt,
        owner: "f".repeat(32),
      };
    }
    if (kind === "run") {
      value.run = "f".repeat(32);
    }
    if (kind === "review") {
      value.review = "f".repeat(64);
    }
    if (kind === "overflow") {
      value.result.logs.stdout = "x".repeat(16_385);
    }
    if (kind === "legacy") {
      value.kind = "graph-control-reply";
    }
    const decoded: unknown =
      kind === "extra" ? { ...value, extra: true } : value;
    expect(() => parseNativeAuthoredLogs(decoded, f.receipt, "web")).toThrow();
  });
});
const unsupported: readonly Partial<NativeComposeCommandOptions>[] = [
  { service: undefined },
  { service: "../web" },
  { tail: 0 },
  { tail: 1001 },
  { tail: 1.5 },
  { profiles: [] },
  { overlay: null },
  { services: [] },
  { command: [] },
  { workdir: "/" },
  { logFormat: "pretty" },
  { recover: true },
  { detach: true },
  { unsupportedOptions: true },
];
test.each([
  ...unsupported,
])("unsupported logs %j refuse before runtime or input", async (options) => {
  return owned(async () => {
    let calls = 0;
    await expect(
      tryNativeAuthoredCommand({
        selected: { kind: "native", projectRoot: "/absent-authored-logs" },
        options: {
          cwd: "/absent-authored-logs",
          operation: "logs",
          service: "web",
          follow: false,
          ...options,
        },
        env: {
          HACK_RUNTIME_BACKEND: "native",
          HACK_NATIVE_BINARY: "/absent-native",
          HACK_NATIVE_HOME: "/absent-home",
        },
        logs: async () => {
          calls++;
          throw new Error("must not run");
        },
      })
    ).rejects.toMatchObject({
      // HACK-2950: refused by macOS's form checks too, not only the platform gate.
      code: unsupportedEverywhere({
        operation: "logs",
        service: "web",
        follow: false,
        ...options,
      }),
    });
    expect(calls).toBe(0);
  });
});
test("logs drain domain refuses mutations, follow, private input and noncanonical tail before spawn", async () => {
  return owned(async () => {
    const f = await fixture();
    for (const args of [
      f.args.slice(0, -1),
      [...f.args, "--follow"],
      f.args.map((value) => (value === "logs" ? "cleanup" : value)),
      f.args.map((value) => (value === "17" ? "017" : value)),
    ]) {
      await expect(
        invokeNativeRuntime({
          runtime: { binary: "/absent-native", home: "/absent-home" },
          cwd: "/absent-home",
          args,
          boundNativeAuthoredLogsDrain: true,
        })
      ).rejects.toThrow("budget");
    }
    await expect(
      invokeNativeRuntime({
        ...f,
        cwd: f.scope.projectRoot,
        args: f.args,
        privateInput: new Uint8Array([1]),
        boundNativeAuthoredLogsDrain: true,
      })
    ).rejects.toThrow("budget");
  });
});
test("a stopped runtime leaves the held read as its own closed error, only while the selection holds", async () => {
  return owned(async () => {
    const f = await fixture();
    const stopped = () =>
      new NativeRuntimeRequestError({
        message: "stopped",
        nativeCode: "runtime_not_running",
      });
    let calls = 0;
    const outcome = nativeAuthoredProjectLogs({
      ...f,
      service: "web",
      invoke: () => {
        calls++;
        return Promise.reject(stopped());
      },
    });
    await expect(outcome).rejects.toBeInstanceOf(NativeRuntimeRequestError);
    await expect(outcome).rejects.toMatchObject({
      nativeCode: "runtime_not_running",
    });
    expect(calls).toBe(1);
    // An executable that changed during the request refuses instead.
    await expect(
      nativeAuthoredProjectLogs({
        ...f,
        service: "web",
        invoke: async () => {
          await Bun.write(f.runtime.binary, "changed");
          throw stopped();
        },
      })
    ).rejects.toThrow("changed");
  });
});
test("logs cancellation settles its read child and returns no captured bytes", async () => {
  return owned(async () => {
    const f = await fixture();
    await Bun.write(
      f.runtime.binary,
      `#!${process.execPath}\nconsole.log('private-log-canary'); await Bun.sleep(60000);\n`
    );
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 100);
    try {
      await expect(
        invokeNativeRuntime({
          ...f,
          cwd: f.scope.projectRoot,
          args: f.args,
          signal: controller.signal,
          boundNativeAuthoredLogsDrain: true,
        })
      ).rejects.toThrow("canceled");
    } finally {
      clearTimeout(timer);
    }
  });
});
async function joinKeeper(pidPath: string) {
  const pid = Number(await readFile(pidPath, "utf8")),
    deadline = performance.now() + 3000;
  if (!Number.isSafeInteger(pid) || pid < 1) {
    throw new Error("Invalid synthetic PID");
  }
  while (true) {
    try {
      process.kill(pid, 0);
    } catch (error: unknown) {
      if (
        typeof error === "object" &&
        error !== null &&
        "code" in error &&
        error.code === "ESRCH"
      ) {
        break;
      }
      throw error;
    }
    if (performance.now() >= deadline) {
      throw new Error("Synthetic keeper remains unconfirmed");
    }
    await Bun.sleep(10);
  }
}
/** An inherited-pipe keeper its case never releases still retires after this cap. */
const KEEPER_HOLD_CAP_MS = 60_000;
test(
  "leader exit with an inherited pipe refuses output; the exact finite keeper is joined",
  async () => {
    return owned(async () => {
      const f = await fixture(),
        pidPath = join(f.runtime.home, "keeper.pid"),
        release = join(f.runtime.home, "keeper.release");
      // The keeper holds the inherited stdout and stderr until the test releases
      // it after the refusal, so the leader's output cannot settle to EOF and the
      // exit-relative drain bound (NATIVE_EXIT_DRAIN_BOUND_MS) ends the drain.
      const keeper = `import {existsSync} from 'node:fs';const end=Date.now()+${KEEPER_HOLD_CAP_MS};while(!existsSync(${JSON.stringify(release)})&&Date.now()<end)await Bun.sleep(20);`;
      await Bun.write(
        f.runtime.binary,
        `#!${process.execPath}\nconst c=Bun.spawn([process.execPath,'--eval',${JSON.stringify(keeper)}],{stdin:'ignore',stdout:'inherit',stderr:'inherit'});await Bun.write(${JSON.stringify(pidPath)},String(c.pid));console.log('{}');process.exit(0);\n`
      );
      try {
        await expect(
          invokeNativeRuntime({
            ...f,
            cwd: f.scope.projectRoot,
            args: f.args,
            boundNativeAuthoredLogsDrain: true,
          })
        ).rejects.toThrow("did not settle");
      } finally {
        await Bun.write(release, "release");
        await joinKeeper(pidPath);
      }
    });
  },
  NATIVE_EXIT_DRAIN_BOUND_MS + 15_000
);

test("cancellation after the real held-read owner closes withholds the result", async () => {
  return owned(async () => {
    const f = await fixture();
    const controller = new AbortController();
    let completed = false;
    await expect(
      nativeAuthoredProjectLogs({
        ...f,
        service: "web",
        signal: controller.signal,
        invoke: async () => f.reply,
        withStatus: async (scope, action) => {
          const result = await withNativeAuthoredProjectStatus(scope, action);
          completed = true;
          controller.abort();
          return result;
        },
      })
    ).rejects.toThrow("logs are unavailable");
    expect(completed).toBe(true);
  });
});
test.skipIf(process.platform !== "darwin")(
  "public cancellation after an overridden log read returns130 before rendering",
  async () => {
    return owned(async () => {
      const f = await fixture();
      const out = spyOn(process.stdout, "write"),
        err = spyOn(process.stderr, "write");
      try {
        const result = await tryNativeAuthoredCommand({
          selected: { kind: "native", projectRoot: f.scope.projectRoot },
          options: {
            cwd: f.scope.projectRoot,
            operation: "logs",
            service: "web",
            follow: false,
            json: true,
          },
          env: {
            HACK_RUNTIME_BACKEND: "native",
            HACK_NATIVE_BINARY: f.runtime.binary,
            HACK_NATIVE_HOME: f.runtime.home,
          },
          logs: async () => {
            process.emit("SIGINT");
            return {
              backend: "native",
              run: f.receipt.review.provenance.run,
              service: "web",
              container: "2".repeat(64),
              stdout: "must-not-render",
              stderr: "must-not-render",
              truncated: false,
            };
          },
        });
        expect(result).toBe(130);
        expect(out).not.toHaveBeenCalled();
        expect(err).not.toHaveBeenCalled();
      } finally {
        out.mockRestore();
        err.mockRestore();
      }
    });
  }
);

const macTest = process.platform === "darwin" ? test : test.skip;
macTest.each([
  { json: true, extra: [], allowed: true },
  { json: false, extra: [], allowed: true },
  ...[
    ["--query", ""],
    ["--services", ""],
    ["--since", ""],
    ["--until", ""],
    ["--compose"],
    ["--loki"],
    ["--follow"],
    ["--profile", ""],
    ["--pretty"],
  ].map((extra) => ({ json: true, extra, allowed: false })),
])(
  "source CLI finite logs %j preserves literal selection and refuses unsupported requests before runtime",
  async ({ json, extra, allowed }) =>
    owned(async () => {
      const f = await fixture();
      await Bun.write(
        join(f.scope.projectDir, "hack.project.json"),
        JSON.stringify({
          version: 1,
          services: { web: { image: "synthetic:test" } },
        })
      );
      const attempts = join(f.runtime.home, "log-attempts");
      const expected = [
        "--candidate-root",
        f.runtime.home,
        ...f.args.map((value) => (value === "17" ? "200" : value)),
      ];
      await Bun.write(
        f.runtime.binary,
        `#!${process.execPath}\nimport {appendFileSync} from 'node:fs';\nif(JSON.stringify(process.argv.slice(2))!==${JSON.stringify(JSON.stringify(expected))})process.exit(97);appendFileSync(${JSON.stringify(attempts)},'logs\\n');console.log(${JSON.stringify(JSON.stringify(f.reply))});\n`
      );
      const result = await captureCompletedJobFixtureCommand({
        argv: [
          process.execPath,
          "--no-env-file",
          resolve(import.meta.dir, "../index.ts"),
          "--path",
          f.scope.projectRoot,
          "logs",
          "web",
          "--no-follow",
          ...(json ? ["--json"] : []),
          ...extra,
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
          uncertain = true;
        },
      });
      if (!allowed) {
        expect(result.exitCode).toBe(1);
        expect(result.combined).toContain("E_USAGE");
        expect(await Bun.file(attempts).exists()).toBe(false);
        return;
      }
      expect({
        exitCode: result.exitCode,
        output: result.combined,
      }).toMatchObject({ exitCode: 0 });
      expect(await Bun.file(attempts).text()).toBe("logs\n");
      if (json) {
        expect(JSON.parse(result.stdout)).toMatchObject({
          backend: "native",
          service: "web",
          stdout: "literal stdout\n",
          stderr: "literal stderr\n",
        });
      } else {
        expect(result.stdout).toBe("literal stdout\n");
        expect(result.stderr).toBe("literal stderr\n");
      }
    }),
  20_000
);

macTest.each([
  { json: true, nativeCode: "runtime_not_running" },
  { json: false, nativeCode: "runtime_not_running" },
  { json: true, nativeCode: "native_graph_foreground" },
  { json: false, nativeCode: "native_graph_foreground" },
])(
  "source CLI authored logs --no-follow reports a stopped runtime as E_DOCKER_UNAVAILABLE (%j)",
  ({ json, nativeCode }) =>
    owned(async () => {
      const f = await fixture();
      await Bun.write(
        join(f.scope.projectDir, "hack.project.json"),
        JSON.stringify({
          version: 1,
          services: { web: { image: "synthetic:test" } },
        })
      );
      const attempts = join(f.runtime.home, "log-attempts");
      const expected = [
        "--candidate-root",
        f.runtime.home,
        ...f.args.map((value) => (value === "17" ? "200" : value)),
      ];
      // The candidate's reply to any read while its runtime is stopped.
      await Bun.write(
        f.runtime.binary,
        `#!${process.execPath}\nimport {appendFileSync} from 'node:fs';\nif(JSON.stringify(process.argv.slice(2))!==${JSON.stringify(JSON.stringify(expected))})process.exit(97);appendFileSync(${JSON.stringify(attempts)},'logs\\n');process.stderr.write(${JSON.stringify(JSON.stringify({ code: nativeCode, ...(nativeCode === "native_graph_foreground" ? { cause_code: "runtime_not_running" } : {}) }))});process.exit(1);\n`
      );
      const result = await captureCompletedJobFixtureCommand({
        argv: [
          process.execPath,
          "--no-env-file",
          resolve(import.meta.dir, "../index.ts"),
          "--path",
          f.scope.projectRoot,
          "logs",
          "web",
          "--no-follow",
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
          uncertain = true;
        },
      }).catch((error: unknown) => {
        uncertain = true;
        throw error;
      });
      expect({
        exitCode: result.exitCode,
        output: result.combined,
      }).toMatchObject({ exitCode: 1 });
      // The authored read reached the stopped runtime exactly once.
      expect(await Bun.file(attempts).text()).toBe("logs\n");
      expect(result.combined).not.toMatch(/^\s+at /m);
      expect(result.combined).not.toContain("E_LIFECYCLE_FAILED");
      if (json) {
        expect(JSON.parse(result.stdout)).toMatchObject({
          ok: false,
          error: { code: "E_DOCKER_UNAVAILABLE" },
        });
      } else {
        expect(result.stdout).toBe("");
        expect(result.stderr.split("\n").filter(Boolean)).toEqual([
          expect.stringContaining(
            "E_DOCKER_UNAVAILABLE: Native runtime is not running; no service logs are available. Start the native runtime and retry."
          ),
        ]);
      }
    }),
  20_000
);
