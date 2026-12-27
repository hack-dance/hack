#!/usr/bin/env bun
import { chmod, copyFile, mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { verifyConfigCompilerBuildPath } from "./build-config-compiler.ts";

// Cold Apple Silicon and Intel builds have exceeded 15 and 30 minutes,
// respectively, on the hosted release runners.
export function rustCliBuildTimeoutMs(
  platform: NodeJS.Platform,
  arch: string
): number {
  if (platform === "darwin") {
    return arch === "x64" ? 2_700_000 : 1_800_000;
  }
  return 900_000;
}

/** Local builds leave cores free. CI sets Cargo's own variable to use them all.
 * The job count changes build time only: the executable is byte-identical. */
export function rustCliBuildJobs(
  env: Readonly<Record<string, string | undefined>> = process.env
): string {
  return env.CARGO_BUILD_JOBS || "2";
}

/** Keep Cargo's linked build output separate from the executable that an
 * installer may sign, chmod or replace while an older CLI is still running. */
export async function buildRustCli({
  version,
  standardNative,
  output,
}: {
  readonly version?: string;
  readonly standardNative?: string;
  readonly output: string;
}): Promise<void> {
  const root = resolve(import.meta.dir, "..");
  const target =
    process.env.HACK_CLI_TARGET_DIR ?? join(root, ".hack-local/cli-target");
  if (!isAbsolute(target)) {
    throw new Error("CLI target directory must be absolute.");
  }
  const release = join(target, "release");
  const binary = join(release, "hack");
  const parent = dirname(output);
  if (!isAbsolute(output)) {
    throw new Error("CLI output must be an absolute path.");
  }
  for (const path of [
    join(root, ".hack-local"),
    target,
    release,
    parent,
    output,
  ]) {
    await verifyConfigCompilerBuildPath({ path });
  }
  const timeout = rustCliBuildTimeoutMs(process.platform, process.arch);
  const started = performance.now();
  const child = Bun.spawn(
    [
      "cargo",
      "+1.97.1",
      "build",
      "--release",
      "--locked",
      "--jobs",
      rustCliBuildJobs(),
      "--manifest-path",
      "packages/hack-cli/Cargo.toml",
      "--target-dir",
      target,
    ],
    {
      cwd: root,
      env: {
        ...process.env,
        HACK_CLI_BUILD_VERSION: version ?? "",
        HACK_CLI_STANDARD_NATIVE: standardNative ?? "off",
      },
      stdin: "ignore",
      stdout: "inherit",
      stderr: "inherit",
      timeout,
    }
  );
  const code = await child.exited;
  if (code !== 0) {
    const seconds = Math.round((performance.now() - started) / 1000);
    const status = child.signalCode ?? `exit ${code}`;
    throw new Error(
      `Rust CLI build failed after ${seconds}s (${status}, limit ${timeout / 1000}s).`
    );
  }
  await verifyConfigCompilerBuildPath({
    path: binary,
    allowCargoHardLink: true,
  });
  await mkdir(parent, { recursive: true });
  const stage = await mkdtemp(join(parent, ".hack-cli-build-"));
  try {
    const file = join(stage, "hack");
    await copyFile(binary, file);
    await chmod(file, 0o755);
    if (process.platform === "darwin") {
      for (const args of [
        ["--force", "--sign", "-"],
        ["--verify", "--strict"],
      ]) {
        const signature = Bun.spawn(["/usr/bin/codesign", ...args, file], {
          stdin: "ignore",
          stdout: "inherit",
          stderr: "inherit",
          timeout: 30_000,
        });
        if ((await signature.exited) !== 0) {
          throw new Error("CLI signature verification failed.");
        }
      }
    }
    await verifyConfigCompilerBuildPath({ path: output });
    await rename(file, output);
  } finally {
    await rm(stage, { recursive: true, force: true });
  }
}
if (import.meta.main) {
  await buildRustCli({
    output: Bun.argv[2] ?? resolve(import.meta.dir, "../dist/hack"),
    version: Bun.argv[3] ?? "",
  });
}
