import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createRuntimeCache } from "../src/daemon/runtime-cache.ts";
import {
  isTempRootedProjectPath,
  pruneMissingTempRootProjects,
  readProjectsRegistry,
} from "../src/lib/projects-registry.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const REPO_ROOT = resolve(import.meta.dir, "..");
const CLI_ENTRYPOINT = resolve(REPO_ROOT, "src/index.ts");
const tempDirs: string[] = [];
const originalHackHome = process.env.HACK_HOME;
const originalGlobalConfigPath = process.env.HACK_GLOBAL_CONFIG_PATH;
const originalTmpDir = process.env.TMPDIR;

afterEach(async () => {
  if (originalHackHome === undefined) {
    Reflect.deleteProperty(process.env, "HACK_HOME");
  } else {
    process.env.HACK_HOME = originalHackHome;
  }
  if (originalGlobalConfigPath === undefined) {
    Reflect.deleteProperty(process.env, "HACK_GLOBAL_CONFIG_PATH");
  } else {
    process.env.HACK_GLOBAL_CONFIG_PATH = originalGlobalConfigPath;
  }
  if (originalTmpDir === undefined) {
    Reflect.deleteProperty(process.env, "TMPDIR");
  } else {
    process.env.TMPDIR = originalTmpDir;
  }
  for (const dir of tempDirs.splice(0)) {
    await rm(dir, { recursive: true, force: true });
  }
});

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

test("isTempRootedProjectPath matches paths inside temp roots only (HACK-3245)", () => {
  expect(isTempRootedProjectPath("/tmp/hack-e2e-123")).toBe(true);
  expect(isTempRootedProjectPath("/private/tmp/hack-e2e-123")).toBe(true);
  expect(isTempRootedProjectPath("/var/tmp/fixture-app")).toBe(true);
  expect(isTempRootedProjectPath("/private/var/tmp/fixture-app")).toBe(true);
  expect(isTempRootedProjectPath("/var/folders/aa/bb/T/fixture-app")).toBe(
    true
  );
  expect(
    isTempRootedProjectPath("/private/var/folders/aa/bb/T/fixture-app")
  ).toBe(true);
  expect(isTempRootedProjectPath(join(tmpdir(), "fixture-app"))).toBe(true);

  // Root directories themselves, prefix lookalikes, and normal user paths are false.
  expect(isTempRootedProjectPath("/tmp")).toBe(false);
  expect(isTempRootedProjectPath("/tmp-real/app")).toBe(false);
  expect(isTempRootedProjectPath("/var/tmp-real/app")).toBe(false);
  expect(isTempRootedProjectPath("/Users/example/dev/my-app")).toBe(false);
  expect(isTempRootedProjectPath("/home/example/workspace/my-app")).toBe(false);
});

test("isTempRootedProjectPath ignores overly broad TMPDIR such as HOME or root (HACK-3245)", () => {
  const home = homedir();
  const checkoutInHome = join(home, "workspace", "real-project");

  for (const unsafeTmp of [home, "/", "/Users", "/home", "/var"]) {
    process.env.TMPDIR = unsafeTmp;
    expect(isTempRootedProjectPath(checkoutInHome)).toBe(false);
    // Built-in OS temp roots remain active even when TMPDIR is unsafe.
    expect(isTempRootedProjectPath("/tmp/fixture-app")).toBe(true);
  }
});

test("pruneMissingTempRootProjects drops vanished temp fixtures while keeping live temp and non-temp entries (HACK-3245)", async () => {
  const hackHome = await makeTempDir("hack-home-temp-prune-");
  const liveTempRoot = await makeTempDir("hack-live-temp-proj-");
  const goneTempRoot = await makeTempDir("hack-gone-temp-proj-");
  await rm(goneTempRoot, { recursive: true, force: true });

  process.env.HACK_HOME = hackHome;
  process.env.HACK_GLOBAL_CONFIG_PATH = join(hackHome, "hack.config.json");

  const registryPath = join(hackHome, "projects.json");
  await writeFile(
    registryPath,
    `${JSON.stringify(
      {
        version: 1,
        projects: [
          {
            id: "gone-temp-id",
            name: "gone-temp",
            repoRoot: goneTempRoot,
            projectDirName: ".hack",
            projectDir: join(goneTempRoot, ".hack"),
            createdAt: "2026-01-01T00:00:00.000Z",
          },
          {
            id: "live-temp-id",
            name: "live-temp",
            repoRoot: liveTempRoot,
            projectDirName: ".hack",
            projectDir: join(liveTempRoot, ".hack"),
            createdAt: "2026-01-01T00:00:00.000Z",
          },
          {
            id: "missing-user-id",
            name: "missing-user-checkout",
            repoRoot: "/nonexistent-user-workspace/example-app",
            projectDirName: ".hack",
            projectDir: "/nonexistent-user-workspace/example-app/.hack",
            createdAt: "2026-01-01T00:00:00.000Z",
          },
        ],
      },
      null,
      2
    )}\n`
  );

  const result = await pruneMissingTempRootProjects();
  expect(result.removed.map((project) => project.id)).toEqual(["gone-temp-id"]);
  expect(result.registry.projects.map((project) => project.id)).toEqual([
    "live-temp-id",
    "missing-user-id",
  ]);

  const reread = await readProjectsRegistry();
  expect(reread.projects.map((project) => project.id)).toEqual([
    "live-temp-id",
    "missing-user-id",
  ]);
});

