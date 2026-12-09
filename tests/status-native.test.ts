import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { NativeProjectPsResult } from "../src/backends/native-project-observe.ts";
import { resolveNativeRuntimeSelection } from "../src/backends/native-runtime-client.ts";
import { CliUsageError } from "../src/cli/command.ts";
import { __testOnlyProjectsCommand } from "../src/commands/projects.ts";
import {
  serializeAutostartGlobal,
  serializeProjectAutostart,
} from "../src/lib/autostart-view.ts";
import { ProjectInputSelectionError } from "../src/lib/project-input-selection.ts";
import { getDefaultAutostartGlobal } from "../src/lib/projects-registry.ts";

const { runNativeStatus } = __testOnlyProjectsCommand;
const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

/** A Compose-shaped project checkout with no native run mapping and no git repository. */
async function projectFixture() {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-status-native-"))
  );
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o700 });
  await Bun.write(
    join(root, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: example/web:1\n"
  );
  const nativeHome = join(root, "native-home");
  await mkdir(nativeHome, { mode: 0o700 });
  return { root, nativeHome };
}

const observed: NativeProjectPsResult = {
  backend: "native",
  status: "observed",
  run: "a".repeat(32),
  phase: "ready-observed",
  items: [
    {
      service: "web",
      container: "1".repeat(64),
      phase: "started",
      state: "running",
      health: "healthy",
      exitCode: null,
    },
  ],
};

async function captureStdout(body: () => Promise<void>): Promise<string> {
  const original = process.stdout.write;
  let out = "";
  process.stdout.write = ((chunk: string | Uint8Array) => {
    out += typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk);
    return true;
  }) as typeof process.stdout.write;
  try {
    await body();
  } finally {
    process.stdout.write = original;
  }
  return out;
}

test("hack status under native selection observes the cwd project like native ps (HACK-1988)", async () => {
  const { root, nativeHome } = await projectFixture();
  const native = { binary: "/opt/candidate/hack-native", home: nativeHome };
  const scopes: unknown[] = [];
  const out = await captureStdout(async () => {
    const code = await runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({
        version: 1,
        projects: [
          {
            id: "native-example",
            name: "example",
            repoRoot: root,
            projectDir: join(root, ".hack"),
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00Z",
            autostart: {
              branch: null,
              paused: true,
              lastResult: {
                status: "skipped",
                reason: "interactive_required",
                at: "2026-01-01T00:00:00Z",
              },
              lastAttemptBootId: "boot-example",
            },
          },
        ],
      }),
      cwd: root,
      native,
      projectOpt: undefined,
      json: true,
      authored: async () => null,
      ps: async (opts) => {
        scopes.push({ runtime: opts.runtime, scope: opts.scope });
        return observed;
      },
    });
    expect(code).toBe(0);
  });
  // Exactly one bounded native observation, scoped to the project and the base instance.
  expect(scopes).toEqual([
    {
      runtime: native,
      scope: {
        projectRoot: root,
        projectDir: join(root, ".hack"),
        nativeHome,
        branch: null,
      },
    },
  ]);
  // The JSON envelope matches native `hack ps --json`; nothing reports "stopped".
  const parsed = JSON.parse(out) as {
    ok: boolean;
    data: NativeProjectPsResult & {
      readonly engine: string;
      readonly engine_source: string;
      readonly provider: string | null;
      readonly autostart: unknown;
      readonly autostart_global: unknown;
    };
  };
  expect(parsed.ok).toBe(true);
  expect(parsed.data).toEqual({
    ...observed,
    engine: "native",
    engine_source: "default",
    provider: null,
    autostart_global: serializeAutostartGlobal(
      getDefaultAutostartGlobal(),
      false
    ),
    autostart: {
      enabled: true,
      state: "paused",
      paused_reason: "manual_stop",
      failures: {
        count: 0,
        last_at: null,
        failed_services: [],
        last_error_code: null,
      },
      max_failures: 3,
      branch: null,
      paused: true,
      last_result: {
        status: "skipped",
        reason: "interactive_required",
        at: "2026-01-01T00:00:00Z",
      },
    },
  });
  expect(out).not.toContain("stopped");
});

