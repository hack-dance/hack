import { expect, test } from "bun:test";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkStableReleaseAssets as checkFolder } from "../scripts/installer/check-stable-release-assets.ts";
import {
  STABLE_ARCHIVE_TARGETS,
  stableArchiveName,
  stableChecksumAssetName,
  writeStableDownloadInstallers,
} from "../scripts/installer/stable-download.ts";

import {
  deterministicGzip,
  writeTar,
} from "../scripts/lib/deterministic-tar.ts";
import {
  FIRMWARE_LIBRARY,
  NOTICES,
  SOURCE_ASSET,
} from "../scripts/native-release-sources.ts";
import { fixtureFirmware } from "./helpers/firmware.ts";

const sha = (text: string) =>
  new Bun.CryptoHasher("sha256").update(text).digest("hex");
const pins = {
  archive: sha("fixture sources"),
  notices: sha("fixture notices"),
  payload: sha("fixture firmware"),
};
function checkStableReleaseAssets(opts: { dir: string; version: string }) {
  return checkFolder({ ...opts, pins });
}

const version = "0.0.0-fixture";

async function publishFolder(corrupt?: string): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "hack-release-assets-test-"));
  for (const target of STABLE_ARCHIVE_TARGETS) {
    await writeFile(
      join(dir, stableArchiveName(version, target)),
      `archive for ${target}\n`
    );
  }
  await writeFile(
    join(dir, SOURCE_ASSET),
    corrupt === SOURCE_ASSET ? "stale" : "fixture sources"
  );
  const files = [
    { name: "LICENSE", data: await Bun.file("LICENSE").bytes() },
    {
      name: `assets/native/${FIRMWARE_LIBRARY}`,
      data: fixtureFirmware(corrupt === FIRMWARE_LIBRARY ? "stale" : undefined),
    },
    {
      name: NOTICES,
      data: Buffer.from(corrupt === NOTICES ? "stale" : "fixture notices"),
    },
  ].filter((file) => corrupt !== "LICENSE" || file.name !== "LICENSE");
  const tar = writeTar(
    files.map(({ name, data }) => ({
      path: `hack-${version}-release/${name}`,
      data,
      mode: 0o644,
      mtime: 0,
      linkname: "",
      type: "file",
    })),
    0
  );
  await writeFile(
    join(dir, stableArchiveName(version, "darwin-arm64")),
    deterministicGzip(tar)
  );
  await writeStableDownloadInstallers({ dir, version, requireAll: true });
  return dir;
}

