import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { __testOnlyProjectsCommand } from "../src/commands/projects.ts";
import {
  findDeadProjectRegistrations,
  findMissingWorktreeRecords,
  type RegisteredProject,
  readProjectsRegistry,
  removeProjectsById,
  removeWorktreeRecords,
} from "../src/lib/projects-registry.ts";
import type { RuntimeProject } from "../src/lib/runtime-projects.ts";
import { requireFixtureRoot } from "./helpers/fixture-root.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

let tempDir: string | null = null;
let originalHackHome: string | undefined;
let originalGlobalConfigPath: string | undefined;

beforeEach(async () => {
  originalHackHome = process.env.HACK_HOME;
  originalGlobalConfigPath = process.env.HACK_GLOBAL_CONFIG_PATH;
  Reflect.deleteProperty(process.env, "HACK_GLOBAL_CONFIG_PATH");
  tempDir = await mkdtemp(join(tmpdir(), "hack-projects-prune-"));
  process.env.HACK_HOME = join(tempDir, "hack-home");
});

afterEach(async () => {
  restoreEnv("HACK_HOME", originalHackHome);
  restoreEnv("HACK_GLOBAL_CONFIG_PATH", originalGlobalConfigPath);
  if (tempDir) {
    await rm(tempDir, { recursive: true, force: true });
    tempDir = null;
  }
});

function restoreEnv(key: string, value: string | undefined): void {
  if (value === undefined) {
    Reflect.deleteProperty(process.env, key);
  } else {
    process.env[key] = value;
  }
}

function buildRegistration(opts: {
  readonly id: string;
  readonly name: string;
  readonly repoRoot: string;
}): RegisteredProject {
  return {
    id: opts.id,
    name: opts.name,
    repoRoot: opts.repoRoot,
    projectDirName: ".hack",
    projectDir: join(opts.repoRoot, ".hack"),
    createdAt: "2026-01-01T00:00:00.000Z",
  };
}

async function writeRegistry(
  projects: readonly RegisteredProject[]
): Promise<void> {
  const hackHome = process.env.HACK_HOME;
  if (!hackHome) {
    throw new Error("HACK_HOME not set");
  }
  const path = join(hackHome, "projects.json");
  await mkdir(dirname(path), { recursive: true });
  await writeFile(
    path,
    `${JSON.stringify({ version: 1, projects }, null, 2)}\n`
  );
}

async function createLiveRepo(name: string): Promise<string> {
  if (!tempDir) {
    throw new Error("tempDir not set");
  }
  const repoRoot = join(tempDir, name);
  await mkdir(join(repoRoot, ".hack"), { recursive: true });
  return repoRoot;
}

test("findDeadProjectRegistrations flags only entries with a missing repo root", async () => {
  const liveRoot = await createLiveRepo("live-repo");
  const live = buildRegistration({
    id: "live00000001",
    name: "live",
    repoRoot: liveRoot,
  });
  const dead = buildRegistration({
    id: "dead00000001",
    name: "dead",
    repoRoot: join(
      requireFixtureRoot(tempDir, "projects-prune fixture"),
      "gone",
      "hack-project-stale"
    ),
  });

  const found = await findDeadProjectRegistrations({
    projects: [live, dead],
  });

  expect(found).toHaveLength(1);
  expect(found[0]?.project.id).toBe("dead00000001");
  expect(found[0]?.reason).toBe("missing repo root");
});

test("findDeadProjectRegistrations returns empty for an empty registry", async () => {
  const found = await findDeadProjectRegistrations({ projects: [] });
  expect(found).toEqual([]);
});

test("prune removes dead entries from the registry and keeps live ones", async () => {
  const liveRoot = await createLiveRepo("live-repo");
  const live = buildRegistration({
    id: "live00000001",
    name: "live",
    repoRoot: liveRoot,
  });
  const dead = buildRegistration({
    id: "dead00000001",
    name: "dead",
    repoRoot: join(
      requireFixtureRoot(tempDir, "projects-prune fixture"),
      "gone",
      "hack-project-stale"
    ),
  });
  await writeRegistry([live, dead]);

  const registry = await readProjectsRegistry();
  expect(registry.projects).toHaveLength(2);

  const found = await findDeadProjectRegistrations({
    projects: registry.projects,
  });
  const { removed } = await removeProjectsById({
    ids: found.map((entry) => entry.project.id),
  });

  expect(removed.map((entry) => entry.id)).toEqual(["dead00000001"]);

  const after = await readProjectsRegistry();
  expect(after.projects.map((entry) => entry.id)).toEqual(["live00000001"]);
});

