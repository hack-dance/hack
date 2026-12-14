import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  projectViewForBranch,
  resolveBranchForProjectView,
  resolveRawRequestedBranchFilter,
  resolveRequestedBranchFilter,
} from "../src/commands/projects-branch-filter.ts";
import { recordBranchUsage } from "../src/lib/branch-usage.ts";
import type { ProjectView } from "../src/lib/project-views.ts";
import { runFixtureGit } from "./helpers/fixture-git.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const CLI = resolve(import.meta.dir, "..", "index.ts");
const roots: string[] = [];

afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

async function runCmd(opts: {
  readonly cmd: readonly string[];
  readonly cwd: string;
  readonly env: Record<string, string>;
}) {
  const child = Bun.spawn([...opts.cmd], {
    cwd: opts.cwd,
    env: opts.env,
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: 20_000,
  });
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { code, stdout, stderr };
}

async function createDetachedWorktreeFixture(opts: {
  readonly projectName: string;
  readonly devHost: string;
}) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-detached-status-"))
  );
  roots.push(root);

  const primaryRoot = join(root, "repo-primary");
  const detachedRoot = join(root, "repo-detached");
  const binDir = join(root, "bin");
  const hackHome = join(root, "hack-home");

  await mkdir(join(primaryRoot, ".hack"), { recursive: true, mode: 0o700 });
  await mkdir(binDir, { recursive: true, mode: 0o700 });
  await mkdir(hackHome, { recursive: true, mode: 0o700 });

  await writeFile(
    join(primaryRoot, ".hack", "hack.config.json"),
    JSON.stringify(
      {
        name: opts.projectName,
        dev_host: opts.devHost,
        worktree: { auto_branch: true },
      },
      null,
      2
    )
  );
  await writeFile(
    join(primaryRoot, ".hack", "docker-compose.yml"),
    [
      `name: ${opts.projectName}`,
      "services:",
      "  web:",
      "    image: example/web:1",
      "  api:",
      "    image: example/api:1",
      "",
    ].join("\n")
  );
  await writeFile(join(primaryRoot, "README.md"), "# sample\n");

  const baseEnv = privateCliEnv({
    root,
    env: {
      HACK_HOME: hackHome,
      HACK_RUNTIME_BACKEND: "compose",
      PATH: `${binDir}:${process.env.PATH ?? ""}`,
    },
  });

  const gitInit = await runFixtureGit({
    args: ["init", "-b", "main"],
    cwd: primaryRoot,
    env: baseEnv,
  });
  expect(gitInit.exitCode).toBe(0);

  const gitAdd = await runFixtureGit({
    args: ["add", "."],
    cwd: primaryRoot,
    env: baseEnv,
  });
  expect(gitAdd.exitCode).toBe(0);

  const gitCommit = await runFixtureGit({
    args: [
      "-c",
      "user.name=Hack Test",
      "-c",
      "user.email=test@example.com",
      "commit",
      "-m",
      "init",
    ],
    cwd: primaryRoot,
    env: baseEnv,
  });
  expect(gitCommit.exitCode).toBe(0);

  const worktreeAdd = await runFixtureGit({
    args: ["worktree", "add", "--detach", detachedRoot, "HEAD"],
    cwd: primaryRoot,
    env: baseEnv,
  });
  expect(worktreeAdd.exitCode).toBe(0);

  const resolvedDetachedRoot = await realpath(detachedRoot);
  const resolvedPrimaryRoot = await realpath(primaryRoot);

  // Stub docker responding to `docker ps -a --format ...` (used by readRuntimeProjects)
  // and `docker compose ... ps ... --format json` (used by hack ps).
  const dockerStub = `#!/bin/sh
base_proj="\${COMPOSE_PROJECT_NAME:-${opts.projectName}}"
if [ "$1" = "ps" ]; then
  printf '%s\\n' "{\\"ID\\":\\"cid-base-web\\",\\"Names\\":\\"\${base_proj}-web-1\\",\\"Image\\":\\"example/web:1\\",\\"State\\":\\"running\\",\\"Status\\":\\"Up 5 minutes\\",\\"Ports\\":\\"0.0.0.0:3000->3000/tcp\\",\\"Labels\\":\\"com.docker.compose.project=\${base_proj},com.docker.compose.service=web,com.docker.compose.project.working_dir=${resolvedPrimaryRoot}/.hack\\"}"
  printf '%s\\n' '{"ID":"cid-feat-web","Names":"${opts.projectName}--feat-a-web-1","Image":"example/web:1","State":"running","Status":"Up 3 minutes","Ports":"0.0.0.0:3001->3000/tcp","Labels":"com.docker.compose.project=${opts.projectName}--feat-a,com.docker.compose.service=web,com.docker.compose.project.working_dir=${resolvedDetachedRoot}/.hack"}'
  printf '%s\\n' '{"ID":"cid-other-api","Names":"${opts.projectName}--other-b-api-1","Image":"example/api:1","State":"running","Status":"Up 1 minute","Ports":"0.0.0.0:3002->4000/tcp","Labels":"com.docker.compose.project=${opts.projectName}--other-b,com.docker.compose.service=api,com.docker.compose.project.working_dir=${resolvedPrimaryRoot}/.hack"}'
  exit 0
fi
if [ "$1" = "inspect" ]; then
  printf '[]\\n'
  exit 0
fi
if [ "$1" = "compose" ]; then
  proj=""
  prev=""
  for arg in "$@"; do
    if [ "$prev" = "-p" ]; then
      proj="$arg"
      prev=""
      continue
    fi
    if [ "$arg" = "-p" ]; then
      prev="-p"
    else
      prev=""
    fi
  done
  case " $* " in
    *" config --format "*)
      printf '{"name":"%s"}\\n' "$base_proj"
      exit 0
      ;;
    *" ps "*" --format "*)
      if [ "$proj" = "${opts.projectName}--feat-a" ]; then
        printf '%s\\n' '{"ID":"cid-feat-web","Service":"web","Name":"${opts.projectName}--feat-a-web-1","State":"running","Health":"healthy","Status":"Up 3 minutes","ExitCode":0,"Ports":"0.0.0.0:3001->3000/tcp","Labels":"com.docker.compose.project=${opts.projectName}--feat-a,com.docker.compose.project.working_dir=${resolvedDetachedRoot}/.hack"}'
      elif [ "$proj" = "${opts.projectName}--other-b" ]; then
        printf '%s\\n' '{"ID":"cid-other-api","Service":"api","Name":"${opts.projectName}--other-b-api-1","State":"running","Health":"healthy","Status":"Up 1 minute","ExitCode":0,"Ports":"0.0.0.0:3002->4000/tcp","Labels":"com.docker.compose.project=${opts.projectName}--other-b,com.docker.compose.project.working_dir=${resolvedPrimaryRoot}/.hack"}'
      elif [ "$proj" = "$base_proj" ]; then
        printf '%s\\n' "{\\"ID\\":\\"cid-base-web\\",\\"Service\\":\\"web\\",\\"Name\\":\\"\${base_proj}-web-1\\",\\"State\\":\\"running\\",\\"Health\\":\\"healthy\\",\\"Status\\":\\"Up 5 minutes\\",\\"ExitCode\\":0,\\"Ports\\":\\"0.0.0.0:3000->3000/tcp\\",\\"Labels\\":\\"com.docker.compose.project=\${base_proj},com.docker.compose.project.working_dir=${resolvedPrimaryRoot}/.hack\\"}"
      elif [ -z "$proj" ]; then
        printf 'missing explicit -p base project name: %s\\n' "$proj" >&2
        exit 1
      fi
      exit 0
      ;;
  esac
fi
exit 0
`;
  const dockerPath = join(binDir, "docker");
  await writeFile(dockerPath, dockerStub);
  await chmod(dockerPath, 0o755);

  await writeFile(
    join(hackHome, "projects.json"),
    JSON.stringify(
      {
        version: 1,
        projects: [
          {
            id: "proj-sample-detached",
            name: opts.projectName,
            devHost: opts.devHost,
            repoRoot: resolvedPrimaryRoot,
            projectDir: join(resolvedPrimaryRoot, ".hack"),
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00Z",
            worktrees: [
              {
                path: resolvedDetachedRoot,
                branch: null,
                lastSeenAt: "2026-01-01T00:00:00Z",
              },
            ],
          },
        ],
      },
      null,
      2
    )
  );

  return {
    root,
    primaryRoot: resolvedPrimaryRoot,
    detachedRoot: resolvedDetachedRoot,
    env: baseEnv,
  };
}

