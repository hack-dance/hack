import { expect, test } from "bun:test";
import {
  checkPublishedImageSource,
  requirePreviewDispatch,
} from "../scripts/check-published-image.ts";
import {
  prereleaseMetadata,
  renderReleaseMetadata,
} from "../scripts/prerelease-plan.ts";
import { publishRuntimeIndexes } from "../scripts/publish-runtime-images.ts";

import { recoveryArchives } from "../scripts/recover-runtime-images.ts";

test("a rerun cannot reuse approval for publication", () => {
  const fresh = {
    GITHUB_REF: "refs/heads/next",
    GITHUB_EVENT_NAME: "workflow_dispatch",
    GITHUB_REF_PROTECTED: "true",
    GITHUB_RUN_ATTEMPT: "1",
  };
  requirePreviewDispatch(fresh, true);
  const again = { ...fresh, GITHUB_RUN_ATTEMPT: "2" };
  requirePreviewDispatch(again, false);
  expect(() => requirePreviewDispatch(again, true)).toThrow("fresh");
  for (const input of [
    { GITHUB_REF: "refs/heads/main" },
    { GITHUB_REF_PROTECTED: "false" },
    { GITHUB_EVENT_NAME: "pull_request" },
  ]) {
    expect(() => requirePreviewDispatch({ ...fresh, ...input }, true)).toThrow(
      "protected"
    );
  }
});

const version = "5.0.0-next.17";
const tag = `v${version}`;
const revision = "b".repeat(40);
const record = {
  tag_name: tag,
  target_commitish: revision,
  published_at: "2026-01-20T00:00:00Z",
  draft: false,
  prerelease: true,
  assets: [
    {
      name: "prerelease.json",
      state: "uploaded",
      digest: `sha256:${new Bun.CryptoHasher("sha256").update(renderReleaseMetadata(prereleaseMetadata({ version, sourceRevision: revision }))).digest("hex")}`,
    },
  ],
};
const list = "releases?per_page=100&page=1";
const ref = `git/ref/tags/${tag}`;
const release = `releases/tags/${tag}`;
const protection = "environments/v5-prerelease";
const approval = "actions/runs/23/approvals";
const fixtures: Record<string, unknown> = {
  [list]: [record],
  [ref]: { object: { type: "commit", sha: revision } },
  [release]: record,
  [protection]: {
    name: "v5-prerelease",
    id: 7,
    can_admins_bypass: false,
    protection_rules: [
      {
        type: "required_reviewers",
        reviewers: [{ type: "User", reviewer: { id: 8 } }],
      },
    ],
  },
  [approval]: [
    {
      state: "approved",
      environments: [{ id: 7 }],
      user: { type: "User", id: 9 },
    },
  ],
};

function check(overrides: Record<string, unknown> = {}, publish = true) {
  const calls: string[] = [];
  const results = { ...fixtures, ...overrides };
  const done = checkPublishedImageSource({
    api: (path) => {
      calls.push(path);
      return Promise.resolve(results[path]);
    },
    version,
    revision,
    publish,
    ...(publish ? { approvedRun: "23" } : {}),
  });
  return { done, calls };
}
test("preview image recovery binds public metadata and the approval to this run", async () => {
  const live = check();
  await live.done;
  expect(live.calls).toEqual([list, ref, release, protection, approval]);
  const dry = check({}, false);
  await dry.done;
  expect(dry.calls).toEqual([list, ref, release]);
});

test("image recovery refuses stale, moved, incomplete or unreviewed previews", async () => {
  for (const invalid of [
    { [list]: [record, { ...record, tag_name: "v5.0.0-next.18" }] },
    { [list]: [{ ...record, draft: true }] },
    { [ref]: { object: { type: "commit", sha: "a".repeat(40) } } },
    { [release]: { ...record, target_commitish: "next" } },
    {
      [release]: {
        ...record,
        assets: [{ ...record.assets[0], digest: `sha256:${"0".repeat(64)}` }],
      },
    },
    { [release]: { ...record, assets: [] } },
    { [protection]: { name: "v5-prerelease", id: 7 } },
    { [approval]: [] },
    {
      [approval]: [
        {
          state: "approved",
          environments: [{ id: 777 }],
          user: { type: "User", id: 9 },
        },
      ],
    },
  ]) {
    await expect(check(invalid).done).rejects.toThrow();
  }
});

