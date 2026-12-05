import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseNativeAuthoredReceipt } from "../src/backends/native-authored-graph-protocol.ts";
import {
  NATIVE_AUTHORED_EXEC_VALUES_LIFETIME_SECONDS,
  nativeAuthoredProjectExec,
} from "../src/backends/native-authored-project-exec.ts";
import { nativeAuthoredProjectRun } from "../src/backends/native-authored-project-oneoff.ts";
import {
  nativeAuthoredProjectNamespace,
  saveNativeAuthoredProjectRun,
} from "../src/backends/native-authored-project-run.ts";
import {
  nativeAuthoredCommandNotRunRefusal,
  nativeOwnerPreEffectMessage,
} from "../src/backends/native-command-lease.ts";
import { NativeAuthoredExecSelectionUnknownError } from "../src/backends/native-exec-stale-env.ts";
import {
  NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { PROJECT_ENV_KEY_FILENAME } from "../src/constants.ts";
import { withComposeServiceEnvFingerprints } from "../src/lib/compose-env-fingerprint.ts";
import { nativeAuthoredCommandFailure } from "../src/lib/native-authored-command.ts";
import {
  createNativeEnvFingerprintEntry,
  saveNativeEnvFingerprint,
} from "../src/lib/native-env-fingerprint-state.ts";
import { setProjectEnvValue } from "../src/lib/project-env-config.ts";
import { restoreEnv } from "./helpers/env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * HACK-2944: a native-format project's `hack exec` carries the target service's
 * managed values (layer values, service-scoped secrets and `env_ref` remaps,
 * named as startup delivers them) as the request's private stdin only. The real
 * config compiler and env owner resolve them; only the runtime is a fixture.
 */
const compiler = requireTestConfigCompiler();
const KEYS = [
  "CI",
  "HACK_EXECUTION_MODE",
  "HACK_HOME",
  "HACK_GLOBAL_CONFIG_PATH",
  "HACK_CONFIG_COMPILER_BINARY",
  "HACK_ENV_SECRET_KEY",
  "HACK_NO_INTERACTIVE",
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_COMMON_DIR",
] as const;
const LAYER = "synthetic-layer-value-canary";
const REF_TARGET = "synthetic-env-ref-target-canary";
const SECRET = "synthetic-web-secret-canary";
const OTHER = "synthetic-worker-only-canary";
const CANARIES = [LAYER, REF_TARGET, SECRET, OTHER];
const RUN = "a".repeat(32);
const COMMAND = ["/bin/tool", "$literal; space", ""] as const;

let parent = "";
let saved: Record<string, string | undefined> = {};
beforeEach(async () => {
  saved = Object.fromEntries(KEYS.map((key) => [key, process.env[key]]));
  for (const key of KEYS) {
    Reflect.deleteProperty(process.env, key);
  }
  parent = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-exec-env-"))
  );
  process.env.HACK_HOME = join(parent, "home");
  process.env.HACK_CONFIG_COMPILER_BINARY = compiler;
  process.env.HACK_NO_INTERACTIVE = "1";
});
afterEach(async () => {
  for (const key of KEYS) {
    restoreEnv(key, saved[key]);
  }
  await rm(parent, { recursive: true, force: true });
});