test("HACK-3242: hack ps --json succeeds in a detached linked worktree and lists base + branch instances with checkout marker", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  const psJson = await runCmd({
    cmd: [process.execPath, CLI, "ps", "--json"],
    cwd: fixture.detachedRoot,
    env: fixture.env,
  });

  expect(psJson.code).toBe(0);
  const parsed = JSON.parse(psJson.stdout) as {
    readonly project: string;
    readonly branch: string | null;
    readonly composeProject: string | null;
    readonly detachedWorktree: boolean;
    readonly mappedBranch: string | null;
    readonly mappedToCheckout: boolean;
    readonly items: readonly { readonly Name?: string }[];
    readonly waiting: Readonly<Record<string, readonly string[]>>;
    readonly instances: readonly {
      readonly branch: string | null;
      readonly composeProject: string;
      readonly currentCheckout: boolean;
      readonly items: readonly { readonly Service?: string }[];
    }[];
  };
  expect(parsed.project).toBe("sample-app");
  expect(parsed.detachedWorktree).toBe(true);
  expect(parsed.mappedToCheckout).toBe(true);
  expect(parsed.mappedBranch).toBe("feat-a");
  // Top-level branch, composeProject, items, and waiting reflect only the
  // single mapped instance rather than flattening containers from other instances.
  expect(parsed.branch).toBe("feat-a");
  expect(parsed.composeProject).toBe("sample-app--feat-a");
  expect(parsed.items.map((item) => item.Name)).toEqual([
    "sample-app--feat-a-web-1",
  ]);
  expect(parsed.waiting).toEqual({});
  expect(parsed.instances.map((entry) => entry.branch)).toEqual([
    null,
    "feat-a",
    "other-b",
  ]);
  expect(
    parsed.instances.map((entry) => ({
      branch: entry.branch,
      currentCheckout: entry.currentCheckout,
      composeProject: entry.composeProject,
    }))
  ).toEqual([
    {
      branch: null,
      currentCheckout: false,
      composeProject: "sample-app",
    },
    {
      branch: "feat-a",
      currentCheckout: true,
      composeProject: "sample-app--feat-a",
    },
    {
      branch: "other-b",
      currentCheckout: false,
      composeProject: "sample-app--other-b",
    },
  ]);

  const psText = await runCmd({
    cmd: [process.execPath, CLI, "ps"],
    cwd: fixture.detachedRoot,
    env: fixture.env,
  });
  expect(psText.code).toBe(0);
  expect(psText.stdout).toContain("Detached linked worktree");
  expect(psText.stdout).toContain("base (sample-app)");
  expect(psText.stdout).toContain(
    "branch feat-a (sample-app--feat-a) [this checkout]"
  );
  expect(psText.stdout).toContain("branch other-b (sample-app--other-b)");
}, 30_000);