const sourcePath = "actions/runs/21";
const oldSha = "a".repeat(40);
const compare = `compare/${oldSha}...${revision}?per_page=1`;
const nativeJobs = `${sourcePath}/attempts/1/jobs?per_page=100&page=1`;
const nativeArtifacts = `${sourcePath}/artifacts?per_page=100&page=1`;
const sourceRun = {
  id: 21,
  run_attempt: 1,
  status: "completed",
  conclusion: "failure",
  event: "workflow_dispatch",
  path: ".github/workflows/release.yml",
  head_branch: "next",
  head_sha: oldSha,
  repository: { full_name: "hack-dance/hack" },
  head_repository: { full_name: "hack-dance/hack" },
};
const pair = ["linux/amd64", "linux/arm64"].map((platform) => ({
  name: `recover-images / verify (${platform})`,
  run_id: 21,
  head_sha: oldSha,
  conclusion: "success",
}));
const firstArchive = {
  id: 1,
  expired: false,
  name: "runtime-oci-ubuntu-24.04",
  digest: `sha256:${"1".repeat(64)}`,
  workflow_run: { id: 21, head_sha: oldSha },
};
const secondArchive = {
  ...firstArchive,
  id: 2,
  name: `${firstArchive.name}-arm`,
  digest: `sha256:${"2".repeat(64)}`,
};
function recover(
  changes: Record<string, unknown> = {},
  runId = "21",
  finalRun: unknown = sourceRun
) {
  let reads = 0;
  const replies: Record<string, unknown> = {
    [sourcePath]: sourceRun,
    [compare]: { status: "ahead" },
    [nativeJobs]: { jobs: pair },
    [nativeArtifacts]: { artifacts: [secondArchive, firstArchive] },
    ...changes,
  };
  return recoveryArchives({
    api: (path) => {
      if (path === sourcePath) {
        reads += 1;
      }
      return Promise.resolve(
        path === sourcePath && reads > 1 ? finalRun : replies[path]
      );
    },
    currentSha: revision,
    currentRun: "23",
    runId,
  });
}
test("a partial publish can reuse both verified archives from one Release run", async () => {
  const expected = [firstArchive, secondArchive].map(
    ({ name, id, digest }) => ({ name, id, checksum: digest.slice(7) })
  );
  expect(await recover()).toEqual(expected);
  expect(
    await recover({
      [nativeJobs]: {
        jobs: pair.map((job) => ({
          ...job,
          name: job.name.replace(
            "recover-images",
            "prerelease / publish-images"
          ),
        })),
      },
    })
  ).toEqual(expected);
});
test("a new attempt during archive selection invalidates the entire pair", async () => {
  await expect(
    recover({}, "21", { ...sourceRun, run_attempt: 2, status: "in_progress" })
  ).rejects.toThrow("first attempt");
  await expect(
    recover({}, "21", { ...sourceRun, head_sha: revision })
  ).rejects.toThrow("revision changed");
});
test("image recovery refuses a foreign, rerun, in-progress or unverified source", async () => {
  for (const id of ["23", "21/attempts/1", "0", "1e1", "21?filter=latest"]) {
    await expect(recover({}, id)).rejects.toThrow("previous Release");
  }
  for (const override of [
    { run_attempt: 2 },
    { head_branch: "main" },
    { event: "pull_request" },
    { head_repository: { full_name: "fork/hack" } },
    { status: "in_progress" },
    { path: ".github/workflows/ci.yml" },
    { id: 22 },
  ]) {
    await expect(
      recover({ [sourcePath]: { ...sourceRun, ...override } })
    ).rejects.toThrow("on next");
  }
  await expect(recover({ [compare]: { status: "diverged" } })).rejects.toThrow(
    "history"
  );
  for (const other of [
    { conclusion: "failure" },
    { head_sha: revision },
    { run_id: 23 },
    { name: "prerelease / publish-images / verify (linux/arm64)" },
  ]) {
    await expect(
      recover({ [nativeJobs]: { jobs: [pair[0], { ...pair[1], ...other }] } })
    ).rejects.toThrow("native verification");
  }
});
test("a missing, ambiguous, expired or cross-run archive never falls back to building", async () => {
  for (const artifacts of [
    [firstArchive],
    [firstArchive, secondArchive, secondArchive],
    ...[
      { expired: true },
      { id: 1 },
      { digest: "sha256:invalid" },
      { workflow_run: { id: 22, head_sha: oldSha } },
      { workflow_run: { id: 21, head_sha: revision } },
    ].map((override) => [firstArchive, { ...secondArchive, ...override }]),
  ]) {
    await expect(
      recover({ [nativeArtifacts]: { artifacts } })
    ).rejects.toThrow();
  }
});

