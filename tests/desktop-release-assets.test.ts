import { expect, test } from "bun:test";
import { mkdtemp, rm, symlink, unlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  desktopDownloads,
  desktopReleaseAssets,
} from "../scripts/desktop-release-assets.ts";

test("only a complete native download set can be checksummed and published", async () => {
  const root = await mkdtemp(join(tmpdir(), "desktop-release-"));
  const version = "5.0.0-next.35";
  const opts = { root, version };
  try {
    const downloads = desktopDownloads(version);
    expect(downloads).toHaveLength(8);
    for (const name of downloads) {
      await Bun.write(join(root, name), name);
    }
    const assets = await desktopReleaseAssets({ ...opts, writeSums: true });
    expect(await desktopReleaseAssets(opts)).toEqual(assets);
    const sample = `hack-desktop-${version}-darwin-arm64.dmg`;
    const checksum = new Bun.CryptoHasher("sha256")
      .update(sample)
      .digest("hex");
    expect(await Bun.file(join(root, "SHA256SUMS-desktop")).text()).toContain(
      `${checksum}  ${sample}\n`
    );
    await Bun.write(join(root, sample), "changed");
    await expect(desktopReleaseAssets(opts)).rejects.toThrow("differ");
    await unlink(join(root, sample));
    await expect(desktopReleaseAssets(opts)).rejects.toThrow("Incomplete");
    await symlink("SHA256SUMS-desktop", join(root, sample));
    await expect(desktopReleaseAssets(opts)).rejects.toThrow("regular file");
    await Bun.write(join(root, "extra"), "extra");
    await expect(desktopReleaseAssets(opts)).rejects.toThrow("unexpected");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("desktop publication waits for independent CLI qualification in both channels", async () => {
  const workflow = async (name: string) =>
    Bun.YAML.parse(await Bun.file(`.github/workflows/${name}.yml`).text()) as {
      jobs: Record<
        string,
        {
          needs?: string | string[];
          uses?: string;
          if?: string;
          environment?: string;
        }
      >;
      permissions: Record<string, string>;
    };
  const release = await workflow("release");
  expect(release.jobs.build?.needs).toBe("plan-stable");
  expect(release.jobs.desktop?.needs).toBe("plan-stable");
  expect(release.jobs["create-release"]?.needs).toEqual([
    "plan-stable",
    "build",
    "desktop",
  ]);
  expect(release.jobs["desktop-dry-run"]?.uses).toBe(
    release.jobs.desktop?.uses
  );
  expect(release.jobs["desktop-dry-run"]?.if).toContain(
    "inputs.channel == 'desktop-dry-run'"
  );
  const prerelease = await workflow("prerelease");
  expect(prerelease.jobs.desktop?.uses).toBe(release.jobs.desktop?.uses);
  expect(prerelease.jobs.publish?.environment).toBe("v5-prerelease");
  expect(prerelease.jobs.publish?.needs).toContain("desktop");
  expect((await workflow("desktop-release")).permissions).toEqual({
    contents: "read",
  });
});
