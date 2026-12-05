import { afterEach, beforeEach, expect, spyOn } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseNativeAuthoredReceipt } from "../../src/backends/native-authored-graph-protocol.ts";
import {
  nativeAuthoredProjectNamespace,
  saveNativeAuthoredProjectRun,
} from "../../src/backends/native-authored-project-run.ts";
import { PROJECT_ENV_KEY_FILENAME } from "../../src/constants.ts";
import { withComposeServiceEnvFingerprints } from "../../src/lib/compose-env-fingerprint.ts";
import {
  createNativeEnvFingerprintEntry,
  saveNativeEnvFingerprint,
} from "../../src/lib/native-env-fingerprint-state.ts";
import { setProjectEnvValue } from "../../src/lib/project-env-config.ts";
import { restoreEnv } from "./env.ts";
import { requireTestConfigCompiler } from "./test-config-compiler.ts";

/**
 * A started native-format project with real encrypted env layers, compiled by
 * the real config compiler, for the authored `hack exec` (HACK-2944) and
 * one-off `hack run` (HACK-2948) value tests. Only the runtime is a fixture.
 */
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
export const LAYER = "synthetic-layer-value-canary";
export const REF_TARGET = "synthetic-env-ref-target-canary";
export const SECRET = "synthetic-web-secret-canary";
export const OTHER = "synthetic-worker-only-canary";
export const CANARIES = [LAYER, REF_TARGET, SECRET, OTHER];
export const RUN = "a".repeat(32);
export const COMMAND = ["/bin/tool", "$literal; space", ""] as const;

/**
 * Registers this file's isolated home and compiler for each test. Returns the
 * current test's temporary parent directory.
 */
export function useNativeAuthoredEnvProjects(prefix: string): () => string {
  const compiler = requireTestConfigCompiler();
  let parent = "";
  let saved: Record<string, string | undefined> = {};
  beforeEach(async () => {
    saved = Object.fromEntries(KEYS.map((key) => [key, process.env[key]]));
    for (const key of KEYS) {
      Reflect.deleteProperty(process.env, key);
    }
    parent = await realpath(await mkdtemp(join(tmpdir(), prefix)));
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
  return () => parent;
}

/** A started native-format project whose run recorded its env selection. */
export async function nativeAuthoredEnvProject(
  parent: string,
  opts: { readonly record?: boolean } = {}
) {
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
  /** A one-off reply for `service`, whose member is its canonical container. */
  const oneOffReply = (service: "web" | "worker") => ({
    version: 2,
    kind: "native-graph-control-reply",
    run: RUN,
    review: review.review_id,
    result: {
      outcome: "one-off",
      one_off: {
        receipt,
        service,
        member: receipt.resources[`container:${service}`]?.id,
        container: "9".repeat(64),
        name: `hkn-${RUN}-oneoff-${"5".repeat(32)}`,
        exit_code: 0,
        stdout_base64: Buffer.from("out\n").toString("base64"),
        stderr_base64: "",
        truncated: false,
      },
    },
  });
  const runtime = { binary: join(nativeHome, "native"), home: nativeHome };
  await writeFile(runtime.binary, "#!/bin/sh\nexit 97\n");
  await chmod(runtime.binary, 0o700);
  return { scope, runtime, review, reply, oneOffReply };
}

/** Captures what reaches the terminal while `body` runs. */
export async function captured<T>(body: () => Promise<T>) {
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