type Job = {
  readonly if?: string;
  readonly concurrency?: { group: string; "cancel-in-progress": boolean };
  readonly needs?: string | string[];
  readonly uses?: string;
  readonly environment?: string;
  readonly permissions?: Record<string, string>;
  readonly with?: Record<string, unknown>;
  readonly secrets?: Record<string, unknown>;
  readonly steps?: Array<{
    uses?: string;
    run?: string;
    with?: Record<string, unknown>;
    if?: string;
    env?: Record<string, string>;
  }>;
};
async function jobs(name: string): Promise<Record<string, Job>> {
  const workflow = Bun.YAML.parse(
    await Bun.file(`.github/workflows/${name}.yml`).text()
  ) as { jobs: Record<string, Job> };
  return workflow.jobs;
}
test("recovering images has no release write or signing access and skips publication by default", async () => {
  const releaseJobs = await jobs("release");
  const checkJob = releaseJobs["check-image-recovery"];
  expect(checkJob?.if).toContain("github.ref_protected");
  expect(checkJob?.permissions?.actions).toBe("read");
  expect(checkJob?.if).toContain("github.ref == 'refs/heads/next'");
  expect(checkJob?.if).toContain("inputs.channel == 'prerelease-images'");
  const importStep = checkJob?.steps?.find((step) =>
    step.run?.includes("recover-runtime-images.ts")
  );
  expect(importStep?.if).toBe("${{ inputs.image_source_run != '' }}");
  expect(importStep?.run).toMatch(
    /recover-runtime-images[.]ts.*artifacts\/[$]id\/zip.*sha256sum --check.*unzip/s
  );
  const archives = checkJob?.steps?.filter((step) =>
    step.uses?.startsWith("actions/upload-artifact")
  );
  expect(archives?.map((s) => s.with?.name)).toEqual([
    firstArchive.name,
    secondArchive.name,
  ]);
  for (const step of archives ?? []) {
    expect(step.if).toBe(importStep?.if);
    expect(step.with?.["if-no-files-found"]).toBe("error");
  }
  const approve = releaseJobs["approve-image-recovery"];
  expect(approve?.needs).toBe("check-image-recovery");
  expect(approve?.environment).toBe("v5-prerelease");
  expect(approve?.if).toContain("inputs.publish_prerelease");
  const retry = releaseJobs["recover-images"];
  expect(retry?.needs).toEqual([
    "check-image-recovery",
    "approve-image-recovery",
  ]);
  expect(retry?.if).toContain("needs.check-image-recovery.result == 'success'");
  expect(retry?.if).toContain(
    "!inputs.publish_prerelease || needs.approve-image-recovery.result == 'success'"
  );
  expect(retry?.uses).toBe("./.github/workflows/publish-runtime-images.yml");
  expect(retry?.permissions).toEqual({ contents: "read", packages: "write" });
  expect(retry?.with).toMatchObject({
    channel: "prerelease",
    push: "${{ inputs.publish_prerelease }}",
    reuse_verified: "${{ inputs.image_source_run != '' }}",
    revision: "${{ inputs.source_revision }}",
  });
  for (const value of Object.values(retry?.secrets ?? {})) {
    expect(value).toContain("inputs.publish_prerelease &&");
  }
  expect(Object.keys(retry?.secrets ?? {}).sort()).toEqual([
    "DOCKERHUB_TOKEN",
    "DOCKERHUB_USERNAME",
  ]);
});
test("only native smoke-tested layouts reach the publisher", async () => {
  const workflow = await jobs("publish-runtime-images");
  expect(workflow.verify?.permissions).toEqual({ contents: "read" });
  const verify = workflow.verify?.steps ?? [];
  const smoke = verify.findIndex((s) =>
    s.run?.includes('runtime-image-oci.sh "$IMAGE_ACTION"')
  );
  const downloadIndex = verify.findIndex((s) =>
    s.uses?.startsWith("actions/download-artifact")
  );
  expect(downloadIndex).toBeGreaterThan(-1);
  expect(verify[downloadIndex]?.if).toBe("${{ inputs.reuse_verified }}");
  expect(verify[downloadIndex]?.with?.name).toBe(
    "runtime-oci-${{ matrix.os }}"
  );
  expect(smoke).toBeGreaterThan(downloadIndex);
  const tags = verify.find((step) =>
    step.run?.includes("scripts/resolve-runtime-image-tags.ts")
  );
  expect(tags?.run).toContain("--no-dockerhub");
  expect(tags?.run).toContain("--no-floating");
  expect(verify[smoke]?.env).toMatchObject({
    RUNTIME_TAG: "${{ steps.tags.outputs.runtime_tags }}",
    SLIM_TAG: "${{ steps.tags.outputs.slim_tags }}",
  });
  expect(verify[smoke]?.env?.IMAGE_ACTION).toBe(
    "${{ inputs.reuse_verified && 'smoke' || 'build' }}"
  );
  const retain = verify.find((s) =>
    s.uses?.startsWith("actions/upload-artifact")
  );
  expect(retain?.if).toBe("${{ !inputs.reuse_verified }}");
  expect(retain?.with?.["retention-days"]).toBe(14);
  expect(
    verify.findIndex((s) => s.uses?.startsWith("actions/upload-artifact"))
  ).toBeGreaterThan(smoke);
  const dispatch = workflow["dry-run"];
  expect(dispatch?.permissions).toEqual({ contents: "read" });
  expect(dispatch?.if).toBe("${{ !inputs.push }}");
  expect(JSON.stringify(dispatch)).not.toMatch(
    /secrets\.|login-action|publish-runtime-images\.ts/
  );
  expect(workflow.publish?.if).toBe(
    "${{ inputs.push && github.workflow_ref == format('{0}/.github/workflows/release.yml@{1}', github.repository, github.ref) }}"
  );
  const publish = workflow.publish?.steps ?? [];
  expect(
    publish.some(
      (s) => s.uses?.includes("setup-qemu") || s.run?.includes("buildx build")
    )
  ).toBe(false);
  const download = publish.findIndex((s) =>
    s.uses?.startsWith("actions/download-artifact")
  );
  const combine = publish.findIndex((s) =>
    s.run?.includes("runtime-image-oci.sh assemble")
  );
  const lastCheck = publish.findIndex((s) =>
    s.run?.includes("check-published-image.ts")
  );
  const push = publish.findIndex((s) =>
    s.run?.includes("scripts/publish-runtime-images.ts")
  );
  expect(download).toBeGreaterThan(-1);
  expect(combine).toBeGreaterThan(download);
  expect(lastCheck).toBeGreaterThan(combine);
  expect(push).toBeGreaterThan(lastCheck);
  expect(dispatch?.steps?.at(-1)).toEqual(publish[combine]);
  const queue = workflow.publish?.concurrency;
  expect(queue?.group).toContain("inputs.channel");
  expect(queue?.group).not.toContain("github.run_id");
  expect(queue?.["cancel-in-progress"]).toBe(false);
  expect(publish[lastCheck]?.if).toContain("inputs.channel == 'prerelease'");
});