/** A started native-format project whose run recorded its env selection. */
async function project(opts: { readonly record?: boolean } = {}) {
  const projectRoot = join(parent, "checkout");
  const projectDir = join(projectRoot, ".hack");
  const nativeHome = join(parent, "candidate");
  await mkdir(projectDir, { recursive: true, mode: 0o700 });
  await mkdir(nativeHome, { mode: 0o700 });
  await writeFile(
    join(projectDir, "hack.project.json"),
    JSON.stringify({
      schema_version: 1,
      name: "fixture",
      worktree: { auto_branch: false, inherit_local: true },
      services: {
        web: {
          image: "fixture:1",
          environment: { RENAMED: { env_ref: "API_TOKEN" } },
        },
        worker: { image: "fixture:1" },
      },
    })
  );
  await writeFile(
    join(projectRoot, PROJECT_ENV_KEY_FILENAME),
    "synthetic-project-key-never-real-credentials",
    { mode: 0o600 }
  );
  const layer = { projectRoot, projectDir, envName: null };
  for (const [scope, key, value, secret] of [
    ["global", "LAYER_VALUE", LAYER, false],
    ["global", "API_TOKEN", REF_TARGET, false],
    ["web", "WEB_SECRET", SECRET, true],
    ["worker", "WORKER_ONLY", OTHER, false],
  ] as const) {
    await setProjectEnvValue({ ...layer, scope, key, value, secret });
  }
  // The secret is stored encrypted; only the env owner can read it.
  expect(
    await readFile(join(projectDir, "hack.env.default.yaml"), "utf8")
  ).not.toContain(SECRET);
  const scope = { projectRoot, projectDir, nativeHome, branch: null };
  const provenance = {
    version: 1,
    kind: "native",
    namespace: nativeAuthoredProjectNamespace(scope),
    run: RUN,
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
    readiness: { web: "healthy", worker: "healthy" },
    resources: {
      "network:default": {
        kind: "network",
        key: "default",
        name: `hkn-${RUN}-network-0`,
        id: "1".repeat(64),
        image: null,
        phase: "created",
        outbound: true,
      },
      ...Object.fromEntries(
        ["web", "worker"].map((service, index) => [
          `container:${service}`,
          {
            kind: "container",
            key: service,
            name: `hkn-${RUN}-container-${index}`,
            id: String(index + 2).repeat(64),
            image: `sha256:${"4".repeat(64)}`,
            phase: "started",
            networks: ["default"],
          },
        ])
      ),
    },
  });
  await saveNativeAuthoredProjectRun({
    ...scope,
    record: { version: 2, kind: "native-authored-project-run", receipt },
  });
  if (opts.record !== false) {
    await saveNativeEnvFingerprint(
      { projectDir, owner: "authored", branch: null },
      createNativeEnvFingerprintEntry({
        owner: "authored",
        run: RUN,
        fingerprint: withComposeServiceEnvFingerprints({
          existing: undefined,
          services: ["web", "worker"],
          envByService: { web: {}, worker: {} },
        }),
        selection: {},
      })
    );
  }
  const reply = {
    version: 2,
    kind: "native-graph-control-reply",
    run: RUN,
    review: review.review_id,
    result: {
      outcome: "exec",
      exec: {
        receipt,
        service: "web",
        container: "2".repeat(64),
        exit_code: 0,
        stdout_base64: Buffer.from("out\n").toString("base64"),
        stderr_base64: "",
        truncated: false,
      },
    },
  };
  const runtime = { binary: join(nativeHome, "native"), home: nativeHome };
  await writeFile(runtime.binary, "#!/bin/sh\nexit 97\n");
  await chmod(runtime.binary, 0o700);
  return { scope, runtime, review, reply };
}

/** Captures what reaches the terminal while `body` runs. */
async function captured<T>(body: () => Promise<T>) {
  const out: string[] = [];
  const stdout = spyOn(process.stdout, "write").mockImplementation(
    (chunk: unknown) => {
      out.push(String(chunk));
      return true;
    }
  );
  const stderr = spyOn(process.stderr, "write").mockImplementation(
    (chunk: unknown) => {
      out.push(String(chunk));
      return true;
    }
  );
  try {
    return { result: await body(), output: out.join("") };
  } finally {
    stdout.mockRestore();
    stderr.mockRestore();
  }
}