test("hack status under native selection refuses outside a project instead of listing Compose state", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-status-native-empty-"))
  );
  roots.push(root);
  let observations = 0;
  await expect(
    runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({ version: 1, projects: [] }),
      cwd: root,
      native: { binary: "/opt/candidate/hack-native", home: root },
      projectOpt: undefined,
      json: false,
      authored: async () => null,
      ps: async () => {
        observations++;
        return observed;
      },
    })
  ).rejects.toBeInstanceOf(CliUsageError);
  await expect(
    runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({ version: 1, projects: [] }),
      cwd: root,
      native: { binary: "/opt/candidate/hack-native", home: root },
      projectOpt: undefined,
      json: false,
      authored: async () => null,
      ps: async () => observed,
    })
  ).rejects.toThrow("Run it inside a project or pass --project <name>.");
  expect(observations).toBe(0);
});

test("without HACK_RUNTIME_BACKEND=native, status keeps the Compose listing path", () => {
  expect(resolveNativeRuntimeSelection({})).toBeNull();
  expect(
    resolveNativeRuntimeSelection({ HACK_RUNTIME_BACKEND: "compose" })
  ).toBeNull();
});

test("hack status under native selection dispatches a native-authored project like hack ps", async () => {
  const { root, nativeHome } = await projectFixture();
  // Authored inputs: legacy discovery refuses this checkout.
  await rm(join(root, ".hack", "docker-compose.yml"));
  await Bun.write(
    join(root, ".hack", "hack.project.json"),
    JSON.stringify({ schema_version: 1, name: "status-authored" })
  );
  const native = { binary: "/opt/candidate/hack-native", home: nativeHome };
  const dispatched: unknown[] = [];
  let observations = 0;
  const code = await runNativeStatus({
    serviceReady: async () => false,
    readRegistry: async () => ({ version: 1, projects: [] }),
    cwd: root,
    native,
    projectOpt: undefined,
    json: true,
    authored: async (input) => {
      expect(await input.statusMetadata?.()).toEqual({
        engine: "native",
        engine_source: "default",
        provider: null,
        autostart: serializeProjectAutostart(undefined),
        autostart_global: serializeAutostartGlobal(
          getDefaultAutostartGlobal(),
          false
        ),
      });
      dispatched.push(input);
      return 7;
    },
    ps: async () => {
      observations++;
      return observed;
    },
  });
  // The authored observer's exit code is the result; the legacy path never runs.
  expect(code).toBe(7);
  expect(observations).toBe(0);
  expect(dispatched).toEqual([
    {
      cwd: root,
      project: undefined,
      operation: "ps",
      json: true,
      statusMetadata: expect.any(Function),
    },
  ]);
  // Control: without the authored dispatch this checkout is refused before any observation.
  await expect(
    runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({ version: 1, projects: [] }),
      cwd: root,
      native,
      projectOpt: undefined,
      json: true,
      authored: async () => null,
      ps: async () => observed,
    })
  ).rejects.toBeInstanceOf(ProjectInputSelectionError);
});

test("HACK-3249: hack status --branch on native targets the requested branch instance", async () => {
  const { root, nativeHome } = await projectFixture();
  const native = { binary: "/opt/candidate/hack-native", home: nativeHome };
  const scopes: Array<{ readonly branch: string | null }> = [];
  const out = await captureStdout(async () => {
    const code = await runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({ version: 1, projects: [] }),
      cwd: root,
      native,
      projectOpt: undefined,
      branchOpt: "feature/demo",
      json: true,
      authored: async () => null,
      ps: async (opts) => {
        scopes.push({ branch: opts.scope.branch });
        return observed;
      },
    });
    expect(code).toBe(0);
  });
  expect(scopes).toEqual([{ branch: "feature-demo" }]);
  const parsed = JSON.parse(out) as { ok: boolean; data: { engine: string } };
  expect(parsed.ok).toBe(true);
  expect(parsed.data.engine).toBe("native");
});