const targets = ["one", "two"].flatMap((repo) =>
  ["runtime", "slim"].map((layout) => {
    const suffix = layout === "runtime" ? "" : "-slim";
    return {
      layout,
      digest: `hash-${layout}`,
      versioned: `${repo}:${version}${suffix}`,
      alias: `${repo}:next${suffix}`,
    };
  })
);

function registryTrial(
  options: {
    stale?: boolean;
    failReadback?: boolean;
    conflict?: boolean;
    unavailable?: boolean;
  } = {}
) {
  const seen = new Map<string, string>();
  seen.set(`one:${version}`, options.conflict ? "other" : "hash-runtime");
  const writes: string[] = [];
  let checks = 0;
  const done = publishRuntimeIndexes({
    targets,
    registry: {
      list(repo) {
        if (repo === "two" && options.unavailable) {
          return Promise.reject(new Error("registry unavailable"));
        }
        return Promise.resolve(repo === "one" ? [version] : []);
      },
      inspect(name) {
        return Promise.resolve(seen.get(name) ?? "missing");
      },
      copy(layout, name) {
        writes.push(name);
        seen.set(name, options.failReadback ? "wrong" : `hash-${layout}`);
        return Promise.resolve();
      },
    },
    checkCurrent() {
      checks += 1;
      if (checks === 2 && options.stale) {
        return Promise.reject(new Error("preview superseded"));
      }
      return Promise.resolve();
    },
  });
  return { done, writes, seen };
}

test("all versioned tags are verified before either alias moves", async () => {
  const trial = registryTrial();
  await trial.done;
  expect(trial.writes).toEqual([
    ...targets.slice(1).map((item) => item.versioned),
    ...targets.map((item) => item.alias),
  ]);
  for (const item of targets) {
    expect(trial.seen.get(item.versioned)).toBe(item.digest);
    expect(trial.seen.get(item.alias)).toBe(item.digest);
  }
});

test("a partial, superseded or conflicting publication leaves floating tags alone", async () => {
  for (const opts of [{ conflict: true }, { unavailable: true }]) {
    const stopped = registryTrial(opts);
    await expect(stopped.done).rejects.toThrow();
    expect(stopped.writes).toEqual([]);
  }
  const lost = registryTrial({ failReadback: true });
  await expect(lost.done).rejects.toThrow("Unexpected index digest");
  expect(lost.writes).toEqual([`one:${version}-slim`]);
  const stale = registryTrial({ stale: true });
  await expect(stale.done).rejects.toThrow("preview superseded");
  expect(stale.writes).toEqual(targets.slice(1).map((item) => item.versioned));
});
