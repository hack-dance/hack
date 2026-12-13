import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildLibkrunFromSource,
  buildVmmProviderArchive,
  type CommandRunner,
  checkoutLibkrun,
  EXPECTED_HACK_LIBKRUN_SYMBOLS,
  loadVmmRecipe,
  normalizeLibkrunRepository,
  REQUIRED_LIBKRUN_SYMBOLS,
  type VmmProviderRecipe,
  verifyLibkrunfwDylib,
  verifyVmmProviderArchive,
} from "../scripts/build-vmm-provider-archive.ts";
import {
  deterministicGzip,
  gunzip,
  readTar,
  type TarEntry,
  writeTar,
} from "../scripts/lib/deterministic-tar.ts";
import {
  downloadVerifiedSourceArchive,
  PINNED_VMM_PROVIDER_SOURCE,
  type PinnedVmmProviderSource,
  parsePrepareArgs,
  prepareVmmProviderArchive,
} from "../scripts/prepare-vmm-provider-archive.ts";
import { stageVmmLibraries } from "../scripts/stage-vmm-libraries.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const repoRoot = resolve(import.meta.dir, "..");
const patchesDir = join(repoRoot, "packages/runtime-core/provider-patches");
const SEMVER_V_PREFIX = /^v\d/;
const GIT_SHA_40 = /^[0-9a-f]{40}$/;
const ROOT_OWNER = / root(?:\/| +)root /;
const WHITESPACE_SPLIT = /\s+/;
const SHA256_64 = /^[a-f0-9]{64}$/;

function sha256Hex(data: Buffer | Uint8Array | string): string {
  return createHash("sha256").update(data).digest("hex");
}

function createFakeSysroot(root: string): string {
  const sysroot = join(root, "fake-sysroot");
  const muslLibDir = join(
    sysroot,
    "lib/rustlib/aarch64-unknown-linux-musl/lib"
  );
  const gccLdDir = join(sysroot, "lib/rustlib/aarch64-apple-darwin/bin/gcc-ld");
  mkdirSync(muslLibDir, { recursive: true });
  mkdirSync(gccLdDir, { recursive: true });
  writeFileSync(join(muslLibDir, "libstd-fixture.rlib"), "fake-rlib\n");
  writeFileSync(join(gccLdDir, "ld.lld"), "fake-lld\n");
  return sysroot;
}

function allExpectedNmOutput(): string {
  const symbols = [
    ...REQUIRED_LIBKRUN_SYMBOLS,
    ...EXPECTED_HACK_LIBKRUN_SYMBOLS,
  ];
  return `${symbols.map((symbol) => `0000000000001000 T _${symbol}`).join("\n")}\n`;
}

