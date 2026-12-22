import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdtemp, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

const repoRoot = path.resolve(import.meta.dir, "..");
const featureDir = path.join(repoRoot, "devcontainer/src/hack");
const installScriptPath = path.join(featureDir, "install.sh");

async function runFeatureHelper(
  scriptBody: string,
  stdinText?: string
): Promise<{
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}> {
  const child = Bun.spawn(
    [
      "/bin/sh",
      "-eu",
      "-c",
      `HACK_FEATURE_SOURCE_ONLY=1 . "${installScriptPath}"\n${scriptBody}`,
    ],
    {
      stdin: stdinText === undefined ? "ignore" : new Response(stdinText),
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [exitCode, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { exitCode, stdout, stderr };
}

function sha256(content: string): string {
  return createHash("sha256").update(content).digest("hex");
}

describe("Dev Container Feature metadata and install script", () => {
  test("devcontainer-feature.json defines hack feature with next/latest/5.x version option and HACK_ASSETS_DIR", async () => {
    const manifest = (await Bun.file(
      path.join(featureDir, "devcontainer-feature.json")
    ).json()) as {
      id: string;
      version: string;
      name: string;
      containerEnv?: Record<string, string>;
      options: {
        version: {
          type: string;
          default: string;
          proposals: string[];
        };
      };
    };

    expect(manifest.id).toBe("hack");
    expect(manifest.version).toMatch(/^\d+\.\d+\.\d+$/);
    expect(manifest.containerEnv?.HACK_ASSETS_DIR).toBe(
      "/usr/local/share/hack/assets"
    );
    expect(manifest.options.version.type).toBe("string");
    expect(manifest.options.version.default).toBe("next");
    expect(manifest.options.version.proposals).toEqual(
      expect.arrayContaining(["next", "latest", "5.x"])
    );
  });

  test("install.sh is executable and does not assume sudo", async () => {
    const info = await stat(installScriptPath);
    expect((info.mode & 0o111) !== 0).toBe(true);

    const source = await Bun.file(installScriptPath).text();
    expect(source).not.toMatch(/\bsudo\b/);
  });

  test("a private build umask still installs the companion for other users", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "hack-feature-"));
    try {
      const result = await runFeatureHelper(`
        set -eu
        umask 077
        cd "${dir}"
        mkdir src downloads scratch
        for name in hack-cli hack-cli-compat hack-v5; do
          printf '#!/bin/sh\\nexit 0\\n' >"src/$name"
          printf '%s  %s\\n' "$(sha256_of "src/$name")" "$name" >>src/SHA256SUMS
        done
        file=hack-5.0.0-next.39-linux-x86_64-compose.tar.gz
        tar -C src -czf "downloads/$file" hack-cli hack-cli-compat hack-v5 SHA256SUMS
        printf '%s  %s\\n' "$(sha256_of "downloads/$file")" "$file" >downloads/SHA256SUMS-linux
        curl_https() { cp "downloads/$(basename "$1")" "$3"; }
        install_prerelease v5.0.0-next.39 x86_64 "$PWD/scratch" "$PWD/bin" "$PWD/lib"
      `);
      expect(result.exitCode, result.stderr).toBe(0);
      for (const name of ["hack-cli", "hack-cli-compat", "hack-v5"]) {
        expect((await stat(path.join(dir, "lib", name))).mode & 0o777).toBe(
          0o755
        );
      }
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test("classify_version_spec handles next, latest, 5.x, exact tags, and rejects invalid inputs", async () => {
    const cases: ReadonlyArray<readonly [string, string]> = [
      ["", "next-latest"],
      ["next", "next-latest"],
      ["latest", "stable-latest"],
      ["5.x", "stable-prefix 5"],
      ["v5.x", "stable-prefix 5"],
      ["5", "stable-prefix 5"],
      ["5.0", "stable-prefix 5.0"],
      ["5.0.x", "stable-prefix 5.0"],
      ["5.0.0", "stable-tag v5.0.0"],
      ["v5.0.0", "stable-tag v5.0.0"],
      ["5.0.0-next.35", "next-tag v5.0.0-next.35"],
      ["v5.0.0-next.35", "next-tag v5.0.0-next.35"],
    ];

    for (const [input, expected] of cases) {
      const result = await runFeatureHelper(`classify_version_spec '${input}'`);
      expect(result.exitCode).toBe(0);
      expect(result.stdout.trim()).toBe(expected);
    }

    for (const invalid of [
      "5.0.0-next.0",
      "../etc/passwd",
      "5.0.0;id",
      "canary",
      "v5.x.y",
    ]) {
      const result = await runFeatureHelper(
        `classify_version_spec '${invalid}'`
      );
      expect(result.exitCode).not.toBe(0);
    }
  });

  test("resolve_tag_from_releases_json filters draft, prerelease, and version prefixes accurately", async () => {
    const releasesJson = JSON.stringify([
      { tag_name: "v5.0.0-next.99", draft: true, prerelease: true },
      { tag_name: "v5.0.0-next.36", draft: false, prerelease: true },
      { tag_name: "v5.1.0", draft: true, prerelease: false },
      { tag_name: "v5.0.2", draft: false, prerelease: false },
      { tag_name: "v4.3.1", draft: false, prerelease: false },
    ]);

    const nextResult = await runFeatureHelper(
      'resolve_tag_from_releases_json "next"',
      releasesJson
    );
    expect(nextResult.exitCode).toBe(0);
    expect(nextResult.stdout.trim()).toBe("v5.0.0-next.36");

    const latestResult = await runFeatureHelper(
      'resolve_tag_from_releases_json "latest"',
      releasesJson
    );
    expect(latestResult.exitCode).toBe(0);
    expect(latestResult.stdout.trim()).toBe("v5.0.2");

    const prefix5 = await runFeatureHelper(
      'resolve_tag_from_releases_json "prefix:5"',
      releasesJson
    );
    expect(prefix5.exitCode).toBe(0);
    expect(prefix5.stdout.trim()).toBe("v5.0.2");

    const prefix4 = await runFeatureHelper(
      'resolve_tag_from_releases_json "prefix:4.3"',
      releasesJson
    );
    expect(prefix4.exitCode).toBe(0);
    expect(prefix4.stdout.trim()).toBe("v4.3.1");

    const prefix6 = await runFeatureHelper(
      'resolve_tag_from_releases_json "prefix:6"',
      releasesJson
    );
    expect(prefix6.exitCode).toBe(0);
    expect(prefix6.stdout.trim()).toBe("");
  });

  test("resolve_tag_from_releases_atom and extract_tag_from_release_url resolve tags without GitHub REST API", async () => {
    const atomXml = [
      '<?xml version="1.0" encoding="UTF-8"?>',
      '<feed xmlns="http://www.w3.org/2005/Atom">',
      '  <link rel="alternate" type="text/html" href="https://github.com/hack-dance/hack/releases"/>',
      '  <entry><link rel="alternate" type="text/html" href="https://github.com/hack-dance/hack/releases/tag/provider-hack-vmm-0.1.0"/></entry>',
      '  <entry><link rel="alternate" type="text/html" href="https://github.com/hack-dance/hack/releases/tag/v5.0.0-next.36"/></entry>',
      '  <entry><link rel="alternate" type="text/html" href="https://github.com/hack-dance/hack/releases/tag/v5.0.2"/></entry>',
      '  <entry><link rel="alternate" type="text/html" href="https://github.com/hack-dance/hack/releases/tag/v4.3.1"/></entry>',
      "</feed>",
    ].join("\n");

    const nextResult = await runFeatureHelper(
      'resolve_tag_from_releases_atom "next"',
      atomXml
    );
    expect(nextResult.exitCode).toBe(0);
    expect(nextResult.stdout.trim()).toBe("v5.0.0-next.36");

    const latestResult = await runFeatureHelper(
      'resolve_tag_from_releases_atom "latest"',
      atomXml
    );
    expect(latestResult.exitCode).toBe(0);
    expect(latestResult.stdout.trim()).toBe("v5.0.2");

    const prefix5 = await runFeatureHelper(
      'resolve_tag_from_releases_atom "prefix:5"',
      atomXml
    );
    expect(prefix5.exitCode).toBe(0);
    expect(prefix5.stdout.trim()).toBe("v5.0.2");

    const prefix4 = await runFeatureHelper(
      'resolve_tag_from_releases_atom "prefix:4.3"',
      atomXml
    );
    expect(prefix4.exitCode).toBe(0);
    expect(prefix4.stdout.trim()).toBe("v4.3.1");

    const redirectValid = await runFeatureHelper(
      'extract_tag_from_release_url "https://github.com/hack-dance/hack/releases/tag/v5.0.2"'
    );
    expect(redirectValid.exitCode).toBe(0);
    expect(redirectValid.stdout.trim()).toBe("v5.0.2");

    const redirectPrerelease = await runFeatureHelper(
      'extract_tag_from_release_url "https://github.com/hack-dance/hack/releases/tag/v5.0.0-next.36"'
    );
    expect(redirectPrerelease.exitCode).not.toBe(0);
  });

  test("extract_checksum and verify_bundle_checksums accept valid digests and reject tampering, globs, unlisted files, or path traversal", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "hack-feature-test-"));
    try {
      const cliContent = "#!/bin/sh\necho hack v5.0.0-next.35\n";
      const launcherContent = "#!/bin/sh\nexec ./hack-cli\n";
      await writeFile(path.join(dir, "hack-cli"), cliContent);
      await writeFile(path.join(dir, "hack-v5"), launcherContent);

      const sumsContent = [
        `${sha256(cliContent)}  hack-cli`,
        `${sha256(launcherContent)}  *hack-v5`,
      ].join("\n");
      const sumsPath = path.join(dir, "SHA256SUMS");
      await writeFile(sumsPath, `${sumsContent}\n`);

      // Run inside dir so any unquoted glob expansion of `*hack-v5` would trigger.
      const extracted = await runFeatureHelper(
        `cd "${dir}" && extract_checksum "${sumsPath}" "hack-v5"`
      );
      expect(extracted.exitCode).toBe(0);
      expect(extracted.stdout.trim()).toBe(sha256(launcherContent));

      const validVerify = await runFeatureHelper(
        `cd "${dir}" && verify_bundle_checksums "${dir}"`
      );
      expect(validVerify.exitCode).toBe(0);

      // Unlisted extra file must be rejected
      await writeFile(path.join(dir, "extra.bin"), "unverified\n");
      const unlistedFileVerify = await runFeatureHelper(
        `verify_bundle_checksums "${dir}"`
      );
      expect(unlistedFileVerify.exitCode).not.toBe(0);
      expect(unlistedFileVerify.stderr).toContain("Unlisted file");
      await rm(path.join(dir, "extra.bin"));

      // Unlisted dangling symlink must also be rejected
      await symlink("/nonexistent/target", path.join(dir, "evil-link"));
      const unlistedLinkVerify = await runFeatureHelper(
        `verify_bundle_checksums "${dir}"`
      );
      expect(unlistedLinkVerify.exitCode).not.toBe(0);
      expect(unlistedLinkVerify.stderr).toContain("Unlisted file");
      await rm(path.join(dir, "evil-link"));

      // Tamper with hack-cli
      await writeFile(path.join(dir, "hack-cli"), "tampered\n");
      const tamperedVerify = await runFeatureHelper(
        `verify_bundle_checksums "${dir}"`
      );
      expect(tamperedVerify.exitCode).not.toBe(0);
      expect(tamperedVerify.stderr).toContain("checksum mismatch");

      // Path traversal entry in SHA256SUMS
      await writeFile(path.join(dir, "hack-cli"), cliContent);
      await writeFile(sumsPath, `${sumsContent}\n${sha256("x")}  ../escape\n`);
      const traversalVerify = await runFeatureHelper(
        `verify_bundle_checksums "${dir}"`
      );
      expect(traversalVerify.exitCode).not.toBe(0);
      expect(traversalVerify.stderr).toContain("Unsafe path");
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});