test("project-scoped prune selects only one project family", () => {
  const alpha = buildRegistration({
    id: "alpha0000001",
    name: "alpha",
    repoRoot: "/missing/alpha",
  });
  const beta = buildRegistration({
    id: "beta00000001",
    name: "beta",
    repoRoot: "/missing/beta",
  });
  const runtime = [
    runtimeProject("alpha"),
    runtimeProject("alpha--feature-one"),
    runtimeProject("beta--feature-two"),
  ];

  expect(
    __testOnlyProjectsCommand
      .filterPruneRegistryProjects({ projects: [alpha, beta], filter: "alpha" })
      .map((project) => project.name)
  ).toEqual(["alpha"]);
  expect(
    __testOnlyProjectsCommand
      .filterPruneRuntimeProjects({ runtime, filter: "alpha" })
      .map((project) => project.project)
  ).toEqual(["alpha", "alpha--feature-one"]);
});

function runtimeProject(project: string): RuntimeProject {
  return {
    project,
    workingDir: `/missing/${project}`,
    services: new Map(),
    isGlobal: false,
  };
}

test("prune dry-run leaves a missing registration intact", async () => {
  const dead = buildRegistration({
    id: "preview000001",
    name: "preview",
    repoRoot: join(
      requireFixtureRoot(tempDir, "projects-prune fixture"),
      "gone"
    ),
  });
  await writeRegistry([dead]);
  const { runCli } = await import("../src/cli/run.ts");
  expect(
    await runCli([
      "projects",
      "prune",
      "--project",
      "preview",
      "--dry-run",
      "--json",
    ])
  ).toBe(0);
  expect(
    (await readProjectsRegistry()).projects.map((project) => project.id)
  ).toEqual([dead.id]);
});

test("project-scoped prune accepts one legacy alias and refuses competing registry or runtime identities", () => {
  const legacy = buildRegistration({
    id: "legacy",
    name: "my_app",
    repoRoot: "/missing/legacy",
  });
  const other = buildRegistration({
    id: "other",
    name: "my-app",
    repoRoot: "/missing/other",
  });
  expect(
    __testOnlyProjectsCommand.filterPruneRegistryProjects({
      projects: [legacy],
      filter: "my-app",
    })
  ).toEqual([legacy]);
  expect(() =>
    __testOnlyProjectsCommand.filterPruneRegistryProjects({
      projects: [legacy, other],
      filter: "my-app",
    })
  ).toThrow("Ambiguous project name");
  const runtime = [runtimeProject("my_app"), runtimeProject("my_app--feature")];
  expect(
    __testOnlyProjectsCommand.filterPruneRuntimeProjects({
      runtime,
      filter: "my-app",
    })
  ).toEqual(runtime);
  expect(() =>
    __testOnlyProjectsCommand.filterPruneRuntimeProjects({
      runtime: [...runtime, runtimeProject("my-app--other")],
      filter: "my-app",
    })
  ).toThrow("Ambiguous project name");
});

test("prune removes missing worktree records of a project that stays", async () => {
  const liveRoot = await createLiveRepo("live-repo");
  const kept = await createLiveRepo("live-repo-wt-kept");
  const gone = join(
    requireFixtureRoot(tempDir, "projects-prune fixture"),
    "gone",
    "live-repo-wt-old"
  );
  const live: RegisteredProject = {
    ...buildRegistration({
      id: "live00000001",
      name: "live",
      repoRoot: liveRoot,
    }),
    worktrees: [
      { path: kept, branch: "kept", lastSeenAt: "2026-01-01T00:00:00.000Z" },
      { path: gone, branch: "old", lastSeenAt: "2026-01-01T00:00:00.000Z" },
    ],
  };
  await writeRegistry([live]);

  const registry = await readProjectsRegistry();
  const found = await findMissingWorktreeRecords({
    projects: registry.projects,
  });
  expect(found.map((entry) => [entry.project.id, entry.worktree.path])).toEqual(
    [["live00000001", gone]]
  );
  expect(found[0]?.reason).toBe("missing worktree path");

  const { removed } = await removeWorktreeRecords({
    records: found.map((entry) => ({
      id: entry.project.id,
      path: entry.worktree.path,
    })),
  });
  expect(removed).toEqual([{ id: "live00000001", path: gone }]);
  const after = await readProjectsRegistry();
  expect(after.projects).toHaveLength(1);
  expect(after.projects[0]?.worktrees?.map((w) => w.path)).toEqual([kept]);
});

