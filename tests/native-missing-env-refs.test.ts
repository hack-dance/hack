import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runCli } from "../src/cli/run.ts";
import type { NativeConfigPlanResult } from "../src/lib/native-config-compiler.ts";
import {
  formatNativeMissingEnvReference,
  nativeMissingEnvReferences,
} from "../src/lib/native-missing-env-refs.ts";
import { restoreEnv } from "./helpers/env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

const realCompiler = requireTestConfigCompiler();
const ENV_NAMES = [
  "HACK_GLOBAL_CONFIG_PATH",
  "HACK_CONFIG_COMPILER_BINARY",
  "HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK",
  "HACK_EXECUTION_MODE",
  "HACK_HOME",
  "HOME",
  "CI",
] as const;
const savedEnv = new Map<string, string | undefined>();
let root = "";
let project = "";
const IMAGE = `sha256:${"a".repeat(64)}`;

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-missing-env-")));
  project = join(root, "acme-web");
  for (const name of ENV_NAMES) {
    savedEnv.set(name, process.env[name]);
    Reflect.deleteProperty(process.env, name);
  }
  process.env.HOME = join(root, "home");
  process.env.HACK_HOME = join(root, "hack-home");
  process.env.HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK = "1";
  process.env.HACK_GLOBAL_CONFIG_PATH = join(root, "global.json");
  process.env.HACK_CONFIG_COMPILER_BINARY = realCompiler;
  await writeFile(process.env.HACK_GLOBAL_CONFIG_PATH, "{}");
  await mkdir(join(project, ".hack"), { recursive: true });
  await writeFile(
    join(project, ".hack/hack.project.json"),
    JSON.stringify({
      schema_version: 1,
      name: "acme-web",
      worktree: { inherit_local: false, auto_branch: false },
      services: {
        api: {
          image: IMAGE,
          environment: {
            LOG_LEVEL: { env_ref: "LOG_LEVEL" },
            PRESENT: { env_ref: "PRESENT" },
            MODE: { literal: "x" },
          },
        },
        web: { image: IMAGE, environment: { TOKEN: { env_ref: "API_TOKEN" } } },
      },
      jobs: {
        migrate: {
          image: IMAGE,
          environment: { DB: { env_ref: "DATABASE_URL" } },
        },
      },
    })
  );
  await writeFile(
    join(project, ".hack/hack.env.default.yaml"),
    JSON.stringify({
      version: 1,
      environment: "default",
      secretsprovider: "project_key",
      values: { global: { PRESENT: "stored" } },
    })
  );
});

afterEach(async () => {
  for (const [name, value] of savedEnv) {
    restoreEnv(name, value);
  }
  savedEnv.clear();
  await rm(root, { recursive: true, force: true });
});

async function capture(args: readonly string[]) {
  const stdout: Buffer[] = [];
  const stderr: Buffer[] = [];
  const originalOut = process.stdout.write;
  const originalErr = process.stderr.write;
  process.stdout.write = ((chunk: string | Uint8Array) => {
    stdout.push(Buffer.from(chunk));
    return true;
  }) as typeof process.stdout.write;
  process.stderr.write = ((chunk: string | Uint8Array) => {
    stderr.push(Buffer.from(chunk));
    return true;
  }) as typeof process.stderr.write;
  try {
    const code = await runCli(args);
    return {
      code,
      stdout: Buffer.concat(stdout).toString(),
      stderr: Buffer.concat(stderr).toString(),
    };
  } finally {
    process.stdout.write = originalOut;
    process.stderr.write = originalErr;
  }
}

test("config plan --json lists each missing env_ref per service and job, names only", async () => {
  const result = await capture(["config", "plan", "--json", "--path", project]);
  expect(result.code).toBe(1);
  const payload = JSON.parse(result.stdout) as Record<string, unknown>;
  const missing = payload.missing_env_references as Record<string, unknown>[];
  expect(
    missing.map(({ kind, workload, variable, env_ref, document }) => ({
      kind,
      workload,
      variable,
      env_ref,
      document,
    }))
  ).toEqual([
    {
      kind: "service",
      workload: "api",
      variable: "LOG_LEVEL",
      env_ref: "LOG_LEVEL",
      document: "project",
    },
    {
      kind: "service",
      workload: "web",
      variable: "TOKEN",
      env_ref: "API_TOKEN",
      document: "project",
    },
    {
      kind: "job",
      workload: "migrate",
      variable: "DB",
      env_ref: "DATABASE_URL",
      document: "project",
    },
  ]);
  for (const item of missing) {
    expect(typeof item.line).toBe("number");
    expect(typeof item.column).toBe("number");
  }
  // The stored key is not reported, and no value is ever printed.
  expect(result.stdout).not.toContain("stored");
});

test("config plan text names the service, the key and the fix", async () => {
  const result = await capture(["config", "plan", "--path", project]);
  expect(result.code).toBe(1);
  expect(result.stdout).toContain(
    "service api expects LOG_LEVEL, which isn't set"
  );
  expect(result.stdout).toContain(
    "service web expects API_TOKEN as TOKEN, which isn't set"
  );
  expect(result.stdout).toContain("hack env set API_TOKEN");
  expect(result.stdout).not.toContain("stored");
});

test("a complete plan reports no missing references", async () => {
  await writeFile(
    join(project, ".hack/hack.env.default.yaml"),
    JSON.stringify({
      version: 1,
      environment: "default",
      secretsprovider: "project_key",
      values: {
        global: {
          PRESENT: "stored",
          LOG_LEVEL: "x",
          API_TOKEN: "x",
          DATABASE_URL: "x",
        },
      },
    })
  );
  const result = await capture(["config", "plan", "--json", "--path", project]);
  expect(result.code).toBe(0);
  expect(JSON.parse(result.stdout).missing_env_references).toEqual([]);
});

test("pointer decoding, inherited names and non-workload pointers stay safe", () => {
  const plan = {
    services: { "a/b~c": { environment: { V: { env_ref: "K" } } } },
  };
  const result = {
    ok: true,
    plan,
    environment_plan: {
      diagnostics: [
        {
          code: "missing_env_reference",
          pointer: "/services/a~1b~0c/environment/V",
          message: "",
          line: 1,
          column: 2,
        },
        {
          code: "missing_env_reference",
          pointer: "/constructor/x/environment/V",
          message: "",
          line: 3,
          column: 4,
        },
        { code: "other_code", pointer: "/x", message: "", line: 1, column: 1 },
      ],
    },
  } as unknown as NativeConfigPlanResult;
  const missing = nativeMissingEnvReferences(result);
  expect(missing).toHaveLength(2);
  expect(missing[0]).toMatchObject({
    kind: "service",
    workload: "a/b~c",
    variable: "V",
    env_ref: "K",
  });
  expect(missing[1]).toMatchObject({
    kind: "other",
    workload: null,
    env_ref: null,
  });
  expect(formatNativeMissingEnvReference(missing[1] as never)).toContain(
    "/constructor/x/environment/V expects V"
  );
});