test("pruneMissingTempRootProjects defers immediately when the registry lock is busy (HACK-3245)", async () => {
  const hackHome = await makeTempDir("hack-home-temp-prune-busy-");
  const goneTempRoot = await makeTempDir("hack-gone-busy-temp-");
  await rm(goneTempRoot, { recursive: true, force: true });

  process.env.HACK_HOME = hackHome;
  process.env.HACK_GLOBAL_CONFIG_PATH = join(hackHome, "hack.config.json");

  await writeFile(
    join(hackHome, "projects.json"),
    `${JSON.stringify(
      {
        version: 1,
        projects: [
          {
            id: "gone-busy-id",
            name: "gone-busy",
            repoRoot: goneTempRoot,
            projectDirName: ".hack",
            projectDir: join(goneTempRoot, ".hack"),
            createdAt: "2026-01-01T00:00:00.000Z",
          },
        ],
      },
      null,
      2
    )}\n`
  );
  // Hold the registry lock with our own live PID so pruning sees active contention.
  await writeFile(
    join(hackHome, "projects.json.lock"),
    `${JSON.stringify({
      version: 1,
      pid: process.pid,
      token: "test-busy-lock",
      createdAt: new Date().toISOString(),
    })}\n`
  );

  const startedAt = performance.now();
  const result = await pruneMissingTempRootProjects();
  const elapsedMs = performance.now() - startedAt;

  expect(elapsedMs).toBeLessThan(2000);
  expect(result.removed).toEqual([]);
  expect(result.registry.projects.map((project) => project.id)).toEqual([
    "gone-busy-id",
  ]);
});

