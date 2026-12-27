import { isRecord } from "../src/lib/guards.ts";
import { latestPublishedPrerelease } from "./docs/check-prerelease-pin.ts";
import {
  type Api,
  githubApi,
  pages,
  prereleaseMetadata,
  renderReleaseMetadata,
  requireHumanApproval,
  requireReviewerProtection,
} from "./prerelease-plan.ts";

/** Image recovery is read-only with respect to CLI releases and tags. */
export async function checkPublishedImageSource(options: {
  readonly api: Api;
  readonly version: string;
  readonly revision: string;
  readonly publish: boolean;
  readonly approvedRun?: string;
}): Promise<void> {
  const { api, version, revision, publish, approvedRun } = options;
  const metadata = prereleaseMetadata({ version, sourceRevision: revision });
  const { tag } = metadata;
  const releases = await pages({ api, path: "releases" });
  if (latestPublishedPrerelease(releases, tag) !== tag) {
    throw new Error("A newer preview owns the next image tags");
  }
  const ref = await api(`git/ref/tags/${tag}`);
  if (
    !(
      isRecord(ref) &&
      isRecord(ref.object) &&
      ref.object.type === "commit" &&
      ref.object.sha === revision
    )
  ) {
    throw new Error("The published tag must point to the requested commit");
  }
  const release = await api(`releases/tags/${tag}`);
  const hash = new Bun.CryptoHasher("sha256")
    .update(renderReleaseMetadata(metadata))
    .digest("hex");
  if (
    !(
      isRecord(release) &&
      release.tag_name === tag &&
      release.target_commitish === revision &&
      release.draft === false &&
      release.prerelease === true &&
      Array.isArray(release.assets) &&
      release.assets.some(
        (asset: unknown) =>
          isRecord(asset) &&
          asset.name === "prerelease.json" &&
          asset.state === "uploaded" &&
          asset.digest === `sha256:${hash}`
      )
    )
  ) {
    throw new Error(
      "The published preview metadata does not match the requested source"
    );
  }
  if (publish) {
    const environmentId = requireReviewerProtection(
      await api("environments/v5-prerelease")
    );
    if (approvedRun !== undefined) {
      if (!/^[1-9][0-9]*$/.test(approvedRun)) {
        throw new Error("Missing image recovery run ID");
      }
      requireHumanApproval({
        environmentId,
        reviews: await api(`actions/runs/${approvedRun}/approvals`),
      });
    }
  }
}

export function requirePreviewDispatch(
  env: Readonly<Record<string, string | undefined>>,
  publish: boolean
) {
  if (
    env.GITHUB_REF !== "refs/heads/next" ||
    env.GITHUB_EVENT_NAME !== "workflow_dispatch" ||
    env.GITHUB_REF_PROTECTED !== "true"
  ) {
    throw new Error("Image recovery requires a dispatch on protected next");
  }
  if (publish && env.GITHUB_RUN_ATTEMPT !== "1") {
    throw new Error("Publication requires a fresh image recovery run");
  }
}

if (import.meta.main) {
  const env = process.env;
  const stage = Bun.argv[2];
  if (stage !== "plan" && stage !== "publish") {
    throw new Error("Expected an image recovery plan or publish check");
  }
  const publishing = stage === "publish" || env.SHOULD_PUSH === "true";
  requirePreviewDispatch(env, publishing);
  await checkPublishedImageSource({
    api: githubApi(),
    version: env.IMAGE_VERSION ?? "",
    revision: env.IMAGE_REVISION ?? "",
    publish: publishing,
    ...(stage === "publish" ? { approvedRun: env.GITHUB_RUN_ID ?? "" } : {}),
  });
}