test("a rendered publish folder passes, and the installer refuses a changed host archive", async () => {
  const dir = await publishFolder();
  try {
    const result = await checkStableReleaseAssets({ dir, version });
    expect(result.files).toHaveLength(10);
    // Every platform the suite runs on is a stable release target.
    expect(result.tamper).toBe(true);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test.each([
  ["missing source archive", SOURCE_ASSET, "missing hack-native-sources.tar"],
  ["a missing installer", "hack-install.sh", "missing hack-install.sh"],
  [
    "a missing checksum file",
    stableChecksumAssetName(version),
    `missing ${stableChecksumAssetName(version)}`,
  ],
])("the check fails on %s", async (_label, name, message) => {
  const dir = await publishFolder();
  try {
    await rm(join(dir, name));
    await expect(checkStableReleaseAssets({ dir, version })).rejects.toThrow(
      message
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test.each([
  "LICENSE",
  FIRMWARE_LIBRARY,
  NOTICES,
  SOURCE_ASSET,
])("rejects missing or stale %s even when installer hashes match", async (name) => {
  const dir = await publishFolder(name);
  try {
    await expect(checkStableReleaseAssets({ dir, version })).rejects.toThrow(
      name
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("the check fails on an unexpected file, a stale checksum file and a stale pin", async () => {
  const dir = await publishFolder();
  try {
    await writeFile(join(dir, "notes.txt"), "stray\n");
    await expect(checkStableReleaseAssets({ dir, version })).rejects.toThrow(
      "unexpected notes.txt"
    );
    await rm(join(dir, "notes.txt"));
    // An archive that changed after the installers were rendered.
    const archive = join(dir, stableArchiveName(version, "linux-arm64"));
    await writeFile(archive, "repacked after rendering\n");
    await expect(checkStableReleaseAssets({ dir, version })).rejects.toThrow(
      "does not list the digest of each archive"
    );
    const sums = join(dir, stableChecksumAssetName(version));
    const fresh = await mkdtemp(join(tmpdir(), "hack-release-assets-sums-"));
    try {
      for (const target of STABLE_ARCHIVE_TARGETS) {
        const name = stableArchiveName(version, target);
        await writeFile(
          join(fresh, name),
          await Bun.file(join(dir, name)).bytes()
        );
      }
      await writeStableDownloadInstallers({
        dir: fresh,
        version,
        requireAll: true,
      });
      await writeFile(
        sums,
        await Bun.file(join(fresh, stableChecksumAssetName(version))).bytes()
      );
    } finally {
      await rm(fresh, { recursive: true, force: true });
    }
    await expect(checkStableReleaseAssets({ dir, version })).rejects.toThrow(
      "does not pin"
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("the check fails when a refused install leaves its scratch behind", async () => {
  const dir = await publishFolder();
  try {
    const installer = join(dir, "hack-install.sh");
    const text = await Bun.file(installer).text();
    expect(text).toContain("trap cleanup EXIT\n");
    // Same pins, same refusal, but the downloaded archive is no longer removed.
    await writeFile(installer, text.replace("trap cleanup EXIT\n", ""));
    await expect(checkStableReleaseAssets({ dir, version })).rejects.toThrow(
      "a refused install left files behind"
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("stable-dry-run renders and checks the publish folder like create-release, with no write permission", async () => {
  const workflow = Bun.YAML.parse(
    await Bun.file(".github/workflows/release.yml").text()
  ) as {
    jobs: Record<
      string,
      {
        if?: string;
        needs?: string[];
        permissions?: Record<string, string>;
        steps: Array<{
          if?: string;
          uses?: string;
          run?: string;
          with?: Record<string, unknown>;
        }>;
      }
    >;
  };
  const publish = workflow.jobs["create-release"];
  const dryRun = workflow.jobs["dry-run-release-assets"];
  if (!(publish && dryRun)) {
    throw new Error("release workflow lost a job this test covers");
  }
  expect(dryRun.if).toContain("inputs.channel == 'stable-dry-run'");
  expect(dryRun.needs).toEqual(["plan-stable", "build"]);
  expect(dryRun.permissions).toEqual({ contents: "read" });
  expect(dryRun.steps.some((step) => step.uses?.includes("gh-release"))).toBe(
    false
  );
  const shared = (job: typeof publish) => ({
    download: job.steps.find((step) => step.with?.pattern === "stable-cli-*")
      ?.with,
    runs: job.steps
      .map((step) => step.run)
      .filter((run) => run?.includes("scripts/installer/")),
  });
  expect(shared(dryRun)).toEqual(shared(publish));
  expect(shared(dryRun).runs).toEqual([
    'bun scripts/installer/stable-download.ts "$RUNNER_TEMP/cli" "$RELEASE_VERSION"',
    'bun scripts/installer/check-stable-release-assets.ts "$RUNNER_TEMP/cli" "$RELEASE_VERSION"',
  ]);
  // The check runs before the publish step, on the folder it uploads.
  const steps = publish.steps;
  const publishIndex = steps.findIndex((step) =>
    step.uses?.includes("gh-release")
  );
  expect(
    steps.findIndex((step) => step.run?.includes("check-stable-release-assets"))
  ).toBeLessThan(publishIndex);
  expect(String(steps[publishIndex]?.with?.files)).toContain(
    "${{ runner.temp }}/cli/*"
  );
  // Every build, dry run included, hands its archive to those jobs.
  const upload = workflow.jobs.build?.steps.find(
    (step) => step.with?.name === "stable-cli-${{ matrix.os }}"
  );
  expect(upload).toBeDefined();
  expect(upload?.if).toBeUndefined();
});
