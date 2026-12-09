import { describe, expect, test } from "bun:test";
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildVmmProviderArchive,
  loadVmmRecipe,
  verifyVmmProviderArchive,
} from "../scripts/build-vmm-provider-archive.ts";
import {
  deterministicGzip,
  gunzip,
  readTar,
  type TarEntry,
  writeTar,
} from "../scripts/lib/deterministic-tar.ts";
import { stageVmmLibraries } from "../scripts/stage-vmm-libraries.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const repoRoot = resolve(import.meta.dir, "..");
const patchesDir = join(repoRoot, "packages/runtime-core/provider-patches");
const SEMVER_V_PREFIX = /^v\d/;
const GIT_SHA_40 = /^[0-9a-f]{40}$/;
const ROOT_OWNER = / root(?:\/| +)root /;
const WHITESPACE_SPLIT = /\s+/;

function writeStagedInputs(dir: string) {
  mkdirSync(dir, { recursive: true });
  const libkrunPath = join(dir, "libkrun.dylib");
  const libkrunfwPath = join(dir, "libkrunfw.5.dylib");
  const agentPath = join(dir, "hack-vm-agent");
  writeFileSync(libkrunPath, Buffer.from("fake-libkrun-macho-bytes\n"));
  writeFileSync(libkrunfwPath, Buffer.from("fake-libkrunfw-kernel-bytes\n"));
  writeFileSync(agentPath, Buffer.from("fake-static-musl-agent-bytes\n"));
  return { libkrunPath, libkrunfwPath, agentPath };
}

function repackArchive(
  entries: readonly TarEntry[],
  mtime: number
): Uint8Array {
  return deterministicGzip(writeTar(entries, mtime));
}

