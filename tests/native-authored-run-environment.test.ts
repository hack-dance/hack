import { expect, test } from "bun:test";
import { chmod, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { NATIVE_AUTHORED_EXEC_VALUES_LIFETIME_SECONDS } from "../src/backends/native-authored-project-exec.ts";
import { nativeAuthoredProjectRun } from "../src/backends/native-authored-project-oneoff.ts";
import {
  isNativeCommandNotRun,
  NATIVE_OWNER_AUTHORED_RUN_ENVIRONMENT_UNSUPPORTED,
  nativeAuthoredCommandNotRunRefusal,
  nativeOwnerPreEffectMessage,
} from "../src/backends/native-command-lease.ts";
import { NativeAuthoredExecSelectionUnknownError } from "../src/backends/native-exec-stale-env.ts";
import { NativeRuntimeRequestError } from "../src/backends/native-runtime-client.ts";
import { nativeAuthoredCommandFailure } from "../src/lib/native-authored-command.ts";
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
 * HACK-2948: a native-format project's one-off `hack run` carries the target
 * service's managed values, as `hack exec` does (HACK-2944): layer values,
 * service-scoped secrets and `env_ref` remaps, named as startup delivers them,
 * only as the request's private stdin. HACK-2949: a one-off whose values cannot
 * be passed refuses as not run. The real config compiler and env owner resolve
 * the values; only the runtime is a fixture.
 */
const parentDir = useNativeAuthoredEnvProjects("native-authored-run-env-");
const project = (opts: { readonly record?: boolean } = {}) =>
  nativeAuthoredEnvProject(parentDir(), opts);

test("a one-off run sends exactly the service's managed values, remapped as at start, on private stdin only", async () => {
  const f = await project();
  let args: readonly string[] = [];
  let sent: Uint8Array | undefined;
  let envelope: unknown;
  const { result, output } = await captured(() =>
    nativeAuthoredProjectRun({
      ...f,
      service: "web",
      command: COMMAND,
      invoke: async (request) => {
        args = request.args;
        sent = request.privateInput;
        envelope = JSON.parse(Buffer.from(sent ?? []).toString("utf8"));
        return f.oneOffReply("web");
      },
    })
  );
  expect(result.exitCode).toBe(0);
  expect(args).toEqual([
    "graph",
    "native",
    "one-off",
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
  // Another service's value never travels with this one-off.
  expect(JSON.stringify(envelope)).not.toContain(OTHER);
  expect(JSON.stringify(envelope)).not.toContain("WORKER_ONLY");
  // Values stay out of argv, the terminal and the result; the private copy is zeroed.
  for (const canary of CANARIES) {
    expect(args.join("\0")).not.toContain(canary);
    expect(output).not.toContain(canary);
    expect(JSON.stringify(result)).not.toContain(canary);
  }
  expect(sent?.length).toBeGreaterThan(0);
  expect(sent?.every((byte) => byte === 0)).toBe(true);
});

test("a one-off run of another service sends only that service's values", async () => {
  const f = await project();
  let envelope: { services?: unknown } = {};
  await nativeAuthoredProjectRun({
    ...f,
    service: "worker",
    command: COMMAND,
    invoke: async (request) => {
      envelope = JSON.parse(
        Buffer.from(request.privateInput ?? []).toString("utf8")
      );
      return f.oneOffReply("worker");
    },
  });
  expect(envelope.services).toEqual({
    worker: { LAYER_VALUE: LAYER, API_TOKEN: REF_TARGET, WORKER_ONLY: OTHER },
  });
  expect(JSON.stringify(envelope)).not.toContain(SECRET);
});

test("the private copy is zeroed when the request fails, and the failure carries no value", async () => {
  const f = await project();
  let sent: Uint8Array | undefined;
  const error = await nativeAuthoredProjectRun({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async (request) => {
      sent = request.privateInput;
      throw new Error("synthetic transport failure");
    },
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(Error);
  expect(sent?.every((byte) => byte === 0)).toBe(true);
  for (const canary of CANARIES) {
    expect(String(error)).not.toContain(canary);
  }
});

test("a ready run with env layers but no recorded selection refuses the one-off before anything is sent", async () => {
  const f = await project({ record: false });
  let invoked = false;
  const error = await nativeAuthoredProjectRun({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async () => {
      invoked = true;
      return f.oneOffReply("web");
    },
  }).catch((caught: unknown) => caught);
  expect(invoked).toBe(false);
  expect(error).toBeInstanceOf(NativeAuthoredExecSelectionUnknownError);
  expect(String(error)).toContain("hack run cannot resolve");
  const failure = nativeAuthoredCommandFailure({ error, operation: "run" });
  expect(failure.code).toBe("E_LIFECYCLE_FAILED");
  expect(failure.message).toContain("nothing ran");
  expect(failure.detail).toEqual({ status: "not_run" });
  expect(JSON.stringify(failure)).not.toContain(SECRET);
});

test("without values the one-off is unchanged: no flag and no private input", async () => {
  const f = await project({ record: false });
  for (const name of await readdir(f.scope.projectDir)) {
    if (/^hack\.env\..+\.yaml$/.test(name)) {
      await rm(join(f.scope.projectDir, name));
    }
  }
  let args: readonly string[] = [];
  const result = await nativeAuthoredProjectRun({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async (request) => {
      args = request.args;
      expect(request.privateInput).toBeUndefined();
      return f.oneOffReply("web");
    },
  });
  expect(result.exitCode).toBe(0);
  expect(args).toEqual([
    "graph",
    "native",
    "one-off",
    "--run-id",
    RUN,
    "--service",
    "web",
    "--json",
    "--",
    ...COMMAND,
  ]);
});

test("values resolved for another run refuse the one-off before anything is sent, without values in the error", async () => {
  const f = await project();
  let calls = 0;
  const error: unknown = await nativeAuthoredProjectRun({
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
      return f.oneOffReply("web");
    },
  }).catch((value: unknown) => value);
  expect(error).toBeInstanceOf(Error);
  expect(calls).toBe(0);
  expect(String(error)).not.toContain(SECRET);
});

test("the real runtime client pipes the one-off envelope to the requester's stdin and accepts the exact argv shape", async () => {
  const f = await project();
  const received = join(parentDir(), "received.json");
  await writeFile(
    f.runtime.binary,
    `#!${process.execPath}
import { writeFileSync } from "node:fs";
writeFileSync(${JSON.stringify(received)}, JSON.stringify({ argv: process.argv.slice(2), stdin: await Bun.stdin.text() }), { mode: 0o600 });
console.log(${JSON.stringify(JSON.stringify(f.oneOffReply("web")))});
`
  );
  await chmod(f.runtime.binary, 0o700);
  const result = await nativeAuthoredProjectRun({
    ...f,
    service: "web",
    command: COMMAND,
  });
  expect(result.exitCode).toBe(0);
  const seen = JSON.parse(await readFile(received, "utf8")) as {
    readonly argv: readonly string[];
    readonly stdin: string;
  };
  expect(seen.argv).toContain("one-off");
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

test("HACK-2949: a one-off whose values cannot be passed reports that nothing ran, with its own code", async () => {
  const f = await project();
  const code = NATIVE_OWNER_AUTHORED_RUN_ENVIRONMENT_UNSUPPORTED;
  expect(code).toBe("graph_authored_run_environment_unsupported");
  const error = await nativeAuthoredProjectRun({
    ...f,
    service: "web",
    command: COMMAND,
    invoke: async () => {
      throw new NativeRuntimeRequestError({
        message: "refused",
        nativeCode: "native_graph_foreground",
        nativeCauseCode: code,
      });
    },
  }).catch((caught: unknown) => caught);
  if (!(error instanceof NativeRuntimeRequestError)) {
    throw error;
  }
  expect(isNativeCommandNotRun(error)).toBe(true);
  const message = error.message;
  const expected = nativeOwnerPreEffectMessage(code, "hack run");
  expect(expected).toBeDefined();
  expect(message).toBe(expected ?? "");
  expect(message).toContain("hack run did not start");
  expect(message).toContain(code);
  expect(message).toContain("nothing ran");
  expect(message).toContain("hack down, then hack up");
  const failure = nativeAuthoredCommandFailure({ error, operation: "run" });
  expect(failure.code).toBe("E_LIFECYCLE_FAILED");
  expect(failure.message).toBe(message);
  expect(failure.detail).toEqual({
    status: "not_run",
    nativeCode: "native_graph_foreground",
    nativeCauseCode: code,
  });
  for (const canary of CANARIES) {
    expect(JSON.stringify(failure)).not.toContain(canary);
  }
  // An exec keeps its own refusals; the run code is a one-off's only.
  expect(nativeOwnerPreEffectMessage(code, "hack exec")).toBeUndefined();
});

test("values new since up refuse a one-off as not run, in the one-off's own words", () => {
  const cause = "graph_service_exec_environment_changed";
  const refusal = nativeAuthoredCommandNotRunRefusal(
    new NativeRuntimeRequestError({
      message: "refused",
      nativeCode: "native_graph_foreground",
      nativeCauseCode: cause,
    }),
    "hack run"
  );
  expect(refusal?.message).toContain("hack run did not start");
  expect(refusal?.message).toContain(cause);
  expect(refusal?.message).toContain("nothing ran");
  expect(refusal?.message).toContain("hack down, then hack up");
  expect(isNativeCommandNotRun(refusal)).toBe(true);
});
