import { expect, test } from "bun:test";
import { join } from "node:path";

import {
  HACK_MCP_PLUGIN_NAME,
  HACK_PLUGIN_NAME,
  PLUGIN_LICENSE_FILE,
  renderPluginLicense,
} from "../scripts/generate-agent-plugins.ts";
import { renderFormula } from "../scripts/update-homebrew-tap.ts";
import { isRecord } from "../src/lib/guards.ts";

const repoRoot = join(import.meta.dir, "..");
const read = (path: string) => Bun.file(join(repoRoot, path)).text();

/** SPDX id of the repository licence. */
const REPOSITORY_LICENSE = "FSL-1.1-MIT";
/**
 * SHA-256 of `LICENSE`: the official FSL-1.1-MIT template
 * (https://fsl.software/FSL-1.1-MIT.template.md) with only its notice line
 * filled in. The text is used verbatim, so any other edit must fail here.
 * Replace the hash only together with a new copy of the official text.
 */
const REPOSITORY_LICENSE_SHA256 =
  "78e710f7ac8d9d28012108aec22bb58f18020ec9592f63204b68db91c91b1073";
const NOTICE = "Copyright 2026 HACK DANCE LLC";

test("the repository licence is the unmodified FSL-1.1-MIT text with our notice", async () => {
  const text = await read("LICENSE");
  const lines = text.split("\n");
  expect(lines[0]).toBe(
    "# Functional Source License, Version 1.1, MIT Future License"
  );
  expect(lines.filter((line) => line.startsWith("Copyright "))).toEqual([
    NOTICE,
  ]);
  expect(text).not.toContain("${");
  expect(new Bun.CryptoHasher("sha256").update(text).digest("hex")).toBe(
    REPOSITORY_LICENSE_SHA256
  );
});

test("every place that names the repository licence uses the same SPDX id", async () => {
  const pkg: unknown = JSON.parse(await read("package.json"));
  expect(isRecord(pkg) ? pkg.license : null).toBe(REPOSITORY_LICENSE);

  const desktop: unknown = Bun.TOML.parse(
    await read("apps/desktop/Cargo.toml")
  );
  const workspace = isRecord(desktop) ? desktop.workspace : null;
  const shared = isRecord(workspace) ? workspace.package : null;
  expect(isRecord(shared) ? shared.license : null).toBe(REPOSITORY_LICENSE);

  const asset = { name: "hack.tar.gz", sha256: "0" };
  const formula = renderFormula({
    repo: "hack-dance/hack",
    tag: "v0.0.0",
    version: "0.0.0",
    darwinArm64: asset,
    darwinX64: asset,
    linuxArm64: asset,
    linuxX64: asset,
  });
  expect(
    formula.split("\n").filter((line) => line.trim().startsWith("license "))
  ).toEqual([`  license "${REPOSITORY_LICENSE}"`]);
});

test("the stable release archive carries the licence file", async () => {
  // The archive is assembled from a compiled build; this reads the producer.
  expect(await read("scripts/build-release.ts")).toContain(
    'from: resolve(repoRoot, "LICENSE"),'
  );
});

test("the plugin packages stay MIT and carry the kept MIT text", async () => {
  const mit = await read("LICENSES/MIT.txt");
  expect(
    mit.startsWith("MIT License\n\nCopyright (c) 2026 HACK DANCE LLC\n")
  ).toBe(true);
  expect(renderPluginLicense()).toBe(mit);
  for (const name of [HACK_PLUGIN_NAME, HACK_MCP_PLUGIN_NAME]) {
    expect(await read(`plugins/${name}/${PLUGIN_LICENSE_FILE}`)).toBe(mit);
    for (const manifest of [
      ".codex-plugin/plugin.json",
      ".claude-plugin/plugin.json",
      ".cursor-plugin/plugin.json",
      "plugin.json",
    ]) {
      const parsed: unknown = JSON.parse(
        await read(`plugins/${name}/${manifest}`)
      );
      expect(isRecord(parsed) ? parsed.license : null).toBe("MIT");
    }
  }
});