test("HACK-3242: hack up without --branch still refuses in a detached linked worktree", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  const upResult = await runCmd({
    cmd: [process.execPath, CLI, "up", "--json"],
    cwd: fixture.detachedRoot,
    env: fixture.env,
  });

  expect(upResult.code).not.toBe(0);
  const combined = `${upResult.stdout}\n${upResult.stderr}`;
  expect(combined).toContain("Detached linked worktree");
}, 30_000);

test("HACK-3249: hack status --branch and hack projects --details --branch show the requested branch instance", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  const [statusJson, stoppedBranch, projectsJson, emptyBranch, summaryBranch] =
    await Promise.all([
      runCmd({
        cmd: [process.execPath, CLI, "status", "--branch", "feat-a", "--json"],
        cwd: fixture.detachedRoot,
        env: fixture.env,
      }),
      // Stopped branch inside the cwd project still returns exit 0 with stopped status.
      runCmd({
        cmd: [
          process.execPath,
          CLI,
          "status",
          "--branch",
          "nonexistent-branch",
          "--json",
        ],
        cwd: fixture.detachedRoot,
        env: fixture.env,
      }),
      // `hack projects --details --branch <name> --json` matches the same behavior.
      runCmd({
        cmd: [
          process.execPath,
          CLI,
          "projects",
          "--details",
          "--branch",
          "other-b",
          "--json",
        ],
        cwd: fixture.primaryRoot,
        env: fixture.env,
      }),
      // Blank --branch is treated as unset (matching `hack ps --branch`).
      runCmd({
        cmd: [process.execPath, CLI, "status", "--branch", "   ", "--json"],
        cwd: fixture.primaryRoot,
        env: fixture.env,
      }),
      // Reject --summary combined with --branch.
      runCmd({
        cmd: [
          process.execPath,
          CLI,
          "projects",
          "--summary",
          "--branch",
          "feat-a",
          "--json",
        ],
        cwd: fixture.primaryRoot,
        env: fixture.env,
      }),
    ]);

  expect(statusJson.code).toBe(0);
  const statusParsed = JSON.parse(statusJson.stdout) as {
    readonly branch: string;
    readonly projects: readonly {
      readonly name: string;
      readonly status: string;
      readonly compose_project: string | null;
      readonly dev_host: string | null;
      readonly runtime: { readonly project: string } | null;
      readonly branch_runtime: readonly { readonly branch: string }[];
    }[];
  };
  expect(statusParsed.branch).toBe("feat-a");
  expect(statusParsed.projects).toHaveLength(1);
  expect(statusParsed.projects[0]?.name).toBe("sample-app");
  expect(statusParsed.projects[0]?.status).toBe("running");
  expect(statusParsed.projects[0]?.compose_project).toBe("sample-app--feat-a");
  expect(statusParsed.projects[0]?.dev_host).toBe(
    "feat-a.sample-app.hack.local"
  );
  expect(statusParsed.projects[0]?.runtime?.project).toBe("sample-app--feat-a");
  expect(statusParsed.projects[0]?.branch_runtime.map((b) => b.branch)).toEqual(
    ["feat-a"]
  );

  expect(stoppedBranch.code).toBe(0);
  const stoppedParsed = JSON.parse(stoppedBranch.stdout) as {
    readonly branch: string;
    readonly projects: readonly {
      readonly status: string;
      readonly compose_project: string | null;
    }[];
  };
  expect(stoppedParsed.branch).toBe("nonexistent-branch");
  expect(stoppedParsed.projects).toHaveLength(1);
  expect(stoppedParsed.projects[0]?.status).toBe("stopped");
  expect(stoppedParsed.projects[0]?.compose_project).toBe(
    "sample-app--nonexistent-branch"
  );

  expect(projectsJson.code).toBe(0);
  const projectsParsed = JSON.parse(projectsJson.stdout) as {
    readonly branch: string;
    readonly projects: readonly {
      readonly compose_project: string | null;
      readonly status: string;
    }[];
  };
  expect(projectsParsed.branch).toBe("other-b");
  expect(projectsParsed.projects).toHaveLength(1);
  expect(projectsParsed.projects[0]?.compose_project).toBe(
    "sample-app--other-b"
  );
  expect(projectsParsed.projects[0]?.status).toBe("running");

  expect(emptyBranch.code).toBe(0);
  const emptyParsed = JSON.parse(emptyBranch.stdout) as {
    readonly branch?: string;
  };
  expect(emptyParsed.branch).toBeUndefined();

  expect(summaryBranch.code).not.toBe(0);
}, 30_000);