describe("standalone hack-vmm provider recipe and deterministic archive builder", () => {
  test("stages verified libraries beside hack-vmm in a fresh bundle without provider state", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-bundle-"));
    try {
      const inputs = writeStagedInputs(join(root, "inputs"));
      const built = buildVmmProviderArchive({
        outDir: join(root, "archive"),
        ...inputs,
      });
      const destination = join(root, "candidate.vmm/assets/native");
      mkdirSync(destination, { recursive: true });
      writeFileSync(join(destination, "hack-vmm"), "fixture-binary");
      const stage = (sha256: string) =>
        stageVmmLibraries({ archive: built.archivePath, sha256, destination });
      expect(() => stage("PLACEHOLDER_NOT_A_REAL_PIN")).toThrow("SHA-256");
      expect(() => stage("0".repeat(64))).toThrow("SHA-256 mismatch");
      expect(existsSync(join(destination, "libkrun.dylib"))).toBe(false);
      stage(built.archiveSha256);
      expect(readFileSync(join(destination, "libkrun.dylib"))).toEqual(
        readFileSync(inputs.libkrunPath)
      );
      for (const name of ["libkrunfw.5.dylib", "libkrunfw.dylib"]) {
        const path = join(destination, name);
        expect(statSync(path).isFile()).toBe(true);
        expect(readFileSync(path)).toEqual(readFileSync(inputs.libkrunfwPath));
      }
      expect(existsSync(join(root, "providers"))).toBe(false);
      expect(() => stage(built.archiveSha256)).toThrow("EEXIST");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("hack-vmm.json recipe defines standalone provider archive with zero upstream legacy dependency", () => {
    const recipePath = join(patchesDir, "hack-vmm.json");
    const raw = JSON.parse(readFileSync(recipePath, "utf8")) as Record<
      string,
      unknown
    >;
    const recipe = loadVmmRecipe(recipePath);

    expect(recipe.schema).toBe("hack.vmm-provider-build/v1");
    expect(recipe.version).toBe("0.1.0");
    expect(recipe.platform).toBe("darwin-arm64");
    expect(recipe.directory).toBe("hack-vmm-provider-0.1.0-darwin-arm64");
    expect(recipe.asset).toBe("hack-vmm-provider-0.1.0-darwin-arm64.tar.gz");
    expect(recipe.release_tag).toBe("provider-hack-vmm-0.1.0");
    expect(recipe.release_tag).not.toMatch(SEMVER_V_PREFIX);
    expect(recipe.contents).toEqual({
      libkrun: "lib/libkrun.dylib",
      libkrunfw: "lib/libkrunfw.5.dylib",
      libkrunfw_symlink: "lib/libkrunfw.dylib",
      agent: "bin/hack-vm-agent",
      checksums: "checksums.txt",
    });
    expect("upstream" in raw).toBe(false);
    expect(recipe.libkrun.commit).toMatch(GIT_SHA_40);
    expect(recipe.libkrun.patches.length).toBeGreaterThan(0);
    for (const patch of recipe.libkrun.patches) {
      expect(existsSync(join(patchesDir, patch))).toBe(true);
    }
    expect(recipe.agent).toEqual({
      manifest: "packages/hack-vm-agent/Cargo.toml",
      binary: "hack-vm-agent",
      target: "aarch64-unknown-linux-musl",
    });
    expect(recipe.forbidden_entries).toContain("legacy-vm-bin");
    expect(recipe.forbidden_entries).toContain("legacy-vm-agent");
  });

  test("buildVmmProviderArchive produces byte-identical deterministic archives across two independent runs with zero host paths", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-archive-det-"));
    try {
      const inputsA = writeStagedInputs(join(root, "inputs-alpha"));
      const inputsB = writeStagedInputs(join(root, "nested/inputs-beta"));
      const outA = join(root, "out-a");
      const outB = join(root, "out-b");

      const first = buildVmmProviderArchive({
        outDir: outA,
        libkrunPath: inputsA.libkrunPath,
        libkrunfwPath: inputsA.libkrunfwPath,
        agentPath: inputsA.agentPath,
      });
      const second = buildVmmProviderArchive({
        outDir: outB,
        libkrunPath: inputsB.libkrunPath,
        libkrunfwPath: inputsB.libkrunfwPath,
        agentPath: inputsB.agentPath,
      });

      const bytesA = readFileSync(first.archivePath);
      const bytesB = readFileSync(second.archivePath);

      expect(bytesA.equals(bytesB)).toBe(true);
      expect(first.archiveSha256).toBe(second.archiveSha256);
      expect(first.sizeBytes).toBe(second.sizeBytes);
      // Deterministic gzip header: no filename, no flags, zero timestamp.
      expect([...bytesA.subarray(0, 8)]).toEqual([
        0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0,
      ]);

      // Verify archive via helper.
      const verified = verifyVmmProviderArchive({
        archiveBytes: new Uint8Array(bytesA),
        expectedSha256: first.archiveSha256,
      });
      expect(verified.entries.map((entry) => entry.path)).toEqual([
        "hack-vmm-provider-0.1.0-darwin-arm64",
        "hack-vmm-provider-0.1.0-darwin-arm64/bin",
        "hack-vmm-provider-0.1.0-darwin-arm64/bin/hack-vm-agent",
        "hack-vmm-provider-0.1.0-darwin-arm64/checksums.txt",
        "hack-vmm-provider-0.1.0-darwin-arm64/lib",
        "hack-vmm-provider-0.1.0-darwin-arm64/lib/libkrun.dylib",
        "hack-vmm-provider-0.1.0-darwin-arm64/lib/libkrunfw.5.dylib",
        "hack-vmm-provider-0.1.0-darwin-arm64/lib/libkrunfw.dylib",
      ]);

      // System tar confirms root:root ownership and symlink target.
      const listing = spawnSyncBounded(["tar", "-tvzf", first.archivePath], {
        stdout: "pipe",
        stderr: "pipe",
      });
      expect(listing.exitCode).toBe(0);
      const listingText = listing.stdout.toString();
      expect(listingText).toContain("lib/libkrunfw.dylib -> libkrunfw.5.dylib");
      for (const line of listingText.trim().split("\n")) {
        expect(line).toMatch(ROOT_OWNER);
      }

      // Extract archive and validate checksums.txt + outer .sha256 with shasum.
      const extractDir = join(root, "extracted");
      mkdirSync(extractDir, { recursive: true });
      const extract = spawnSyncBounded(
        ["tar", "-xzf", first.archivePath, "-C", extractDir],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(extract.exitCode).toBe(0);

      const checkInner = spawnSyncBounded(
        ["shasum", "-a", "256", "--check", "checksums.txt"],
        {
          cwd: join(extractDir, "hack-vmm-provider-0.1.0-darwin-arm64"),
          stdout: "pipe",
          stderr: "pipe",
        }
      );
      expect(checkInner.stderr.toString()).toBe("");
      expect(checkInner.exitCode).toBe(0);

      const checkOuter = spawnSyncBounded(
        [
          "shasum",
          "-a",
          "256",
          "--check",
          "hack-vmm-provider-0.1.0-darwin-arm64.tar.gz.sha256",
        ],
        { cwd: outA, stdout: "pipe", stderr: "pipe" }
      );
      expect(checkOuter.stderr.toString()).toBe("");
      expect(checkOuter.exitCode).toBe(0);

      // build-info.json carries zero host paths.
      const buildInfoText = readFileSync(first.buildInfoPath, "utf8");
      expect(buildInfoText).not.toContain(root);
      expect(buildInfoText).not.toContain(repoRoot);
      if (process.env.HOME && process.env.HOME.length > 1) {
        expect(buildInfoText).not.toContain(process.env.HOME);
      }
      expect(first.buildInfo.schema).toBe("hack.vmm-provider-build-info/v1");
      expect(first.buildInfo.mode).toBe("staged");
      expect(first.buildInfo.archive_sha256).toBe(first.archiveSha256);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("verifyVmmProviderArchive strictly refuses forbidden legacy entries, tampered checksums, and inventory drift", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-archive-neg-"));
    try {
      const recipe = loadVmmRecipe();
      const inputs = writeStagedInputs(join(root, "inputs"));
      const built = buildVmmProviderArchive({
        outDir: join(root, "out"),
        libkrunPath: inputs.libkrunPath,
        libkrunfwPath: inputs.libkrunfwPath,
        agentPath: inputs.agentPath,
      });
      const baseEntries = readTar(
        gunzip(new Uint8Array(readFileSync(built.archivePath)))
      );
      const mtime = recipe.mtime;

      // 1. Refuse forbidden legacy entries.
      for (const forbiddenPath of [
        `${recipe.directory}/legacy-vm-bin`,
        `${recipe.directory}/bin/legacy-vm-bin`,
        `${recipe.directory}/bin/legacy-vm-agent`,
        `${recipe.directory}/legacy-vm-agent`,
        `${recipe.directory}/legacy-vm`,
      ]) {
        const poisoned = repackArchive(
          [
            ...baseEntries,
            {
              path: forbiddenPath,
              type: "file",
              mode: 0o755,
              mtime,
              linkname: "",
              data: new TextEncoder().encode("forbidden\n"),
            },
          ],
          mtime
        );
        expect(() =>
          verifyVmmProviderArchive({ archiveBytes: poisoned, recipe })
        ).toThrow("Forbidden legacy entry");
      }

      // 2. Refuse symlink pointing at a forbidden legacy entry.
      const poisonedSymlink = repackArchive(
        baseEntries.map((entry) =>
          entry.path ===
          `${recipe.directory}/${recipe.contents.libkrunfw_symlink}`
            ? { ...entry, linkname: "legacy-vm-bin" }
            : entry
        ),
        mtime
      );
      expect(() =>
        verifyVmmProviderArchive({ archiveBytes: poisonedSymlink, recipe })
      ).toThrow("Forbidden legacy symlink target");

      // 3. Refuse tampered payload bytes (checksum mismatch).
      const tampered = repackArchive(
        baseEntries.map((entry) =>
          entry.path === `${recipe.directory}/${recipe.contents.libkrun}`
            ? { ...entry, data: new TextEncoder().encode("tampered-dylib\n") }
            : entry
        ),
        mtime
      );
      expect(() =>
        verifyVmmProviderArchive({ archiveBytes: tampered, recipe })
      ).toThrow("Checksum mismatch");

      // 4. Refuse missing required entry.
      const missingAgent = repackArchive(
        baseEntries.filter(
          (entry) =>
            entry.path !== `${recipe.directory}/${recipe.contents.agent}`
        ),
        mtime
      );
      expect(() =>
        verifyVmmProviderArchive({ archiveBytes: missingAgent, recipe })
      ).toThrow("Archive inventory mismatch");

      // 5. Refuse unexpected extra file.
      const extraFile = repackArchive(
        [
          ...baseEntries,
          {
            path: `${recipe.directory}/bin/extra-tool`,
            type: "file",
            mode: 0o755,
            mtime,
            linkname: "",
            data: new TextEncoder().encode("extra\n"),
          },
        ],
        mtime
      );
      expect(() =>
        verifyVmmProviderArchive({ archiveBytes: extraFile, recipe })
      ).toThrow("Archive inventory mismatch");

      // 6. Refuse wrong symlink target for lib/libkrunfw.dylib.
      const badLink = repackArchive(
        baseEntries.map((entry) =>
          entry.path ===
          `${recipe.directory}/${recipe.contents.libkrunfw_symlink}`
            ? { ...entry, linkname: "libkrunfw.4.dylib" }
            : entry
        ),
        mtime
      );
      expect(() =>
        verifyVmmProviderArchive({ archiveBytes: badLink, recipe })
      ).toThrow("Symlink");

      // 7. Refuse overwriting an existing output directory.
      expect(() =>
        buildVmmProviderArchive({
          outDir: join(root, "out"),
          libkrunPath: inputs.libkrunPath,
          libkrunfwPath: inputs.libkrunfwPath,
          agentPath: inputs.agentPath,
        })
      ).toThrow("exists");

      // 8. Refuse staged input named legacy-vm-agent.
      const forbiddenAgent = join(root, "legacy-vm-agent");
      writeFileSync(forbiddenAgent, "forbidden\n");
      expect(() =>
        buildVmmProviderArchive({
          outDir: join(root, "out-forbidden"),
          libkrunPath: inputs.libkrunPath,
          libkrunfwPath: inputs.libkrunfwPath,
          agentPath: forbiddenAgent,
        })
      ).toThrow("Refusing forbidden legacy input");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("CLI staged build and --verify modes work end-to-end", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-archive-cli-"));
    try {
      const inputs = writeStagedInputs(join(root, "inputs"));
      const outDir = join(root, "cli-out");

      const buildRun = spawnSyncBounded(
        [
          process.execPath,
          join(repoRoot, "scripts/build-vmm-provider-archive.ts"),
          "--libkrun",
          inputs.libkrunPath,
          "--libkrunfw",
          inputs.libkrunfwPath,
          "--agent",
          inputs.agentPath,
          "--out",
          outDir,
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(buildRun.stderr.toString()).toBe("");
      expect(buildRun.exitCode).toBe(0);

      const archivePath = join(
        outDir,
        "hack-vmm-provider-0.1.0-darwin-arm64.tar.gz"
      );
      const shaText = readFileSync(`${archivePath}.sha256`, "utf8").trim();
      const expectedSha = shaText.split(WHITESPACE_SPLIT)[0] ?? "";

      const verifyRun = spawnSyncBounded(
        [
          process.execPath,
          join(repoRoot, "scripts/build-vmm-provider-archive.ts"),
          "--verify",
          archivePath,
          "--expected-sha256",
          expectedSha,
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(verifyRun.stderr.toString()).toBe("");
      expect(verifyRun.exitCode).toBe(0);
      expect(verifyRun.stdout.toString()).toContain("Verified");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("bundles and stages guest agent-rootfs and compressed disk templates deterministically while keeping assets/native flat", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-guest-inputs-"));
    try {
      const inputs = writeStagedInputs(join(root, "inputs"));
      const storageTemplatePath = join(
        root,
        "inputs/storage-template.ext4.zst"
      );
      const overlayTemplatePath = join(
        root,
        "inputs/overlay-template.ext4.zst"
      );
      writeFileSync(storageTemplatePath, Buffer.from("fake-storage-zst\n"));
      writeFileSync(overlayTemplatePath, Buffer.from("fake-overlay-zst\n"));

      const agentRootfsPath = join(root, "inputs/agent-rootfs");
      mkdirSync(join(agentRootfsPath, "bin"), { recursive: true });
      mkdirSync(join(agentRootfsPath, "var/empty"), { recursive: true });
      mkdirSync(join(agentRootfsPath, "lib/apk/db"), { recursive: true });
      writeFileSync(join(agentRootfsPath, "bin/busybox"), "elf-bytes\n", {
        mode: 0o755,
      });
      writeFileSync(join(agentRootfsPath, "lib/apk/db/lock"), "");
      symlinkSync("/bin/busybox", join(agentRootfsPath, "bin/sh"));
      chmodSync(join(agentRootfsPath, "var/empty"), 0o500);

      const first = buildVmmProviderArchive({
        outDir: join(root, "out-a"),
        ...inputs,
        agentRootfsPath,
        storageTemplatePath,
        overlayTemplatePath,
      });
      const second = buildVmmProviderArchive({
        outDir: join(root, "out-b"),
        ...inputs,
        agentRootfsPath,
        storageTemplatePath,
        overlayTemplatePath,
      });

      expect(first.archiveSha256).toBe(second.archiveSha256);
      expect(
        readFileSync(first.archivePath).equals(readFileSync(second.archivePath))
      ).toBe(true);

      // Extract and verify checksums.txt via shasum (covers templates and rootfs files, skips guest symlinks).
      const extractDir = join(root, "extracted");
      mkdirSync(extractDir, { recursive: true });
      const extract = spawnSyncBounded(
        ["tar", "-xzf", first.archivePath, "-C", extractDir],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(extract.exitCode).toBe(0);
      const checkInner = spawnSyncBounded(
        ["shasum", "-a", "256", "--check", "checksums.txt"],
        {
          cwd: join(extractDir, "hack-vmm-provider-0.1.0-darwin-arm64"),
          stdout: "pipe",
          stderr: "pipe",
        }
      );
      expect(checkInner.stderr.toString()).toBe("");
      expect(checkInner.exitCode).toBe(0);

      // Stage into candidate.vmm/assets/native: templates live flat in assets/native,
      // while agent-rootfs lives at sibling assets/agent-rootfs.
      const nativeDir = join(root, "candidate.vmm/assets/native");
      mkdirSync(nativeDir, { recursive: true });
      stageVmmLibraries({
        archive: first.archivePath,
        sha256: first.archiveSha256,
        destination: nativeDir,
      });

      expect(existsSync(join(nativeDir, "agent-rootfs"))).toBe(false);
      expect(
        readFileSync(join(nativeDir, "storage-template.ext4.zst"))
      ).toEqual(readFileSync(storageTemplatePath));
      expect(
        readFileSync(join(nativeDir, "overlay-template.ext4.zst"))
      ).toEqual(readFileSync(overlayTemplatePath));

      const stagedRootfs = join(root, "candidate.vmm/assets/agent-rootfs");
      expect(lstatSync(stagedRootfs).isDirectory()).toBe(true);
      expect(readFileSync(join(stagedRootfs, "bin/busybox"), "utf8")).toBe(
        "elf-bytes\n"
      );
      expect(statSync(join(stagedRootfs, "bin/busybox")).mode & 0o777).toBe(
        0o755
      );
      expect(statSync(join(stagedRootfs, "lib/apk/db/lock")).size).toBe(0);
      expect(readlinkSync(join(stagedRootfs, "bin/sh"))).toBe("/bin/busybox");
      expect(lstatSync(join(stagedRootfs, "var/empty")).mode & 0o777).toBe(
        0o500
      );

      // Restore writable bit so cleanup succeeds cleanly on all platforms.
      chmodSync(join(agentRootfsPath, "var/empty"), 0o700);
      chmodSync(join(stagedRootfs, "var/empty"), 0o700);
      chmodSync(
        join(
          extractDir,
          "hack-vmm-provider-0.1.0-darwin-arm64/agent-rootfs/var/empty"
        ),
        0o700
      );
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
