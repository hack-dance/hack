#!/usr/bin/env bun
/**
 * Compare an installed Apple Silicon candidate with the release archive and
 * the signed VMM artifact retained by the same build. Never boot the guest
 * or run code from the archive. See docs/qualification/signed-vmm.md.
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import {
  bundleInventory,
  verifyBundle,
  verifySignatures,
} from "./installer/bundle.ts";
import {
  archiveEntries,
  checksums,
  compareCandidateVersions,
  digest,
  hash,
  parseJson,
  readPinnedArchive,
  requireThat,
  VERSION,
} from "./installer/integrity.ts";

const SIGNED = [
  "hack-cli",
  "hack-native",
  "hack-config-compiler",
  "hack-lifecycle-supervisor",
  "assets/native/hack-vmm",
  "assets/native/hack-image-store",
  "assets/native/libkrun.dylib",
  "assets/native/libkrunfw.5.dylib",
];
const NATIVE = [
  ...SIGNED.filter((name) => name.startsWith("assets/native/")),
  "assets/native/hack-vm-agent",
  "assets/native/agent-rootfs.tar.gz",
  "assets/native/storage-template.ext4.zst",
  "assets/native/overlay-template.ext4.zst",
];
const SIGNING_MANIFEST = "notarized-binaries.sha256";
const RECEIPT = "notarization.json";
const NOTICES = "THIRD-PARTY-NOTICES.txt";
const flat = (name: string) => name.replace("assets/native/", "");

// Older candidates ship a single CLI. Use the same set for the notarization
// manifest, Developer ID requirement and per-executable entitlements.
function signedExecutables(payload: readonly string[]) {
  return payload.includes("hack-cli-compat")
    ? [...SIGNED, "hack-cli-compat"]
    : SIGNED;
}

/** Older managers accept bundles with no VMM group. A VM qualification cannot. */
export function checkVmmEvidence(opts: {
  readonly version: string;
  readonly installed: Readonly<Record<string, string>>;
  readonly nativeChecksums: Uint8Array;
  readonly signingChecksums: Uint8Array;
  readonly receipt: Uint8Array;
  readonly readRecord?: (name: string) => Uint8Array;
}): void {
  // Only published releases through .41 may omit both records. A partial
  // pair must fail even when checking a legacy release.
  const legacy = compareCandidateVersions(opts.version, "5.0.0-next.41") <= 0;
  const records =
    legacy && !Buffer.from(opts.nativeChecksums).includes("  LICENSE")
      ? []
      : ["LICENSE", NOTICES];
  const native = checksums(opts.nativeChecksums, [
    ...NATIVE,
    SIGNING_MANIFEST,
    RECEIPT,
    ...records,
  ]);
  for (const name of records) {
    const bytes = opts.readRecord?.(name);
    requireThat(
      bytes?.length && hash(bytes) === native[name],
      `Missing or changed VMM evidence: ${name}`
    );
  }
  requireThat(
    hash(opts.receipt) === native[RECEIPT] &&
      hash(opts.signingChecksums) === native[SIGNING_MANIFEST],
    "Notarization evidence differs from the VMM artifact manifest."
  );
  const receipt = parseJson(opts.receipt);
  requireThat(
    receipt.status === "Accepted" &&
      typeof receipt.id === "string" &&
      receipt.id.trim().length > 0,
    "Apple notarization was not accepted."
  );
  const executables = signedExecutables(Object.keys(opts.installed));
  const signed = checksums(opts.signingChecksums, executables);
  for (const [paths, manifest] of [
    [NATIVE, native],
    [executables, signed],
  ] as const) {
    for (const path of paths) {
      const name = flat(path);
      requireThat(
        opts.installed[name],
        `Missing installed VMM payload: ${name}`
      );
      requireThat(
        opts.installed[name] === manifest[path],
        `Installed bytes differ from release evidence: ${name}`
      );
    }
  }
}