test("HACK-3249: hack projects --details --branch preserves native backend for native branch instances instead of reporting fake compose stopped", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });
  const nativeRunsDir = join(
    fixture.detachedRoot,
    ".hack",
    ".internal",
    "native-runs"
  );
  await mkdir(nativeRunsDir, { recursive: true, mode: 0o700 });
  await writeFile(
    join(nativeRunsDir, `${"a".repeat(64)}.json`),
    JSON.stringify({
      version: 1,
      scope: { branch: "native-only" },
    })
  );

  // Under --observe (no live native subprocess), a native-only branch instance
  // must stay backend="native", state="unknown" / status="unknown" instead of
  // being downgraded to backend="compose", status="stopped".
  const observed = await runCmd({
    cmd: [
      process.execPath,
      CLI,
      "projects",
      "--details",
      "--observe",
      "--branch",
      "native-only",
      "--json",
    ],
    cwd: fixture.primaryRoot,
    env: fixture.env,
  });
  expect(observed.code).toBe(0);
  const parsed = JSON.parse(observed.stdout) as {
    readonly ok: boolean;
    readonly data: {
      readonly branch: string;
      readonly projects: readonly {
        readonly name: string;
        readonly status: string;
        readonly runtime_status: string;
        readonly backend: string;
        readonly state: string;
        readonly state_reason: string | null;
        readonly native_branch_runtime: readonly { readonly branch: string }[];
      }[];
    };
  };
  expect(parsed.ok).toBe(true);
  expect(parsed.data.branch).toBe("native-only");
  expect(parsed.data.projects).toHaveLength(1);
  expect(parsed.data.projects[0]?.name).toBe("sample-app");
  expect(parsed.data.projects[0]?.status).toBe("unknown");
  expect(parsed.data.projects[0]?.runtime_status).toBe("unknown");
  expect(parsed.data.projects[0]?.backend).toBe("native");
  expect(parsed.data.projects[0]?.state).toBe("unknown");
  expect(parsed.data.projects[0]?.state_reason).toBe(
    "native-observer-required"
  );
  expect(
    parsed.data.projects[0]?.native_branch_runtime.map((entry) => entry.branch)
  ).toEqual(["native-only"]);
}, 30_000);

test("HACK-3249: hack status --branch projects service definitions from the branch owning worktree", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });
  const branchWorktree = join(fixture.root, "repo-worker");
  const addWorktree = await runFixtureGit({
    args: ["worktree", "add", "-b", "feat-worker", branchWorktree, "HEAD"],
    cwd: fixture.primaryRoot,
    env: fixture.env,
  });
  expect(addWorktree.exitCode).toBe(0);
  const resolvedWorktree = await realpath(branchWorktree);
  // Linked worktree replaces primary `api` with `worker`.
  await writeFile(
    join(resolvedWorktree, ".hack", "docker-compose.yml"),
    [
      "name: sample-app",
      "services:",
      "  web:",
      "    image: example/web:1",
      "  worker:",
      "    image: example/worker:1",
      "",
    ].join("\n")
  );
  // Register the linked worktree alongside the primary checkout.
  await writeFile(
    join(fixture.root, "hack-home", "projects.json"),
    JSON.stringify(
      {
        version: 1,
        projects: [
          {
            id: "proj-sample-detached",
            name: "sample-app",
            devHost: "sample-app.hack.local",
            repoRoot: fixture.primaryRoot,
            projectDir: join(fixture.primaryRoot, ".hack"),
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00Z",
            worktrees: [
              { path: fixture.detachedRoot, branch: null },
              { path: resolvedWorktree, branch: "feat-worker" },
            ],
          },
        ],
      },
      null,
      2
    )
  );

  const statusJson = await runCmd({
    cmd: [process.execPath, CLI, "status", "--branch", "feat-worker", "--json"],
    cwd: fixture.primaryRoot,
    env: fixture.env,
  });
  expect(statusJson.code).toBe(0);
  const parsed = JSON.parse(statusJson.stdout) as {
    readonly branch: string;
    readonly projects: readonly {
      readonly defined_services: readonly string[] | null;
      readonly services: readonly { readonly name: string }[];
    }[];
  };
  expect(parsed.branch).toBe("feat-worker");
  expect(parsed.projects).toHaveLength(1);
  expect(parsed.projects[0]?.defined_services).toEqual(["web", "worker"]);
  expect(parsed.projects[0]?.services.map((service) => service.name)).toEqual([
    "web",
    "worker",
  ]);
}, 30_000);

test("HACK-3242: detached-worktree hack ps respects COMPOSE_PROJECT_NAME override for the base instance", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  const psJson = await runCmd({
    cmd: [process.execPath, CLI, "ps", "--json"],
    cwd: fixture.detachedRoot,
    env: {
      ...fixture.env,
      COMPOSE_PROJECT_NAME: "custom-base",
    },
  });

  expect(psJson.code).toBe(0);
  const parsed = JSON.parse(psJson.stdout) as {
    readonly instances: readonly {
      readonly branch: string | null;
      readonly composeProject: string;
      readonly items: readonly { readonly Name?: string }[];
    }[];
  };
  expect(
    parsed.instances.map((entry) => ({
      branch: entry.branch,
      composeProject: entry.composeProject,
      names: entry.items.map((item) => item.Name),
    }))
  ).toEqual([
    {
      branch: null,
      composeProject: "custom-base",
      names: ["custom-base-web-1"],
    },
    {
      branch: "feat-a",
      composeProject: "sample-app--feat-a",
      names: ["sample-app--feat-a-web-1"],
    },
    {
      branch: "other-b",
      composeProject: "sample-app--other-b",
      names: ["sample-app--other-b-api-1"],
    },
  ]);
}, 30_000);