test("authored exec sends exactly the service's managed values, remapped as at start, on private stdin only", async () => {
  const f = await project();
  let args: readonly string[] = [];
  let sent: Uint8Array | undefined;
  let envelope: unknown;
  const { result, output } = await captured(() =>
    nativeAuthoredProjectExec({
      ...f,
      service: "web",
      command: COMMAND,
      invoke: async (request) => {
        args = request.args;
        sent = request.privateInput;
        envelope = JSON.parse(Buffer.from(sent ?? []).toString("utf8"));
        return f.reply;
      },
    })
  );
  expect(result.exitCode).toBe(0);
  expect(args).toEqual([
    "graph",
    "native",
    "exec",
    "--run-id",
    RUN,
    "--service",
    "web",
    "--expect-review",
    f.review.review_id,
    "--environment-stdin",
    "--json",
    "--",
    ...COMMAND,
  ]);
  expect(envelope).toEqual({
    version: 1,
    plan: f.review.review_id,
    run: RUN,
    lifetime_seconds: NATIVE_AUTHORED_EXEC_VALUES_LIFETIME_SECONDS,
    services: {
      web: {
        // A layer value, a service-scoped secret and an env_ref remap.
        LAYER_VALUE: LAYER,
        API_TOKEN: REF_TARGET,
        RENAMED: REF_TARGET,
        WEB_SECRET: SECRET,
      },
    },
  });
  // Another service's value never travels with this exec.
  expect(JSON.stringify(envelope)).not.toContain(OTHER);
  expect(JSON.stringify(envelope)).not.toContain("WORKER_ONLY");
  // Values stay out of argv, the terminal and the result; the private copy is zeroed.
  for (const canary of CANARIES) {
    expect(args.join("\0")).not.toContain(canary);
    expect(output).not.toContain(canary);
    expect(JSON.stringify(result)).not.toContain(canary);
  }
  expect(sent?.every((byte) => byte === 0)).toBe(true);
});

test("authored exec of another service sends only that service's values", async () => {
  const f = await project();
  let envelope: { services?: unknown } = {};
  await nativeAuthoredProjectExec({
    ...f,
    service: "worker",
    command: COMMAND,
    invoke: async (request) => {
      envelope = JSON.parse(
        Buffer.from(request.privateInput ?? []).toString("utf8")
      );
      return {
        ...f.reply,
        result: {
          ...f.reply.result,
          exec: {
            ...f.reply.result.exec,
            service: "worker",
            container: "3".repeat(64),
          },
        },
      };
    },
  });
  expect(envelope.services).toEqual({
    worker: { LAYER_VALUE: LAYER, API_TOKEN: REF_TARGET, WORKER_ONLY: OTHER },
  });
  expect(JSON.stringify(envelope)).not.toContain(SECRET);
});

test("a ready run with env layers but no recorded selection refuses before anything is sent", async () => {
  const f = await project({ record: false });
  let invoked = false;
  const error = await nativeAuthoredProjectExec({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async () => {
      invoked = true;
      return f.reply;
    },
  }).catch((caught: unknown) => caught);
  expect(invoked).toBe(false);
  expect(error).toBeInstanceOf(NativeAuthoredExecSelectionUnknownError);
  const failure = nativeAuthoredCommandFailure({ error, operation: "exec" });
  expect(failure.code).toBe("E_LIFECYCLE_FAILED");
  expect(failure.message).toContain("nothing ran");
  expect(failure.message).toContain("hack restart");
  expect(failure.detail).toEqual({ status: "not_run" });
  expect(JSON.stringify(failure)).not.toContain(SECRET);
});