function createStubSourceBuildRunner(opts: {
  readonly sysroot: string;
  readonly rustcVersion?: string;
  readonly installName?: string;
  readonly otoolLinked?: readonly string[];
  readonly adhocSignature?: boolean;
  readonly nmOutput?: string;
  readonly libkrunBytes?: Buffer;
  readonly krunfwNmOutput?: string;
  readonly recorded?: {
    command: string;
    args: readonly string[];
    env?: NodeJS.ProcessEnv;
  }[];
}): CommandRunner {
  const rustcVersion =
    opts.rustcVersion ?? "rustc 1.97.1 (8bab26f4f 2026-07-14)";
  const installName = opts.installName ?? "@rpath/libkrun.dylib";
  const linked = opts.otoolLinked ?? [
    "/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)",
    "/System/Library/Frameworks/Hypervisor.framework/Versions/A/Hypervisor",
  ];
  const adhoc = opts.adhocSignature ?? true;
  const nmOutput = opts.nmOutput ?? allExpectedNmOutput();
  const krunfwNmOutput =
    opts.krunfwNmOutput ?? "0000000000001000 T _krunfw_get_kernel\n";
  const libkrunBytes =
    opts.libkrunBytes ??
    Buffer.from("rebuilt-clean-libkrun-macho-bytes\0libkrunfw.5.dylib\n");

  return (command, args, runOpts) => {
    opts.recorded?.push({ command, args: [...args], env: runOpts?.env });
    if (command === "rustc" && args[0] === "--version") {
      return {
        status: 0,
        signal: null,
        stdout: `${rustcVersion}\n`,
        stderr: "",
      };
    }
    if (command === "rustc" && args[0] === "--print" && args[1] === "sysroot") {
      return {
        status: 0,
        signal: null,
        stdout: `${opts.sysroot}\n`,
        stderr: "",
      };
    }
    if (command === "cargo" && args[0] === "build") {
      const targetRelease = join(runOpts?.cwd ?? "", "target/release");
      mkdirSync(targetRelease, { recursive: true });
      writeFileSync(join(targetRelease, "libkrun.dylib"), libkrunBytes);
      return { status: 0, signal: null, stdout: "", stderr: "" };
    }
    if (command === "install_name_tool") {
      return { status: 0, signal: null, stdout: "", stderr: "" };
    }
    if (command === "otool" && args[0] === "-D") {
      return {
        status: 0,
        signal: null,
        stdout: `${args[1]}:\n${installName}\n`,
        stderr: "",
      };
    }
    if (command === "otool" && args[0] === "-L") {
      return {
        status: 0,
        signal: null,
        stdout: `${args[1]}:\n\t${installName}\n${linked.map((line) => `\t${line}`).join("\n")}\n`,
        stderr: "",
      };
    }
    if (command === "codesign") {
      if (args[0] === "-dv") {
        return {
          status: 0,
          signal: null,
          stdout: "",
          stderr: adhoc ? "Signature=adhoc\n" : "Authority=Unsigned\n",
        };
      }
      return { status: 0, signal: null, stdout: "", stderr: "" };
    }
    if (command === "nm" && args[0] === "-gU") {
      const target = args[1] ?? "";
      return {
        status: 0,
        signal: null,
        stdout: target.includes("libkrunfw") ? krunfwNmOutput : nmOutput,
        stderr: "",
      };
    }
    if (command === "git") {
      const real = spawnSyncBounded(["git", ...args], {
        cwd: runOpts?.cwd,
        env: runOpts?.env,
        stdout: "pipe",
        stderr: "pipe",
      });
      return {
        status: real.exitCode,
        signal: null,
        stdout: real.stdout.toString(),
        stderr: real.stderr.toString(),
      };
    }
    throw new Error(`Unexpected stub command: ${command} ${args.join(" ")}`);
  };
}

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
      expect(statSync(join(destination, "libkrunfw.5.dylib")).isFile()).toBe(
        true
      );
      expect(readFileSync(join(destination, "libkrunfw.5.dylib"))).toEqual(
        readFileSync(inputs.libkrunfwPath)
      );
      expect(existsSync(join(destination, "libkrunfw.dylib"))).toBe(false);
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
    expect(recipe.libkrun.commit).toBe(
      "477593c9e2cc4aaac3effa228244aaf4ab6f6970"
    );
    expect(recipe.libkrun.commit).toMatch(GIT_SHA_40);
    expect(recipe.libkrun.package).toBe("libkrun");
    expect(recipe.libkrun.cargo_features).toEqual(["blk", "net"]);
    expect(recipe.libkrun.patches).toContain(
      "libkrun/0001-vsock-unix-drain-queued-guest-output-before-shutdown.patch"
    );
    for (const patch of recipe.libkrun.patches) {
      expect(existsSync(join(patchesDir, patch))).toBe(true);
    }
    expect(recipe.libkrunfw.provenance).toBe("pinned_binary");
    expect(recipe.libkrunfw.abi_version).toBe(5);
    expect(recipe.libkrunfw.install_name).toBe("libkrunfw.5.dylib");
    expect(recipe.libkrunfw.upstream_reference_repository).toBe(
      "https://github.com/smol-machines/libkrunfw.git"
    );
    expect(recipe.libkrunfw.upstream_reference_commit).toBe(
      "cb2901f882a30f923da88e8310006d3ea5a71f79"
    );
    expect(recipe.libkrunfw.correspondence).toBe(
      "unverified_upstream_provenance_record"
    );
    expect(recipe.libkrunfw.pinned_archive.member_sha256).toBe(
      "33f12be46065231ebaae6f03afd2926a5911b3deec17de2ec4bd9bc8618ad3f6"
    );
    expect(recipe.libkrunfw.remaining_gap).toContain("Not built from source");
    expect(recipe.agent).toEqual({
      manifest: "packages/hack-vm-agent/Cargo.toml",
      binary: "hack-vm-agent",
      target: "aarch64-unknown-linux-musl",
    });
    expect(recipe.forbidden_entries).toContain("legacy-vm-bin");
    expect(recipe.forbidden_entries).toContain("legacy-vm-agent");
  });

  test("loadVmmRecipe refuses false libkrunfw source_build provenance or install-name drift", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-recipe-neg-"));
    try {
      const baseRecipe = JSON.parse(
        readFileSync(join(patchesDir, "hack-vmm.json"), "utf8")
      ) as Record<string, unknown>;
      const badProvPath = join(root, "bad-prov.json");
      writeFileSync(
        badProvPath,
        JSON.stringify({
          ...baseRecipe,
          libkrunfw: {
            ...(baseRecipe.libkrunfw as Record<string, unknown>),
            provenance: "source_build",
          },
        })
      );
      expect(() => loadVmmRecipe(badProvPath)).toThrow("pinned_binary");

      const badNamePath = join(root, "bad-name.json");
      writeFileSync(
        badNamePath,
        JSON.stringify({
          ...baseRecipe,
          libkrunfw: {
            ...(baseRecipe.libkrunfw as Record<string, unknown>),
            install_name: "libkrunfw.6.dylib",
          },
        })
      );
      expect(() => loadVmmRecipe(badNamePath)).toThrow("install_name");

      const badCorrPath = join(root, "bad-corr.json");
      writeFileSync(
        badCorrPath,
        JSON.stringify({
          ...baseRecipe,
          libkrunfw: {
            ...(baseRecipe.libkrunfw as Record<string, unknown>),
            correspondence: "verified_reproducible",
          },
        })
      );
      expect(() => loadVmmRecipe(badCorrPath)).toThrow("correspondence");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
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
      expect(first.buildInfo.libkrun.provenance).toBe("staged_input");
      expect(first.buildInfo.libkrun.patches_applied).toBe(false);
      expect(first.buildInfo.libkrun.package).toBe("libkrun");
      expect(first.buildInfo.libkrun.cargo_features).toEqual(["blk", "net"]);
      expect(first.buildInfo.libkrunfw.provenance).toBe("staged_input");
      expect(first.buildInfo.libkrunfw.built_from_source).toBe(false);
      expect(first.buildInfo.libkrunfw.abi_version).toBe(5);
      expect(first.buildInfo.libkrunfw.pinned_archive).toBeUndefined();
      expect(first.buildInfo.libkrunfw.remaining_gap).toContain(
        "Not built from source"
      );
      expect(first.buildInfo.agent.provenance).toBe("staged_input");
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

      // 9. Refuse pinned_binary provenance on libkrunfw digest mismatch (cross-platform fail-fast before creating outDir).
      const badPinnedOut = join(root, "out-bad-pinned-fw");
      expect(() =>
        buildVmmProviderArchive({
          outDir: badPinnedOut,
          libkrunPath: inputs.libkrunPath,
          libkrunfwPath: inputs.libkrunfwPath,
          libkrunfwProvenance: "pinned_binary",
          agentPath: inputs.agentPath,
        })
      ).toThrow("libkrunfw SHA-256 mismatch for pinned_binary provenance");
      expect(existsSync(badPinnedOut)).toBe(false);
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

      // Stage into candidate.vmm/assets/native under umask 077 (matching build-native-candidate.sh):
      // all dylibs, compressed disk templates, and agent-rootfs.tar.gz stay flat regular files
      // with explicit 0o644 permissions and zero symlinks in assets/.
      const nativeDir = join(root, "candidate.vmm/assets/native");
      mkdirSync(nativeDir, { recursive: true });
      const previousUmask = process.umask(0o077);
      try {
        stageVmmLibraries({
          archive: first.archivePath,
          sha256: first.archiveSha256,
          destination: nativeDir,
        });
      } finally {
        process.umask(previousUmask);
      }

      expect(existsSync(join(nativeDir, "agent-rootfs"))).toBe(false);
      expect(existsSync(join(root, "candidate.vmm/assets/agent-rootfs"))).toBe(
        false
      );
      for (const stagedFile of [
        "libkrun.dylib",
        "libkrunfw.5.dylib",
        "storage-template.ext4.zst",
        "overlay-template.ext4.zst",
        "agent-rootfs.tar.gz",
      ]) {
        const fullPath = join(nativeDir, stagedFile);
        const info = lstatSync(fullPath);
        expect(info.isFile()).toBe(true);
        expect(info.isSymbolicLink()).toBe(false);
        expect(info.mode & 0o777).toBe(0o644);
      }
      expect(
        readFileSync(join(nativeDir, "storage-template.ext4.zst"))
      ).toEqual(readFileSync(storageTemplatePath));
      expect(
        readFileSync(join(nativeDir, "overlay-template.ext4.zst"))
      ).toEqual(readFileSync(overlayTemplatePath));

      // Verify agent-rootfs.tar.gz is deterministic and preserves modes, empty files, and guest symlinks.
      const stagedTarEntries = readTar(
        gunzip(
          new Uint8Array(readFileSync(join(nativeDir, "agent-rootfs.tar.gz")))
        )
      );
      const busyboxEntry = stagedTarEntries.find(
        (entry) => entry.path === "agent-rootfs/bin/busybox"
      );
      expect(busyboxEntry?.type).toBe("file");
      if (busyboxEntry?.type === "file") {
        expect(Buffer.from(busyboxEntry.data).toString("utf8")).toBe(
          "elf-bytes\n"
        );
        expect(busyboxEntry.mode & 0o777).toBe(0o755);
      }
      const lockEntry = stagedTarEntries.find(
        (entry) => entry.path === "agent-rootfs/lib/apk/db/lock"
      );
      expect(lockEntry?.type).toBe("file");
      if (lockEntry?.type === "file") {
        expect(lockEntry.data.length).toBe(0);
      }
      const shEntry = stagedTarEntries.find(
        (entry) => entry.path === "agent-rootfs/bin/sh"
      );
      expect(shEntry?.type).toBe("symlink");
      if (shEntry?.type === "symlink") {
        expect(shEntry.linkname).toBe("/bin/busybox");
      }
      const emptyDirEntry = stagedTarEntries.find(
        (entry) => entry.path === "agent-rootfs/var/empty"
      );
      expect(emptyDirEntry?.type).toBe("directory");
      expect((emptyDirEntry?.mode ?? 0) & 0o777).toBe(0o500);

      // Restore writable bit so cleanup succeeds cleanly on all platforms.
      chmodSync(join(agentRootfsPath, "var/empty"), 0o700);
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

  test("prepare-vmm-provider-archive pins libkrunfw/guest inputs without prebuilt libkrun and matches hack-vmm.json", async () => {
    const recipe = loadVmmRecipe();
    expect(PINNED_VMM_PROVIDER_SOURCE.url).toStartWith(
      "https://github.com/hack-dance/hack/releases/download/"
    );
    expect(PINNED_VMM_PROVIDER_SOURCE.sha256).toMatch(SHA256_64);
    expect("libkrun" in PINNED_VMM_PROVIDER_SOURCE.members).toBe(false);
    expect(PINNED_VMM_PROVIDER_SOURCE.releaseTag).toBe(
      recipe.libkrunfw.pinned_archive.release_tag
    );
    expect(PINNED_VMM_PROVIDER_SOURCE.asset).toBe(
      recipe.libkrunfw.pinned_archive.asset
    );
    expect(PINNED_VMM_PROVIDER_SOURCE.url).toBe(
      recipe.libkrunfw.pinned_archive.url
    );
    expect(PINNED_VMM_PROVIDER_SOURCE.sha256).toBe(
      recipe.libkrunfw.pinned_archive.sha256
    );
    expect(PINNED_VMM_PROVIDER_SOURCE.directory).toBe(
      recipe.libkrunfw.pinned_archive.directory
    );
    expect(PINNED_VMM_PROVIDER_SOURCE.members.libkrunfw.path).toBe(
      recipe.libkrunfw.pinned_archive.member_path
    );
    expect(PINNED_VMM_PROVIDER_SOURCE.members.libkrunfw.sha256).toBe(
      recipe.libkrunfw.pinned_archive.member_sha256
    );
    for (const member of [
      PINNED_VMM_PROVIDER_SOURCE.members.libkrunfw,
      PINNED_VMM_PROVIDER_SOURCE.members.storageTemplate,
      PINNED_VMM_PROVIDER_SOURCE.members.overlayTemplate,
    ]) {
      expect(member.sha256).toMatch(SHA256_64);
    }

    const root = mkdtempSync(join(tmpdir(), "hack-vmm-prep-neg-"));
    try {
      const fakeSource = join(root, "tampered.tar.gz");
      const fakeAgent = join(root, "hack-vm-agent");
      writeFileSync(fakeSource, "not-the-pinned-archive\n");
      writeFileSync(fakeAgent, "fake-agent\n");
      await expect(
        prepareVmmProviderArchive({
          agentPath: fakeAgent,
          outDir: join(root, "out"),
          sourceArchive: fakeSource,
        })
      ).rejects.toThrow("SHA-256 mismatch");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("prepareVmmProviderArchive never forwards prebuilt libkrun from base archive and passes pinned libkrunfw + source build options", async () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-prep-prov-"));
    try {
      const fwBytes = Buffer.from("fixture-pinned-libkrunfw-bytes\n");
      const storageBytes = Buffer.from("fixture-storage-template\n");
      const overlayBytes = Buffer.from("fixture-overlay-template\n");
      const decoyLibkrunBytes = Buffer.from("DO-NOT-COPY-PREBUILT-LIBKRUN\n");
      const dir = "fixture-base-1.0.0-darwin-arm64";
      const archiveBytes = deterministicGzip(
        writeTar(
          [
            {
              path: dir,
              type: "directory",
              mode: 0o755,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(),
            },
            {
              path: `${dir}/lib`,
              type: "directory",
              mode: 0o755,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(),
            },
            {
              path: `${dir}/lib/libkrun.dylib`,
              type: "file",
              mode: 0o755,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(decoyLibkrunBytes),
            },
            {
              path: `${dir}/lib/libkrunfw.5.dylib`,
              type: "file",
              mode: 0o755,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(fwBytes),
            },
            {
              path: `${dir}/storage-template.ext4.zst`,
              type: "file",
              mode: 0o644,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(storageBytes),
            },
            {
              path: `${dir}/overlay-template.ext4.zst`,
              type: "file",
              mode: 0o644,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(overlayBytes),
            },
            {
              path: `${dir}/agent-rootfs`,
              type: "directory",
              mode: 0o755,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(),
            },
            {
              path: `${dir}/agent-rootfs/bin`,
              type: "directory",
              mode: 0o755,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(),
            },
            {
              path: `${dir}/agent-rootfs/bin/busybox`,
              type: "file",
              mode: 0o755,
              mtime: 1_700_000_000,
              linkname: "",
              data: new Uint8Array(Buffer.from("busybox\n")),
            },
          ],
          1_700_000_000
        )
      );
      const sourceArchivePath = join(root, "base.tar.gz");
      writeFileSync(sourceArchivePath, archiveBytes);
      const agentPath = join(root, "hack-vm-agent");
      writeFileSync(agentPath, "fresh-agent-bytes\n");

      const sourceSpec: PinnedVmmProviderSource = {
        releaseTag: "provider-fixture-1.0.0",
        asset: "base.tar.gz",
        url: "https://example.invalid/base.tar.gz",
        sha256: sha256Hex(archiveBytes),
        directory: dir,
        members: {
          libkrunfw: {
            path: "lib/libkrunfw.5.dylib",
            sha256: sha256Hex(fwBytes),
          },
          storageTemplate: {
            path: "storage-template.ext4.zst",
            sha256: sha256Hex(storageBytes),
          },
          overlayTemplate: {
            path: "overlay-template.ext4.zst",
            sha256: sha256Hex(overlayBytes),
          },
          agentRootfs: "agent-rootfs",
        },
      };

      let capturedBuildOptions:
        | Parameters<typeof buildVmmProviderArchive>[0]
        | undefined;
      const stubLibkrunPath = join(root, "built-from-source-libkrun.dylib");
      writeFileSync(stubLibkrunPath, "built-from-source-libkrun\n");

      const result = await prepareVmmProviderArchive({
        agentPath,
        outDir: join(root, "out-ok"),
        sourceArchive: sourceArchivePath,
        libkrunRepository: "/local/mirror/libkrun.git",
        sourceSpec,
        buildArchive: (buildOpts) => {
          capturedBuildOptions = buildOpts;
          // Prove libkrunPath was NOT supplied from the historical base archive.
          expect(buildOpts.libkrunPath).toBeUndefined();
          expect(buildOpts.libkrunfwProvenance).toBe("pinned_binary");
          expect(buildOpts.libkrunRepository).toBe("/local/mirror/libkrun.git");
          expect(readFileSync(buildOpts.libkrunfwPath)).toEqual(fwBytes);
          return buildVmmProviderArchive({
            ...buildOpts,
            libkrunPath: stubLibkrunPath,
            libkrunfwProvenance: "staged_input",
          });
        },
      });
      expect(capturedBuildOptions).toBeDefined();
      expect(result.checksums["lib/libkrun.dylib"]).toBe(
        sha256Hex("built-from-source-libkrun\n")
      );
      expect(result.checksums["lib/libkrun.dylib"]).not.toBe(
        sha256Hex(decoyLibkrunBytes)
      );
      expect(result.checksums["lib/libkrunfw.5.dylib"]).toBe(
        sha256Hex(fwBytes)
      );

      // Tampered member SHA-256 inside the archive must be refused.
      await expect(
        prepareVmmProviderArchive({
          agentPath,
          outDir: join(root, "out-bad-member"),
          sourceArchive: sourceArchivePath,
          sourceSpec: {
            ...sourceSpec,
            members: {
              ...sourceSpec.members,
              libkrunfw: {
                path: "lib/libkrunfw.5.dylib",
                sha256: "0".repeat(64),
              },
            },
          },
        })
      ).rejects.toThrow("Pinned member lib/libkrunfw.5.dylib SHA-256 mismatch");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("checkoutLibkrun checks out immutable commit, applies committed patch, and refuses commit/patch/symlink errors", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-checkout-"));
    try {
      const originRepo = join(root, "origin-libkrun");
      mkdirSync(join(originRepo, "src"), { recursive: true });
      const gitOrigin = (args: string[]) => {
        const res = spawnSyncBounded(["git", "-C", originRepo, ...args], {
          env: {
            ...process.env,
            GIT_AUTHOR_NAME: "Test",
            GIT_AUTHOR_EMAIL: "test@example.com",
            GIT_COMMITTER_NAME: "Test",
            GIT_COMMITTER_EMAIL: "test@example.com",
          },
          stdout: "pipe",
          stderr: "pipe",
        });
        expect(res.exitCode).toBe(0);
        return res.stdout.toString().trim();
      };
      gitOrigin(["init", "-q"]);
      writeFileSync(
        join(originRepo, "src/proxy.rs"),
        "fn shutdown() {\n    close_now();\n}\n"
      );
      gitOrigin(["add", "src/proxy.rs"]);
      gitOrigin(["commit", "-q", "-m", "initial"]);
      const commitSha = gitOrigin(["rev-parse", "HEAD"]);

      const fixturePatchesDir = join(root, "patches");
      mkdirSync(join(fixturePatchesDir, "libkrun"), { recursive: true });
      const patchFile = "libkrun/0001-drain.patch";
      writeFileSync(
        join(fixturePatchesDir, patchFile),
        [
          "diff --git a/src/proxy.rs b/src/proxy.rs",
          "--- a/src/proxy.rs",
          "+++ b/src/proxy.rs",
          "@@ -1,3 +1,3 @@",
          " fn shutdown() {",
          "-    close_now();",
          "+    drain_then_close();",
          " }",
          "",
        ].join("\n")
      );

      const baseRecipe = loadVmmRecipe();
      const fixtureRecipe: VmmProviderRecipe = {
        ...baseRecipe,
        libkrun: {
          ...baseRecipe.libkrun,
          repository: originRepo,
          commit: commitSha,
          patches: [patchFile],
        },
      };

      const checkoutDir = join(root, "checked-out");
      checkoutLibkrun({
        recipe: fixtureRecipe,
        source: originRepo,
        directory: checkoutDir,
        patchesDir: fixturePatchesDir,
      });
      expect(readFileSync(join(checkoutDir, "src/proxy.rs"), "utf8")).toContain(
        "drain_then_close();"
      );

      // Symlinked patch must be refused before any git fetch.
      const symlinkPatch = "libkrun/symlink.patch";
      symlinkSync(
        join(fixturePatchesDir, patchFile),
        join(fixturePatchesDir, symlinkPatch)
      );
      expect(() =>
        checkoutLibkrun({
          recipe: {
            ...fixtureRecipe,
            libkrun: { ...fixtureRecipe.libkrun, patches: [symlinkPatch] },
          },
          source: originRepo,
          directory: join(root, "checked-out-symlink"),
          patchesDir: fixturePatchesDir,
        })
      ).toThrow("regular non-symlink file");

      // Patch that fails to apply must fail closed.
      const badPatch = "libkrun/0002-bad.patch";
      writeFileSync(
        join(fixturePatchesDir, badPatch),
        [
          "diff --git a/src/proxy.rs b/src/proxy.rs",
          "--- a/src/proxy.rs",
          "+++ b/src/proxy.rs",
          "@@ -1,3 +1,3 @@",
          " fn shutdown() {",
          "-    nonexistent_line();",
          "+    drain_then_close();",
          " }",
          "",
        ].join("\n")
      );
      expect(() =>
        checkoutLibkrun({
          recipe: {
            ...fixtureRecipe,
            libkrun: { ...fixtureRecipe.libkrun, patches: [badPatch] },
          },
          source: originRepo,
          directory: join(root, "checked-out-bad-patch"),
          patchesDir: fixturePatchesDir,
        })
      ).toThrow("git -C");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("buildLibkrunFromSource enforces pinned rustc, musl stdlib, cargo package/features, env scrubbing, install_name, ABI symbols, and zero host paths", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-src-build-"));
    try {
      const recipe = loadVmmRecipe();
      const sysroot = createFakeSysroot(root);
      const workDir = join(root, "work");
      const sourceDir = join(root, "source");
      mkdirSync(workDir, { recursive: true });
      mkdirSync(sourceDir, { recursive: true });

      const recorded: {
        command: string;
        args: readonly string[];
        env?: NodeJS.ProcessEnv;
      }[] = [];
      const builtPath = buildLibkrunFromSource({
        recipe,
        workDir,
        sourceDir,
        runner: createStubSourceBuildRunner({ sysroot, recorded }),
      });
      expect(existsSync(builtPath)).toBe(true);

      const cargoCall = recorded.find((call) => call.command === "cargo");
      expect(cargoCall?.args).toEqual([
        "build",
        "--release",
        "--locked",
        "--jobs",
        "2",
        "--package",
        "libkrun",
        "--features",
        "blk",
        "--features",
        "net",
      ]);
      expect(cargoCall?.env?.MACOSX_DEPLOYMENT_TARGET).toBe("11.0");
      expect(cargoCall?.env?.CARGO_INCREMENTAL).toBe("0");
      expect(cargoCall?.env?.KRUN_INIT_BINARY_PATH).toBeUndefined();
      expect(cargoCall?.env?.RUSTFLAGS).toBeUndefined();
      expect(cargoCall?.env?.CARGO_ENCODED_RUSTFLAGS).toBeUndefined();
      expect(cargoCall?.env?.CARGO_BUILD_TARGET).toBeUndefined();
      expect(
        cargoCall?.env?.CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS
      ).toContain("=/build");

      // Wrong rustc version fails closed.
      expect(() =>
        buildLibkrunFromSource({
          recipe,
          workDir,
          sourceDir,
          runner: createStubSourceBuildRunner({
            sysroot,
            rustcVersion: "rustc 1.96.0 (wrong)",
          }),
        })
      ).toThrow("Pinned Rust 1.97.1 is required");

      // Missing musl target stdlib fails closed (prevents silent dynamic init fallback).
      const noMuslSysroot = join(root, "no-musl-sysroot");
      mkdirSync(
        join(noMuslSysroot, "lib/rustlib/aarch64-apple-darwin/bin/gcc-ld"),
        { recursive: true }
      );
      writeFileSync(
        join(
          noMuslSysroot,
          "lib/rustlib/aarch64-apple-darwin/bin/gcc-ld/ld.lld"
        ),
        "lld\n"
      );
      expect(() =>
        buildLibkrunFromSource({
          recipe,
          workDir,
          sourceDir,
          runner: createStubSourceBuildRunner({ sysroot: noMuslSysroot }),
        })
      ).toThrow("missing target aarch64-unknown-linux-musl stdlib");

      // Wrong install_name fails closed.
      expect(() =>
        buildLibkrunFromSource({
          recipe,
          workDir,
          sourceDir,
          runner: createStubSourceBuildRunner({
            sysroot,
            installName: "libkrun.2.dylib",
          }),
        })
      ).toThrow("install name is");

      // Linking any non-system dylib (Homebrew, Nix, etc.) fails closed.
      for (const nonSystemLib of [
        "/opt/homebrew/lib/libvirglrenderer.1.dylib",
        "/nix/store/abc123-llvm/lib/libclang.dylib",
      ]) {
        expect(() =>
          buildLibkrunFromSource({
            recipe,
            workDir,
            sourceDir,
            runner: createStubSourceBuildRunner({
              sysroot,
              otoolLinked: [nonSystemLib],
            }),
          })
        ).toThrow("non-system libraries");
      }

      // Missing ad-hoc signature fails closed.
      expect(() =>
        buildLibkrunFromSource({
          recipe,
          workDir,
          sourceDir,
          runner: createStubSourceBuildRunner({
            sysroot,
            adhocSignature: false,
          }),
        })
      ).toThrow("not ad-hoc signed");

      // Missing required ABI symbol fails closed.
      expect(() =>
        buildLibkrunFromSource({
          recipe,
          workDir,
          sourceDir,
          runner: createStubSourceBuildRunner({
            sysroot,
            nmOutput: "0000000000001000 T _krun_create_ctx\n",
          }),
        })
      ).toThrow("missing required ABI symbols");

      // Built libkrun missing libkrunfw.5.dylib reference fails closed.
      expect(() =>
        buildLibkrunFromSource({
          recipe,
          workDir,
          sourceDir,
          runner: createStubSourceBuildRunner({
            sysroot,
            libkrunBytes: Buffer.from(
              "libkrun-referencing-libkrunfw.6.dylib\n"
            ),
          }),
        })
      ).toThrow("does not reference expected firmware ABI libkrunfw.5.dylib");

      // Host path embedded in rebuilt dylib fails closed.
      expect(() =>
        buildLibkrunFromSource({
          recipe,
          workDir,
          sourceDir,
          runner: createStubSourceBuildRunner({
            sysroot,
            libkrunBytes: Buffer.from(
              `leaked:${workDir}/src/lib.rs\0libkrunfw.5.dylib\n`
            ),
          }),
        })
      ).toThrow("contains host path");

      // libkrunfw ABI check refuses missing krunfw_get_kernel.
      expect(() =>
        verifyLibkrunfwDylib({
          libraryPath: join(root, "libkrunfw.5.dylib"),
          runner: createStubSourceBuildRunner({
            sysroot,
            krunfwNmOutput: "0000000000001000 T _unrelated_symbol\n",
          }),
        })
      ).toThrow("krunfw_get_kernel");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test.skipIf(process.platform !== "darwin" || process.arch !== "arm64")(
    "source-mode buildVmmProviderArchive records libkrun source_build and libkrunfw pinned_binary truthfully with zero host paths and fails fast on bad libkrunfw",
    () => {
      const root = mkdtempSync(join(tmpdir(), "hack-vmm-source-e2e-"));
      try {
        const originRepo = join(root, "origin-libkrun");
        mkdirSync(join(originRepo, "src"), { recursive: true });
        const gitOrigin = (args: string[]) => {
          const res = spawnSyncBounded(["git", "-C", originRepo, ...args], {
            env: {
              ...process.env,
              GIT_AUTHOR_NAME: "Test",
              GIT_AUTHOR_EMAIL: "test@example.com",
              GIT_COMMITTER_NAME: "Test",
              GIT_COMMITTER_EMAIL: "test@example.com",
            },
            stdout: "pipe",
            stderr: "pipe",
          });
          expect(res.exitCode).toBe(0);
          return res.stdout.toString().trim();
        };
        gitOrigin(["init", "-q"]);
        writeFileSync(join(originRepo, "src/unix.rs"), "shutdown_now();\n");
        gitOrigin(["add", "src/unix.rs"]);
        gitOrigin(["commit", "-q", "-m", "fixture"]);
        const commitSha = gitOrigin(["rev-parse", "HEAD"]);

        const recipeDir = join(root, "recipe-dir");
        mkdirSync(join(recipeDir, "libkrun"), { recursive: true });
        const patchRel = "libkrun/0001-drain.patch";
        writeFileSync(
          join(recipeDir, patchRel),
          [
            "diff --git a/src/unix.rs b/src/unix.rs",
            "--- a/src/unix.rs",
            "+++ b/src/unix.rs",
            "@@ -1 +1 @@",
            "-shutdown_now();",
            "+drain_before_shutdown();",
            "",
          ].join("\n")
        );

        const fwBytes = Buffer.from("pinned-fw-binary-bytes\n");
        const fwPath = join(root, "libkrunfw.5.dylib");
        writeFileSync(fwPath, fwBytes);
        const agentPath = join(root, "hack-vm-agent");
        writeFileSync(agentPath, "staged-agent-bytes\n");

        const baseRecipe = loadVmmRecipe();
        const customRecipePath = join(recipeDir, "hack-vmm.json");
        writeFileSync(
          customRecipePath,
          JSON.stringify(
            {
              ...baseRecipe,
              libkrun: {
                ...baseRecipe.libkrun,
                commit: commitSha,
                patches: [patchRel],
              },
              libkrunfw: {
                ...baseRecipe.libkrunfw,
                pinned_archive: {
                  ...baseRecipe.libkrunfw.pinned_archive,
                  member_sha256: sha256Hex(fwBytes),
                },
              },
            },
            null,
            2
          )
        );

        const sysroot = createFakeSysroot(root);
        const result = buildVmmProviderArchive({
          outDir: join(root, "out-source"),
          recipePath: customRecipePath,
          libkrunfwPath: fwPath,
          libkrunfwProvenance: "pinned_binary",
          agentPath,
          libkrunRepository: originRepo,
          commandRunner: createStubSourceBuildRunner({ sysroot }),
        });

        expect(result.buildInfo.mode).toBe("source");
        expect(result.buildInfo.libkrun.provenance).toBe("source_build");
        expect(result.buildInfo.libkrun.patches_applied).toBe(true);
        expect(result.buildInfo.libkrun.commit).toBe(commitSha);
        expect(result.buildInfo.libkrunfw.provenance).toBe("pinned_binary");
        expect(result.buildInfo.libkrunfw.built_from_source).toBe(false);
        expect(result.buildInfo.libkrunfw.correspondence).toBe(
          "unverified_upstream_provenance_record"
        );
        expect(result.buildInfo.libkrunfw.pinned_archive?.member_sha256).toBe(
          sha256Hex(fwBytes)
        );
        expect(result.buildInfo.agent.provenance).toBe("staged_input");

        const buildInfoText = readFileSync(result.buildInfoPath, "utf8");
        expect(buildInfoText).not.toContain(root);
        expect(buildInfoText).not.toContain(originRepo);

        // Fail fast BEFORE git/cargo if pinned_binary digest mismatches in source mode.
        const wrongFwPath = join(root, "wrong-libkrunfw.5.dylib");
        writeFileSync(wrongFwPath, "tampered-fw-bytes\n");
        const recordedOnBadDigest: {
          command: string;
          args: readonly string[];
        }[] = [];
        expect(() =>
          buildVmmProviderArchive({
            outDir: join(root, "out-wrong-fw"),
            recipePath: customRecipePath,
            libkrunfwPath: wrongFwPath,
            libkrunfwProvenance: "pinned_binary",
            agentPath,
            libkrunRepository: originRepo,
            commandRunner: createStubSourceBuildRunner({
              sysroot,
              recorded: recordedOnBadDigest,
            }),
          })
        ).toThrow("libkrunfw SHA-256 mismatch for pinned_binary provenance");
        expect(recordedOnBadDigest).toEqual([]);

        // Fail fast BEFORE git/cargo if libkrunfw lacks krunfw_get_kernel export.
        const recordedOnBadAbi: {
          command: string;
          args: readonly string[];
        }[] = [];
        expect(() =>
          buildVmmProviderArchive({
            outDir: join(root, "out-bad-fw-abi"),
            recipePath: customRecipePath,
            libkrunfwPath: fwPath,
            libkrunfwProvenance: "pinned_binary",
            agentPath,
            libkrunRepository: originRepo,
            commandRunner: createStubSourceBuildRunner({
              sysroot,
              krunfwNmOutput: "0000000000001000 T _other_symbol\n",
              recorded: recordedOnBadAbi,
            }),
          })
        ).toThrow("krunfw_get_kernel");
        expect(
          recordedOnBadAbi.some(
            (call) => call.command === "git" || call.command === "cargo"
          )
        ).toBe(false);
      } finally {
        rmSync(root, { recursive: true, force: true });
      }
    }
  );

  test("downloadVerifiedSourceArchive keeps abort timeout armed across response.arrayBuffer() after 200 headers (negative stall + positive success + retry)", async () => {
    const root = mkdtempSync(join(tmpdir(), "hack-vmm-dl-timeout-"));
    const payload = Buffer.from("verified-provider-archive-payload-bytes\n");
    const expectedSha = sha256Hex(payload);
    let flakeyAttempts = 0;

    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req) {
        const { pathname } = new URL(req.url);
        if (pathname === "/stall-after-200") {
          const stream = new ReadableStream<Uint8Array>({
            start(controller) {
              controller.enqueue(new TextEncoder().encode("partial-"));
              // Intentionally never close the stream to simulate post-200 body stall.
            },
          });
          return new Response(stream, {
            status: 200,
            headers: { "content-type": "application/octet-stream" },
          });
        }
        if (pathname === "/stall-before-headers") {
          return new Promise<Response>(() => {
            // Intentionally never resolve headers.
          });
        }
        if (pathname === "/ok-streamed") {
          const stream = new ReadableStream<Uint8Array>({
            async start(controller) {
              const midpoint = Math.floor(payload.length / 2);
              controller.enqueue(new Uint8Array(payload.subarray(0, midpoint)));
              await Bun.sleep(25);
              controller.enqueue(new Uint8Array(payload.subarray(midpoint)));
              controller.close();
            },
          });
          return new Response(stream, {
            status: 200,
            headers: { "content-type": "application/octet-stream" },
          });
        }
        if (pathname === "/flaky-then-ok") {
          flakeyAttempts += 1;
          if (flakeyAttempts === 1) {
            const stream = new ReadableStream<Uint8Array>({
              start(controller) {
                controller.enqueue(new TextEncoder().encode("stalled-first"));
              },
            });
            return new Response(stream, { status: 200 });
          }
          return new Response(payload, { status: 200 });
        }
        if (pathname === "/bad-sha") {
          return new Response("wrong-archive-bytes\n", { status: 200 });
        }
        return new Response("not found", { status: 404 });
      },
    });

    try {
      const baseUrl = `http://127.0.0.1:${server.port}`;

      // 1. Negative control: stall AFTER HTTP 200 headers must abort during arrayBuffer().
      const stalledDest = join(root, "stalled.tar.gz");
      const startedAt = Date.now();
      await expect(
        downloadVerifiedSourceArchive({
          destination: stalledDest,
          url: `${baseUrl}/stall-after-200`,
          expectedSha256: expectedSha,
          timeoutMs: 150,
          maxAttempts: 1,
        })
      ).rejects.toThrow("Download timed out after 150ms");
      expect(Date.now() - startedAt).toBeLessThan(3000);
      expect(existsSync(stalledDest)).toBe(false);
      expect(
        readdirSync(root).filter((name) => name.includes(".part-"))
      ).toEqual([]);

      // 2. Negative control: stall BEFORE headers must abort within timeout.
      const headerStallDest = join(root, "header-stall.tar.gz");
      await expect(
        downloadVerifiedSourceArchive({
          destination: headerStallDest,
          url: `${baseUrl}/stall-before-headers`,
          expectedSha256: expectedSha,
          timeoutMs: 120,
          maxAttempts: 1,
        })
      ).rejects.toThrow("Download timed out after 120ms");
      expect(existsSync(headerStallDest)).toBe(false);

      // 3. Positive control: streamed 200 response completes within timeout and verifies SHA-256.
      const okDest = join(root, "ok.tar.gz");
      const saved = await downloadVerifiedSourceArchive({
        destination: okDest,
        url: `${baseUrl}/ok-streamed`,
        expectedSha256: expectedSha,
        timeoutMs: 2000,
        maxAttempts: 1,
      });
      expect(saved).toBe(okDest);
      expect(readFileSync(okDest)).toEqual(payload);
      expect(lstatSync(okDest).mode & 0o777).toBe(0o600);
      expect(
        readdirSync(root).filter((name) => name.includes(".part-"))
      ).toEqual([]);

      // 4. Retry recovery: first attempt stalls after 200 headers, second succeeds.
      const retryDest = join(root, "retry.tar.gz");
      const recovered = await downloadVerifiedSourceArchive({
        destination: retryDest,
        url: `${baseUrl}/flaky-then-ok`,
        expectedSha256: expectedSha,
        timeoutMs: 150,
        maxAttempts: 2,
        retryDelayMs: () => 0,
      });
      expect(recovered).toBe(retryDest);
      expect(flakeyAttempts).toBe(2);
      expect(readFileSync(retryDest)).toEqual(payload);

      // 5. Negative control: completed 200 body with wrong SHA-256 fails closed without leaving temp files.
      const badShaDest = join(root, "bad-sha.tar.gz");
      await expect(
        downloadVerifiedSourceArchive({
          destination: badShaDest,
          url: `${baseUrl}/bad-sha`,
          expectedSha256: expectedSha,
          timeoutMs: 2000,
          maxAttempts: 1,
        })
      ).rejects.toThrow("SHA-256 mismatch");
      expect(existsSync(badShaDest)).toBe(false);
      expect(
        readdirSync(root).filter((name) => name.includes(".part-"))
      ).toEqual([]);
    } finally {
      server.stop(true);
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("parsePrepareArgs and normalizeLibkrunRepository resolve relative local mirrors and preserve remote URLs", () => {
    const parsed = parsePrepareArgs([
      "--agent",
      "/tmp/hack-vm-agent",
      "--out-dir",
      "/tmp/out",
      "--libkrun-repository",
      "./local/libkrun-mirror",
    ]);
    expect(parsed.agentPath).toBe("/tmp/hack-vm-agent");
    expect(parsed.outDir).toBe("/tmp/out");
    expect(parsed.libkrunRepository).toBe(resolve("./local/libkrun-mirror"));
    expect(
      normalizeLibkrunRepository("https://github.com/smol-machines/libkrun.git")
    ).toBe("https://github.com/smol-machines/libkrun.git");
    expect(
      normalizeLibkrunRepository("git@github.com:smol-machines/libkrun.git")
    ).toBe("git@github.com:smol-machines/libkrun.git");
    expect(() =>
      parsePrepareArgs([
        "--agent",
        "/tmp/a",
        "--out-dir",
        "/tmp/o",
        "--libkrun-repository",
      ])
    ).toThrow("requires a value");
  });
});
