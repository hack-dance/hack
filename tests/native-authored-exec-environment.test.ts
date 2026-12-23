import { expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  readdir,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { join } from "node:path";
import {
  NATIVE_AUTHORED_EXEC_VALUES_LIFETIME_SECONDS,
  nativeAuthoredProjectExec,
} from "../src/backends/native-authored-project-exec.ts";
import { nativeAuthoredProjectRun } from "../src/backends/native-authored-project-oneoff.ts";
import {
  nativeAuthoredCommandNotRunRefusal,
  nativeOwnerPreEffectMessage,
} from "../src/backends/native-command-lease.ts";
import {
  NativeAuthoredExecSelectionUnknownError,
  resolveNativeAuthoredExecEnvironment,
} from "../src/backends/native-exec-stale-env.ts";
import {
  NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { withComposeServiceEnvFingerprints } from "../src/lib/compose-env-fingerprint.ts";
import { nativeAuthoredCommandFailure } from "../src/lib/native-authored-command.ts";
import {
  createNativeEnvFingerprintEntry,
  saveNativeEnvFingerprint,
} from "../src/lib/native-env-fingerprint-state.ts";
import { runFixtureGit } from "./helpers/fixture-git.ts";
import {
  CANARIES,
  COMMAND,
  captured,
  LAYER,
  nativeAuthoredEnvProject,
  OTHER,
  REF_TARGET,
  RUN,
  SECRET,
  useNativeAuthoredEnvProjects,
} from "./helpers/native-authored-env-project.ts";

/**
 * HACK-2944: a native-format project's `hack exec` carries the target service's
 * managed values (layer values, service-scoped secrets and `env_ref` remaps,
 * named as startup delivers them) as the request's private stdin only. The real
 * config compiler and env owner resolve them; only the runtime is a fixture.
 */
const parentDir = useNativeAuthoredEnvProjects("native-authored-exec-env-");
const project = (opts: { readonly record?: boolean } = {}) =>
  nativeAuthoredEnvProject(parentDir(), opts);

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

test("a service without managed values sends no flag, for exec and for a one-off run", async () => {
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
    resolveEnvironment: async () => undefined,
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
  const received = join(parentDir(), "received.json");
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
    // A one-off has its own refusals (HACK-2949); only a changed selection is shared.
    if (cause !== "graph_service_exec_environment_changed") {
      expect(nativeOwnerPreEffectMessage(cause, "hack run")).toBeUndefined();
    }
  }
  expect(
    nativeOwnerPreEffectMessage(
      "graph_service_exec_environment_changed",
      "hack exec"
    )
  ).toBe(NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE);
});

test("missing run selection checks eligible primary-only layers by name", async () => {
  const primary = join(parentDir(), "primary");
  const dir = join(primary, ".hack");
  await mkdir(dir, { recursive: true });
  await writeFile(
    join(dir, "hack.project.json"),
    JSON.stringify({
      schema_version: 1,
      name: "fixture",
      services: { web: { image: "web:1" } },
    })
  );
  for (const args of [
    ["init", "-b", "main"],
    ["add", ".hack/hack.project.json"],
    ["commit", "-m", "fixture"],
    ["worktree", "add", "-b", "topic", "../linked"],
  ]) {
    expect((await runFixtureGit({ cwd: primary, args })).exitCode).toBe(0);
  }
  const projectRoot = join(parentDir(), "linked");
  const scope = {
    projectRoot,
    projectDir: join(projectRoot, ".hack"),
    nativeHome: join(parentDir(), "runtime"),
    branch: "topic",
  };
  const resolve = () =>
    resolveNativeAuthoredExecEnvironment({
      scope,
      service: "web",
      currentReview: async () => ({ run: RUN, review: "b".repeat(64) }),
    });
  await writeFile(join(dir, "hack.env.qa.yaml"), "never inherited");
  expect(await resolve()).toBeUndefined();
  for (const name of [
    "hack.env.Local.yaml",
    "hack.env.qa.Local.yaml",
    "HACK.ENV.LOCAL.YAML",
  ]) {
    await writeFile(join(dir, name), "invalid");
    await expect(resolve()).rejects.toBeInstanceOf(
      NativeAuthoredExecSelectionUnknownError
    );
    await rm(join(dir, name));
  }
  await writeFile(join(dir, "hack.env.qa.local.yaml"), "invalid");
  await expect(resolve()).rejects.toBeInstanceOf(
    NativeAuthoredExecSelectionUnknownError
  );
  process.env.CI = "true";
  expect(await resolve()).toBeUndefined();
});