test("a recorded selection from another run refuses like a missing one", async () => {
  const f = await project({ record: false });
  await saveNativeEnvFingerprint(
    { projectDir: f.scope.projectDir, owner: "authored", branch: null },
    createNativeEnvFingerprintEntry({
      owner: "authored",
      run: "f".repeat(32),
      fingerprint: withComposeServiceEnvFingerprints({
        existing: undefined,
        services: ["web"],
        envByService: { web: {} },
      }),
      selection: {},
    })
  );
  const error = await nativeAuthoredProjectExec({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async () => f.reply,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(NativeAuthoredExecSelectionUnknownError);
});

test("without env layers and without a record the exec is unchanged: no flag and no private input", async () => {
  const f = await project({ record: false });
  for (const name of await readdir(f.scope.projectDir)) {
    if (/^hack\.env\..+\.yaml$/.test(name)) {
      await rm(join(f.scope.projectDir, name));
    }
  }
  await nativeAuthoredProjectExec({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async (request) => {
      expect(request.args).not.toContain("--environment-stdin");
      expect(request.args).not.toContain("--expect-review");
      expect(request.privateInput).toBeUndefined();
      return f.reply;
    },
  });
});

test("a service without managed values sends no flag; one-off run is unchanged", async () => {
  const f = await project();
  await nativeAuthoredProjectExec({
    ...f,
    service: "web",
    command: COMMAND,
    resolveEnvironment: async () => undefined,
    invoke: async (request) => {
      expect(request.args).not.toContain("--environment-stdin");
      expect(request.privateInput).toBeUndefined();
      return f.reply;
    },
  });
  let runArgs: readonly string[] = [];
  await nativeAuthoredProjectRun({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async (request) => {
      runArgs = request.args;
      expect(request.privateInput).toBeUndefined();
      throw new Error("stop after the request shape");
    },
  }).catch(() => undefined);
  expect(runArgs.slice(0, 3)).toEqual(["graph", "native", "one-off"]);
  expect(runArgs).not.toContain("--environment-stdin");
});

test("values resolved for another run refuse before anything is sent, without values in the error", async () => {
  const f = await project();
  let calls = 0;
  const error: unknown = await nativeAuthoredProjectExec({
    ...f,
    service: "web",
    command: COMMAND,
    resolveEnvironment: async () => ({
      run: "f".repeat(32),
      review: f.review.review_id,
      values: { TOKEN: SECRET },
    }),
    invoke: async () => {
      calls++;
      return f.reply;
    },
  }).catch((value: unknown) => value);
  expect(error).toBeInstanceOf(Error);
  expect(calls).toBe(0);
  expect(String(error)).not.toContain(SECRET);
});

test("the real runtime client pipes the envelope to the requester's stdin and accepts the exact argv shape", async () => {
  const f = await project();
  const received = join(parent, "received.json");
  await writeFile(
    f.runtime.binary,
    `#!${process.execPath}
import { writeFileSync } from "node:fs";
writeFileSync(${JSON.stringify(received)}, JSON.stringify({ argv: process.argv.slice(2), stdin: await Bun.stdin.text() }), { mode: 0o600 });
console.log(${JSON.stringify(JSON.stringify(f.reply))});
`
  );
  await chmod(f.runtime.binary, 0o700);
  const result = await nativeAuthoredProjectExec({
    ...f,
    service: "web",
    command: COMMAND,
  });
  expect(result.exitCode).toBe(0);
  const seen = JSON.parse(await readFile(received, "utf8")) as {
    readonly argv: readonly string[];
    readonly stdin: string;
  };
  expect(seen.argv).toContain("--environment-stdin");
  for (const canary of CANARIES) {
    expect(seen.argv.join("\0")).not.toContain(canary);
  }
  const envelope = JSON.parse(seen.stdin) as {
    readonly services: Readonly<Record<string, Record<string, string>>>;
  };
  expect(Object.keys(envelope.services)).toEqual(["web"]);
  expect(envelope.services.web?.WEB_SECRET).toBe(SECRET);
  expect(envelope.services.web?.RENAMED).toBe(REF_TARGET);
});

test("refusals that the values could not be passed say nothing ran and name the restart", () => {
  for (const cause of [
    "graph_authored_exec_environment_unsupported",
    "graph_service_exec_launcher",
    "graph_service_exec_environment_changed",
  ]) {
    const refusal = nativeAuthoredCommandNotRunRefusal(
      new NativeRuntimeRequestError({
        message: "refused",
        nativeCode: "native_graph_foreground",
        nativeCauseCode: cause,
      }),
      "hack exec"
    );
    expect(refusal?.message).toContain(cause);
    expect(refusal?.message).toMatch(/nothing ran|No command was started/);
    expect(refusal?.message).toContain("hack down, then hack up");
    // The interactive report carries the owner's code itself.
    expect(nativeOwnerPreEffectMessage(cause, "hack exec")).toBe(
      refusal?.message
    );
    // A one-off run never carries values, so these are not its refusals.
    expect(nativeOwnerPreEffectMessage(cause, "hack run")).toBeUndefined();
  }
  expect(
    nativeOwnerPreEffectMessage(
      "graph_service_exec_environment_changed",
      "hack exec"
    )
  ).toBe(NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE);
});
