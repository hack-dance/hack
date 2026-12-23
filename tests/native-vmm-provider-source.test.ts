import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  buildLibkrunFromSource,
  buildVmmProviderArchive,
  type CommandRunner,
  EXPECTED_HACK_LIBKRUN_SYMBOLS,
  loadVmmRecipe,
  REQUIRED_LIBKRUN_SYMBOLS,
  verifyLibkrunfwDylib,
} from "../scripts/build-vmm-provider-archive.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";
import { fixtureGitEnv, runFixtureGitSync } from "./helpers/fixture-git.ts";

function sha256Hex(data: Buffer): string {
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
        env: runOpts?.env ?? fixtureGitEnv(),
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

describe("native VMM provider source builds", () => {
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
      const darwinFlags =
        cargoCall?.env?.CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS;
      const guestFlags =
        cargoCall?.env?.CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS;
      expect(darwinFlags).toContain("=/build");
      expect(darwinFlags).toContain("-Cstrip=none");
      expect(darwinFlags).toContain("-C link-arg=-Wl,-S");
      expect(guestFlags).toContain("-Wl,-strip-debug");
      expect(guestFlags).not.toContain("-Wl,-S");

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
          const res = runFixtureGitSync({ cwd: originRepo, args });
          expect(res.exitCode, res.stderr).toBe(0);
          return res.stdout.trim();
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
});