test("a worktree restored after the preview keeps its record", async () => {
  const liveRoot = await createLiveRepo("live-repo-restored");
  const back = join(
    requireFixtureRoot(tempDir, "projects-prune fixture"),
    "gone",
    "live-repo-wt-back"
  );
  const live: RegisteredProject = {
    ...buildRegistration({
      id: "live00000002",
      name: "live-restored",
      repoRoot: liveRoot,
    }),
    worktrees: [
      { path: back, branch: "back", lastSeenAt: "2026-01-01T00:00:00.000Z" },
    ],
  };
  await writeRegistry([live]);
  const found = await findMissingWorktreeRecords({
    projects: (await readProjectsRegistry()).projects,
  });
  expect(found).toHaveLength(1);

  // The checkout comes back between the preview and the confirmed removal.
  await mkdir(back, { recursive: true });
  const { removed } = await removeWorktreeRecords({
    records: found.map((entry) => ({
      id: entry.project.id,
      path: entry.worktree.path,
    })),
  });
  expect(removed).toEqual([]);
  const after = await readProjectsRegistry();
  expect(after.projects[0]?.worktrees?.map((w) => w.path)).toEqual([back]);
});

test("prune reports only the worktree records it actually removed", async () => {
  const liveRoot = await createLiveRepo("live-repo-reported");
  const root = requireFixtureRoot(tempDir, "projects-prune fixture");
  const back = join(root, "gone", "live-repo-wt-reported-back");
  const gone = join(root, "gone", "live-repo-wt-reported-gone");
  const live: RegisteredProject = {
    ...buildRegistration({
      id: "live00000003",
      name: "live-reported",
      repoRoot: liveRoot,
    }),
    worktrees: [
      { path: back, branch: "back", lastSeenAt: "2026-01-01T00:00:00.000Z" },
      { path: gone, branch: "gone", lastSeenAt: "2026-01-01T00:00:00.000Z" },
    ],
  };
  await writeRegistry([live]);
  const worktrees = await findMissingWorktreeRecords({
    projects: (await readProjectsRegistry()).projects,
  });
  expect(worktrees).toHaveLength(2);

  // One checkout comes back between the preview and the confirmed prune.
  await mkdir(back, { recursive: true });
  const removed = await __testOnlyProjectsCommand.applyPrune({
    candidates: [],
    worktrees,
    orphaned: [],
  });
  expect(removed.worktrees.map((entry) => entry.worktree.path)).toEqual([gone]);
});

test("a project being pruned contributes no separate worktree records", async () => {
  const root = requireFixtureRoot(tempDir, "projects-prune fixture");
  const dead: RegisteredProject = {
    ...buildRegistration({
      id: "dead00000001",
      name: "dead",
      repoRoot: join(root, "gone", "dead"),
    }),
    worktrees: [
      {
        path: join(root, "gone", "dead-wt"),
        branch: "x",
        lastSeenAt: "2026-01-01T00:00:00.000Z",
      },
    ],
  };
  const candidates = await findDeadProjectRegistrations({ projects: [dead] });
  expect(
    await __testOnlyProjectsCommand.collectPruneWorktreeCandidates({
      projects: [dead],
      removing: candidates,
    })
  ).toEqual([]);
});

test("CLI prune previews and removes only absent roots, preserving live non-Compose checkouts", async () => {
  const root = requireFixtureRoot(tempDir, "projects-prune fixture");
  const live = buildRegistration({
    id: "live",
    name: "native",
    repoRoot: await createLiveRepo("native"),
  });
  const missing = buildRegistration({
    id: "dead",
    name: "gone",
    repoRoot: join(root, "gone"),
  });
  await writeRegistry([live, missing]);
  const invoke = async (flags: string[]) => {
    const child = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "../index.ts"),
        "projects",
        "prune",
        "--json",
        ...flags,
      ],
      {
        cwd: root,
        env: privateCliEnv({ root, env: { HACK_HOME: process.env.HACK_HOME } }),
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(code, stderr).toBe(0);
    return JSON.parse(stdout).data;
  };
  expect(
    (await invoke(["--dry-run"])).registryCandidates.map(
      (p: { name: string }) => p.name
    )
  ).toEqual(["gone"]);
  expect((await readProjectsRegistry()).projects).toHaveLength(2);
  await mkdir(missing.repoRoot);
  expect(
    (await removeProjectsById({ ids: [missing.id], onlyMissingRoots: true }))
      .removed
  ).toEqual([]);
  await rm(missing.repoRoot, { recursive: true });
  expect(
    (await invoke([])).removedRegistryEntries.map((p: { id: string }) => p.id)
  ).toEqual(["dead"]);
  expect((await readProjectsRegistry()).projects.map((p) => p.id)).toEqual([
    "live",
  ]);
});