test("HACK-3242: hack status on native lists base and branch instances in a detached linked worktree", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-status-native-detached-"))
  );
  roots.push(root);
  const primary = join(root, "primary");
  const detached = join(root, "detached");
  const nativeHome = join(root, "native-home");
  await mkdir(join(primary, ".hack"), { recursive: true, mode: 0o700 });
  await mkdir(nativeHome, { recursive: true, mode: 0o700 });
  await Bun.write(
    join(primary, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: example/web:1\n"
  );
  await Bun.write(
    join(primary, ".hack", "hack.config.json"),
    JSON.stringify({ name: "native-demo", worktree: { auto_branch: true } })
  );
  await Bun.write(
    join(primary, ".hack", "hack.branches.json"),
    JSON.stringify({
      version: 1,
      branches: [
        {
          name: "feat-1",
          slug: "feat-1",
          created_at: "2026-01-01T00:00:00Z",
          last_used_at: "2026-01-01T00:00:00Z",
        },
      ],
    })
  );
  const runGit = async (args: readonly string[], cwd: string) => {
    const child = Bun.spawn(["git", ...args], {
      cwd,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    expect(await child.exited).toBe(0);
  };
  await runGit(["init", "-b", "main"], primary);
  await runGit(["add", "."], primary);
  await runGit(
    [
      "-c",
      "user.name=Hack Test",
      "-c",
      "user.email=test@example.com",
      "commit",
      "-m",
      "init",
    ],
    primary
  );
  await runGit(["worktree", "add", "--detach", detached, "HEAD"], primary);

  const resolvedDetached = await realpath(detached);
  const resolvedPrimary = await realpath(primary);
  const detachedNativeRuns = join(
    resolvedDetached,
    ".hack",
    ".internal",
    "native-runs"
  );
  await mkdir(detachedNativeRuns, { recursive: true, mode: 0o700 });
  await Bun.write(
    join(detachedNativeRuns, `${"b".repeat(64)}.json`),
    JSON.stringify({ version: 1, scope: { branch: "feat-live" } })
  );

  const native = { binary: "/opt/candidate/hack-native", home: nativeHome };
  const observedScopes: Array<{
    readonly branch: string | null;
    readonly projectRoot: string;
  }> = [];
  const out = await captureStdout(async () => {
    const code = await runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({
        version: 1,
        projects: [
          {
            id: "native-demo-id",
            name: "native-demo",
            repoRoot: resolvedPrimary,
            projectDir: join(resolvedPrimary, ".hack"),
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00Z",
            worktrees: [
              {
                path: resolvedDetached,
                branch: null,
                lastSeenAt: "2026-01-01T00:00:00Z",
              },
            ],
          },
        ],
      }),
      cwd: resolvedDetached,
      native,
      projectOpt: undefined,
      json: true,
      authored: async () => null,
      ps: async (opts) => {
        observedScopes.push({
          branch: opts.scope.branch,
          projectRoot: opts.scope.projectRoot,
        });
        return observed;
      },
    });
    expect(code).toBe(0);
  });
  // `feat-1` comes only from branches.json with no runtime record in any known
  // checkout, so it must NOT be observed against the detached checkout.
  expect(observedScopes).toEqual([
    { branch: null, projectRoot: resolvedPrimary },
    { branch: "feat-live", projectRoot: resolvedDetached },
  ]);
  const parsed = JSON.parse(out) as {
    ok: boolean;
    data: {
      detachedWorktree: boolean;
      mappedBranch: string | null;
      mappedToCheckout: boolean;
      engine: string;
      instances: readonly {
        readonly branch: string | null;
        readonly currentCheckout: boolean;
        readonly checkoutRoot: string | null;
        readonly observation: unknown;
        readonly observationStatus: string;
      }[];
    };
  };
  expect(parsed.ok).toBe(true);
  expect(parsed.data.detachedWorktree).toBe(true);
  expect(parsed.data.mappedToCheckout).toBe(true);
  expect(parsed.data.mappedBranch).toBe("feat-live");
  expect(parsed.data.engine).toBe("native");
  expect(
    parsed.data.instances.map((entry) => ({
      branch: entry.branch,
      currentCheckout: entry.currentCheckout,
      checkoutRoot: entry.checkoutRoot,
      observationStatus: entry.observationStatus,
      hasObservation: entry.observation !== null,
    }))
  ).toEqual([
    {
      branch: null,
      currentCheckout: false,
      checkoutRoot: resolvedPrimary,
      observationStatus: "observed",
      hasObservation: true,
    },
    {
      branch: "feat-1",
      currentCheckout: false,
      checkoutRoot: null,
      observationStatus: "checkout_unknown",
      hasObservation: false,
    },
    {
      branch: "feat-live",
      currentCheckout: true,
      checkoutRoot: resolvedDetached,
      observationStatus: "observed",
      hasObservation: true,
    },
  ]);
});

