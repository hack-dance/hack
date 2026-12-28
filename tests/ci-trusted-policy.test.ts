import { expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fullPushPlan } from "../scripts/ci-pr-plan.ts";
import { requiresWorkflowFull } from "../scripts/ci-workflow-guard.ts";
import { fixtureGitEnv, runFixtureGitSync } from "./helpers/fixture-git.ts";

const repository = resolve(import.meta.dir, "..");
const linuxCompilerHosts = JSON.stringify(
  JSON.parse(fullPushPlan({ releaseHosts: false }).compiler_hosts).filter(
    (host: { platform: string }) => host.platform === "linux"
  )
);
const workflow = Bun.YAML.parse(
  await Bun.file(join(repository, ".github/workflows/ci.yml")).text()
) as {
  concurrency: { group: string; "cancel-in-progress": string };
  on: { pull_request: { types: string[] }; merge_group: { types: string[] } };
  jobs: Record<
    string,
    { steps: { id?: string; name?: string; run?: string }[] }
  >;
};
const script =
  workflow.jobs.changes?.steps.find((step) => step.id === "scope")?.run ?? "";
if (!script) {
  throw new Error("missing scope boundary");
}

async function scope(opts: {
  path?: string;
  also?: string;
  renameTo?: string;
  draft?: boolean;
  event?: string;
  full?: boolean;
  mac?: boolean;
  e2e?: boolean;
  bootstrap?: boolean;
  legacy?: boolean;
  tamper?: boolean;
  noMerge?: boolean;
  emptyDiff?: boolean;
  ref?: string;
  baseRef?: string;
  tierPlan?: boolean;
  before?: string;
  predecessor?: string;
  dispatchFull?: boolean;
  expectedExit?: number;
}) {
  const root = await mkdtemp(join(tmpdir(), "trusted-ci-policy-"));
  try {
    const env = fixtureGitEnv({
      env: {
        HOME: root,
        XDG_CONFIG_HOME: join(root, "config"),
        XDG_STATE_HOME: join(root, "state"),
        XDG_DATA_HOME: join(root, "data"),
        XDG_CACHE_HOME: join(root, "cache"),
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_NO_INTERACTIVE: "1",
        FIXTURE_BUN: process.execPath,
        EVENT_NAME: opts.event ?? "pull_request",
        CI_REF: opts.ref ?? "refs/pull/1/merge",
        DISPATCH_FULL: String(opts.dispatchFull ?? true),
        GITHUB_REPOSITORY: "fixture/repository",
        PR_DRAFT: String(opts.draft ?? false),
        PR_BASE_REF: opts.baseRef ?? "next",
        PR_FULL: String(opts.full ?? false),
        PR_MAC: String(opts.mac ?? false),
        PR_E2E: String(opts.e2e ?? false),
        RUNNER_TEMP: join(root, "runner"),
        GITHUB_WORKSPACE: root,
        GITHUB_OUTPUT: join(root, "outputs"),
        GITHUB_STEP_SUMMARY: join(root, "summary"),
      },
    });
    const git = (...args: string[]) => {
      const result = runFixtureGitSync({
        cwd: root,
        args,
        env,
      });
      if (result.exitCode !== 0) {
        throw new Error(result.stderr);
      }
    };
    const put = async (path: string, source: string) => {
      await mkdir(dirname(join(root, path)), { recursive: true });
      await writeFile(join(root, path), source);
    };
    const tierPlan = opts.tierPlan
      ? ` await Bun.write(process.env.GITHUB_OUTPUT!, await Bun.file(process.env.GITHUB_OUTPUT!).text() + ${JSON.stringify(`compiler_hosts=${fullPushPlan({ releaseHosts: false }).compiler_hosts}\nruntime_core=true\ntest_shards=[1,2,3,4,5,6,7,8]\ndocker_suite=true\n`)});`
      : "";
    const policy = opts.legacy
      ? 'throw Error("legacy policy must not execute");'
      : `/* --base-revision= */ const root=process.argv.find(a=>a.startsWith("--repo-root="))?.slice(12); if(!root)throw Error("missing merge data"); await Bun.write(process.env.GITHUB_OUTPUT!, "policy=base\\ndata="+await Bun.file(root+"/src/value.ts").text()+"\\n");${tierPlan}`;
    const path = opts.path ?? "src/value.ts";
    await put(path, path.endsWith(".json") ? "{}" : "# base");
    await put("src/value.ts", "base");
    if (opts.also) {
      await put(opts.also, "base");
    }
    await put("package.json", '{"type":"module"}');
    if (!opts.bootstrap) {
      await put("scripts/ci-change-scope.ts", policy);
      await put("scripts/ci-pr-plan.ts", "export {};");
    }
    git("init", "--quiet", "--initial-branch=base");
    git("add", ".");
    git("commit", "--quiet", "-m", "base");
    const base = runFixtureGitSync({
      cwd: root,
      args: ["rev-parse", "HEAD"],
      env,
    }).stdout.trim();
    env.BEFORE_SHA = opts.before ?? base;
    git("checkout", "--quiet", "-b", "topic");
    if (!opts.emptyDiff) {
      await put(
        path,
        path === "scripts/ci-change-scope.ts"
          ? `${policy}\n// topic`
          : path.endsWith(".json")
            ? '{"topic":true}'
            : "topic"
      );
    }
    if (opts.also) {
      await put(opts.also, "changed");
    }
    if (opts.renameTo) {
      await mkdir(dirname(join(root, opts.renameTo)), { recursive: true });
      git("mv", path, opts.renameTo);
    }
    git("add", ".");
    git("commit", "--quiet", "--allow-empty", "-m", "topic");
    if (!opts.noMerge) {
      git("checkout", "--quiet", "base");
      git("merge", "--quiet", "--no-ff", "--no-edit", "topic");
    }
    if (opts.tamper) {
      await put(
        "scripts/ci-change-scope.ts",
        'throw Error("PR selector must never execute");'
      );
    }
    await mkdir(join(root, "runner"));
    await mkdir(join(root, "bin"));
    // No dependency install is needed for this fixture policy; still execute its real Bun code.
    await put(
      "bin/bun",
      '#!/bin/sh\n[ "$1" = "--no-env-file" ] && shift\nif [ "$1" = "install" ]; then exit 0; fi\nexec "$FIXTURE_BUN" --no-env-file "$@"\n'
    );
    await chmod(join(root, "bin/bun"), 0o700);
    await put(
      "bin/gh",
      opts.predecessor === "error"
        ? "#!/bin/sh\nexit 1\n"
        : `#!/bin/sh\ncat <<'EOF'\n${JSON.stringify({ workflow_runs: opts.predecessor === "missing" ? [] : [{ head_sha: base, head_branch: "next", event: "push", path: ".github/workflows/ci.yml", status: opts.predecessor === "running" ? "in_progress" : "completed", conclusion: opts.predecessor ?? "success" }] })}\nEOF\n`
    );
    await chmod(join(root, "bin/gh"), 0o700);
    const result = Bun.spawnSync(["bash", "-c", script], {
      cwd: root,
      env: { ...env, PATH: `${join(root, "bin")}:${process.env.PATH}` },
      stdout: "pipe",
      stderr: "pipe",
      timeout: 10_000,
    });
    expect(result.exitCode, result.stderr.toString()).toBe(
      opts.expectedExit ?? 0
    );
    if (opts.expectedExit) {
      return {};
    }
    return Object.fromEntries(
      (await Bun.file(join(root, "outputs")).text())
        .trim()
        .split("\n")
        .map((line) => {
          const i = line.indexOf("=");
          return [line.slice(0, i), line.slice(i + 1)];
        })
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

test("trusted base policy executes against merge-tree data, not merge-tree code", async () => {
  expect(requiresWorkflowFull(["src/value.ts"])).toBe(false);
  expect(await scope({ tamper: true })).toEqual({
    policy: "base",
    data: "topic",
    ci_evidence: "scoped",
    compiler_hosts: '[{"os":"ubuntu-latest","platform":"linux","arch":"x64"}]',
    runtime_core: "false",
    test_shards: "[5,6,7,8]",
    defer_macos: "true",
    guest_macos: "false",
    authored_macos: "false",
    docker_suite: "false",
    no_docker: "false",
    build_smoke: "false",
    resource_e2e: "false",
  });
});
for (const path of [
  "scripts/lib/native-plan-home.ts",
  "scripts/ci-test-selection.ts",
  "scripts/ci-change-scope.ts",
  "scripts/ci-pr-plan.ts",
  "scripts/test-shard-plan.ts",
  "scripts/test-shard-durations.json",
  ".github/workflows/other.yml",
  "bun.lock",
  "package.json",
  "packages/cli/package.json",
  "bunfig.toml",
  "packages/db/bunfig.toml",
  "tsconfig.json",
  "packages/db/tsconfig.json",
  "tests/preload.ts",
  "tests/helpers/preload-input.ts",
  "src/lib/guards.ts",
  "src/lib/cli-result.ts",
  "packages/config-compiler/Cargo.toml",
  "packages/config-compiler/rust-toolchain.toml",
  "docker/runtime/Dockerfile",
  "devcontainer/src/hack/install.sh",
]) {
  test(`protected input ${path} retains full Linux/Docker/build tiers and defers macOS`, async () => {
    const outputs = await scope({ path });
    expect(requiresWorkflowFull([path])).toBe(true);
    expect(outputs.selection_mode).toBe("full");
    expect(outputs.test_files).toBe("");
    expect(outputs.compiler_hosts).toBe(linuxCompilerHosts);
    expect(outputs.runtime_core).toBe("true");
    expect(outputs.test_shards).toBe("[5,6,7,8]");
    expect(outputs.docker_suite).toBe("true");
    expect(outputs.defer_macos).toBe("true");
    expect(outputs.build_smoke).toBe("true");
    expect(outputs.ci_evidence).toBe("scoped");
  });
}
test("bootstrap and unavailable diffs retain full Linux tiers without executing a PR selector", async () => {
  for (const [options, noDocker] of [
    [{ bootstrap: true }, false],
    [{ legacy: true }, false],
    [{ noMerge: true }, true],
    [{ emptyDiff: true }, true],
  ] as const) {
    expect(await scope(options)).toEqual(
      Object.fromEntries(
        Object.entries({
          ...fullPushPlan({ releaseHosts: false }),
          compiler_hosts: linuxCompilerHosts,
          test_shards: "[5,6,7,8]",
          defer_macos: true,
          guest_macos: false,
          ci_evidence: "scoped",
          no_docker: noDocker,
        }).map(([key, value]) => [key, String(value)])
      )
    );
  }
});
test.each([
  { mac: true },
  { full: true },
  { baseRef: "main" },
])("protected-input PR opts into macOS with %j", async (options) => {
  expect(await scope({ path: ".github/workflows/ci.yml", ...options })).toEqual(
    Object.fromEntries(
      Object.entries({
        ...fullPushPlan({ releaseHosts: options.baseRef === "main" }),
        ci_evidence: "scoped",
        no_docker: true,
      }).map(([key, value]) => [key, String(value)])
    )
  );
});
test.each([
  "src/lib/resource-detachment.ts",
  "src/commands/resources.ts",
  "apps/desktop/app/src/resource_inventory_view.rs",
  "apps/desktop/core/tests/resource_inventory_cli.rs",
  "tests/e2e/resource-inventory.test.ts",
])("resource inventory change selects the required Docker job for %s", async (path) => {
  expect(await scope({ path })).toMatchObject({
    resource_e2e: "true",
    docker_suite: path.startsWith("tests/e2e/") ? "true" : "false",
  });
});

test("protected next push retains the pooled macOS and Linux integration layout", async () => {
  expect(
    await scope({
      path: ".github/workflows/ci.yml",
      event: "push",
      ref: "refs/heads/next",
    })
  ).toEqual(
    Object.fromEntries(
      Object.entries({
        ...fullPushPlan({ releaseHosts: false }),
        ci_evidence: "scoped",
      }).map(([key, value]) => [key, String(value)])
    )
  );
});
test("protected PR deferral passes the required fan-in only with successful selected jobs", async () => {
  const outputs = await scope({ path: ".github/workflows/ci.yml" });
  const gate = workflow.jobs.test?.steps.find(
    (step) => step.name === "Reject failed or skipped test shards"
  )?.run;
  if (!gate) {
    throw new Error("missing test fan-in");
  }
  expect(outputs.defer_macos).toBe("true");
  for (const [shards, docker, expected] of [
    ["success", "success", 0],
    ["failure", "success", 1],
    ["cancelled", "success", 1],
    ["skipped", "success", 1],
    ["success", "failure", 1],
    ["success", "cancelled", 1],
    ["success", "skipped", 1],
  ] as const) {
    const checked = Bun.spawnSync(["bash", "-eu", "-c", gate], {
      env: {
        PR_DRAFT: outputs.draft,
        CHANGES_RESULT: "success",
        SCOPE: outputs.scope,
        SUITE: outputs.suite,
        TEST_FOCUS: outputs.test_focus,
        SHARD_RESULT: shards,
        FOCUS_RESULT: "success",
        GUEST_ENABLED: outputs.runtime_core,
        GUEST_RESULT: "success",
        COMPILER_ENABLED: String(outputs.compiler_hosts !== "[]"),
        COMPILER_RESULT: "success",
        LIFETIME_ENABLED: outputs.docker_suite,
        LIFETIME_RESULT: "success",
        RESOURCE_ENABLED: outputs.resource_e2e,
        RESOURCE_RESULT: "success",
        BUILD_ENABLED: outputs.build_smoke,
        BUILD_RESULT: "success",
        PR_DOCKER_ENABLED: outputs.docker_suite,
        DOCKER_RESULT: docker,
      },
      stdout: "pipe",
      stderr: "pipe",
      timeout: 5000,
    });
    expect(checked.exitCode, `shards=${shards}, Docker E2E=${docker}`).toBe(
      expected
    );
  }
});

test.each([
  "src/lib/project-env-envelope.ts",
  "src/lib/project-env-key-override.ts",
  "src/lib/env-hydrate-input.ts",
  "src/lib/env-value-stdin.ts",
  "src/lib/hack-env-status.ts",
  "src/lib/legacy-env-cleanup-receipt.ts",
  "src/lib/secret-sources.ts",
  "src/lib/secrets-hygiene.ts",
  "src/lib/upgrade-key-permissions.ts",
  "src/commands/project.ts",
  "src/init/discovery.ts",
  "tests/e2e/harness.ts",
  "tests/e2e/scenarios/env-secrets.ts",
])("selects Docker E2E only on ready PRs touching %s", async (path) => {
  expect(await scope({ path, tierPlan: true })).toMatchObject({
    docker_suite: "true",
    docker_tier: "false",
    no_docker: "false",
    defer_macos: "true",
    build_smoke: "false",
  });
  expect(await scope({ path, draft: true, tierPlan: true })).toMatchObject({
    docker_suite: "false",
    no_docker: "false",
  });
});

test("scopes the no-Docker Linux pass to ready global install PRs", async () => {
  expect(await scope({ path: "src/commands/global.ts" })).toMatchObject({
    docker_suite: "false",
    no_docker: "true",
    defer_macos: "true",
  });
  expect(
    await scope({ path: "src/commands/global.ts", draft: true })
  ).toMatchObject({
    docker_suite: "false",
    no_docker: "false",
  });
  expect(await scope({ path: "docs/guide.md" })).toMatchObject({
    docker_suite: "false",
    no_docker: "false",
  });
  expect(await scope({ path: "docs/guide.md", full: true })).toMatchObject({
    docker_suite: "true",
    no_docker: "false",
  });
});
test("independent full guard preserves the non-mergeable draft tier", async () => {
  expect(await scope({ path: "bun.lock", draft: true })).toMatchObject({
    scope: "full",
    draft: "true",
    compiler_hosts: "[]",
    runtime_core: "false",
    test_shards: "[5,6,7,8]",
    test_files: "",
  });
});
test("ready PRs into main retain every tier and Intel without release evidence", async () => {
  expect(await scope({ baseRef: "main" })).toEqual(
    Object.fromEntries(
      Object.entries({
        ...fullPushPlan(),
        ci_evidence: "scoped",
        no_docker: false,
      }).map(([key, value]) => [key, String(value)])
    )
  );
  expect(await scope({ baseRef: "main", draft: true })).toMatchObject({
    compiler_hosts: "[]",
    runtime_core: "false",
    docker_suite: "false",
    build_smoke: "false",
    test_shards: "[5,6,7,8]",
    draft: "true",
    ci_evidence: "scoped",
  });
});
for (const path of [
  "packages/runtime-core/src/provider/setup.rs",
  "packages/relay-guest/src/main.rs",
  "packages/config-compiler/src/lib.rs",
  "packages/config-compiler/build.rs",
  "packages/runtime-core/provider-pins.json",
  "packages/config-compiler/tests/fixtures/schema-corpus.json",
  "packages/relay-guest/README.md",
]) {
  test(`light Rust input ${path} retains Linux checks without native Mac tiers`, async () => {
    const outputs = await scope({ path });
    expect(JSON.parse(outputs.compiler_hosts ?? "null")).toEqual(
      JSON.parse(fullPushPlan({ releaseHosts: false }).compiler_hosts).filter(
        (host: { platform: string }) => host.platform === "linux"
      )
    );
    expect(outputs).toMatchObject({
      runtime_core: "true",
      compiler_rust: "true",
      test_shards: "[5,6,7,8]",
      defer_macos: "true",
      docker_suite: "false",
      build_smoke: "false",
    });
    expect(await scope({ path, draft: true })).toMatchObject({
      runtime_core: "false",
      compiler_hosts: "[]",
      defer_macos: "true",
    });
    const mac = await scope({ path, tierPlan: true, mac: true });
    expect(
      JSON.parse(mac.compiler_hosts ?? "null")
        .map((host: { os: string }) => host.os)
        .sort()
    ).toEqual(
      JSON.parse(fullPushPlan({ releaseHosts: false }).compiler_hosts)
        .map((host: { os: string }) => host.os)
        .sort()
    );
    expect(mac.runtime_core).toBe("true");
    expect(mac.defer_macos).toBe("false");
  });
}
const authoredPaths = [
  "src/backends/native-authored-project-start.ts",
  "src/lib/native-authored-open.ts",
  "tests/fixtures/native-authored-exec-output-worker.ts",
  "tests/native-authored-project-start-recovery.test.ts",
];
test.each(
  authoredPaths
)("native-authored path %s retains one Mac shard with older base policy", async (path) => {
  expect(await scope({ path, tamper: true })).toMatchObject({
    authored_macos: "true",
    test_shards: "[1,5,6,7,8]",
    defer_macos: "true",
    guest_macos: "false",
    docker_suite: "false",
    runtime_core: "false",
  });
});
test.each(
  authoredPaths
)("draft native-authored path %s stays Linux-only", async (path) => {
  expect(await scope({ path, draft: true })).toMatchObject({
    authored_macos: "false",
    test_shards: "[5,6,7,8]",
  });
});
test.each(
  authoredPaths
)("ci:mac includes the native-authored family for %s", async (path) => {
  expect(await scope({ path, tierPlan: true, mac: true })).toMatchObject({
    authored_macos: "true",
    test_shards: "[1,2,3,4,5,6,7,8]",
    defer_macos: "false",
  });
});

test.each([
  { full: true },
  { baseRef: "main" },
])("full Mac coverage keeps the whole pool for an authored change with %j", async (options) => {
  expect(
    await scope({
      path: "src/lib/native-authored-open.ts",
      also: "tests/e2e/scenarios/init-native.ts",
      ...options,
    })
  ).toMatchObject({
    authored_macos: "false",
    test_shards: "[1,2,3,4,5,6,7,8]",
    defer_macos: "false",
    docker_tier: "true",
    docker_suite: "true",
  });
});

test("native-authored helpers and protected changes retain the Mac tests", async () => {
  for (const input of [
    { path: "tests/helpers/native-authored-start-fixture.ts" },
    {
      path: "src/backends/native-authored-project-start.ts",
      also: "package.json",
    },
  ]) {
    expect(await scope(input)).toMatchObject({
      selection_mode: "full",
      test_files: "",
      authored_macos: "true",
      test_shards: "[1,5,6,7,8]",
      defer_macos: "true",
    });
  }
});

test("a scoped next push retains the Mac family with an older base selector", async () => {
  expect(
    await scope({
      event: "push",
      ref: "refs/heads/next",
      path: "src/lib/native-authored-open.ts",
      noMerge: true,
    })
  ).toMatchObject({
    policy: "base",
    authored_macos: "true",
    test_shards: "[1,2,3,4,5,6,7,8]",
    defer_macos: "false",
  });
});

// HACK-3131: guest crate changes keep the macOS guest-protocol leg without a
// ci:mac label, while the rest of the PR still defers macOS.
for (const path of [
  "packages/hack-vmm/src/lib.rs",
  "packages/hack-image-store/src/index.rs",
  "packages/hack-vm-protocol/src/lib.rs",
  "packages/hack-vmm/Cargo.toml",
]) {
  test(`guest crate ${path} keeps macOS guest-protocol without a label`, async () => {
    expect(await scope({ path })).toMatchObject({
      runtime_core: "true",
      test_shards: "[5,6,7,8]",
      defer_macos: "true",
      guest_macos: "true",
    });
    expect(await scope({ path, tierPlan: true, mac: true })).toMatchObject({
      defer_macos: "false",
      guest_macos: "true",
    });
    expect(await scope({ path, draft: true })).toMatchObject({
      runtime_core: "false",
      defer_macos: "true",
      guest_macos: "false",
    });
  });
}
test.each([
  "packages/hack-vmm/README.md",
  "packages/hack-vm-protocol/docs/notes.md",
  "packages/hack-vm-agent/src/main.rs",
  "packages/runtime-core/src/provider/setup.rs",
  "src/value.ts",
])("non-guest-crate change %s keeps macOS guest-protocol deferred", async (path) => {
  expect(await scope({ path })).toMatchObject({
    defer_macos: "true",
    guest_macos: "false",
  });
});
// Each case owns one repository. Exercise the host-tier variants once rather
// than rebuilding all six repositories for each variant (18 fixtures in one test).
test.each([
  "src/lib/activity-log.ts",
  "src/commands/project.ts",
  "src/backends/native-project-start.ts",
  "src/cli/run.ts",
  "index.ts",
  "packages/cli/index.ts",
])("the inline boundary keeps relocated acceptance with old base policy: %s", async (path) => {
  expect(await scope({ path, tamper: true })).toMatchObject({
    policy: "base",
    compiler_hosts: '[{"os":"ubuntu-latest","platform":"linux","arch":"x64"}]',
    runtime_core: "false",
    test_shards: "[5,6,7,8]",
    defer_macos: "true",
    docker_suite: path === "src/commands/project.ts" ? "true" : "false",
  });
});
test("the inline boundary retains the HOME-write acceptance leg with ci:mac", async () => {
  expect(
    await scope({ path: "src/lib/activity-log.ts", mac: true, tamper: true })
  ).toMatchObject({
    policy: "base",
    compiler_hosts: '[{"os":"ubuntu-latest","platform":"linux","arch":"x64"}]',
    defer_macos: "false",
  });
});
test("the inline boundary keeps HOME-write acceptance deferred for drafts", async () => {
  expect(
    await scope({ path: "src/lib/activity-log.ts", draft: true })
  ).toMatchObject({
    compiler_hosts: "[]",
  });
});
test("PR metadata edits do not restart CI, but readiness and pushes still qualify", () => {
  expect(workflow.on.pull_request.types).not.toContain("edited");
  expect(workflow.on.pull_request.types).toContain("ready_for_review");
  expect(workflow.on.pull_request.types).toContain("synchronize");
});

test("merge queue trees receive full Linux qualification without a predecessor", async () => {
  expect(workflow.on.merge_group.types).toEqual(["checks_requested"]);
  expect(
    await scope({
      event: "merge_group",
      ref: "refs/heads/gh-readonly-queue/next/pr-1",
      before: "",
      noMerge: true,
      legacy: true,
    })
  ).toMatchObject({
    scope: "full",
    selection_mode: "full",
    ci_evidence: "scoped",
    authored_macos: "false",
    compiler_hosts: linuxCompilerHosts,
    compiler_rust: "true",
    suite: "true",
    runtime_core: "true",
    test_shards: "[5,6,7,8]",
    defer_macos: "true",
    docker_suite: "true",
    draft: "false",
    docs_site: "true",
    build_smoke: "true",
  });
});

test("only a new PR head cancels active CI", () => {
  expect(workflow.concurrency.group).toBe(
    "${{ github.workflow }}-${{ github.event_name == 'pull_request' && format('pr-{0}', github.event.pull_request.number) || (github.event_name == 'push' && github.ref == 'refs/heads/next' && 'push-next') || format('push-{0}', github.run_id) }}"
  );
  expect(workflow.concurrency["cancel-in-progress"]).toBe(
    "${{ github.event_name == 'pull_request' && github.event.action == 'synchronize' }}"
  );
});

test("next push runs trusted before policy only after a successful predecessor", async () => {
  expect(
    await scope({
      event: "push",
      ref: "refs/heads/next",
      noMerge: true,
      tamper: true,
    })
  ).toEqual({
    policy: "base",
    data: "topic",
    ci_evidence: "scoped",
    defer_macos: "false",
    guest_macos: "true",
    authored_macos: "false",
    build_smoke: "true",
    resource_e2e: "false",
  });
});

for (const predecessor of [
  "failure",
  "cancelled",
  "running",
  "missing",
  "error",
]) {
  test(`next cannot lose coverage after ${predecessor} predecessor`, async () => {
    expect(
      await scope({
        event: "push",
        ref: "refs/heads/next",
        predecessor,
        noMerge: true,
      })
    ).toMatchObject({
      selection_mode: "full",
      ci_evidence: "scoped",
      test_files: "",
    });
  });
}

for (const before of ["", "0".repeat(40), "f".repeat(40), "HEAD~1", "nope"]) {
  test(`unavailable next before ${before || "missing"} widens to full`, async () => {
    expect(
      await scope({ event: "push", ref: "refs/heads/next", before })
    ).toMatchObject({ selection_mode: "full", ci_evidence: "scoped" });
  });
}

test("main and explicit full dispatch retain all release hosts and certificate", async () => {
  for (const options of [
    { event: "push", ref: "refs/heads/main" },
    { event: "workflow_dispatch", ref: "refs/heads/next" },
  ]) {
    expect(await scope(options)).toEqual(
      Object.fromEntries(
        Object.entries({ ...fullPushPlan(), ci_evidence: "release-full" }).map(
          ([key, value]) => [key, String(value)]
        )
      )
    );
  }
});

test("manual qualification refuses full=false before launching a suite", async () => {
  expect(
    await scope({
      event: "workflow_dispatch",
      dispatchFull: false,
      expectedExit: 2,
    })
  ).toEqual({});
});

test("PR labels opt into independent tiers without widening the other tier", async () => {
  const input = { path: "src/value.ts", tierPlan: true };
  const mac = await scope({ ...input, mac: true });
  expect(JSON.parse(mac.compiler_hosts ?? "null")).toEqual(
    JSON.parse(fullPushPlan({ releaseHosts: false }).compiler_hosts).sort(
      (a: { os: string }, b: { os: string }) => a.os.localeCompare(b.os)
    )
  );
  expect(mac).toMatchObject({
    runtime_core: "true",
    test_shards: "[1,2,3,4,5,6,7,8]",
    docker_suite: "false",
    defer_macos: "false",
    build_smoke: "false",
  });
  expect(await scope({ ...input, e2e: true })).toMatchObject({
    compiler_hosts: '[{"os":"ubuntu-latest","platform":"linux","arch":"x64"}]',
    runtime_core: "false",
    test_shards: "[5,6,7,8]",
    docker_suite: "true",
    defer_macos: "true",
    build_smoke: "false",
  });
  expect(await scope({ ...input, full: true })).toMatchObject({
    compiler_hosts: fullPushPlan({ releaseHosts: false }).compiler_hosts,
    runtime_core: "true",
    test_shards: "[1,2,3,4,5,6,7,8]",
    docker_suite: "true",
    defer_macos: "false",
    build_smoke: "true",
  });
  expect(
    await scope({ ...input, draft: true, full: true, mac: true, e2e: true })
  ).toMatchObject({
    compiler_hosts: "[]",
    runtime_core: "false",
    test_shards: "[5,6,7,8]",
    docker_suite: "false",
    defer_macos: "true",
    build_smoke: "false",
  });
});

const modelRegistry = "scripts/lib/tla-runtime-models.ts";
test.each([
  undefined,
  "tests/models/sample.tla",
  "packages/runtime-core/src/sample.rs",
  "packages/runtime-core/Cargo.lock",
  "packages/hack-vmm/src/sample.rs",
  "packages/hack-vm-protocol/src/sample.rs",
  "packages/hack-vm-agent/src/sample.rs",
  "packages/hack-image-store/src/sample.rs",
  "docs/sample.md",
])("skips just Docker for allowlisted next diffs paired with %s", async (also) => {
  const outputs = await scope({
    path: modelRegistry,
    ...(also ? { also } : {}),
  });
  expect(outputs).toMatchObject({
    docker_suite: "false",
    build_smoke: "true",
    runtime_core: "true",
    compiler_hosts: linuxCompilerHosts,
  });
});

test.each([
  { also: "src/value.ts" },
  { also: "tests/docker-context.test.ts" },
  { also: ".github/workflows/other.yml" },
  { also: "packages/runtime-core/Cargo.toml" },
  { also: "packages/hack-vmm/Cargo.toml" },
  { also: "packages/hack-vmm/Cargo.lock" },
  { also: "packages/hack-cli/src/sample.rs" },
  { full: true },
  { e2e: true },
  { baseRef: "main" },
  {
    path: "scripts/example.sh",
    renameTo: "docs/example.sh",
    also: modelRegistry,
  },
])("keeps Docker when the next exception does not apply: %o", async (extra) => {
  expect((await scope({ path: modelRegistry, ...extra })).docker_suite).toBe(
    "true"
  );
});