test("HACK-3249: native-authored branch filter preserves raw instance names containing slashes", () => {
  const branch = resolveRequestedBranchFilter("feature/demo");
  const rawBranch = resolveRawRequestedBranchFilter("feature/demo");
  expect(branch).toBe("feature-demo");
  expect(rawBranch).toBe("feature/demo");

  const authoredView: ProjectView = {
    projectId: "proj-authored",
    name: "authored-demo",
    devHost: "authored-demo.hack.local",
    repoRoot: "/tmp/authored-demo",
    projectDir: "/tmp/authored-demo/.hack",
    projectFormat: "native",
    definedServices: ["api"],
    extensionsEnabled: [],
    features: [],
    serviceHosts: { api: ["authored-demo.hack.local"] },
    runtimeConfigured: true,
    runtimeStatus: "stopped",
    status: "stopped",
    ownership: {
      mode: "local",
      ownerType: "user",
      ownerId: null,
      managedBy: "local",
    },
    kind: "registered",
    sessions: [],
    lifecycle: null,
    worktrees: null,
    runtime: null,
    branchRuntime: [],
    nativeBranchRuntime: [
      {
        branch: "feature/demo",
        store: "authored",
        identity: {
          name: "feature/demo",
          nameSource: "recorded",
          checkout: {
            kind: "primary",
            root: "/tmp/authored-demo",
            projectDir: "/tmp/authored-demo/.hack",
          },
          serviceHosts: { api: ["feature-demo.authored-demo.hack.local"] },
          hostsSource: "config",
          url: "https://feature-demo.authored-demo.hack.local",
          urlHost: "dev",
        },
      },
    ],
    observation: {
      backend: "native",
      state: "stopped",
      state_reason: null,
      started_at: null,
      services: [],
    },
  };

  expect(
    resolveBranchForProjectView({
      view: authoredView,
      branch: branch ?? "",
      rawBranch,
    })
  ).toBe("feature/demo");

  const projected = projectViewForBranch({
    view: authoredView,
    branch: branch ?? "",
    rawBranch,
    runtimeOk: true,
  });
  expect(projected.hasBranch).toBe(true);
  expect(projected.view.nativeBranchRuntime).toHaveLength(1);
  expect(projected.view.nativeBranchRuntime?.[0]?.branch).toBe("feature/demo");

  const composeView: ProjectView = {
    ...authoredView,
    projectFormat: undefined,
    observation: undefined,
  };
  expect(
    resolveBranchForProjectView({
      view: composeView,
      branch: branch ?? "",
      rawBranch,
    })
  ).toBe("feature-demo");
});

test("HACK-3242: detached-worktree hack ps discovers stopped branches saved only in primary or sibling checkout branch-usage.json", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  // Create a sibling registered linked worktree with its own .hack dir.
  const siblingRoot = join(fixture.root, "wt-sibling");
  await mkdir(join(siblingRoot, ".hack"), { recursive: true });
  const resolvedSiblingRoot = await realpath(siblingRoot);

  // Register the sibling worktree alongside the primary and detached checkouts.
  const registryPath = join(fixture.env.HACK_HOME ?? "", "projects.json");
  const registry = JSON.parse(await Bun.file(registryPath).text()) as {
    readonly version: number;
    readonly projects: Array<{
      readonly worktrees?: Array<{
        readonly path: string;
        readonly branch: string | null;
        readonly lastSeenAt: string;
      }>;
      [key: string]: unknown;
    }>;
  };
  registry.projects[0]?.worktrees?.push({
    path: resolvedSiblingRoot,
    branch: "sibling-branch",
    lastSeenAt: "2026-01-01T00:00:00Z",
  });
  await writeFile(registryPath, JSON.stringify(registry, null, 2));

  // Record stopped branches ONLY in branch-usage.json (neither in hack.branches.json nor Docker).
  await recordBranchUsage({
    projectDir: join(fixture.primaryRoot, ".hack"),
    branch: "stopped-primary",
  });
  await recordBranchUsage({
    projectDir: join(resolvedSiblingRoot, ".hack"),
    branch: "stopped-sibling",
  });

  const psJson = await runCmd({
    cmd: [process.execPath, CLI, "ps", "--json"],
    cwd: fixture.detachedRoot,
    env: fixture.env,
  });
  expect(psJson.code).toBe(0);
  const parsed = JSON.parse(psJson.stdout) as {
    readonly instances: readonly {
      readonly branch: string | null;
      readonly composeProject: string;
      readonly items: readonly unknown[];
    }[];
  };
  expect(parsed.instances.map((entry) => entry.branch)).toEqual([
    null,
    "feat-a",
    "other-b",
    "stopped-primary",
    "stopped-sibling",
  ]);
  const stoppedPrimary = parsed.instances.find(
    (entry) => entry.branch === "stopped-primary"
  );
  const stoppedSibling = parsed.instances.find(
    (entry) => entry.branch === "stopped-sibling"
  );
  expect(stoppedPrimary?.composeProject).toBe("sample-app--stopped-primary");
  expect(stoppedPrimary?.items).toEqual([]);
  expect(stoppedSibling?.composeProject).toBe("sample-app--stopped-sibling");
  expect(stoppedSibling?.items).toEqual([]);
}, 30_000);

