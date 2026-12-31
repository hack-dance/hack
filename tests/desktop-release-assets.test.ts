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
  expect(release.jobs.build?.needs).toEqual(["plan-stable", "firmware"]);
  expect(release.jobs.firmware?.needs).toBe("plan-stable");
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
  for (const condition of [
    "github.ref_protected",
    "refs/heads/next",
    "refs/heads/main",
  ]) {
    expect(release.jobs["desktop-dry-run"]?.if).toContain(condition);
  }
  expect(release.jobs.prerelease?.if).toBe(
    "${{ github.event_name == 'workflow_dispatch' && inputs.channel == 'prerelease' && github.ref_protected && github.ref == 'refs/heads/next' }}"
  );
  expect(release.jobs.desktop?.if).toBe(
    "${{ github.event_name == 'push' || (github.event_name == 'workflow_dispatch' && inputs.channel == 'stable' && github.ref_protected && github.ref == 'refs/heads/main') }}"
  );
  const prerelease = await workflow("prerelease");
  expect(prerelease.jobs.desktop?.uses).toBe(release.jobs.desktop?.uses);
  expect(prerelease.jobs.publish?.environment).toBe("v5-prerelease");
  expect(prerelease.jobs.publish?.needs).toContain("desktop");
  expect((await workflow("desktop-release")).permissions).toEqual({
    contents: "read",
  });
});

test("Apple credentials are confined to an isolated signing step on release runs", async () => {
  type Step = {
    uses?: string;
    env?: Record<string, string>;
    with?: Record<string, unknown>;
    run?: string;
  };
  const { jobs } = Bun.YAML.parse(
    await Bun.file(".github/workflows/desktop-release.yml").text()
  ) as {
    jobs: Record<
      string,
      { if?: string; needs?: string | string[]; steps: Step[] }
    >;
  };
  const signer = jobs["macos-sign"];
  expect(signer?.needs).toBe("macos-build");
  expect(signer?.if).toBe("github.event_name != 'pull_request'");
  expect(jobs.assemble?.needs).toContain("macos-sign");
  expect(signer?.steps[0]?.with?.ref).toBe(
    "${{ github.ref == 'refs/heads/next' && 'refs/heads/next' || 'refs/heads/main' }}"
  );
  const selectSigner = signer?.steps.findIndex((step) =>
    step.run?.includes("git merge-base --is-ancestor")
  );
  const firstAppleSecret = signer?.steps.findIndex((step) =>
    Object.hasOwn(step.env ?? {}, "APPLE_CERTIFICATE_P12")
  );
  expect(selectSigner).toBeGreaterThan(0);
  expect(firstAppleSecret).toBeGreaterThan(selectSigner ?? -1);
  const credentialSteps = Object.entries(jobs).flatMap(([job, def]) =>
    def.steps
      .filter((step) => JSON.stringify(step).includes("secrets.APPLE_"))
      .map((step) => [job, step.run])
  );
  expect(credentialSteps).toEqual([
    ["macos-sign", "bash apps/desktop/scripts/package-macos.sh"],
  ]);
  expect(
    signer?.steps.filter((step) => step.uses).map((step) => step.uses)
  ).toEqual([
    expect.stringMatching(/^actions\/checkout@[a-f0-9]{40}$/),
    expect.stringMatching(/^actions\/download-artifact@[a-f0-9]{40}$/),
    expect.stringMatching(/^actions\/upload-artifact@[a-f0-9]{40}$/),
  ]);
  expect(
    jobs["macos-build"]?.steps.some((step) =>
      step.run?.includes("--list-fixtures")
    )
  ).toBe(true);
});
