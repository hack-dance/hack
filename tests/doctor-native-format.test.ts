import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildDoctorRemediationPlanLines,
  checkNativeFormatConfig,
} from "../src/commands/doctor.ts";
import {
  ADOPTED_PROJECT_NOT_APPLICABLE_CHECKS,
  NATIVE_FORMAT_PROJECT_NOT_APPLICABLE_MESSAGE,
} from "../src/lib/doctor-adopted-project.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2923: `hack doctor` runs on a native-format project instead of
// refusing it. The checks that read Compose inputs are skipped with a named
// reason, and a `native config` check validates the native file.
const CLI = resolve(import.meta.dir, "..", "index.ts");
const COMPILER = requireTestConfigCompiler();
const IMAGE = `sha256:${"a".repeat(64)}`;
const CLI_TEST_TIMEOUT_MS = 240_000;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

type DoctorCheck = {
  readonly id: string;
  readonly status: string;
  readonly detail: string;
};

async function fixture(
  file: "hack.config.json" | "hack.project.json",
  document: Record<string, unknown> = {
    schema_version: 1,
    name: "acme-web",
    services: { web: { image: IMAGE } },
  }
) {
  const outer = await realpath(
    await mkdtemp(join(tmpdir(), "hack-doctor-native-"))
  );
  roots.push(outer);
  const root = join(outer, "acme-web");
  await mkdir(join(root, ".hack"), { recursive: true, mode: 0o700 });
  await chmod(root, 0o700);
  await writeFile(join(root, ".hack", file), JSON.stringify(document));
  // A docker stub that is never usable: doctor's Docker checks stay offline.
  const bin = join(outer, "bin");
  await mkdir(bin, { mode: 0o700 });
  await writeFile(join(bin, "docker"), "#!/bin/sh\nexit 1\n", { mode: 0o700 });
  return { outer, root, bin };
}