test("HACK-3242: detached-worktree hack ps resolves Compose names and files from sibling checkouts with a different Compose name", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  // Create a sibling registered checkout whose Compose file uses a different `name:`.
  const siblingRoot = join(fixture.root, "wt-custom-compose");
  await mkdir(join(siblingRoot, ".hack"), { recursive: true });
  await writeFile(
    join(siblingRoot, ".hack", "hack.config.json"),
    JSON.stringify(
      {
        name: "worker-stack",
        dev_host: "sample-app.hack.local",
        worktree: { auto_branch: true },
      },
      null,
      2
    )
  );
  await writeFile(
    join(siblingRoot, ".hack", "docker-compose.yml"),
    [
      "name: worker-stack",
      "services:",
      "  worker:",
      "    image: example/worker:1",
      "",
    ].join("\n")
  );
  const resolvedSiblingRoot = await realpath(siblingRoot);

  // Register the sibling checkout alongside the primary and detached checkouts.
  const registryPath = join(fixture.env.HACK_HOME ?? "", "projects.json");
  const registry = JSON.parse(await Bun.file(registryPath).text()) as {
    readonly version: number;
    readonly projects: Array<{
      readonly worktrees?: Array<{
        readonly path: string;
        readonly branch: string | null;
        readonly lastSeenAt: string;
      }>;
      [key: string]: unknown;
    }>;
  };
  registry.projects[0]?.worktrees?.push({
    path: resolvedSiblingRoot,
    branch: "feat-sibling",
    lastSeenAt: "2026-01-01T00:00:00Z",
  });
  await writeFile(registryPath, JSON.stringify(registry, null, 2));

  // Save a stopped branch in the sibling checkout's branch-usage.json.
  await recordBranchUsage({
    projectDir: join(resolvedSiblingRoot, ".hack"),
    branch: "stopped-sibling-custom",
  });

  // Replace the docker stub so it also reports a running `worker-stack--feat-sibling`
  // instance and records every `compose ... ps` invocation's `-p` and `-f`.
  const composeCallsLog = join(fixture.root, "compose-calls.log");
  const binDir = join(fixture.root, "bin");
  const dockerStub = `#!/bin/sh
if [ "$1" = "ps" ]; then
  printf '%s\\n' '{"ID":"cid-base-web","Names":"sample-app-web-1","Image":"example/web:1","State":"running","Status":"Up 5 minutes","Ports":"0.0.0.0:3000->3000/tcp","Labels":"com.docker.compose.project=sample-app,com.docker.compose.service=web,com.docker.compose.project.working_dir=${fixture.primaryRoot}/.hack"}'
  printf '%s\\n' '{"ID":"cid-sibling-worker","Names":"worker-stack--feat-sibling-worker-1","Image":"example/worker:1","State":"running","Status":"Up 2 minutes","Ports":"0.0.0.0:4000->4000/tcp","Labels":"com.docker.compose.project=worker-stack--feat-sibling,com.docker.compose.service=worker,com.docker.compose.project.working_dir=${resolvedSiblingRoot}/.hack"}'
  exit 0
fi
if [ "$1" = "inspect" ]; then
  printf '[]\\n'
  exit 0
fi
if [ "$1" = "compose" ]; then
  proj=""
  file=""
  prev=""
  for arg in "$@"; do
    if [ "$prev" = "-p" ]; then
      proj="$arg"
      prev=""
      continue
    fi
    if [ "$prev" = "-f" ]; then
      file="$arg"
      prev=""
      continue
    fi
    if [ "$arg" = "-p" ] || [ "$arg" = "-f" ]; then
      prev="$arg"
    else
      prev=""
    fi
  done
  case " $* " in
    *" ps "*" --format "*)
      printf '%s|%s\\n' "$proj" "$file" >> "${composeCallsLog}"
      if [ "$proj" = "worker-stack--feat-sibling" ]; then
        printf '%s\\n' '{"ID":"cid-sibling-worker","Service":"worker","Name":"worker-stack--feat-sibling-worker-1","State":"running","Health":"healthy","Status":"Up 2 minutes","ExitCode":0,"Ports":"0.0.0.0:4000->4000/tcp","Labels":"com.docker.compose.project=worker-stack--feat-sibling,com.docker.compose.project.working_dir=${resolvedSiblingRoot}/.hack"}'
      elif [ "$proj" = "sample-app" ]; then
        printf '%s\\n' '{"ID":"cid-base-web","Service":"web","Name":"sample-app-web-1","State":"running","Health":"healthy","Status":"Up 5 minutes","ExitCode":0,"Ports":"0.0.0.0:3000->3000/tcp","Labels":"com.docker.compose.project=sample-app,com.docker.compose.project.working_dir=${fixture.primaryRoot}/.hack"}'
      fi
      exit 0
      ;;
  esac
fi
exit 0
`;
  const dockerPath = join(binDir, "docker");
  await writeFile(dockerPath, dockerStub);
  await chmod(dockerPath, 0o755);

  const psJson = await runCmd({
    cmd: [process.execPath, CLI, "ps", "--json"],
    cwd: fixture.detachedRoot,
    env: fixture.env,
  });
  expect(psJson.code).toBe(0);
  const parsed = JSON.parse(psJson.stdout) as {
    readonly instances: readonly {
      readonly branch: string | null;
      readonly composeProject: string;
      readonly workingDir: string | null;
      readonly items: readonly { readonly Service?: string }[];
    }[];
  };

  expect(
    parsed.instances.map((entry) => ({
      branch: entry.branch,
      composeProject: entry.composeProject,
    }))
  ).toEqual([
    { branch: null, composeProject: "sample-app" },
    { branch: "feat-sibling", composeProject: "worker-stack--feat-sibling" },
    {
      branch: "stopped-sibling-custom",
      composeProject: "worker-stack--stopped-sibling-custom",
    },
  ]);

  const runningSibling = parsed.instances.find(
    (entry) => entry.composeProject === "worker-stack--feat-sibling"
  );
  expect(runningSibling?.workingDir).toBe(join(resolvedSiblingRoot, ".hack"));
  expect(runningSibling?.items.map((item) => item.Service)).toEqual(["worker"]);

  const calls = (await Bun.file(composeCallsLog).text()).trim().split("\n");
  expect(calls).toContain(
    `worker-stack--feat-sibling|${join(resolvedSiblingRoot, ".hack", "docker-compose.yml")}`
  );
  expect(calls).toContain(
    `worker-stack--stopped-sibling-custom|${join(resolvedSiblingRoot, ".hack", "docker-compose.yml")}`
  );
}, 30_000);

