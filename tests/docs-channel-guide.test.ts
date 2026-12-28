import { expect, test } from "bun:test";
import { curateChannelGuide } from "../scripts/docs/curate-channel-guide";
import versions from "../scripts/docs/versions.json";

test("published image recovery names the pinned tag and commit together", async () => {
  const { entries, revision } = versions.v5;
  const guide = entries.find((page) => page.slug === "guides/prereleases");
  if (!guide) {
    throw new Error("Missing prerelease guide");
  }
  const raw = await Bun.file(guide.snapshot).text();
  const result = curateChannelGuide(guide.slug, raw, revision);
  expect(result).toContain("prerelease_version=5.0.0-next.40");
  expect(result).toContain(`source_revision=${revision}`);
  expect(result).toContain("Starting with `5.0.0-next.39`");
  expect(curateChannelGuide("other", raw, revision)).toBe(raw);
});

test("an upgrade preserves the original volume binding even on the latest manager", async () => {
  const { entries, revision } = versions.v5;
  const guide = entries.find((page) => page.slug === "native/install");
  if (!guide) {
    throw new Error("Missing installation guide");
  }
  const raw = await Bun.file(guide.snapshot).text();
  const result = curateChannelGuide(guide.slug, raw, revision);
  expect(result).toContain("the .39 or .40 manager (install receipt v3)");
  expect(result).toContain("Upgrading the manager keeps that binding.");
  expect(result).toContain("v5.0.0-next.40/hack-next-install.sh");
});

test("the Direct VM example distinguishes prebuilt images from local builds", async () => {
  const { entries, revision } = versions.v5;
  const guide = entries.find((page) => page.slug === "native/try-it");
  if (!guide) {
    throw new Error("Missing native trial guide");
  }
  const raw = await Bun.file(guide.snapshot).text();
  const result = curateChannelGuide(guide.slug, raw, revision);
  expect(result).toContain("prebuilt images can skip pool setup");
  expect(result).toContain("shared pool and local image builds need setup");
  expect(result).toContain("V=5.0.0-next.40");
  expect(result).not.toContain("next.39");
});
