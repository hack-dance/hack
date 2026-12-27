import { describe, expect, test } from "bun:test";
import {
  chmod,
  link,
  mkdir,
  mkdtemp,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { extractArchive } from "../scripts/installer/bundle.ts";
import { digest } from "../scripts/installer/integrity.ts";
import { packageNativeStorageTool } from "../scripts/package-native-storage-tool.ts";
import {
  CONFIG_COMPILER_PAYLOAD,
  createPrereleasePlan,
  PAYLOAD_MODES,
  PRERELEASE_BASE,
  PRERELEASE_PAYLOAD,
  PRERELEASE_PLATFORM,
  PRERELEASE_SUPPORT_ANCHOR,
  packagePrerelease as packagePrereleaseActual,
  prereleaseMetadata,
  prereleaseNotes,
  renderChecksums,
  requireExactHeadCi,
  requireHumanApproval,
  requireReviewerProtection,
  requireUnreleasedCandidateLine,
  selectPrereleaseCiRun,
  stableReleaseVersion,
  VMM_PAYLOAD,
  verifyPrereleaseCi,
  verifyPublishGate,
  verifyReleaseAssets as verifyReleaseAssetsActual,
} from "../scripts/prerelease-plan.ts";
import {
  NATIVE_STORAGE_TOOL_FILE,
  NATIVE_STORAGE_TOOL_MANIFEST,
  nativeStorageToolManifest,
} from "../src/backends/native-authored-storage-tool.ts";
import { packageMcpBundle } from "../src/mcp/bundle.ts";
import { nativeCandidateMcpPayload } from "../src/mcp/candidate-payload.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

function verifyReleaseAssets(
  options: Parameters<typeof verifyReleaseAssetsActual>[0]
) {
  return verifyReleaseAssetsActual({ ...options, nativeSignatures: () => {} });
}

// Synthetic fixture executables do not carry macOS signatures.
const packagePrerelease = (
  options: Parameters<typeof packagePrereleaseActual>[0]
) =>
  packagePrereleaseActual({
    ...options,
    nativeSignatures: () => {},
    buildManager: async (output) => {
      await writeFile(output, "standalone-manager-fixture", { mode: 0o500 });
    },
  });

const sha = "a".repeat(40);
const input = {
  version: "5.0.0-next.1",
  sourceRevision: sha,
  ref: "refs/heads/next",
  eventName: "workflow_dispatch",
  channel: "prerelease",
};
const plan = createPrereleasePlan(input);
const environment = {
  name: "v5-prerelease",
  id: 42,
  can_admins_bypass: false,
  protection_rules: [
    {
      type: "required_reviewers",
      reviewers: [{ type: "User", reviewer: { id: 1 } }],
    },
  ],
};
const approval = [
  {
    state: "approved",
    environments: [{ id: 42 }],
    user: { type: "User", id: 1 },
  },
];
const ciRun = {
  id: 77,
  run_attempt: 1,
  updated_at: "2026-11-12T20:00:00Z",
  check_suite_id: 700,
  head_sha: sha,
  head_branch: "next",
  event: "push",
  status: "completed",
  conclusion: "success",
  path: ".github/workflows/ci.yml",
};
const jobNames = [
  "Config compiler (ubuntu-latest)",
  "Config compiler (macos-latest)",
  "Config compiler (ubuntu-24.04-arm)",
  "Config compiler (macos-15-intel)",
  "Runtime state models",
  "Candidate core (ubuntu-latest)",
  "Candidate core (macos-latest)",
  "secret-scan",
  "runtime-images",
  "docker-e2e shard 1/6",
  "docker-e2e shard 2/6",
  "docker-e2e shard 3/6",
  "docker-e2e shard 4/6",
  "docker-e2e shard 5/6",
  "docker-e2e shard 6/6",
  "docker-e2e",
  "test shard 1/8",
  "test shard 2/8",
  "test shard 3/8",
  "test shard 4/8",
  "test shard 5/8",
  "test shard 6/8",
  "test shard 7/8",
  "test shard 8/8",
  "test",
  "linux-process-lifetime",
  "CLI build smoke",
];
const jobs = jobNames.map((name, id) => ({
  check_run_url: `https://api.github.com/repos/fixture/repository/check-runs/${1000 + id}`,
  steps:
    name === "test"
      ? ["selection_mode=full", "ci_evidence=release-full"].map((name) => ({
          name,
          status: "completed",
          conclusion: "success",
        }))
      : [],
  name,
  head_sha: sha,
  status: "completed",
  conclusion: "success",
}));
const testCheck = {
  id: 1000 + jobNames.indexOf("test"),
  check_suite: { id: 700 },
  name: "test",
  head_sha: sha,
  app: { id: 15_368 },
  status: "completed",
  conclusion: "success",
};
const branch = {
  protected: true,
  commit: { sha },
  protection: {
    required_status_checks: { checks: [], contexts: [] },
  },
};

const runListPath = `actions/workflows/ci.yml/runs?branch=next&head_sha=${sha}&per_page=100&page=1`;
const checkPath = `commits/${sha}/check-runs?filter=all&per_page=100&page=1`;
const attemptPath = "actions/runs/77/attempts/1/jobs?per_page=100&page=1";
const scopedJobs = jobs.map((job) => ({
  ...job,
  steps: job.steps.map((step) => ({
    ...step,
    name: step.name.replace("release-full", "scoped"),
  })),
}));

function gateResponses(overrides: Record<string, unknown> = {}) {
  const data: Record<string, unknown> = {
    "branches/next": branch,
    "environments/v5-prerelease": environment,
    [`actions/workflows/ci.yml/runs?branch=next&head_sha=${sha}&per_page=100&page=1`]:
      { workflow_runs: [ciRun] },
    "actions/runs/77": ciRun,
    "actions/runs/77/attempts/1/jobs?per_page=100&page=1": { jobs },
    "rules/branches/next?per_page=100&page=1": [
      {
        type: "required_status_checks",
        parameters: {
          required_status_checks: [{ context: "test", integration_id: 15_368 }],
        },
      },
    ],
    [`commits/${sha}/check-runs?filter=all&per_page=100&page=1`]: {
      check_runs: [testCheck],
    },
    [`commits/${sha}/statuses?per_page=100&page=1`]: [],
    [`git/ref/tags/${plan.tag}`]: null,
    [`releases/tags/${plan.tag}`]: null,
    [`git/ref/tags/v${plan.base}`]: null,
    [`releases/tags/v${plan.base}`]: null,
    "releases/latest": { tag_name: "v4.2.7" },
    "actions/runs/99/approvals": approval,
    ...overrides,
  };
  data[`commits/${sha}/check-runs?filter=latest&per_page=100&page=1`] ??=
    data[checkPath];
  return data;
}

function gateApi(overrides: Record<string, unknown> = {}) {
  const data = gateResponses(overrides);
  return (path: string): Promise<unknown> => {
    if (!(path in data)) {
      throw new Error(`Unexpected API request ${path}`);
    }
    return Promise.resolve(data[path]);
  };
}

describe("prerelease decision boundary", () => {
  test("a full dispatch qualifies with the opt-in Compose upgrade trial skipped", async () => {
    const dispatch = { ...ciRun, event: "workflow_dispatch" };
    const result = await verifyPrereleaseCi({
      api: gateApi({
        [runListPath]: { workflow_runs: [dispatch] },
        "actions/runs/77": dispatch,
        [attemptPath]: {
          jobs: [
            ...jobs,
            {
              name: "compose-upgrade-trial",
              head_sha: sha,
              status: "completed",
              conclusion: "skipped",
            },
          ],
        },
      }),
      sourceRevision: sha,
    });
    expect(result.run.id).toBe(dispatch.id);
  });

  test("newer non-successful scoped evidence blocks an older green full run", async () => {
    for (const state of [
      { status: "completed", conclusion: "failure" },
      { status: "completed", conclusion: "cancelled" },
      { status: "in_progress", conclusion: null },
    ]) {
      const newer = {
        ...ciRun,
        ...state,
        id: 78,
        updated_at: "2026-11-12T21:00:00Z",
      };
      const refusal = selectPrereleaseCiRun({
        api: gateApi({
          [runListPath]: { workflow_runs: [ciRun, newer] },
          "actions/runs/78": newer,
          "actions/runs/78/attempts/1/jobs?per_page=100&page=1": {
            jobs: scopedJobs,
          },
        }),
        sourceRevision: sha,
      });
      await expect(refusal).rejects.toThrow(
        "gh workflow run ci.yml --ref next -f full=true"
      );
      await expect(refusal).rejects.toThrow(
        "Wait for the scoped push run 78 at this commit to succeed"
      );
      await expect(refusal).rejects.toThrow("gh run rerun 78");
    }
    const newer = { ...ciRun, id: 78, updated_at: "2026-11-12T21:00:00Z" };
    expect(
      (
        await selectPrereleaseCiRun({
          api: gateApi({
            [runListPath]: { workflow_runs: [ciRun, newer] },
            "actions/runs/78": newer,
            "actions/runs/78/attempts/1/jobs?per_page=100&page=1": {
              jobs: scopedJobs,
            },
          }),
          sourceRevision: sha,
        })
      ).run.id
    ).toBe(77);
  });

  test("a newer successful full dispatch supersedes failed scoped evidence", async () => {
    const full = {
      ...ciRun,
      event: "workflow_dispatch",
      updated_at: "2026-11-12T22:00:00Z",
    };
    const scoped = {
      ...ciRun,
      id: 78,
      conclusion: "failure",
      updated_at: "2026-11-12T21:00:00Z",
    };
    expect(
      (
        await selectPrereleaseCiRun({
          api: gateApi({
            [runListPath]: { workflow_runs: [scoped, full] },
            "actions/runs/77": full,
            "actions/runs/78": scoped,
            "actions/runs/78/attempts/1/jobs?per_page=100&page=1": {
              jobs: scopedJobs,
            },
          }),
          sourceRevision: sha,
        })
      ).run.id
    ).toBe(77);
  });

  test("external required checks retain latest semantics across suites", async () => {
    const external = {
      ...testCheck,
      name: "external",
      id: 2000,
      app: { id: 55 },
      check_suite: { id: 900 },
    };
    await expect(
      verifyPrereleaseCi({
        sourceRevision: sha,
        api: gateApi({
          "branches/next": {
            ...branch,
            protection: {
              required_status_checks: {
                checks: [{ context: "external", app_id: 55 }],
                contexts: [],
              },
            },
          },
          [checkPath]: { check_runs: [testCheck, external] },
          [`commits/${sha}/check-runs?filter=latest&per_page=100&page=1`]: {
            check_runs: [{ ...external, id: 2001, conclusion: "failure" }],
          },
        }),
      })
    ).rejects.toThrow("external");
  });
  test("a green subset or full unit selection without release qualification cannot release", async () => {
    for (const evidence of [
      scopedJobs,
      scopedJobs.map((job) => ({
        ...job,
        steps: job.steps.map((step) => ({
          ...step,
          name: step.name.replace("mode=full", "mode=selected"),
        })),
      })),
    ]) {
      await expect(
        verifyPrereleaseCi({
          api: gateApi({ [attemptPath]: { jobs: evidence } }),
          sourceRevision: sha,
        })
      ).rejects.toThrow("gh workflow run ci.yml --ref next -f full=true");
      expect(() =>
        requireExactHeadCi({ run: ciRun, jobs: evidence, sourceRevision: sha })
      ).toThrow("ci_evidence=release-full");
    }
  });

  test("all compiler hosts and executed markers are required", () => {
    for (const name of jobNames.filter((name) =>
      name.startsWith("Config compiler")
    )) {
      expect(() =>
        requireExactHeadCi({
          run: ciRun,
          jobs: jobs.filter((job) => job.name !== name),
          sourceRevision: sha,
        })
      ).toThrow(name);
    }
    for (const conclusion of ["skipped", "cancelled", "failure"]) {
      const evidence = jobs.map((job) => ({
        ...job,
        steps: job.steps.map((step) => ({ ...step, conclusion })),
      }));
      expect(() =>
        requireExactHeadCi({ run: ciRun, jobs: evidence, sourceRevision: sha })
      ).toThrow("successful selection_mode");
    }
  });

  test("a newer failed or cancelled full run cannot expose older green evidence", async () => {
    for (const conclusion of ["cancelled", "failure"]) {
      const newer = {
        ...ciRun,
        id: 78,
        updated_at: "2026-11-12T21:00:00Z",
        conclusion,
      };
      await expect(
        selectPrereleaseCiRun({
          api: gateApi({
            [runListPath]: { workflow_runs: [ciRun, newer] },
            "actions/runs/78": newer,
            "actions/runs/78/attempts/1/jobs?per_page=100&page=1": { jobs },
          }),
          sourceRevision: sha,
        })
      ).rejects.toThrow("successful next");
    }
  });

  test("a rerun uses its latest attempt and refuses an attempt race", async () => {
    const rerun = { ...ciRun, run_attempt: 2 };
    const overrides = {
      "actions/runs/77": rerun,
      "actions/runs/77/attempts/2/jobs?per_page=100&page=1": { jobs },
    };
    expect(
      (
        await selectPrereleaseCiRun({
          api: gateApi(overrides),
          sourceRevision: sha,
        })
      ).run.run_attempt
    ).toBe(2);
    await expect(
      selectPrereleaseCiRun({
        api: gateApi({
          ...overrides,
          "actions/runs/77/attempts/2/jobs?per_page=100&page=1": {
            jobs: scopedJobs,
          },
        }),
        sourceRevision: sha,
      })
    ).rejects.toThrow("release-full");
    let reads = 0;
    const api = gateApi(overrides);
    await expect(
      selectPrereleaseCiRun({
        api: (path) =>
          path === "actions/runs/77" && ++reads > 1
            ? Promise.resolve({ ...rerun, run_attempt: 3 })
            : api(path),
        sourceRevision: sha,
      })
    ).rejects.toThrow("changed during verification");
  });

  test("required CI statuses bind to this suite and exact attempt job, without legacy fallback", async () => {
    for (const check of [
      { ...testCheck, check_suite: { id: 701 } },
      { ...testCheck, id: testCheck.id + 100 },
      { ...testCheck, conclusion: "cancelled" },
    ]) {
      await expect(
        verifyPrereleaseCi({
          api: gateApi({
            [checkPath]: { check_runs: [check] },
            [`commits/${sha}/statuses?per_page=100&page=1`]: [
              { context: "test", state: "success" },
            ],
          }),
          sourceRevision: sha,
        })
      ).rejects.toThrow("Required exact-head check");
    }
    await verifyPrereleaseCi({
      api: gateApi({
        [checkPath]: {
          check_runs: [
            {
              ...testCheck,
              id: 999,
              check_suite: { id: 701 },
              conclusion: "failure",
            },
            testCheck,
          ],
        },
      }),
      sourceRevision: sha,
    });
  });
  test("plans exact immutable assets without publishing by default", () => {
    expect(plan.publish).toBe(false);
    expect(plan.tag).toBe("v5.0.0-next.1");
    expect(plan.archive).toBe("hack-5.0.0-next.1-darwin-arm64-native.tar.gz");
    expect(plan.assets).toEqual([
      plan.archive,
      "prerelease.json",
      "SHA256SUMS",
      "hack-next-manager-darwin-arm64",
      "hack-next-install.sh",
      "INSTALLER-SHA256SUMS",
    ]);
    expect(
      createPrereleasePlan({
        ...input,
        version: "5.0.0-next.22",
        publish: "true",
      }).publish
    ).toBe(true);
  });

  test("current dispatch path plans the next 5.0.0 candidates", () => {
    expect(PRERELEASE_BASE).toBe("5.0.0");
    for (const version of ["5.0.0-next.12", "5.0.0-next.13"]) {
      const next = createPrereleasePlan({ ...input, version, publish: "true" });
      expect(next.tag).toBe(`v${version}`);
      expect(next.base).toBe("5.0.0");
      expect(
        Object.keys(prereleaseMetadata({ version, sourceRevision: sha }))
      ).toEqual(["schema", "version", "tag", "source_revision", "platform"]);
    }
  });

  test("candidate line moves to the next unreleased stable line", () => {
    const moved = createPrereleasePlan({
      ...input,
      version: "5.1.0-next.1",
      base: "5.1.0",
    });
    expect(moved.tag).toBe("v5.1.0-next.1");
    expect(moved.archive).toBe("hack-5.1.0-next.1-darwin-arm64-native.tar.gz");
    expect(
      prereleaseMetadata({
        version: "5.1.0-next.1",
        sourceRevision: sha,
        base: "5.1.0",
      }).tag
    ).toBe("v5.1.0-next.1");
    for (const version of ["5.0.0-next.13", "5.10.0-next.1", "5.1.0-next.0"]) {
      expect(() =>
        createPrereleasePlan({ ...input, version, base: "5.1.0" })
      ).toThrow("Version must be 5.1.0-next.N");
    }
    for (const base of [
      "5.1",
      "v5.1.0",
      "5.01.0",
      "4.3.0",
      "6.0.0",
      "5.1.0-next.1",
    ]) {
      expect(() =>
        createPrereleasePlan({ ...input, version: `${base}-next.1`, base })
      ).toThrow("Candidate base");
    }
  });

  test("refuses invalid versions, revisions, event, channel and publish input", () => {
    for (const version of [
      "5.0.0",
      "v5.0.0-next.1",
      "5.0.0-next.0",
      "5.0.0-next.01",
      "5.0.0-next.1+foo",
      "5.0.0-next.1\n",
      "5.0.0-next.1;touch /tmp/injected",
      "5.0.0-rc.1",
      "4.2.1-next.1",
      " 5.0.0-next.1",
      // Another line than the planned base.
      "5.1.0-next.1",
      "5.0.1-next.1",
    ]) {
      expect(() => createPrereleasePlan({ ...input, version })).toThrow();
    }
    for (const sourceRevision of [
      "abc",
      "A".repeat(40),
      `${sha}\n`,
      "refs/heads/next",
    ]) {
      expect(() =>
        createPrereleasePlan({ ...input, sourceRevision })
      ).toThrow();
    }
    for (const ref of ["refs/heads/main", "refs/tags/v5.0.0-next.1", "next"]) {
      expect(() => createPrereleasePlan({ ...input, ref })).toThrow();
    }
    expect(() =>
      createPrereleasePlan({ ...input, channel: "stable" })
    ).toThrow();
    expect(() =>
      createPrereleasePlan({ ...input, eventName: "push" })
    ).toThrow();
    expect(() => createPrereleasePlan({ ...input, publish: "yes" })).toThrow();
  });

  test("stable path refuses every prerelease and metadata tag even on manual dispatch", () => {
    expect(
      stableReleaseVersion({
        channel: "stable",
        tag: "v4.2.1",
        packageVersion: "4.2.1",
      })
    ).toBe("4.2.1");
    for (const version of [
      "5.0.0-next.1",
      "4.2.1-beta.2",
      "4.2.1+candidate",
      "04.2.1",
      "4.02.1",
      "4.2.01",
    ]) {
      expect(() =>
        stableReleaseVersion({
          channel: "stable",
          tag: `v${version}`,
          packageVersion: version,
        })
      ).toThrow();
    }
    expect(() =>
      stableReleaseVersion({
        channel: "prerelease",
        tag: "v4.2.1",
        packageVersion: "4.2.1",
      })
    ).toThrow();
    expect(() =>
      stableReleaseVersion({
        channel: "stable",
        tag: "v4.2.2",
        packageVersion: "4.2.1",
      })
    ).toThrow();
  });

  test("requires concrete protection and human approval", () => {
    expect(requireReviewerProtection(environment)).toBe(42);
    for (const invalid of [
      { ...environment, protection_rules: [] },
      { ...environment, can_admins_bypass: true },
      {
        ...environment,
        protection_rules: [{ type: "required_reviewers", reviewers: [] }],
      },
      { ...environment, name: "production" },
      {
        ...environment,
        protection_rules: [{ type: "required_reviewers", reviewers: [{}] }],
      },
      {
        ...environment,
        protection_rules: [
          {
            type: "required_reviewers",
            reviewers: [{ type: "Bot", reviewer: { id: 1 } }],
          },
        ],
      },
      {
        ...environment,
        protection_rules: [
          {
            type: "required_reviewers",
            reviewers: [{ type: "User", reviewer: { id: "1" } }],
          },
        ],
      },
    ]) {
      expect(() => requireReviewerProtection(invalid)).toThrow();
    }
    requireHumanApproval({ reviews: approval, environmentId: 42 });
    for (const reviews of [
      [],
      [{ ...approval[0], user: { type: "Bot" } }],
      [{ ...approval[0], user: { type: "User", id: "1" } }],
      [{ ...approval[0], environments: [{ id: 43 }] }],
      [{ ...approval[0], state: "rejected" }],
    ]) {
      expect(() =>
        requireHumanApproval({ reviews, environmentId: 42 })
      ).toThrow();
    }
  });

  test("requires successful exact-head CI and every required job", () => {
    requireExactHeadCi({ run: ciRun, jobs, sourceRevision: sha });
    // The stable release gate points the same check at main (HACK-1424).
    requireExactHeadCi({
      run: { ...ciRun, head_branch: "main" },
      jobs,
      sourceRevision: sha,
      branch: "main",
    });
    expect(() =>
      requireExactHeadCi({
        run: ciRun,
        jobs,
        sourceRevision: sha,
        branch: "main",
      })
    ).toThrow("A successful main push CI run is required");
    for (const run of [
      { ...ciRun, event: "pull_request" },
      { ...ciRun, head_sha: "b".repeat(40) },
      { ...ciRun, head_branch: "main" },
      { ...ciRun, conclusion: "failure" },
    ]) {
      expect(() =>
        requireExactHeadCi({ run, jobs, sourceRevision: sha })
      ).toThrow();
    }
    expect(() =>
      requireExactHeadCi({
        run: ciRun,
        jobs: jobs.slice(1),
        sourceRevision: sha,
      })
    ).toThrow();
    for (let shard = 1; shard <= 8; shard += 1) {
      const name = `test shard ${shard}/8`;
      expect(() =>
        requireExactHeadCi({
          run: ciRun,
          jobs: jobs.filter((job) => job.name !== name),
          sourceRevision: sha,
        })
      ).toThrow(`Exact-head CI job did not succeed: ${name}`);
    }
    // The docker-e2e fan-in alone is not enough: every shard must have succeeded.
    for (let shard = 1; shard <= 6; shard += 1) {
      const name = `docker-e2e shard ${shard}/6`;
      expect(() =>
        requireExactHeadCi({
          run: ciRun,
          jobs: jobs.filter((job) => job.name !== name),
          sourceRevision: sha,
        })
      ).toThrow(`Exact-head CI job did not succeed: ${name}`);
    }
  });

  test.each([
    { name: "additional", status: "completed", conclusion: "skipped" },
    {
      name: "compose-upgrade-trial",
      status: "completed",
      conclusion: "failure",
    },
    {
      name: "compose-upgrade-trial",
      status: "completed",
      conclusion: "cancelled",
    },
    {
      name: "compose-upgrade-trial",
      status: "in_progress",
      conclusion: "skipped",
    },
  ])("rejects $name with $status/$conclusion", (job) => {
    expect(() =>
      requireExactHeadCi({
        run: ciRun,
        jobs: [...jobs, { ...job, head_sha: sha }],
        sourceRevision: sha,
      })
    ).toThrow("Every job in the exact-head CI run must succeed without skips");
  });

  test("stable CI still rejects a skipped Compose upgrade trial", () => {
    expect(() =>
      requireExactHeadCi({
        run: { ...ciRun, head_branch: "main" },
        jobs: [
          ...jobs,
          {
            name: "compose-upgrade-trial",
            head_sha: sha,
            status: "completed",
            conclusion: "skipped",
          },
        ],
        sourceRevision: sha,
        branch: "main",
      })
    ).toThrow("Every job in the exact-head CI run must succeed without skips");
  });

  test("combined publish gate refuses moved head, missing protection/CI, wrong app, existing assets and no approval", async () => {
    await verifyPublishGate({
      plan,
      api: gateApi(),
      runId: "99",
      approved: true,
    });
    for (const overrides of [
      { "branches/next": { protected: true, commit: { sha: "b".repeat(40) } } },
      {
        "environments/v5-prerelease": { ...environment, protection_rules: [] },
      },
      {
        "actions/runs/77/attempts/1/jobs?per_page=100&page=1": {
          jobs: jobs.slice(1),
        },
      },
      {
        [`commits/${sha}/check-runs?filter=all&per_page=100&page=1`]: {
          check_runs: [
            {
              name: "test",
              head_sha: sha,
              app: { id: 999 },
              status: "completed",
              conclusion: "success",
            },
          ],
        },
      },
      { [`git/ref/tags/${plan.tag}`]: { ref: `refs/tags/${plan.tag}` } },
      { [`releases/tags/${plan.tag}`]: { id: 1 } },
      { [`git/ref/tags/v${plan.base}`]: { ref: `refs/tags/v${plan.base}` } },
      { "releases/latest": { tag_name: `v${plan.base}` } },
      { "actions/runs/99/approvals": [] },
    ]) {
      await expect(
        verifyPublishGate({
          plan,
          api: gateApi(overrides),
          runId: "99",
          approved: true,
        })
      ).rejects.toThrow();
    }
    await expect(
      verifyPublishGate({
        plan,
        api: () => Promise.reject(new Error("API unavailable")),
        runId: "99",
        approved: true,
      })
    ).rejects.toThrow("API unavailable");
  });

  test("refuses a candidate line that a stable release already reached", async () => {
    const api = (data: Record<string, unknown>) => (path: string) => {
      if (!(path in data)) {
        throw new Error(`Unexpected API request ${path}`);
      }
      return Promise.resolve(data[path]);
    };
    const unreleased = (latest: unknown, base = "5.0.0") => ({
      [`git/ref/tags/v${base}`]: null,
      [`releases/tags/v${base}`]: null,
      "releases/latest": latest,
    });
    // No stable release yet, or only earlier lines: the line still sorts above stable.
    for (const latest of [
      null,
      { tag_name: "v4.2.7" },
      { tag_name: "v4.99.0" },
    ]) {
      await requireUnreleasedCandidateLine({
        api: api(unreleased(latest)),
        base: "5.0.0",
      });
    }
    await requireUnreleasedCandidateLine({
      api: api(unreleased({ tag_name: "v5.0.3" }, "5.1.0")),
      base: "5.1.0",
    });
    // Released line (tag, release or latest stable at/after it) and malformed latest.
    for (const [data, message] of [
      [
        {
          ...unreleased(null),
          "git/ref/tags/v5.0.0": { ref: "refs/tags/v5.0.0" },
        },
        "Stable v5.0.0 already exists",
      ],
      [
        { ...unreleased(null), "releases/tags/v5.0.0": { id: 1 } },
        "Stable v5.0.0 already exists",
      ],
      [unreleased({ tag_name: "v5.0.0" }), "does not sort above"],
      [unreleased({ tag_name: "v5.0.1" }), "does not sort above"],
      [unreleased({ tag_name: "v5.10.0" }), "does not sort above"],
      [unreleased({ tag_name: "v5.0.0-next.12" }), "vX.Y.Z tag"],
      [unreleased({}), "vX.Y.Z tag"],
    ] as const) {
      await expect(
        requireUnreleasedCandidateLine({ api: api(data), base: "5.0.0" })
      ).rejects.toThrow(message);
    }
  });

  test("uses content-readable classic policy alongside rulesets without an administration endpoint", async () => {
    const classicBranch = {
      ...branch,
      protection: {
        required_status_checks: {
          checks: [{ context: "classic-check", app_id: 123 }],
          contexts: ["classic-check"],
        },
      },
    };
    const checkPath = `commits/${sha}/check-runs?filter=all&per_page=100&page=1`;
    const classicCheck = {
      name: "classic-check",
      head_sha: sha,
      app: { id: 123 },
      status: "completed",
      conclusion: "success",
    };
    const overrides = {
      "branches/next": classicBranch,
      [checkPath]: {
        check_runs: [testCheck, classicCheck],
      },
    };
    await verifyPublishGate({
      plan,
      api: gateApi(overrides),
      runId: "99",
      approved: true,
    });
    for (const check of [
      { ...classicCheck, app: { id: 999 } },
      { ...classicCheck, head_sha: "b".repeat(40) },
      { ...classicCheck, conclusion: "failure" },
    ]) {
      await expect(
        verifyPublishGate({
          plan,
          api: gateApi({
            ...overrides,
            [checkPath]: {
              check_runs: [testCheck, check],
            },
          }),
          runId: "99",
          approved: true,
        })
      ).rejects.toThrow("classic-check");
    }
    for (const protection of [
      undefined,
      { required_status_checks: { contexts: [] } },
      { required_status_checks: { checks: [], contexts: null } },
    ]) {
      await expect(
        verifyPublishGate({
          plan,
          api: gateApi({ "branches/next": { ...branch, protection } }),
          runId: "99",
          approved: true,
        })
      ).rejects.toThrow();
    }
    await expect(
      verifyPublishGate({
        plan,
        api: gateApi({ "rules/branches/next?per_page=100&page=1": [] }),
        runId: "99",
        approved: true,
      })
    ).rejects.toThrow("next must require status checks");
    await verifyPublishGate({
      plan,
      api: gateApi({
        ...overrides,
        "rules/branches/next?per_page=100&page=1": [],
      }),
      runId: "99",
      approved: true,
    });
  });

  test("requires checks on later effective-rule pages", async () => {
    const laterRequirement = {
      type: "required_status_checks",
      parameters: {
        required_status_checks: [
          { context: "later-check", integration_id: 15_368 },
        ],
      },
    };
    const overrides = {
      "rules/branches/next?per_page=100&page=1": Array.from(
        { length: 100 },
        () => ({ type: "deletion" })
      ),
      "rules/branches/next?per_page=100&page=2": [laterRequirement],
    };
    await expect(
      verifyPublishGate({
        plan,
        api: gateApi(overrides),
        runId: "99",
        approved: true,
      })
    ).rejects.toThrow("later-check");
    await verifyPublishGate({
      plan,
      api: gateApi({
        ...overrides,
        [`commits/${sha}/check-runs?filter=all&per_page=100&page=1`]: {
          check_runs: [
            {
              name: "later-check",
              head_sha: sha,
              app: { id: 15_368 },
              status: "completed",
              conclusion: "success",
            },
          ],
        },
      }),
      runId: "99",
      approved: true,
    });
  });
});

/** Smallest Linux ARM64 ELF header the storage tool byte contract accepts. */
function storageToolBytes() {
  const bytes = Buffer.alloc(64);
  bytes.set([0x7f, 0x45, 0x4c, 0x46, 2, 1, 1]);
  bytes.writeUInt16LE(183, 18);
  return bytes;
}

const STORAGE_TOOL_PAYLOAD = [
  NATIVE_STORAGE_TOOL_FILE,
  NATIVE_STORAGE_TOOL_MANIFEST,
] as const;

const NATIVE_FIXTURE_PAYLOAD = [...PRERELEASE_PAYLOAD, ...VMM_PAYLOAD] as const;

async function fixture(root: string) {
  const bundle = join(root, "bundle");
  // The storage tool packager requires the builder's private bundle directory.
  await mkdir(bundle, { mode: 0o700 });
  await chmod(bundle, 0o700);
  for (const name of PRERELEASE_PAYLOAD) {
    if ((STORAGE_TOOL_PAYLOAD as readonly string[]).includes(name)) {
      continue;
    }
    const value =
      name === "prerelease.json"
        ? JSON.stringify(prereleaseMetadata(input))
        : `fixture ${name}\n`;
    await Bun.write(join(bundle, name), value);
    if (name === "hack-cli" || name === "hack-cli-compat") {
      await chmod(join(bundle, name), 0o755);
    }
  }
  // Mirror scripts/build-native-candidate.sh: chmod 500, then the real manifest writer.
  await writeFile(join(bundle, NATIVE_STORAGE_TOOL_FILE), storageToolBytes(), {
    mode: 0o500,
  });
  await chmod(join(bundle, NATIVE_STORAGE_TOOL_FILE), 0o500);
  await packageNativeStorageTool({
    directory: bundle,
    sourceRevision: input.sourceRevision,
  });
  for (const name of VMM_PAYLOAD) {
    const mode = PAYLOAD_MODES[name] ?? 0o600;
    await writeFile(join(bundle, name), `synthetic ${name}\n`, { mode });
    await chmod(join(bundle, name), mode);
  }
  await Bun.write(
    join(bundle, "SHA256SUMS"),
    await renderChecksums({ root: bundle, names: NATIVE_FIXTURE_PAYLOAD })
  );
  return bundle;
}

async function compilerFixture(bundle: string) {
  await writeFile(
    join(bundle, "hack-config-compiler"),
    "synthetic compiler\n",
    { mode: 0o755 }
  );
  await chmod(join(bundle, "hack-config-compiler"), 0o755);
  await writeFile(join(bundle, "hack.project.schema.json"), "{}\n", {
    mode: 0o600,
  });
  await chmod(join(bundle, "hack.project.schema.json"), 0o600);
  await writeFile(join(bundle, "hack.local.schema.json"), "{}\n", {
    mode: 0o600,
  });
  await chmod(join(bundle, "hack.local.schema.json"), 0o600);
  await Bun.write(
    join(bundle, "SHA256SUMS"),
    await renderChecksums({
      root: bundle,
      names: [
        ...PRERELEASE_PAYLOAD,
        ...CONFIG_COMPILER_PAYLOAD,
        ...VMM_PAYLOAD,
      ],
    })
  );
}

test("packages the compiler and both schemas beside the CLI", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-compiler-package-"));
  try {
    const bundle = await fixture(root);
    await compilerFixture(bundle);
    const plan = createPrereleasePlan(input);
    const output = join(root, "assets");
    await packagePrerelease({ plan, bundle, output });
    expect(
      (await archiveMembers(join(output, plan.archive)))
        .map((entry) => entry.name)
        .sort()
    ).toEqual(
      [
        ...PRERELEASE_PAYLOAD,
        ...CONFIG_COMPILER_PAYLOAD,
        ...VMM_PAYLOAD,
        "SHA256SUMS",
      ].sort()
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("packages and extracts the supervisor extension with executable mode", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-supervisor-package-"));
  try {
    const bundle = await fixture(root);
    await compilerFixture(bundle);
    await writeFile(
      join(bundle, "hack-lifecycle-supervisor"),
      "synthetic supervisor\n",
      { mode: 0o755 }
    );
    await chmod(join(bundle, "hack-lifecycle-supervisor"), 0o755);
    await Bun.write(
      join(bundle, "SHA256SUMS"),
      await renderChecksums({
        root: bundle,
        names: [
          ...PRERELEASE_PAYLOAD,
          "hack-lifecycle-supervisor",
          ...CONFIG_COMPILER_PAYLOAD,
          ...VMM_PAYLOAD,
        ],
      })
    );
    const output = join(root, "assets");
    await packagePrerelease({
      plan: createPrereleasePlan(input),
      bundle,
      output,
    });
    const archive = join(output, plan.archive);
    const extracted = join(root, "extracted");
    extractArchive({
      archive,
      checksum: digest(archive),
      destination: extracted,
      version: plan.version,
      signatures: () => {},
    });
    expect(
      await Bun.file(join(extracted, "hack-lifecycle-supervisor")).text()
    ).toBe("synthetic supervisor\n");
    await chmod(join(bundle, "hack-lifecycle-supervisor"), 0o644);
    await expect(
      packagePrerelease({
        plan: createPrereleasePlan(input),
        bundle,
        output: join(root, "bad"),
      })
    ).rejects.toThrow("unsafe permissions");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("packages and extracts the complete VMM payload with exact modes and refuses partial or missing VMM sets", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-vmm-prerelease-package-"));
  try {
    const bundle = await fixture(root);
    await compilerFixture(bundle);
    await writeFile(
      join(bundle, "hack-lifecycle-supervisor"),
      "synthetic supervisor\n",
      { mode: 0o755 }
    );
    await chmod(join(bundle, "hack-lifecycle-supervisor"), 0o755);
    const allNames = [
      ...PRERELEASE_PAYLOAD,
      "hack-lifecycle-supervisor",
      ...CONFIG_COMPILER_PAYLOAD,
      ...VMM_PAYLOAD,
    ];
    await Bun.write(
      join(bundle, "SHA256SUMS"),
      await renderChecksums({ root: bundle, names: allNames })
    );
    const plan = createPrereleasePlan(input);
    const output = join(root, "assets");
    await packagePrerelease({ plan, bundle, output });
    const archive = join(output, plan.archive);
    expect(
      (await archiveMembers(archive)).map((entry) => entry.name).sort()
    ).toEqual([...allNames, "SHA256SUMS"].sort());

    const extracted = join(root, "extracted");
    extractArchive({
      archive,
      checksum: digest(archive),
      destination: extracted,
      version: plan.version,
      signatures: () => {},
    });
    for (const name of VMM_PAYLOAD) {
      expect(await Bun.file(join(extracted, name)).text()).toBe(
        `synthetic ${name}\n`
      );
    }

    // Wrong permissions on a VMM data file must fail packaging.
    await chmod(join(bundle, "libkrun.dylib"), 0o644);
    await expect(
      packagePrerelease({
        plan: createPrereleasePlan(input),
        bundle,
        output: join(root, "bad-mode"),
      })
    ).rejects.toThrow("unsafe permissions");
    await chmod(join(bundle, "libkrun.dylib"), 0o600);

    // Partial VMM group must be refused fail-closed.
    await rm(join(bundle, "libkrunfw.5.dylib"));
    await expect(
      packagePrerelease({
        plan: createPrereleasePlan(input),
        bundle,
        output: join(root, "partial-vmm"),
      })
    ).rejects.toThrow("complete VMM payload");

    // Completely absent VMM group must also be refused for darwin-arm64 packaging.
    for (const name of VMM_PAYLOAD) {
      await rm(join(bundle, name), { force: true });
    }
    await Bun.write(
      join(bundle, "SHA256SUMS"),
      await renderChecksums({
        root: bundle,
        names: [
          ...PRERELEASE_PAYLOAD,
          "hack-lifecycle-supervisor",
          ...CONFIG_COMPILER_PAYLOAD,
        ],
      })
    );
    await expect(
      packagePrerelease({
        plan: createPrereleasePlan(input),
        bundle,
        output: join(root, "missing-vmm"),
      })
    ).rejects.toThrow("complete VMM payload");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("preserves the older complete compiler/project-schema pair", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-compiler-legacy-pair-"));
  try {
    const bundle = await fixture(root);
    await compilerFixture(bundle);
    await rm(join(bundle, "hack.local.schema.json"));
    const names = [
      ...PRERELEASE_PAYLOAD,
      "hack-config-compiler",
      "hack.project.schema.json",
      ...VMM_PAYLOAD,
    ];
    await Bun.write(
      join(bundle, "SHA256SUMS"),
      await renderChecksums({ root: bundle, names })
    );
    const plan = createPrereleasePlan(input);
    const output = join(root, "assets");
    await packagePrerelease({ plan, bundle, output });
    expect(
      (await archiveMembers(join(output, plan.archive)))
        .map((entry) => entry.name)
        .sort()
    ).toEqual([...names, "SHA256SUMS"].sort());
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

for (const members of [
  ["hack-config-compiler"],
  ["hack.project.schema.json"],
  ["hack.local.schema.json"],
  ["hack-config-compiler", "hack.local.schema.json"],
  ["hack.project.schema.json", "hack.local.schema.json"],
]) {
  test(`refuses incomplete compiler inventory despite matching checksums: ${members.join(",")}`, async () => {
    const root = await mkdtemp(join(tmpdir(), "hack-compiler-inventory-"));
    try {
      const bundle = await fixture(root);
      await compilerFixture(bundle);
      for (const name of CONFIG_COMPILER_PAYLOAD) {
        if (!members.includes(name)) {
          await rm(join(bundle, name));
        }
      }
      await Bun.write(
        join(bundle, "SHA256SUMS"),
        await renderChecksums({
          root: bundle,
          names: [...PRERELEASE_PAYLOAD, ...members, ...VMM_PAYLOAD],
        })
      );
      await expect(
        packagePrerelease({
          plan: createPrereleasePlan(input),
          bundle,
          output: join(root, "refused"),
        })
      ).rejects.toThrow("requires the compiler and project schema");
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
}

for (const name of CONFIG_COMPILER_PAYLOAD) {
  for (const corruption of [
    "missing",
    "tampered",
    "symlink",
    "hardlink",
    "mode",
  ] as const) {
    test(`refuses ${corruption} compiler payload ${name}`, async () => {
      const root = await mkdtemp(join(tmpdir(), "hack-compiler-refusal-"));
      try {
        const bundle = await fixture(root);
        await compilerFixture(bundle);
        const path = join(bundle, name);
        if (corruption === "missing") {
          await rm(path);
        } else if (corruption === "tampered") {
          await Bun.write(path, "changed");
        } else if (corruption === "mode") {
          await chmod(path, 0o777);
        } else if (corruption === "symlink") {
          await rm(path);
          await symlink("hack-cli", path);
        } else {
          await link(path, join(root, "alias"));
        }
        await expect(
          packagePrerelease({
            plan: createPrereleasePlan(input),
            bundle,
            output: join(root, "refused"),
          })
        ).rejects.toThrow();
      } finally {
        await rm(root, { recursive: true, force: true });
      }
    });
  }
}

for (const name of STORAGE_TOOL_PAYLOAD) {
  for (const [corruption, message] of [
    ["missing", "exactly the complete payload"],
    ["tampered", "Native storage tool"],
    ["symlink", "regular file"],
    ["hardlink", "regular file"],
    ["mode", "unsafe permissions"],
    ["not-executable", "unsafe permissions"],
  ] as const) {
    test(`refuses ${corruption} storage tool payload ${name}`, async () => {
      const root = await mkdtemp(join(tmpdir(), "hack-storage-tool-refusal-"));
      try {
        const bundle = await fixture(root);
        const path = join(bundle, name);
        const mode = PAYLOAD_MODES[name] ?? 0o600;
        if (corruption === "missing") {
          await rm(path);
        } else if (corruption === "tampered") {
          await chmod(path, 0o600);
          const bytes = Buffer.from(await Bun.file(path).arrayBuffer());
          bytes[bytes.length - 1] = (bytes.at(-1) ?? 0) ^ 1;
          await writeFile(path, bytes);
          await chmod(path, mode);
        } else if (corruption === "mode") {
          await chmod(path, 0o755);
        } else if (corruption === "not-executable") {
          await chmod(path, mode === 0o500 ? 0o400 : 0o700);
        } else if (corruption === "symlink") {
          await rm(path);
          await symlink("hack-cli", path);
        } else {
          await link(path, join(root, "alias"));
        }
        await expect(
          packagePrerelease({
            plan: createPrereleasePlan(input),
            bundle,
            output: join(root, "refused"),
          })
        ).rejects.toThrow(message);
      } finally {
        await rm(root, { recursive: true, force: true });
      }
    });
  }
}

test("refuses a storage tool manifest not bound to the witness or planned source despite matching checksums", async () => {
  const cases: Array<{
    readonly label: string;
    readonly manifest: (bytes: Buffer) => string;
    readonly message: string;
  }> = [
    {
      label: "other source revision",
      manifest: (bytes) =>
        JSON.stringify(nativeStorageToolManifest(bytes, "b".repeat(40))),
      message: "witness bytes and source revision",
    },
    {
      label: "other bytes",
      manifest: (bytes) =>
        JSON.stringify(
          nativeStorageToolManifest(
            Buffer.concat([bytes, Buffer.from([0])]),
            sha
          )
        ),
      message: "witness bytes and source revision",
    },
    {
      label: "extra field",
      manifest: (bytes) =>
        JSON.stringify({
          ...nativeStorageToolManifest(bytes, sha),
          extra: true,
        }),
      message: "manifest is malformed",
    },
    {
      label: "not JSON",
      manifest: () => "not json",
      message: "manifest is malformed",
    },
    {
      label: "oversized",
      manifest: () => " ".repeat(4097),
      message: "manifest is malformed",
    },
  ];
  for (const { label, manifest, message } of cases) {
    const root = await mkdtemp(join(tmpdir(), "hack-storage-tool-binding-"));
    try {
      const bundle = await fixture(root);
      await writeFile(
        join(bundle, NATIVE_STORAGE_TOOL_MANIFEST),
        `${manifest(storageToolBytes())}\n`
      );
      await Bun.write(
        join(bundle, "SHA256SUMS"),
        await renderChecksums({ root: bundle, names: NATIVE_FIXTURE_PAYLOAD })
      );
      await expect(
        packagePrerelease({
          plan: createPrereleasePlan(input),
          bundle,
          output: join(root, "refused"),
        }),
        label
      ).rejects.toThrow(message);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
});

/** Python exposes AppleDouble entries that macOS tar's own listing hides. */
async function archiveMembers(archive: string) {
  const listing = Bun.spawn(
    [
      "python3",
      "-c",
      "import json, sys, tarfile\nwith tarfile.open(sys.argv[1], 'r:gz') as archive:\n print(json.dumps([{'name': member.name, 'file': member.isfile()} for member in archive.getmembers()]))",
      archive,
    ],
    { stdout: "pipe", stderr: "pipe" }
  );
  const [exitCode, stdout, stderr] = await Promise.all([
    listing.exited,
    new Response(listing.stdout).text(),
    new Response(listing.stderr).text(),
  ]);
  expect(exitCode).toBe(0);
  expect(stderr).toBe("");
  return JSON.parse(stdout) as Array<{ name: string; file: boolean }>;
}

test("packages complete metadata-bound archive and refuses replacement, tampering and symlinks", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-prerelease-"));
  try {
    const bundle = await fixture(root);
    const output = join(root, "assets");
    await packagePrerelease({ plan, bundle, output });
    await verifyReleaseAssets({ plan, output });
    for (const name of [
      "hack-next-manager-darwin-arm64",
      "hack-next-install.sh",
      "INSTALLER-SHA256SUMS",
    ]) {
      const path = join(output, name);
      const original = await Bun.file(path).bytes();
      if (name === "hack-next-manager-darwin-arm64") {
        await chmod(path, 0o700);
      }
      await Bun.write(path, "tampered installer asset");
      await expect(verifyReleaseAssets({ plan, output })).rejects.toThrow(
        "Standalone installer"
      );
      await Bun.write(path, original);
      if (name === "hack-next-manager-darwin-arm64") {
        await chmod(path, 0o500);
      }
    }
    const members = await archiveMembers(join(output, plan.archive));
    expect(members.map((member) => member.name).sort()).toEqual(
      [...NATIVE_FIXTURE_PAYLOAD, "SHA256SUMS"].sort()
    );
    expect(members.every((member) => member.file)).toBe(true);
    await expect(packagePrerelease({ plan, bundle, output })).rejects.toThrow();
    await Bun.write(join(output, plan.archive), "tampered");
    await expect(verifyReleaseAssets({ plan, output })).rejects.toThrow(
      "outer checksum"
    );
    await Bun.write(
      join(bundle, "prerelease.json"),
      JSON.stringify({
        ...prereleaseMetadata(input),
        source_revision: "b".repeat(40),
      })
    );
    await expect(
      packagePrerelease({ plan, bundle, output: join(root, "bad-metadata") })
    ).rejects.toThrow("metadata");
    await rm(bundle, { recursive: true });
    await fixture(root);
    await Bun.write(join(bundle, "hack-native"), "tampered");
    await expect(
      packagePrerelease({ plan, bundle, output: join(root, "bad-payload") })
    ).rejects.toThrow("checksums");
    await rm(join(bundle, "hack-native"));
    await symlink("hack-cli", join(bundle, "hack-native"));
    await expect(
      packagePrerelease({ plan, bundle, output: join(root, "alias") })
    ).rejects.toThrow("regular file");
    await rm(join(bundle, "hack-native"));
    await link(join(bundle, "hack-cli"), join(bundle, "hack-native"));
    await expect(
      packagePrerelease({ plan, bundle, output: join(root, "hardlink") })
    ).rejects.toThrow("regular file");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("packages exactly the native payload members despite macOS source extended attributes", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-prerelease-xattr-"));
  try {
    const bundle = await fixture(root);
    const names = [...NATIVE_FIXTURE_PAYLOAD, "SHA256SUMS"];
    if (process.platform === "darwin") {
      // Setting an attribute needs write access; restore the witness's packaged mode.
      const witness = join(bundle, NATIVE_STORAGE_TOOL_FILE);
      await chmod(witness, 0o700);
      const attribute = Bun.spawn(
        [
          "/usr/bin/xattr",
          "-w",
          "com.hack.prerelease-fixture",
          "inventory-regression",
          ...names.map((name) => join(bundle, name)),
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(await new Response(attribute.stderr).text()).toBe("");
      expect(await attribute.exited).toBe(0);
      await chmod(witness, 0o500);
      const controlPath = join(root, "with-metadata.tar.gz");
      const { COPYFILE_DISABLE: _copyfileDisabled, ...controlEnv } =
        process.env;
      const control = Bun.spawn(
        ["tar", "-czf", controlPath, "-C", bundle, ...names],
        { env: controlEnv, stdout: "pipe", stderr: "pipe" }
      );
      expect(await new Response(control.stderr).text()).toBe("");
      expect(await control.exited).toBe(0);
      const controlMembers = await archiveMembers(controlPath);
      expect(controlMembers.map((member) => member.name)).toContain(
        "._hack-native"
      );
      expect(controlMembers).toHaveLength(names.length * 2);
    }
    const output = join(root, "assets");
    await packagePrerelease({ plan, bundle, output });
    await verifyReleaseAssets({ plan, output });
    const members = await archiveMembers(join(output, plan.archive));
    expect(members.map((member) => member.name).sort()).toEqual(names.sort());
    expect(members).toHaveLength(names.length);
    expect(members.every((member) => member.file)).toBe(true);
    if (process.platform === "darwin") {
      const preserved = Bun.spawn(
        [
          "/usr/bin/xattr",
          "-p",
          "com.hack.prerelease-fixture",
          join(bundle, "hack-native"),
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(await new Response(preserved.stdout).text()).toBe(
        "inventory-regression\n"
      );
      expect(await preserved.exited).toBe(0);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

// Budget (60 s, below): this case waits on no timer of its own. It packages
// and verifies the prerelease several times, and each pass hashes and archives
// the bundle and starts every MCP executable's capability probe, so its wall
// time is file and process-start work that grows with host load. It takes
// 0.66 s alone and at most 0.58 s in 12-file batches, but 4.7 s, and past
// Bun's 5 s default in every round, beside the suite's other compile-heavy
// files (HACK-2727). A hang guard, not a speed assertion.
test("packages a verified MCP selection with exact nested checksums and inventory", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-prerelease-mcp-"));
  try {
    const bundle = await fixture(root);
    const inputs = {
      adapter: join(root, "adapter"),
      owner: join(root, "owner"),
      backend: join(root, "backend"),
    };
    for (const role of ["adapter", "owner", "backend"] as const) {
      const info = {
        schemaVersion: 1,
        role,
        startupProtocol: 2,
        wireProtocol: 1,
        platform: process.platform,
        architecture: process.arch,
      };
      await writeFile(
        inputs[role],
        `#!/bin/sh\nprintf '%s\\n' '${JSON.stringify(info)}'\n`,
        { mode: 0o700 }
      );
    }
    const mcp = await packageMcpBundle({
      outputRoot: join(bundle, "mcp"),
      inputs,
    });
    const nested = await nativeCandidateMcpPayload(bundle);
    expect(nested).toHaveLength(4);
    await compilerFixture(bundle);
    const names = [
      ...PRERELEASE_PAYLOAD,
      ...CONFIG_COMPILER_PAYLOAD,
      ...VMM_PAYLOAD,
      ...nested,
    ];
    await Bun.write(
      join(bundle, "SHA256SUMS"),
      await renderChecksums({ root: bundle, names })
    );
    const output = join(root, "assets");
    const packaged = packagePrerelease({ plan, bundle, output });
    if (process.platform === "darwin" && process.arch === "arm64") {
      await packaged;
    } else {
      // The MCP fixture describes this host; the prerelease installer accepts
      // only macOS arm64 payloads even when packaging runs elsewhere.
      await expect(packaged).rejects.toThrow(
        "Incompatible MCP protocol or host."
      );
    }
    expect(
      (await archiveMembers(join(output, plan.archive)))
        .map((entry) => entry.name)
        .sort()
    ).toEqual([...names, "SHA256SUMS"].sort());
    const publishable = verifyReleaseAssets({ plan, output });
    if (process.platform === "darwin" && process.arch === "arm64") {
      await publishable;
    } else {
      await expect(publishable).rejects.toThrow(
        "Incompatible MCP protocol or host."
      );
    }
    await writeFile(join(mcp.directory, "extra"), "foreign");
    await expect(
      packagePrerelease({ plan, bundle, output: join(root, "extra") })
    ).rejects.toThrow("unexpected files");
    await rm(join(mcp.directory, "extra"));
    const foreign = join(bundle, "mcp", "0".repeat(64));
    await rename(mcp.directory, foreign);
    await expect(nativeCandidateMcpPayload(bundle)).rejects.toThrow("identity");
    await rename(foreign, mcp.directory);
    await chmod(mcp.executables.backend, 0o700);
    await writeFile(mcp.executables.backend, "changed");
    await chmod(mcp.executables.backend, 0o500);
    await Bun.write(
      join(bundle, "SHA256SUMS"),
      await renderChecksums({ root: bundle, names })
    );
    await expect(
      packagePrerelease({ plan, bundle, output: join(root, "corrupt") })
    ).rejects.toThrow("integrity");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 60_000);

test("local dry-run has no publishing effects and refuses SHA mismatch and injected input", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-prerelease-plan-"));
  try {
    const gh = join(root, "gh");
    await Bun.write(gh, "#!/bin/sh\nexit 98\n");
    await chmod(gh, 0o755);
    const env = {
      ...process.env,
      PATH: `${root}:${process.env.PATH}`,
      GITHUB_OUTPUT: "",
      GITHUB_REF: input.ref,
      GITHUB_SHA: sha,
      GITHUB_EVENT_NAME: input.eventName,
      RELEASE_CHANNEL: input.channel,
      HACK_PRERELEASE_VERSION: input.version,
      HACK_PRERELEASE_SOURCE_REVISION: sha,
      HACK_PRERELEASE_PUBLISH: "false",
    };
    for (const override of [
      {},
      { GITHUB_SHA: "b".repeat(40) },
      { HACK_PRERELEASE_VERSION: "5.0.0-next.1\narchive=wrong" },
    ]) {
      const child = Bun.spawn(
        [process.execPath, "scripts/prerelease-plan.ts", "plan"],
        { env: { ...env, ...override }, stdout: "pipe", stderr: "pipe" }
      );
      const text = await new Response(child.stdout).text();
      expect(await child.exited).toBe(
        Object.keys(override).length === 0 ? 0 : 1
      );
      if (Object.keys(override).length === 0) {
        expect(JSON.parse(text).publish).toBe(false);
      }
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("publish refuses an invalid release set before tag creation or upload", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-prerelease-publish-"));
  try {
    const gh = join(root, "gh");
    const effects = join(root, "effects");
    const preload = join(root, "github-fixture.ts");
    const output = join(root, "invalid-assets");
    await mkdir(output);
    await writeFile(
      gh,
      '#!/bin/sh\nprintf "%s\\n" "$*" >> "$PUBLISH_EFFECTS"\n',
      { mode: 0o700 }
    );
    await Bun.write(
      preload,
      `const responses = ${JSON.stringify(gateResponses())};
globalThis.fetch = async (input, options) => {
  const url = new URL(input);
  const prefix = "/repos/hack-dance/hack/";
  const key = url.pathname.slice(prefix.length) + url.search;
  if (url.origin !== "https://api.github.com" || !url.pathname.startsWith(prefix) ||
      (options?.method ?? "GET") !== "GET" || !Object.hasOwn(responses, key)) {
    throw new Error("Unexpected GitHub fixture request");
  }
  return responses[key] === null
    ? new Response(null, { status: 404 })
    : Response.json(responses[key]);
};
`
    );
    const child = Bun.spawn(
      [
        process.execPath,
        "--no-env-file",
        "--preload",
        preload,
        "scripts/prerelease-plan.ts",
        "publish",
      ],
      {
        env: privateCliEnv({
          root,
          env: {
            PATH: root,
            GH_TOKEN: "synthetic-fixture-value",
            GITHUB_ACTIONS: "true",
            GITHUB_REPOSITORY: "hack-dance/hack",
            GITHUB_REF: input.ref,
            GITHUB_SHA: sha,
            GITHUB_EVENT_NAME: input.eventName,
            GITHUB_RUN_ID: "99",
            GITHUB_RUN_ATTEMPT: "1",
            RELEASE_CHANNEL: input.channel,
            HACK_PRERELEASE_VERSION: input.version,
            HACK_PRERELEASE_SOURCE_REVISION: sha,
            HACK_PRERELEASE_PUBLISH: "true",
            HACK_PRERELEASE_OUTPUT: output,
            PUBLISH_EFFECTS: effects,
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
        timeout: 10_000,
      }
    );
    const [stderr, exit] = await Promise.all([
      new Response(child.stderr).text(),
      child.exited,
    ]);
    expect(await Bun.file(effects).exists()).toBe(false);
    expect(exit).toBe(1);
    expect(stderr).toContain(
      "Expected exactly the candidate and standalone installer release assets"
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("registered Release routes explicit prerelease to the same-commit reusable workflow and keeps stable/tap isolated", async () => {
  const release = Bun.YAML.parse(
    await Bun.file(".github/workflows/release.yml").text()
  ) as {
    on: {
      push: { tags: string[] };
      workflow_dispatch: { inputs: Record<string, { default?: unknown }> };
    };
    jobs: Record<
      string,
      {
        if?: string;
        uses?: string;
        with?: Record<string, string>;
        secrets?: Record<string, string>;
        steps?: Array<{ run?: string }>;
      }
    >;
  };
  expect(release.on.workflow_dispatch.inputs.channel?.default).toBe("stable");
  expect(release.on.workflow_dispatch.inputs.publish_prerelease?.default).toBe(
    false
  );
  expect(
    release.on.workflow_dispatch.inputs.accept_compat_manager_step
  ).toMatchObject({
    type: "boolean",
    default: false,
  });
  expect(release.jobs.prerelease?.with?.accept_compat_manager_step).toBe(
    "${{ inputs.accept_compat_manager_step }}"
  );
  expect(release.on.push.tags).toEqual(["v*", "!v*-*", "!v*\\+*"]);
  expect(release.jobs.prerelease?.uses).toBe(
    "./.github/workflows/prerelease.yml"
  );
  expect(release.jobs.prerelease?.if).toContain(
    "inputs.channel == 'prerelease'"
  );
  expect(release.jobs.prerelease?.secrets).toEqual({
    APPLE_CERTIFICATE_P12: "${{ secrets.APPLE_CERTIFICATE_P12 }}",
    APPLE_CERTIFICATE_PASSWORD: "${{ secrets.APPLE_CERTIFICATE_PASSWORD }}",
    APPLE_ID: "${{ secrets.APPLE_ID }}",
    APPLE_ID_PASSWORD: "${{ secrets.APPLE_ID_PASSWORD }}",
    APPLE_TEAM_ID: "${{ secrets.APPLE_TEAM_ID }}",
    DOCKERHUB_USERNAME: "${{ secrets.DOCKERHUB_USERNAME }}",
    DOCKERHUB_TOKEN: "${{ secrets.DOCKERHUB_TOKEN }}",
  });
  expect(release.jobs["create-release"]?.if).toContain(
    "inputs.channel == 'stable'"
  );
  expect(release.jobs["update-homebrew-tap"]?.if).toContain(
    "inputs.channel == 'stable'"
  );
  const prerelease = Bun.YAML.parse(
    await Bun.file(".github/workflows/prerelease.yml").text()
  ) as {
    on: { workflow_call: { inputs: Record<string, { default?: unknown }> } };
    jobs: Record<
      string,
      {
        environment?: string;
        if?: string;
        permissions: { contents: string };
        steps: Array<{ run?: string; env?: Record<string, string> }>;
      }
    >;
  };
  expect(prerelease.on.workflow_call.inputs.publish?.default).toBe(false);
  expect(
    prerelease.on.workflow_call.inputs.accept_compat_manager_step
  ).toMatchObject({
    type: "boolean",
    default: false,
  });
  for (const id of ["build-linux", "build"]) {
    const steps = prerelease.jobs[id]?.steps.filter(
      (step) => step.run === "bun scripts/check-prerelease-upgrade.ts"
    );
    expect(steps).toHaveLength(1);
    expect(steps?.[0]?.env?.HACK_PRERELEASE_ACCEPT_MANAGER_STEP).toBe(
      "${{ inputs.accept_compat_manager_step && '1' || '0' }}"
    );
  }
  expect(prerelease.jobs.plan?.permissions.contents).toBe("read");
  expect(prerelease.jobs.build?.permissions.contents).toBe("read");
  expect(prerelease.jobs.publish?.environment).toBe("v5-prerelease");
  expect(prerelease.jobs.publish?.if).toContain("inputs.publish");
  // HACK-2263: the built bundle must start its own hackd at the release
  // version before it is packaged.
  const buildRuns = (prerelease.jobs.build?.steps ?? []).map(
    (step) => step.run ?? ""
  );
  const built = buildRuns.findIndex((run) =>
    run.includes("scripts/build-native-candidate.sh")
  );
  const identity = buildRuns.findIndex((run) =>
    run.includes(
      'scripts/check-candidate-daemon-identity.ts "$HACK_PRERELEASE_BUNDLE" "$HACK_PRERELEASE_VERSION"'
    )
  );
  const packaged = buildRuns.findIndex((run) =>
    run.includes("scripts/prerelease-plan.ts package")
  );
  expect(built).toBeGreaterThanOrEqual(0);
  expect(identity).toBeGreaterThan(built);
  expect(packaged).toBeGreaterThan(identity);
  for (const workflow of [release, prerelease]) {
    for (const job of Object.values(workflow.jobs)) {
      for (const step of job.steps ?? []) {
        expect(step.run ?? "").not.toContain("${{");
      }
    }
  }
  expect(JSON.stringify(prerelease)).not.toContain("RELEASE_PAT");
});

test("macOS prerelease restores and saves only the verified Zig archive", async () => {
  const prerelease = Bun.YAML.parse(
    await Bun.file(".github/workflows/prerelease.yml").text()
  ) as {
    jobs: {
      build: {
        steps: Array<{
          uses?: string;
          if?: string;
          run?: string;
          "continue-on-error"?: boolean;
          with?: Record<string, unknown>;
        }>;
      };
    };
  };
  const { steps } = prerelease.jobs.build;
  const cacheIndex = steps.findIndex((step) =>
    step.uses?.startsWith("actions/cache/restore@")
  );
  const saveIndex = steps.findIndex((step) =>
    step.uses?.startsWith("actions/cache/save@")
  );
  const miseIndex = steps.findIndex((step) =>
    step.uses?.startsWith("jdx/mise-action@")
  );
  const zigIndex = steps.findIndex((step) =>
    step.run?.includes("mise install zig")
  );
  const bunInstallIndex = steps.findIndex(
    (step) => step.run === "bun install --frozen-lockfile"
  );
  expect(cacheIndex).toBeGreaterThanOrEqual(0);
  expect(miseIndex).toBeGreaterThan(cacheIndex);
  expect(zigIndex).toBeGreaterThan(miseIndex);
  expect(saveIndex).toBeGreaterThan(zigIndex);
  expect(bunInstallIndex).toBeGreaterThan(saveIndex);
  expect(steps[cacheIndex]?.["continue-on-error"]).toBe(true);
  expect(steps[cacheIndex]?.with?.["fail-on-cache-miss"]).toBeUndefined();
  expect(steps[cacheIndex]?.with?.path).toBe(
    "${{ runner.temp }}/${{ env.HACK_PRERELEASE_ZIG_ARCHIVE }}"
  );
  expect(steps[saveIndex]?.with?.path).toBe(steps[cacheIndex]?.with?.path);
  expect(steps[saveIndex]?.if).toContain("steps.zig.outputs.archive-ready");
  expect(steps[saveIndex]?.["continue-on-error"]).toBe(true);
  expect(steps[miseIndex]?.with?.install).toBe(false);
  expect(steps[zigIndex]?.if).toBeUndefined();
  expect(steps[zigIndex]?.["continue-on-error"]).toBeUndefined();
});

test("CI admits next branch pushes while excluding release tags", async () => {
  const ci = Bun.YAML.parse(
    await Bun.file(".github/workflows/ci.yml").text()
  ) as {
    on: { push: { branches?: string[]; "tags-ignore": string[] } };
  };
  expect(
    (ci.on.push.branches ?? []).some((pattern) =>
      new Bun.Glob(pattern).match("next")
    )
  ).toBe(true);
  expect(
    ci.on.push["tags-ignore"].some((pattern) =>
      new Bun.Glob(pattern).match("v5.0.0-next.1")
    )
  ).toBe(true);
});

test("compiled CLI reports the embedded candidate version and ordinary source retains package version", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-prerelease-cli-"));
  try {
    const pkg = await Bun.file("package.json").text();
    const executable = join(root, "hack-cli");
    const build = Bun.spawn(
      [
        process.execPath,
        "build",
        join(import.meta.dir, "..", "index.ts"),
        "--compile",
        "--define",
        '__HACK_BUILD_VERSION__="5.0.0-next.22"',
        "--outfile",
        executable,
      ],
      // The compiler stages a transient `.<hash>.bun-build` in its working
      // directory: this test's root, never the checkout (HACK-2727).
      { cwd: root, stdout: "pipe", stderr: "pipe" }
    );
    const errors = await new Response(build.stderr).text();
    expect(await build.exited).toBe(0);
    expect(errors).not.toContain("error:");
    for (const args of [
      [executable, "--version"],
      [executable, "version"],
      [process.execPath, "index.ts", "--version"],
    ]) {
      const child = Bun.spawn(args, {
        env: privateCliEnv({
          root,
          env: {
            HACK_BUILD_VERSION: "wrong",
            __HACK_BUILD_VERSION__: "wrong",
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
      });
      expect(await new Response(child.stdout).text()).toBe(
        args[0] === executable
          ? "hack v5.0.0-next.22\n"
          : `hack v${JSON.parse(pkg).version}\n`
      );
      expect(await child.exited).toBe(0);
    }
    expect(await Bun.file("package.json").text()).toBe(pkg);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 60_000);

test("stable CLI writes only validated version and tag outputs on manual input", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-stable-plan-"));
  try {
    const pkg = await Bun.file("package.json").json();
    const output = join(root, "outputs");
    const env = {
      ...process.env,
      GITHUB_OUTPUT: output,
      RELEASE_CHANNEL: "stable",
      RELEASE_TAG_INPUT: `v${pkg.version}`,
      GITHUB_REF_NAME: "main",
    };
    const success = Bun.spawn(
      [process.execPath, "scripts/prerelease-plan.ts", "stable"],
      { env, stdout: "pipe", stderr: "pipe" }
    );
    expect(await success.exited).toBe(0);
    const expected = `tag=v${pkg.version}\nversion=${pkg.version}\n`;
    expect(await Bun.file(output).text()).toBe(expected);
    const refused = Bun.spawn(
      [process.execPath, "scripts/prerelease-plan.ts", "stable"],
      {
        env: { ...env, RELEASE_TAG_INPUT: "v5.0.0-next.1" },
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    expect(await refused.exited).toBe(1);
    expect(await Bun.file(output).text()).toBe(expected);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

/**
 * Parse the bundle builder's checksum subshell: the authoritative list of files a
 * versioned bundle contains, in `SHA256SUMS` order. Unknown shapes refuse, so a
 * restructured script fails this control instead of silently passing it.
 */
function bundleChecksumContract(script: string) {
  const block = /\n\(\n {2}cd "\$out"\n([\s\S]*?)\n\)\n/.exec(script)?.[1];
  if (!block) {
    throw new Error("Bundle checksum block not found");
  }
  const versioned: string[] = [];
  const unversioned: string[] = [];
  let branch: "both" | "versioned" | "unversioned" = "both";
  for (const line of block.split("\n").map((value) => value.trim())) {
    if (line === 'if [ -n "$version" ]; then' && branch === "both") {
      branch = "versioned";
      continue;
    }
    if (line === "else" && branch === "versioned") {
      branch = "unversioned";
      continue;
    }
    if (line === "fi" && branch === "unversioned") {
      branch = "both";
      continue;
    }
    if (
      (line === 'if [ "$with_vmm" = true ]; then' || line === "fi") &&
      branch === "both"
    ) {
      continue;
    }
    const command =
      /^shasum -a 256 ([\w.*/-]+(?: [\w.*/-]+)*) (>>?) SHA256SUMS$/.exec(line);
    if (!command?.[1]) {
      throw new Error(`Unrecognized bundle checksum line: ${line}`);
    }
    const names = command[1].split(" ");
    for (const [target, active] of [
      [versioned, branch !== "unversioned"],
      [unversioned, branch !== "versioned"],
    ] as const) {
      if (!active) {
        continue;
      }
      if ((command[2] === ">") !== (target.length === 0)) {
        throw new Error("SHA256SUMS must be created once, then appended");
      }
      target.push(...names);
    }
  }
  if (branch !== "both") {
    throw new Error("Unterminated versioned checksum branch");
  }
  return { versioned, unversioned };
}

test("packager payload is exactly the versioned bundle the builder checksums, in order", async () => {
  const script = await Bun.file(
    new URL("../scripts/build-native-candidate.sh", import.meta.url)
  ).text();
  const { versioned, unversioned } = bundleChecksumContract(script);
  expect(unversioned).toEqual(
    versioned.filter((name) => name !== "prerelease.json")
  );
  // Packaging compares SHA256SUMS byte for byte, so order is part of the contract.
  expect(versioned.filter((name) => !name.startsWith("mcp/"))).toEqual([
    ...PRERELEASE_PAYLOAD,
    "hack-lifecycle-supervisor",
    ...CONFIG_COMPILER_PAYLOAD,
    ...VMM_PAYLOAD,
  ]);
  // nativeCandidateMcpPayload owns this group and returns it in this order.
  expect(versioned.filter((name) => name.startsWith("mcp/"))).toEqual([
    "mcp/*/manifest.json",
    "mcp/*/hack-mcp-adapter",
    "mcp/*/hack-mcp-owner",
    "mcp/*/hack-mcp-backend",
  ]);
  // Anything the script writes into the bundle must also be checksummed.
  for (const [, name] of script.matchAll(/"\$out\/([\w.-]+)"/g)) {
    expect(name === "mcp" || versioned.includes(name ?? "")).toBe(true);
  }
  // Modes the script sets are the modes packaging and installation require.
  const chmods = new Map<string, number>();
  for (const [, mode, targets] of script.matchAll(
    /^\s*chmod ([0-7]{3}) ((?:"\$out\/[\w.-]+" ?)+)$/gm
  )) {
    for (const [, name] of (targets ?? "").matchAll(/"\$out\/([\w.-]+)"/g)) {
      chmods.set(name ?? "", Number.parseInt(mode ?? "", 8));
    }
  }
  for (const [name, mode] of Object.entries(PAYLOAD_MODES)) {
    // package-native-storage-tool.ts creates the manifest 0600; the fixture uses it.
    if (name !== NATIVE_STORAGE_TOOL_MANIFEST) {
      expect([name, chmods.get(name)]).toEqual([name, mode]);
    }
  }
});

test("installer accepts exactly the versioned bundle contract with the packaged modes", async () => {
  const { versioned } = bundleChecksumContract(
    await Bun.file(
      new URL("../scripts/build-native-candidate.sh", import.meta.url)
    ).text()
  );
  const id = "f".repeat(64);
  const names = versioned.map((name) => name.replace("mcp/*/", `mcp/${id}/`));
  const probe = Bun.spawnSync(
    [
      "python3",
      "-I",
      "-B",
      "-c",
      [
        "import importlib.util, json, sys",
        "spec = importlib.util.spec_from_file_location('installer_contract', sys.argv[1])",
        "m = importlib.util.module_from_spec(spec)",
        "spec.loader.exec_module(m)",
        "names = set(json.loads(sys.argv[2]))",
        "def refused(extra):",
        "    try:",
        "        m.payload_inventory(extra)",
        "    except m.Refusal:",
        "        return True",
        "    return False",
        "print(json.dumps({",
        "    'accepted': sorted(m.payload_inventory(names | {'SHA256SUMS'})),",
        "    'top_level': sorted(m.PAYLOAD | m.COMPILER_PAYLOAD | m.STORAGE_TOOL_PAYLOAD | m.HELPER_PAYLOAD | m.VMM_PAYLOAD),",
        "    'member_ceiling': m.MAX_ARCHIVE_MEMBERS,",
        "    'modes': {name: m.payload_mode(name) for name in sorted(names)},",
        "    'foreign_refused': refused(names | {'SHA256SUMS', 'native-storage-tool.sig'}),",
        "    'storage_partial_refused': [refused(names - {name} | {'SHA256SUMS'})",
        "                                for name in sorted(m.STORAGE_TOOL_PAYLOAD)],",
        "    'vmm_partial_refused': [refused(names - {name} | {'SHA256SUMS'})",
        "                            for name in sorted(m.VMM_PAYLOAD)],",
        "}))",
      ].join("\n"),
      new URL("../scripts/install-prerelease.py", import.meta.url).pathname,
      JSON.stringify(names),
    ],
    { stdout: "pipe", stderr: "pipe" }
  );
  expect(probe.stderr.toString()).toBe("");
  expect(probe.exitCode).toBe(0);
  const result = JSON.parse(probe.stdout.toString()) as {
    accepted: string[];
    top_level: string[];
    member_ceiling: number;
    modes: Record<string, number>;
    foreign_refused: boolean;
    storage_partial_refused: boolean[];
    vmm_partial_refused: boolean[];
  };
  expect(result.accepted).toEqual([...names].sort());
  expect(result.top_level).toEqual(
    versioned.filter((name) => !name.startsWith("mcp/")).sort()
  );
  for (const [name, mode] of Object.entries(PAYLOAD_MODES)) {
    expect([name, result.modes[name]]).toEqual([name, mode]);
  }
  expect(result.foreign_refused).toBe(true);
  expect(result.storage_partial_refused).toEqual([true, true]);
  expect(result.vmm_partial_refused).toEqual(VMM_PAYLOAD.map(() => true));
  // The packaged archive holds the versioned payload plus SHA256SUMS. Its member
  // count must stay below the installer's fixed ceiling, leaving headroom for a
  // reviewed addition, instead of filling it exactly.
  expect(result.member_ceiling).toBeGreaterThan(names.length + 1);
});

/** GitHub's heading anchor: lowercase, punctuation removed, spaces as hyphens. */
function headingAnchor(heading: string) {
  return heading
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9 _-]/g, "")
    .replaceAll(" ", "-");
}

/** Body of one Markdown section, up to the next heading at the same or a higher level. */
function markdownSection(markdown: string, heading: string) {
  const lines = markdown.split("\n");
  const start = lines.indexOf(heading);
  if (start < 0) {
    throw new Error(`Missing heading ${heading}`);
  }
  const level = heading.indexOf(" ");
  const end = lines.findIndex(
    (line, index) =>
      index > start && /^#+ /.test(line) && line.indexOf(" ") <= level
  );
  return lines.slice(start + 1, end < 0 ? undefined : end).join("\n");
}

const SUPPORT_HEADING = "## Supported platforms and capabilities";

function prereleaseGuide() {
  return Bun.file(
    new URL("../docs/guides/prereleases.md", import.meta.url)
  ).text();
}

describe("published support list", () => {
  test("the Rust bundle tells older channels how to replace the manager safely", () => {
    const notes = (n: number) =>
      prereleaseNotes(
        createPrereleasePlan({
          ...input,
          version: `5.0.0-next.${n}`,
          publish: "true",
        })
      );
    expect(notes(38)).not.toContain("hack-cli-compat");
    for (const n of [39, 40]) {
      const text = notes(n);
      for (const term of [
        "hack-cli-compat",
        "5.0.0-next.38 manager or an earlier one",
        "upgrade-manager",
        "INSTALLER-SHA256SUMS",
        "SHA256SUMS-linux",
        `/blob/v5.0.0-next.${n}/docs/guides/candidate-install.md#rollback-recovery-and-replacing-the-manager`,
      ]) {
        expect(text).toContain(term);
      }
    }
  });

  test("next.17 release notes include the env breaking change, migration commands and preserved-key fix", () => {
    const notes = prereleaseNotes(
      createPrereleasePlan({
        ...input,
        version: "5.0.0-next.17",
        publish: "true",
      })
    );
    for (const detail of [
      "Breaking env output",
      "has_value",
      "hack env get KEY",
      "--value-stdin",
      "only global values",
      "hack env protect KEY...",
      "HACK-2172",
      "cannot recover",
      "--show-values",
      "GET /v1/env",
      "409 yaml_env_mutation_unsupported",
    ]) {
      expect(notes).toContain(detail);
    }
  });
  test("release notes link to the support list pinned at the candidate tag", () => {
    const published = createPrereleasePlan({
      ...input,
      version: "5.0.0-next.7",
      publish: "true",
    });
    const notes = prereleaseNotes(published);
    expect(notes).toContain(published.source_revision);
    expect(notes).toContain(
      "https://github.com/hack-dance/hack/blob/v5.0.0-next.7/docs/guides/prereleases.md#supported-platforms-and-capabilities"
    );
    const links = [...notes.matchAll(/https:\/\/\S+/g)].map(
      (match) => match[0]
    );
    expect(links).toHaveLength(1);
    expect(links[0]).not.toMatch(/\/blob\/(?:next|main)\//);
    expect(prereleaseNotes(plan)).toContain(
      "/blob/v5.0.0-next.1/docs/guides/prereleases.md#"
    );
  });

  test("the linked anchor is the guide's support section heading", async () => {
    const anchors = (await prereleaseGuide())
      .split("\n")
      .filter((line) => line.startsWith("## "))
      .map((line) => headingAnchor(line.slice(3)));
    expect(headingAnchor(SUPPORT_HEADING.slice(3))).toBe(
      PRERELEASE_SUPPORT_ANCHOR
    );
    expect(
      anchors.filter((anchor) => anchor === PRERELEASE_SUPPORT_ANCHOR)
    ).toHaveLength(1);
  });

  test("documented supported platform equals the planned platform constant", async () => {
    const supported = markdownSection(
      markdownSection(await prereleaseGuide(), SUPPORT_HEADING),
      "### Supported platform"
    );
    const documented = [...supported.matchAll(/^- `([^`]+)`/gm)].map(
      (match) => match[1]
    );
    expect(documented).toEqual([PRERELEASE_PLATFORM]);
    expect(prereleaseMetadata(input).platform).toBe(PRERELEASE_PLATFORM);
    expect(plan.archive).toBe(
      `hack-5.0.0-next.1-${PRERELEASE_PLATFORM}-native.tar.gz`
    );
  });

  test("lists unsupported platforms, retired surfaces and linked capability limits", async () => {
    const section = markdownSection(await prereleaseGuide(), SUPPORT_HEADING);
    const unsupported = markdownSection(
      section,
      "### Unsupported platforms and surfaces"
    );
    for (const term of [
      "Intel",
      "Linux",
      "Windows",
      "Remote",
      "gateway",
      "node",
      "dispatch",
      "hosted",
    ]) {
      expect(unsupported).toContain(term);
    }
    const limits = markdownSection(section, "### Candidate capability limits");
    for (const term of [
      "environment overlay, profiles or target",
      "pruning dependency caches",
      "modify source files",
      "Named users or groups",
      "Local registries without an explicit opt-in",
      "Copied or relocated",
      "Downgrading onto newer state",
    ]) {
      expect(limits).toContain(term);
    }
    const candidate = await Bun.file(
      new URL("../docs/guides/native-candidate.md", import.meta.url)
    ).text();
    const anchors = new Set(
      candidate
        .split("\n")
        .filter((line) => /^#{1,6} /.test(line))
        .map((line) => headingAnchor(line.replace(/^#+ /, "")))
    );
    const items = limits.split("\n- ").slice(1);
    expect(items).toHaveLength(6);
    for (const item of items) {
      const linked = [
        ...item.matchAll(/\(native-candidate\.md#([a-z0-9_-]+)\)/g),
      ].map((match) => match[1]);
      expect(linked).toHaveLength(1);
      expect(anchors.has(linked[0] ?? "")).toBe(true);
    }
  });
});
