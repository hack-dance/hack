import { constants } from "node:fs";
import { access, lstat, realpath } from "node:fs/promises";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { parseNativeStorageToolManifest } from "../backends/native-authored-storage-tool.ts";
import { archiveEntry } from "./archive-entry.ts";
import { exec } from "./shell.ts";

export const NATIVE_RELEASE_EXECUTABLES = [
  "hack-native",
  "hack-relay-guest",
  "hack-storage-root-witness",
  "hack-vmm",
  "hack-image-store",
  "hack-vm-agent",
] as const;
export const NATIVE_RELEASE_DATA = [
  "native-storage-tool.json",
  "provider-pins.json",
  "libkrun.dylib",
  "libkrunfw.5.dylib",
  "storage-template.ext4.zst",
  "overlay-template.ext4.zst",
  "agent-rootfs.tar.gz",
] as const;

const GUEST_LINE = /^([a-f0-9]{64}) {2}hack-vm-agent\n$/;

async function witnessIdentity(root: string): Promise<string> {
  const path = join(root, "native-storage-tool.json");
  if ((await lstat(path)).size > 4096) {
    throw new Error("Invalid native bundle metadata.");
  }
  const manifest = parseNativeStorageToolManifest(await Bun.file(path).json());
  return `${manifest.sourceRevision}:${manifest.sha256}`;
}

/** Pin the release source and guest at build time, before macOS signing. */
export async function releaseNativeIdentity(root: string): Promise<string> {
  const guest = await Bun.file(join(root, "hack-vm-agent")).arrayBuffer();
  return `${await witnessIdentity(root)}:${Bun.SHA256.hash(guest, "hex")}`;
}

export type StandardCapability =
  | { readonly kind: "eligible"; readonly binary: string }
  | { readonly kind: "bundle_missing" | "vm_unavailable" | "vm_unverified" };

type Installation = {
  readonly identity: string;
  readonly executable: string;
  readonly assets?: string;
  readonly binaryOverride?: string;
};

/** Inspect only this release's layout. The archive and the runtime still
 * own signature, content, ABI and setup checks. Never execute a guest here. */
async function releaseBinary(opts: Installation): Promise<string | undefined> {
  const executable = await realpath(opts.executable);
  const dir = dirname(executable);
  if (!opts.identity || (opts.assets && !isAbsolute(opts.assets))) {
    return;
  }
  const root = opts.assets
    ? resolve(opts.assets, "native")
    : resolve(
        dir,
        dir.endsWith("/bin") && !archiveEntry(executable)
          ? "../assets/native"
          : "assets/native"
      );
  if (!(await lstat(root)).isDirectory()) {
    return;
  }
  const binary = join(root, "hack-native");
  if (opts.binaryOverride && opts.binaryOverride !== binary) {
    return;
  }
  for (const file of [
    ...NATIVE_RELEASE_EXECUTABLES,
    ...NATIVE_RELEASE_DATA,
    "SHA256SUMS",
  ]) {
    const path = join(root, file);
    const stat = await lstat(path);
    if (
      !(stat.isFile() && stat.size) ||
      (file === "SHA256SUMS" && stat.size > 128)
    ) {
      return;
    }
    const executable = (
      NATIVE_RELEASE_EXECUTABLES as readonly string[]
    ).includes(file);
    await access(
      path,
      executable ? constants.R_OK | constants.X_OK : constants.R_OK
    );
  }
  const sums = await Bun.file(join(root, "SHA256SUMS")).text();
  const guest = GUEST_LINE.exec(sums)?.[1];
  if (guest && `${await witnessIdentity(root)}:${guest}` === opts.identity) {
    return binary;
  }
}

async function hypervisorSupport(): Promise<"yes" | "no" | "unknown"> {
  const result = await exec(["/usr/sbin/sysctl", "-n", "kern.hv_support"], {
    stdin: "ignore",
    unsetEnvKeys: Object.keys(process.env),
    env: { LC_ALL: "C" },
    timeoutMs: 1000,
    maxStdoutBytes: 64,
    maxStderrBytes: 256,
  });
  if (result.exitCode !== 0 || result.stderr) {
    return "unknown";
  }
  switch (result.stdout.trim()) {
    case "1":
      return "yes";
    case "0":
      return "no";
    default:
      return "unknown";
  }
}

export function standardInstallation(identity: string): Installation {
  return {
    identity,
    executable: process.execPath,
    assets: process.env.HACK_ASSETS_DIR,
    binaryOverride: process.env.HACK_NATIVE_BINARY?.trim(),
  };
}

/** For a pinned config query only. No capability or Docker probes. */
export async function standardBundleInstalled(
  identity: string
): Promise<boolean> {
  return Boolean(
    await releaseBinary(standardInstallation(identity)).catch(() => undefined)
  );
}

export async function standardCapability(
  opts: Installation,
  probe = hypervisorSupport
): Promise<StandardCapability> {
  const binary = await releaseBinary(opts).catch(() => undefined);
  if (!binary) {
    return { kind: "bundle_missing" };
  }
  const support = await probe().catch(() => "unknown");
  if (support === "yes") {
    return { kind: "eligible", binary };
  }
  return { kind: support === "no" ? "vm_unavailable" : "vm_unverified" };
}