test("detached linked worktree native status preserves separate instances owned by different checkouts for the same branch slug", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-status-native-shared-"))
  );
  roots.push(root);
  const primary = join(root, "primary");
  const detached = join(root, "detached");
  const nativeHome = join(root, "native-home");
  await mkdir(join(primary, ".hack"), { recursive: true, mode: 0o700 });
  await mkdir(nativeHome, { recursive: true, mode: 0o700 });
  await Bun.write(
    join(primary, ".hack", "hack.config.json"),
    JSON.stringify({
      name: "native-shared",
      dev_host: "native-shared.hack",
      worktree: { auto_branch: true },
    })
  );
  await Bun.write(
    join(primary, ".hack", "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.20\n"
  );

  const runGit = async (args: readonly string[], cwd: string) => {
    const child = Bun.spawn(["git", ...args], {
      cwd,
      stdout: "pipe",
      stderr: "pipe",
    });
    expect(await child.exited).toBe(0);
  };
  await runGit(["init", "-b", "main"], primary);
  await runGit(["add", "."], primary);
  await runGit(
    [
      "-c",
      "user.name=Hack Test",
      "-c",
      "user.email=test@example.com",
      "commit",
      "-m",
      "init",
    ],
    primary
  );
  await runGit(["worktree", "add", "--detach", detached, "HEAD"], primary);

  const resolvedPrimary = await realpath(primary);
  const resolvedDetached = await realpath(detached);
  const primaryRuns = join(
    resolvedPrimary,
    ".hack",
    ".internal",
    "native-runs"
  );
  const detachedRuns = join(
    resolvedDetached,
    ".hack",
    ".internal",
    "native-runs"
  );
  await mkdir(primaryRuns, { recursive: true, mode: 0o700 });
  await mkdir(detachedRuns, { recursive: true, mode: 0o700 });
  // Both checkouts own a base (branch: null) instance AND a `feat-shared` instance.
  await Bun.write(
    join(primaryRuns, `${"1".repeat(64)}.json`),
    JSON.stringify({ version: 1, scope: { branch: null } })
  );
  await Bun.write(
    join(primaryRuns, `${"2".repeat(64)}.json`),
    JSON.stringify({ version: 1, scope: { branch: "feat-shared" } })
  );
  await Bun.write(
    join(detachedRuns, `${"3".repeat(64)}.json`),
    JSON.stringify({ version: 1, scope: { branch: null } })
  );
  await Bun.write(
    join(detachedRuns, `${"4".repeat(64)}.json`),
    JSON.stringify({ version: 1, scope: { branch: "feat-shared" } })
  );

  const observedScopes: Array<{
    readonly branch: string | null;
    readonly projectRoot: string;
  }> = [];
  const out = await captureStdout(async () => {
    const code = await runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({
        version: 1,
        projects: [
          {
            id: "native-shared-id",
            name: "native-shared",
            repoRoot: resolvedPrimary,
            projectDir: join(resolvedPrimary, ".hack"),
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00Z",
            worktrees: [
              {
                path: resolvedDetached,
                branch: null,
                lastSeenAt: "2026-01-01T00:00:00Z",
              },
            ],
          },
        ],
      }),
      cwd: resolvedDetached,
      native: { binary: "/opt/candidate/hack-native", home: nativeHome },
      projectOpt: undefined,
      json: true,
      authored: async () => null,
      ps: async (opts) => {
        observedScopes.push({
          branch: opts.scope.branch,
          projectRoot: opts.scope.projectRoot,
        });
        return observed;
      },
    });
    expect(code).toBe(0);
  });

  // Both checkouts' base and feat-shared instances must be observed and listed.
  expect(observedScopes).toEqual([
    { branch: null, projectRoot: resolvedDetached },
    { branch: null, projectRoot: resolvedPrimary },
    { branch: "feat-shared", projectRoot: resolvedDetached },
    { branch: "feat-shared", projectRoot: resolvedPrimary },
  ]);
  const parsed = JSON.parse(out) as {
    ok: boolean;
    data: {
      mappedToCheckout: boolean;
      mappedBranch: string | null;
      instances: readonly {
        readonly branch: string | null;
        readonly currentCheckout: boolean;
        readonly checkoutRoot: string | null;
        readonly observationStatus: string;
      }[];
    };
  };
  expect(parsed.ok).toBe(true);
  expect(parsed.data.mappedToCheckout).toBe(true);
  expect(parsed.data.mappedBranch).toBeNull();
  expect(parsed.data.instances).toEqual([
    expect.objectContaining({
      branch: null,
      currentCheckout: true,
      checkoutRoot: resolvedDetached,
      observationStatus: "observed",
    }),
    expect.objectContaining({
      branch: null,
      currentCheckout: false,
      checkoutRoot: resolvedPrimary,
      observationStatus: "observed",
    }),
    expect.objectContaining({
      branch: "feat-shared",
      currentCheckout: true,
      checkoutRoot: resolvedDetached,
      observationStatus: "observed",
    }),
    expect.objectContaining({
      branch: "feat-shared",
      currentCheckout: false,
      checkoutRoot: resolvedPrimary,
      observationStatus: "observed",
    }),
  ]);
});
