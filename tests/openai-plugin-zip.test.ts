import { afterEach, expect, test } from "bun:test";
import { cp, mkdtemp, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  buildOpenAiPluginZip,
  defaultOpenAiZipPath,
  parseZipEntries,
} from "../scripts/build-openai-plugin-zip.ts";
import { isRecord } from "../src/lib/guards.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const repoRoot = join(import.meta.dir, "..");

let tempDir: string | null = null;

afterEach(async () => {
  const removed = tempDir;
  tempDir = null;
  if (removed) {
    await rm(removed, { recursive: true, force: true });
  }
});

async function readPackageVersion(): Promise<string> {
  const pkg: unknown = await Bun.file(join(repoRoot, "package.json")).json();
  if (!isRecord(pkg) || typeof pkg.version !== "string") {
    throw new Error("package.json is missing a string version");
  }
  return pkg.version;
}

async function copyHackPluginToTemp(): Promise<string> {
  tempDir = await mkdtemp(join(tmpdir(), "hack-openai-zip-"));
  const pluginRoot = join(tempDir, "plugins", "hack");
  await cp(join(repoRoot, "plugins", "hack"), pluginRoot, { recursive: true });
  return pluginRoot;
}

test("OpenAI submission ZIP is deterministic, versioned from package.json, and contains only allowlisted files", async () => {
  tempDir = await mkdtemp(join(tmpdir(), "hack-openai-zip-"));
  const version = await readPackageVersion();
  expect(defaultOpenAiZipPath(repoRoot, version)).toBe(
    join(repoRoot, "dist", `hack-openai-plugin-${version}.zip`)
  );

  const firstOut = join(tempDir, "first.zip");
  const secondOut = join(tempDir, "second.zip");
  const first = await buildOpenAiPluginZip({ repoRoot, outPath: firstOut });
  const second = await buildOpenAiPluginZip({ repoRoot, outPath: secondOut });

  expect(first.version).toBe(version);
  expect(second.sha256).toBe(first.sha256);
  const firstBytes = new Uint8Array(await Bun.file(firstOut).arrayBuffer());
  const secondBytes = new Uint8Array(await Bun.file(secondOut).arrayBuffer());
  expect(secondBytes).toEqual(firstBytes);

  // Verify the archive with the system unzip utility when present.
  if (Bun.which("unzip")) {
    const verify = spawnSyncBounded(["unzip", "-t", firstOut], {
      stdout: "pipe",
      stderr: "pipe",
      timeout: 10_000,
    });
    expect(
      verify.exitCode,
      verify.stdout.toString() + verify.stderr.toString()
    ).toBe(0);
  }

  const entries = parseZipEntries(firstBytes);
  const paths = [...entries.keys()].sort();
  expect(paths).toEqual([...first.entries]);

  // Must contain core portable files, SVG logos, and all ten skills with openai.yaml.
  for (const required of [
    "plugin.json",
    "README.md",
    "assets/logo.svg",
    "assets/logo-dark.svg",
    "skills/hack-cli/SKILL.md",
    "skills/hack-cli/agents/openai.yaml",
    "skills/hack-branches/SKILL.md",
    "skills/hack-branches/agents/openai.yaml",
    "skills/hack-env/SKILL.md",
    "skills/hack-env/agents/openai.yaml",
    "skills/hack-diagnose/SKILL.md",
    "skills/hack-diagnose/agents/openai.yaml",
    "skills/hack-config/SKILL.md",
    "skills/hack-config/agents/openai.yaml",
    "skills/hack-native/SKILL.md",
    "skills/hack-native/agents/openai.yaml",
    "skills/hack-feedback/SKILL.md",
    "skills/hack-feedback/agents/openai.yaml",
    "skills/hack-init/SKILL.md",
    "skills/hack-init/agents/openai.yaml",
    "skills/hack-install/SKILL.md",
    "skills/hack-install/agents/openai.yaml",
    "skills/hack-remote/SKILL.md",
    "skills/hack-remote/agents/openai.yaml",
  ]) {
    expect(entries.has(required)).toBe(true);
  }

  // Must exclude client-specific overlays, Claude-only PNG, MCP files, hooks, rules, apps, bin.
  for (const path of paths) {
    expect(path.startsWith(".claude-plugin/")).toBe(false);
    expect(path.startsWith(".codex-plugin/")).toBe(false);
    expect(path.startsWith(".cursor-plugin/")).toBe(false);
    expect(path).not.toBe("assets/icon.png");
    expect(path).not.toBe(".mcp.json");
    expect(path).not.toBe("mcp.json");
    expect(path.startsWith("hooks/")).toBe(false);
    expect(path.startsWith("rules/")).toBe(false);
    expect(path.startsWith("bin/")).toBe(false);
    expect(path).not.toBe(".app.json");
  }

  // Parse plugin.json directly from inside the ZIP and verify OpenAI submission rules.
  const manifestBytes = entries.get("plugin.json");
  expect(manifestBytes).toBeDefined();
  const manifest: unknown = JSON.parse(new TextDecoder().decode(manifestBytes));
  if (!(isRecord(manifest) && isRecord(manifest.extensions))) {
    throw new Error("Expected portable plugin.json with extensions");
  }
  expect(manifest.version).toBe(version);
  expect(manifest).not.toHaveProperty("mcpServers");
  expect(manifest).not.toHaveProperty("hooks");
  expect(manifest).not.toHaveProperty("rules");
  expect(manifest).not.toHaveProperty("apps");
  expect(manifest).not.toHaveProperty("review");

  const openai = manifest.extensions["com.openai"];
  if (!(isRecord(openai) && isRecord(openai.interface))) {
    throw new Error("Expected extensions.com.openai.interface");
  }
  expect(openai.requires_local_executor).toBe(true);
  expect(openai).not.toHaveProperty("review");
  expect(openai).not.toHaveProperty("hooks");
  expect(openai).not.toHaveProperty("apps");
  expect(openai).not.toHaveProperty("mcpServers");

  // Every path named in the manifest must exist inside the ZIP.
  const onboarding = String(openai.onboardingSkill).replace(/^\.\//, "");
  expect(entries.has(onboarding)).toBe(true);
  for (const key of ["logo", "logoDark", "composerIcon", "composerIconDark"]) {
    const asset = String(openai.interface[key]).replace(/^\.\//, "");
    expect(entries.has(asset)).toBe(true);
  }
});

test("negative controls: builder rejects disallowed files, missing manifest targets, and forbidden fields", async () => {
  const version = await readPackageVersion();

  // 1. Missing asset referenced in manifest.
  {
    const pluginRoot = await copyHackPluginToTemp();
    await rm(join(pluginRoot, "assets", "logo-dark.svg"));
    await expect(
      buildOpenAiPluginZip({
        repoRoot,
        pluginRoot,
        outPath: join(pluginRoot, "out.zip"),
        expectedVersion: version,
      })
    ).rejects.toThrow("missing from ZIP");
    await rm(tempDir ?? "", { recursive: true, force: true });
    tempDir = null;
  }

  // 2. Missing onboardingSkill target.
  {
    const pluginRoot = await copyHackPluginToTemp();
    const manifestPath = join(pluginRoot, "plugin.json");
    const manifest = (await Bun.file(manifestPath).json()) as Record<
      string,
      Record<string, Record<string, unknown>>
    >;
    manifest.extensions!["com.openai"]!.onboardingSkill =
      "./skills/does-not-exist/SKILL.md";
    await Bun.write(manifestPath, JSON.stringify(manifest, null, 2));
    await expect(
      buildOpenAiPluginZip({
        repoRoot,
        pluginRoot,
        outPath: join(pluginRoot, "out.zip"),
        expectedVersion: version,
      })
    ).rejects.toThrow("onboardingSkill");
    await rm(tempDir ?? "", { recursive: true, force: true });
    tempDir = null;
  }

  // 3. requires_local_executor omitted or false.
  {
    const pluginRoot = await copyHackPluginToTemp();
    const manifestPath = join(pluginRoot, "plugin.json");
    const manifest = (await Bun.file(manifestPath).json()) as Record<
      string,
      Record<string, Record<string, unknown>>
    >;
    manifest.extensions!["com.openai"]!.requires_local_executor = false;
    await Bun.write(manifestPath, JSON.stringify(manifest, null, 2));
    await expect(
      buildOpenAiPluginZip({
        repoRoot,
        pluginRoot,
        outPath: join(pluginRoot, "out.zip"),
        expectedVersion: version,
      })
    ).rejects.toThrow("requires_local_executor");
    await rm(tempDir ?? "", { recursive: true, force: true });
    tempDir = null;
  }

  // 4. review block present in skills-only submission.
  {
    const pluginRoot = await copyHackPluginToTemp();
    const manifestPath = join(pluginRoot, "plugin.json");
    const manifest = (await Bun.file(manifestPath).json()) as Record<
      string,
      Record<string, Record<string, unknown>>
    >;
    manifest.extensions!["com.openai"]!.review = { commerce: false };
    await Bun.write(manifestPath, JSON.stringify(manifest, null, 2));
    await expect(
      buildOpenAiPluginZip({
        repoRoot,
        pluginRoot,
        outPath: join(pluginRoot, "out.zip"),
        expectedVersion: version,
      })
    ).rejects.toThrow("review");
    await rm(tempDir ?? "", { recursive: true, force: true });
    tempDir = null;
  }

  // 5. MCP file or unexpected file inside skills/ or symlink.
  {
    const pluginRoot = await copyHackPluginToTemp();
    await Bun.write(join(pluginRoot, "mcp.json"), "{}");
    await expect(
      buildOpenAiPluginZip({
        repoRoot,
        pluginRoot,
        outPath: join(pluginRoot, "out.zip"),
        expectedVersion: version,
      })
    ).rejects.toThrow("Disallowed file");
    await rm(join(pluginRoot, "mcp.json"));

    await Bun.write(join(pluginRoot, "skills", "hack-cli", "extra.bin"), "x");
    await expect(
      buildOpenAiPluginZip({
        repoRoot,
        pluginRoot,
        outPath: join(pluginRoot, "out.zip"),
        expectedVersion: version,
      })
    ).rejects.toThrow("Disallowed file");
    await rm(join(pluginRoot, "skills", "hack-cli", "extra.bin"));

    await symlink(
      join(pluginRoot, "README.md"),
      join(pluginRoot, "skills", "hack-cli", "link.md")
    );
    await expect(
      buildOpenAiPluginZip({
        repoRoot,
        pluginRoot,
        outPath: join(pluginRoot, "out.zip"),
        expectedVersion: version,
      })
    ).rejects.toThrow("symlinks");
  }
});
