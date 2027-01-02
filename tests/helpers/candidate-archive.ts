import { expect } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { digest, hash, jsonBytes } from "../../scripts/installer/integrity.ts";

const revision = "a".repeat(40);
export function fixtureArchive(
  root: string,
  version = "5.0.0-next.1",
  nativeScript = "fixture-native",
  launcherScript = "fixture-launcher",
  cliScript = "fixture-cli",
  options: { readonly vmm?: boolean } = {}
) {
  const bundle = join(root, `bundle-${version}`);
  mkdirSync(bundle, { mode: 0o700 });
  const files: Record<string, Uint8Array> = {
    "hack-native": Buffer.from(nativeScript),
    "hack-relay-guest": Buffer.from("fixture-guest"),
    "hack-cli": Buffer.from(cliScript),
    "hack-v5": Buffer.from(launcherScript),
    "provider-pins.json": Buffer.from("{}\n"),
    "README.md": Buffer.from("fixture\n"),
    "prerelease.json": jsonBytes({
      schema: "hack.prerelease/v1",
      version,
      tag: `v${version}`,
      source_revision: revision,
      platform: "darwin-arm64",
    }),
  };
  if (options.vmm) {
    for (const name of [
      "hack-vmm",
      "hack-image-store",
      "hack-vm-agent",
      "libkrun.dylib",
      "libkrunfw.5.dylib",
      "storage-template.ext4.zst",
      "overlay-template.ext4.zst",
      "agent-rootfs.tar.gz",
    ]) {
      files[name] = Buffer.from(`fixture-${name}`);
    }
  }
  const checksums = Object.entries(files)
    .map(([name, bytes]) => `${hash(bytes)}  ${name}\n`)
    .join("");
  files.SHA256SUMS = Buffer.from(checksums);
  for (const [name, bytes] of Object.entries(files)) {
    writeFileSync(join(bundle, name), bytes, {
      mode: name.startsWith("hack-") ? 0o755 : 0o600,
    });
  }
  const archive = join(root, `${version}.tar.gz`);
  const tar = Bun.spawnSync(
    [
      "/usr/bin/tar",
      "--format=ustar",
      "-czf",
      archive,
      "-C",
      bundle,
      ...Object.keys(files),
    ],
    { env: { ...process.env, COPYFILE_DISABLE: "1" }, timeout: 10_000 }
  );
  expect(tar.exitCode).toBe(0);
  return { archive, checksum: digest(archive) };
}