test("HACK-3242: detached-worktree text hack ps displays addresses from each instance's owning checkout", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  // Give primary and detached checkouts distinct Caddy labels so the test
  // verifies both base (primary) and sibling instances read their own checkout.
  await writeFile(
    join(fixture.primaryRoot, ".hack", "docker-compose.yml"),
    [
      "name: sample-app",
      "services:",
      "  web:",
      "    image: example/web:1",
      "    labels:",
      "      caddy: sample-app.hack.local",
      "",
    ].join("\n")
  );
  await writeFile(
    join(fixture.detachedRoot, ".hack", "docker-compose.yml"),
    [
      "name: sample-app",
      "services:",
      "  web:",
      "    image: example/web:1",
      "    labels:",
      "      caddy: detached-only.hack.local",
      "",
    ].join("\n")
  );

  // Create a sibling checkout with a different dev_host/Caddy host for `web`
  // plus a sibling-only `admin` service absent from the detached checkout.
  const siblingRoot = join(fixture.root, "wt-sibling-hosts");
  await mkdir(join(siblingRoot, ".hack"), { recursive: true });
  await writeFile(
    join(siblingRoot, ".hack", "hack.config.json"),
    JSON.stringify(
      {
        name: "sibling-hosts",
        dev_host: "sibling-app.hack.local",
        worktree: { auto_branch: true },
      },
      null,
      2
    )
  );
  await writeFile(
    join(siblingRoot, ".hack", "docker-compose.yml"),
    [
      "name: sibling-hosts",
      "services:",
      "  web:",
      "    image: example/web:1",
      "    labels:",
      "      caddy: sibling-app.hack.local",
      "  admin:",
      "    image: example/admin:1",
      "    labels:",
      "      caddy: admin.sibling-app.hack.local",
      "",
    ].join("\n")
  );
  const resolvedSiblingRoot = await realpath(siblingRoot);

  const registryPath = join(fixture.env.HACK_HOME ?? "", "projects.json");
  const registry = JSON.parse(await Bun.file(registryPath).text()) as {
    readonly version: number;
    readonly projects: Array<{
      readonly worktrees?: Array<{
        readonly path: string;
        readonly branch: string | null;
        readonly lastSeenAt: string;
      }>;
      [key: string]: unknown;
    }>;
  };
  registry.projects[0]?.worktrees?.push({
    path: resolvedSiblingRoot,
    branch: "feat-hosts",
    lastSeenAt: "2026-01-01T00:00:00Z",
  });
  await writeFile(registryPath, JSON.stringify(registry, null, 2));

  const dockerPath = join(fixture.root, "bin", "docker");
  await writeFile(
    dockerPath,
    `#!/bin/sh
if [ "$1" = "ps" ]; then
  printf '%s\\n' '{"ID":"cid-base-web","Names":"sample-app-web-1","Image":"example/web:1","State":"running","Status":"Up 5 minutes","Ports":"0.0.0.0:3000->3000/tcp","Labels":"com.docker.compose.project=sample-app,com.docker.compose.service=web,com.docker.compose.project.working_dir=${fixture.primaryRoot}/.hack"}'
  printf '%s\\n' '{"ID":"cid-sib-web","Names":"sibling-hosts--feat-hosts-web-1","Image":"example/web:1","State":"running","Status":"Up 2 minutes","Ports":"0.0.0.0:3001->3000/tcp","Labels":"com.docker.compose.project=sibling-hosts--feat-hosts,com.docker.compose.service=web,com.docker.compose.project.working_dir=${resolvedSiblingRoot}/.hack"}'
  printf '%s\\n' '{"ID":"cid-sib-admin","Names":"sibling-hosts--feat-hosts-admin-1","Image":"example/admin:1","State":"running","Status":"Up 2 minutes","Ports":"0.0.0.0:3002->3002/tcp","Labels":"com.docker.compose.project=sibling-hosts--feat-hosts,com.docker.compose.service=admin,com.docker.compose.project.working_dir=${resolvedSiblingRoot}/.hack"}'
  exit 0
fi
if [ "$1" = "inspect" ]; then
  printf '[]\\n'
  exit 0
fi
if [ "$1" = "compose" ]; then
  proj=""
  prev=""
  for arg in "$@"; do
    if [ "$prev" = "-p" ]; then
      proj="$arg"
      prev=""
      continue
    fi
    if [ "$arg" = "-p" ]; then
      prev="-p"
    else
      prev=""
    fi
  done
  case " $* " in
    *" ps "*" --format "*)
      if [ "$proj" = "sibling-hosts--feat-hosts" ]; then
        printf '%s\\n' '{"ID":"cid-sib-web","Service":"web","Name":"sibling-hosts--feat-hosts-web-1","State":"running","Health":"healthy","Status":"Up 2 minutes","ExitCode":0,"Ports":"0.0.0.0:3001->3000/tcp","Labels":"com.docker.compose.project=sibling-hosts--feat-hosts,com.docker.compose.project.working_dir=${resolvedSiblingRoot}/.hack"}'
        printf '%s\\n' '{"ID":"cid-sib-admin","Service":"admin","Name":"sibling-hosts--feat-hosts-admin-1","State":"running","Health":"healthy","Status":"Up 2 minutes","ExitCode":0,"Ports":"0.0.0.0:3002->3002/tcp","Labels":"com.docker.compose.project=sibling-hosts--feat-hosts,com.docker.compose.project.working_dir=${resolvedSiblingRoot}/.hack"}'
      elif [ "$proj" = "sample-app" ]; then
        printf '%s\\n' '{"ID":"cid-base-web","Service":"web","Name":"sample-app-web-1","State":"running","Health":"healthy","Status":"Up 5 minutes","ExitCode":0,"Ports":"0.0.0.0:3000->3000/tcp","Labels":"com.docker.compose.project=sample-app,com.docker.compose.project.working_dir=${fixture.primaryRoot}/.hack"}'
      fi
      exit 0
      ;;
  esac
fi
exit 0
`
  );
  await chmod(dockerPath, 0o755);

  const psText = await runCmd({
    cmd: [process.execPath, CLI, "ps"],
    cwd: fixture.detachedRoot,
    env: { ...fixture.env, NO_COLOR: "1" },
  });
  expect(psText.code).toBe(0);
  expect(psText.stdout).toContain("https://sample-app.hack.local");
  expect(psText.stdout).toContain("https://feat-hosts.sibling-app.hack.local");
  expect(psText.stdout).toContain(
    "https://admin.feat-hosts.sibling-app.hack.local"
  );
  expect(psText.stdout).not.toContain(
    "https://feat-hosts.sample-app.hack.local"
  );
  expect(psText.stdout).not.toContain("detached-only.hack.local");
}, 30_000);