export function compareEvidence(
  installed: Readonly<Record<string, string>>,
  evidence: string,
  sha256: string,
  version: string
) {
  // Pin the bytes before unzip opens the ZIP by name. Never extract a member
  // to a path from the archive. Only read the bounded evidence records.
  const bytes = readPinnedArchive(resolve(evidence), sha256);
  const scratch = mkdtempSync(join(tmpdir(), "hack-vmm-proof-"));
  try {
    const zip = join(scratch, "evidence.zip");
    writeFileSync(zip, bytes, { mode: 0o600, flag: "wx" });
    const read = (name: string) =>
      execFileSync("/usr/bin/unzip", ["-p", zip, name], {
        env: { PATH: "/usr/bin:/bin" },
        maxBuffer: name === NOTICES ? 1024 * 1024 : 64 * 1024,
        stdio: ["ignore", "pipe", "pipe"],
        timeout: 10_000,
      });
    checkVmmEvidence({
      version,
      installed,
      nativeChecksums: read("SHA256SUMS"),
      signingChecksums: read(SIGNING_MANIFEST),
      receipt: read(RECEIPT),
      readRecord: read,
    });
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

export function verifyDeveloperId(directory: string) {
  verifySignatures(directory, "darwin-arm64");
  const names = signedExecutables(
    bundleInventory(directory, "darwin-arm64")
  ).map(flat);
  // The first '=' separates the option. The second marks an inline requirement.
  execFileSync(
    "/usr/bin/codesign",
    [
      "--verify",
      "--strict",
      "--test-requirement==anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists",
      ...names.map((name) => join(directory, name)),
    ],
    { timeout: 30_000, stdio: "pipe" }
  );
  for (const name of names) {
    const entitlements = readEntitlements(join(directory, name));
    if (name === "hack-vmm") {
      requireThat(
        entitlements["com.apple.security.hypervisor"] === true &&
          entitlements["com.apple.security.cs.disable-library-validation"] ===
            true,
        "Installed hack-vmm lacks the required VMM entitlements."
      );
    } else {
      requireThat(
        !Object.hasOwn(entitlements, "com.apple.security.hypervisor"),
        `Unexpected hypervisor entitlement: ${name}`
      );
    }
  }
}

function readEntitlements(path: string): Record<string, unknown> {
  const plist = execFileSync(
    "/usr/bin/codesign",
    ["--display", "--entitlements", "-", "--xml", path],
    { maxBuffer: 64 * 1024, timeout: 10_000, stdio: ["ignore", "pipe", "pipe"] }
  );
  if (plist.length === 0) {
    return {};
  }
  return parseJson(
    execFileSync(
      "/usr/bin/plutil",
      ["-convert", "json", "-o", "-", "--", "-"],
      {
        maxBuffer: 64 * 1024,
        timeout: 10_000,
        input: plist,
      }
    )
  );
}

export function checkInstalledPrereleaseVmm(args: string[]) {
  const { values } = parseArgs({
    args,
    options: {
      archive: { type: "string" },
      sha256: { type: "string" },
      version: { type: "string" },
      revision: { type: "string" },
      bundle: { type: "string" },
      evidence: { type: "string" },
      "evidence-sha256": { type: "string" },
    },
  });
  const { archive, sha256, version, revision, bundle, evidence } = values;
  const evidenceSha = values["evidence-sha256"];
  requireThat(
    archive &&
      sha256 &&
      version &&
      VERSION.test(version) &&
      revision &&
      bundle &&
      evidence &&
      evidenceSha,
    "Expected --archive --sha256 --version --revision --bundle --evidence --evidence-sha256."
  );
  const directory = resolve(bundle);
  const { identity, manifest } = verifyBundle(
    directory,
    version,
    "darwin-arm64"
  );
  requireThat(
    identity.source_revision === revision,
    "Installed revision differs from the planned release."
  );
  const entries = archiveEntries(
    readPinnedArchive(resolve(archive), sha256),
    "darwin-arm64"
  );
  requireThat(
    entries.size === Object.keys(manifest).length + 1,
    "Installed inventory differs from the archive."
  );
  for (const [name, bytes] of entries) {
    const expected =
      name === "SHA256SUMS" ? digest(join(directory, name)) : manifest[name];
    requireThat(hash(bytes) === expected, `Archive mismatch: ${name}`);
  }
  compareEvidence(manifest, evidence, evidenceSha, version);
  verifyDeveloperId(directory);
  console.log(
    JSON.stringify({
      stage: "installed-bytes",
      version,
      revision,
      sha256,
      evidenceSha,
      vmm: manifest["hack-vmm"],
      agent: manifest["hack-vm-agent"],
      notarization: "Accepted",
      hypervisor: true,
      vmStarted: false,
    })
  );
}

if (import.meta.main) {
  checkInstalledPrereleaseVmm(process.argv.slice(2));
}
