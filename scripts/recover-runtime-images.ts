import { isRecord } from "../src/lib/guards.ts";
import { type Api, githubApi, pages } from "./prerelease-plan.ts";

const platforms = [
  { platform: "linux/amd64", name: "runtime-oci-ubuntu-24.04" },
  { platform: "linux/arm64", name: "runtime-oci-ubuntu-24.04-arm" },
] as const;
const runIdPattern = /^[1-9][0-9]*$/;
const shaPattern = /^[0-9a-f]{40}$/;
const digestPattern = /^sha256:[0-9a-f]{64}$/;

function previousRun(value: unknown, id: string) {
  if (
    !(
      isRecord(value) &&
      value.id === Number(id) &&
      value.run_attempt === 1 &&
      value.status === "completed" &&
      value.event === "workflow_dispatch" &&
      value.path === ".github/workflows/release.yml" &&
      value.head_branch === "next" &&
      isRecord(value.repository) &&
      value.repository.full_name === "hack-dance/hack" &&
      isRecord(value.head_repository) &&
      value.head_repository.full_name === value.repository.full_name &&
      typeof value.head_sha === "string" &&
      shaPattern.test(value.head_sha)
    )
  ) {
    throw new Error("Expected a completed first attempt of Release on next");
  }
  return value.head_sha;
}

function verifiedPair(jobs: readonly unknown[], runId: string, sha: string) {
  return ["prerelease / publish-images", "recover-images"].some((prefix) =>
    platforms.every(({ platform }) =>
      jobs.some(
        (job) =>
          isRecord(job) &&
          job.run_id === Number(runId) &&
          job.head_sha === sha &&
          job.name === `${prefix} / verify (${platform})` &&
          job.conclusion === "success"
      )
    )
  );
}

function selectArchive(options: {
  readonly name: string;
  readonly artifacts: readonly unknown[];
  readonly runId: string;
  readonly sha: string;
}) {
  const { name, artifacts, runId, sha } = options;
  const matches = artifacts.filter(
    (item) => isRecord(item) && item.name === name
  );
  const artifact = matches[0];
  if (
    !(
      matches.length === 1 &&
      isRecord(artifact) &&
      artifact.expired === false &&
      typeof artifact.id === "number" &&
      Number.isSafeInteger(artifact.id) &&
      artifact.id > 0 &&
      isRecord(artifact.workflow_run) &&
      artifact.workflow_run.id === Number(runId) &&
      artifact.workflow_run.head_sha === sha &&
      typeof artifact.digest === "string" &&
      digestPattern.test(artifact.digest)
    )
  ) {
    throw new Error(`Missing, expired or ambiguous verified artifact: ${name}`);
  }
  return { name, id: artifact.id, checksum: artifact.digest.slice(7) };
}

// Publication may have failed after the native jobs finished. Only accept
// their original pair, even if another run built the same preview version.
export async function recoveryArchives(options: {
  readonly api: Api;
  readonly runId: string;
  readonly currentRun: string;
  readonly currentSha: string;
}) {
  const { api, runId, currentRun, currentSha } = options;
  if (
    !(runIdPattern.test(runId) && Number.isSafeInteger(Number(runId))) ||
    runId === currentRun ||
    !shaPattern.test(currentSha)
  ) {
    throw new Error("Expected a previous Release run ID");
  }
  const path = `actions/runs/${runId}`;
  const sha = previousRun(await api(path), runId);
  if (sha !== currentSha) {
    const comparison = await api(`compare/${sha}...${currentSha}?per_page=1`);
    if (!isRecord(comparison) || comparison.status !== "ahead") {
      throw new Error("Source workflow is outside this next branch history");
    }
  }
  const jobs = await pages({
    api,
    path: `${path}/attempts/1/jobs`,
    field: "jobs",
  });
  if (!verifiedPair(jobs, runId, sha)) {
    throw new Error(
      "Both native verification jobs must have succeeded in the source run"
    );
  }
  const artifacts = await pages({
    api,
    path: `${path}/artifacts`,
    field: "artifacts",
  });
  const pair = platforms.map(({ name }) =>
    selectArchive({ name, artifacts, runId, sha })
  );
  if (pair[0]?.id === pair[1]?.id) {
    throw new Error("The two native archives must be distinct");
  }
  // Artifacts are listed across attempts. If a rerun began while listing
  // them, discard the selection before fetching anything by immutable ID.
  if (previousRun(await api(path), runId) !== sha) {
    throw new Error("Source revision changed while selecting image archives");
  }
  return pair;
}

if (import.meta.main) {
  const pair = await recoveryArchives({
    api: githubApi(),
    runId: process.env.IMAGE_SOURCE_RUN ?? "",
    currentRun: process.env.GITHUB_RUN_ID ?? "",
    currentSha: process.env.GITHUB_SHA ?? "",
  });
  for (const { name, id, checksum } of pair) {
    process.stdout.write(`${name}\t${id}\t${checksum}\n`);
  }
}