test("hack projects --json drops a deleted temp fixture with no prompt (HACK-3245)", async () => {
  const hackHome = await makeTempDir("hack-cli-temp-prune-home-");
  const childTmp = await makeTempDir("hack-cli-temp-prune-tmp-");
  const liveTempRoot = await mkdtemp(join(childTmp, "live-"));
  const goneTempRoot = await mkdtemp(join(childTmp, "gone-"));
  await mkdir(join(liveTempRoot, ".hack"), { recursive: true });
  await writeFile(
    join(liveTempRoot, ".hack", "hack.config.json"),
    `${JSON.stringify({ name: "live-temp-proj" }, null, 2)}\n`
  );
  await writeFile(
    join(liveTempRoot, ".hack", "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:latest\n"
  );
  await rm(goneTempRoot, { recursive: true, force: true });

  const registryPath = join(hackHome, "projects.json");
  await writeFile(
    registryPath,
    `${JSON.stringify(
      {
        version: 1,
        projects: [
          {
            id: "gone-fixture-id",
            name: "gone-fixture",
            repoRoot: goneTempRoot,
            projectDirName: ".hack",
            projectDir: join(goneTempRoot, ".hack"),
            createdAt: "2026-01-01T00:00:00.000Z",
          },
          {
            id: "live-fixture-id",
            name: "live-temp-proj",
            repoRoot: liveTempRoot,
            projectDirName: ".hack",
            projectDir: join(liveTempRoot, ".hack"),
            createdAt: "2026-01-01T00:00:00.000Z",
          },
        ],
      },
      null,
      2
    )}\n`
  );

  const proc = Bun.spawn(
    [process.execPath, CLI_ENTRYPOINT, "projects", "--json", "--no-daemon"],
    {
      cwd: hackHome,
      env: privateCliEnv({
        root: hackHome,
        env: {
          HACK_HOME: hackHome,
          HACK_GLOBAL_CONFIG_PATH: join(hackHome, "hack.config.json"),
          DOCKER_HOST: `unix://${join(hackHome, "no-docker.sock")}`,
          TMPDIR: childTmp,
          NO_COLOR: "1",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [exitCode, stdout] = await Promise.all([
    proc.exited,
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);

  expect(exitCode).toBe(0);
  const parsed = JSON.parse(stdout) as {
    readonly projects: readonly { readonly name: string }[];
  };
  const names = parsed.projects.map((project) => project.name);
  expect(names).not.toContain("gone-fixture");
  expect(names).toContain("live-temp-proj");

  const persisted = JSON.parse(await readFile(registryPath, "utf8")) as {
    readonly projects: readonly { readonly id: string }[];
  };
  expect(persisted.projects.map((project) => project.id)).toEqual([
    "live-fixture-id",
  ]);
}, 20_000);

test("daemon runtime cache prunes missing temp-rooted projects on startup and listing (HACK-3245)", async () => {
  let pruneCalls = 0;
  const cache = createRuntimeCache({
    deps: {
      pruneMissingTempRootProjects: async () => {
        pruneCalls += 1;
        return {
          registry: { version: 1, projects: [] },
          removed: [],
        };
      },
      readAutostartServiceReady: async () => false,
    },
  });

  await cache.refresh({ reason: "startup" });
  expect(pruneCalls).toBe(1);

  await cache.getProjectsPayload({
    filter: null,
    includeGlobal: false,
    includeUnregistered: false,
    includeMeta: false,
  });
  expect(pruneCalls).toBe(2);
}, 15_000);

test("hack projects --json preserves missing checkouts inside the active temp sandbox while pruning external temp leftovers (HACK-3245)", async () => {
  const sandboxRoot = await makeTempDir("hack-cli-sandbox-");
  const stateDir = join(sandboxRoot, "state");
  await mkdir(stateDir, { recursive: true });
  const sandboxGone = join(sandboxRoot, "gone-checkout");
  const externalTmp = await makeTempDir("hack-cli-external-tmp-");
  const externalGone = join(externalTmp, "leaked-fixture");

  const registryPath = join(stateDir, "projects.json");
  await writeFile(
    registryPath,
    `${JSON.stringify(
      {
        version: 1,
        projects: [
          {
            id: "sandbox-gone-id",
            name: "sandbox-gone",
            repoRoot: sandboxGone,
            projectDirName: ".hack",
            projectDir: join(sandboxGone, ".hack"),
            createdAt: "2026-01-01T00:00:00.000Z",
          },
          {
            id: "external-gone-id",
            name: "external-gone",
            repoRoot: externalGone,
            projectDirName: ".hack",
            projectDir: join(externalGone, ".hack"),
            createdAt: "2026-01-01T00:00:00.000Z",
          },
        ],
      },
      null,
      2
    )}\n`
  );

  const proc = Bun.spawn(
    [process.execPath, CLI_ENTRYPOINT, "projects", "--json", "--no-daemon"],
    {
      cwd: sandboxRoot,
      env: privateCliEnv({
        root: sandboxRoot,
        env: {
          HACK_HOME: stateDir,
          HACK_GLOBAL_CONFIG_PATH: join(stateDir, "hack.config.json"),
          DOCKER_HOST: `unix://${join(sandboxRoot, "no-docker.sock")}`,
          TMPDIR: externalTmp,
          NO_COLOR: "1",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [exitCode, stdout, stderr] = await Promise.all([
    proc.exited,
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);

  expect(exitCode, stderr).toBe(0);
  const parsed = JSON.parse(stdout) as {
    readonly projects: readonly {
      readonly project_id: string;
      readonly status: string;
    }[];
  };
  expect(parsed.projects).toContainEqual(
    expect.objectContaining({
      project_id: "sandbox-gone-id",
      status: "missing",
    })
  );
  expect(
    parsed.projects.some((project) => project.project_id === "external-gone-id")
  ).toBe(false);

  const persisted = JSON.parse(await readFile(registryPath, "utf8")) as {
    readonly projects: readonly { readonly id: string }[];
  };
  expect(persisted.projects.map((project) => project.id)).toEqual([
    "sandbox-gone-id",
  ]);
}, 20_000);