async function doctor(
  h: Awaited<ReturnType<typeof fixture>>,
  argv: readonly string[] = ["--json"]
) {
  const state = join(h.outer, "state");
  await mkdir(state, { recursive: true });
  const child = Bun.spawn(
    [process.execPath, CLI, "doctor", "--path", h.root, ...argv],
    {
      cwd: h.root,
      env: privateCliEnv({
        root: h.outer,
        env: {
          HACK_HOME: state,
          HACK_GLOBAL_CONFIG_PATH: join(state, "hack.config.json"),
          HACK_NO_INTERACTIVE: "1",
          HACK_LOGGER: "console",
          HACK_RUNTIME_BACKEND: "compose",
          HACK_DAEMON_AUTOSTART_DISABLE: "1",
          HACK_CONFIG_COMPILER_BINARY: COMPILER,
          XDG_CACHE_HOME: join(h.outer, "cache"),
          PATH: `${h.bin}:/usr/bin:/bin`,
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [exit, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { exit, stdout, stderr };
}

function checksOf(stdout: string): Map<string, DoctorCheck> {
  const parsed = JSON.parse(stdout) as {
    readonly ok: boolean;
    readonly data: { readonly checks: readonly DoctorCheck[] };
  };
  expect(parsed.ok).toBe(true);
  return new Map(parsed.data.checks.map((check) => [check.id, check]));
}

for (const file of ["hack.config.json", "hack.project.json"] as const) {
  test(
    `doctor runs on a native-format project (${file}) and skips Compose-input checks with a named reason`,
    async () => {
      const h = await fixture(file);
      const run = await doctor(h);
      expect(run.stdout + run.stderr).not.toContain("E_NATIVE_PROJECT");
      const checks = checksOf(run.stdout);
      expect(checks.get("project")).toMatchObject({
        status: "ok",
        detail: `Native-format project at ${join(h.root, ".hack")}. It has no Compose inputs, so the checks that read them are skipped; the native config check validates its file.`,
      });
      expect(checks.get("native config")).toMatchObject({
        status: "ok",
        detail: `${join(h.root, ".hack", file)} is valid.`,
      });
      for (const id of ADOPTED_PROJECT_NOT_APPLICABLE_CHECKS) {
        expect(checks.get(id)).toMatchObject({
          status: "ok",
          detail: NATIVE_FORMAT_PROJECT_NOT_APPLICABLE_MESSAGE,
        });
      }
      // The env key audit still runs for the project.
      expect(checks.get("env key")).toBeDefined();
    },
    CLI_TEST_TIMEOUT_MS
  );
}

test(
  "an invalid native file is a native config warning, not a refusal",
  async () => {
    const h = await fixture("hack.config.json", {
      schema_version: 1,
      name: "acme-web",
      services: { web: { image: IMAGE, unknown_field: true } },
    });
    const run = await doctor(h);
    expect(run.stdout + run.stderr).not.toContain("E_NATIVE_PROJECT");
    expect(checksOf(run.stdout).get("native config")).toMatchObject({
      status: "warn",
    });
    expect(checksOf(run.stdout).get("native config")?.detail).toContain(
      "Run hack config validate for details."
    );
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a native file next to Compose inputs still refuses as a conflict",
  async () => {
    const h = await fixture("hack.project.json");
    await writeFile(
      join(h.root, ".hack/docker-compose.yml"),
      "services:\n  web:\n    image: acme/web:1\n"
    );
    const run = await doctor(h);
    expect(run.stdout + run.stderr).toContain("E_NATIVE_PROJECT_CONFLICT");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "--fix plans no change to the native file, and leaves the project untouched",
  async () => {
    const h = await fixture("hack.config.json");
    const before = (await readdir(join(h.root, ".hack"))).sort();
    const lines = await buildDoctorRemediationPlanLines({
      startDir: h.root,
      migrateEnvConfig: false,
    });
    expect(
      lines.some((line) =>
        line.endsWith(
          "Leave the native-format project's file to 'hack config validate' and its editor; --fix changes none of it."
        )
      )
    ).toBe(true);
    expect((await readdir(join(h.root, ".hack"))).sort()).toEqual(before);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "the explicit doctor modes refuse a native-format project with a named reason",
  async () => {
    const h = await fixture("hack.config.json");
    for (const argv of [
      ["--domain-migration", "preview"],
      ["--native-run-mapping", "inspect"],
      ["--native-cleanup", "inspect"],
    ]) {
      const run = await doctor(h, argv);
      expect(run.exit).not.toBe(0);
      expect(run.stdout + run.stderr).not.toContain("E_NATIVE_PROJECT");
      expect(run.stdout + run.stderr).toContain(
        `hack doctor ${argv[0]} inspects Compose-format or legacy native project state; this project is native-format, so it has none.`
      );
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "native config agrees with config validate: a tag image warns when the native engine is selected",
  async () => {
    const h = await fixture("hack.config.json", {
      schema_version: 1,
      name: "acme-web",
      services: { web: { image: "nginx:latest" } },
    });
    const project = {
      projectRoot: h.root,
      projectDir: join(h.root, ".hack"),
      projectDirName: ".hack" as const,
      state: "active" as const,
      source: "native-format" as const,
      nativeFile: join(h.root, ".hack/hack.config.json"),
    };
    const saved = {
      backend: process.env.HACK_RUNTIME_BACKEND,
      compiler: process.env.HACK_CONFIG_COMPILER_BINARY,
    };
    process.env.HACK_CONFIG_COMPILER_BINARY = COMPILER;
    try {
      process.env.HACK_RUNTIME_BACKEND = "compose";
      expect(await checkNativeFormatConfig(project)).toMatchObject({
        status: "ok",
      });
      process.env.HACK_RUNTIME_BACKEND = "native";
      const native = await checkNativeFormatConfig(project);
      expect(native.status).toBe("warn");
      expect(native.message).toContain("native_graph_admission");
    } finally {
      for (const [key, value] of [
        ["HACK_RUNTIME_BACKEND", saved.backend],
        ["HACK_CONFIG_COMPILER_BINARY", saved.compiler],
      ] as const) {
        if (value === undefined) {
          delete process.env[key];
        } else {
          process.env[key] = value;
        }
      }
    }
  },
  CLI_TEST_TIMEOUT_MS
);