test("HACK-3249: stopped linked-worktree branch projects service_hosts and routing from its owning checkout", async () => {
  const fixture = await createDetachedWorktreeFixture({
    projectName: "sample-app",
    devHost: "sample-app.hack.local",
  });

  await writeFile(
    join(fixture.primaryRoot, ".hack", "docker-compose.yml"),
    [
      "name: sample-app",
      "services:",
      "  web:",
      "    image: example/web:1",
      "    labels:",
      "      caddy: sample-app.hack.local",
      "",
    ].join("\n")
  );

  // Add a real linked git worktree with distinct dev_host, Caddy labels, and
  // a worktree-only `admin` service, with no containers running.
  const wtRoot = join(fixture.root, "wt-stopped-hosts");
  const wtAdd = await runFixtureGit({
    args: ["worktree", "add", "-b", "feat-stopped-hosts", wtRoot, "HEAD"],
    cwd: fixture.primaryRoot,
    env: fixture.env,
  });
  expect(wtAdd.exitCode, wtAdd.stderr).toBe(0);
  const resolvedWtRoot = await realpath(wtRoot);
  await writeFile(
    join(resolvedWtRoot, ".hack", "hack.config.json"),
    JSON.stringify(
      {
        name: "sample-app",
        dev_host: "wt-custom.hack.local",
        worktree: { auto_branch: true },
      },
      null,
      2
    )
  );
  await writeFile(
    join(resolvedWtRoot, ".hack", "docker-compose.yml"),
    [
      "name: sample-app",
      "services:",
      "  web:",
      "    image: example/web:1",
      "    labels:",
      "      caddy: wt-custom.hack.local",
      "  admin:",
      "    image: example/admin:1",
      "    labels:",
      "      caddy: admin.wt-custom.hack.local",
      "",
    ].join("\n")
  );

  const registryPath = join(fixture.env.HACK_HOME ?? "", "projects.json");
  const registry = JSON.parse(await Bun.file(registryPath).text()) as {
    readonly version: number;
    readonly projects: Array<{
      readonly worktrees?: Array<{
        readonly path: string;
        readonly branch: string | null;
        readonly lastSeenAt: string;
      }>;
      [key: string]: unknown;
    }>;
  };
  registry.projects[0]?.worktrees?.push({
    path: resolvedWtRoot,
    branch: "feat-stopped-hosts",
    lastSeenAt: "2026-01-01T00:00:00Z",
  });
  await writeFile(registryPath, JSON.stringify(registry, null, 2));

  const dockerPath = join(fixture.root, "bin", "docker");
  await writeFile(
    dockerPath,
    `#!/bin/sh
if [ "$1" = "ps" ]; then
  exit 0
fi
if [ "$1" = "inspect" ]; then
  printf '[]\\n'
  exit 0
fi
exit 0
`
  );
  await chmod(dockerPath, 0o755);

  for (const command of ["status", "projects"] as const) {
    const res = await runCmd({
      cmd: [
        process.execPath,
        CLI,
        command,
        "--branch",
        "feat-stopped-hosts",
        "--json",
      ],
      cwd: fixture.primaryRoot,
      env: { ...fixture.env, NO_COLOR: "1" },
    });
    expect(res.code, res.stderr).toBe(0);
    const parsed = JSON.parse(res.stdout) as {
      readonly projects: readonly {
        readonly name: string;
        readonly status: string;
        readonly dev_host: string | null;
        readonly open_url: string | null;
        readonly defined_services: readonly string[] | null;
        readonly service_hosts: Readonly<
          Record<string, readonly string[]>
        > | null;
      }[];
    };
    const project = parsed.projects.find(
      (entry) => entry.name === "sample-app"
    );
    expect(project?.status).toBe("stopped");
    expect(project?.defined_services).toEqual(["admin", "web"]);
    expect(project?.dev_host).toBe("feat-stopped-hosts.wt-custom.hack.local");
    expect(project?.open_url).toBe(
      "https://feat-stopped-hosts.wt-custom.hack.local"
    );
    expect(project?.service_hosts).toEqual({
      web: ["feat-stopped-hosts.wt-custom.hack.local"],
      admin: ["admin.feat-stopped-hosts.wt-custom.hack.local"],
    });
  }
}, 30_000);
