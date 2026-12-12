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
import { verifyBundle, verifySignatures } from "./installer/bundle.ts";
import {
  archiveEntries,
  checksums,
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
const flat = (name: string) => name.replace("assets/native/", "");

/** Older managers accept bundles with no VMM group. A VM qualification cannot. */
export function checkVmmEvidence(opts: {
  readonly installed: Readonly<Record<string, string>>;
  readonly nativeChecksums: Uint8Array;
  readonly signingChecksums: Uint8Array;
  readonly receipt: Uint8Array;
}): void {
  const native = checksums(opts.nativeChecksums, [
    ...NATIVE,
    SIGNING_MANIFEST,
    RECEIPT,
  ]);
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
  const signed = checksums(opts.signingChecksums, SIGNED);
  for (const [paths, manifest] of [
    [NATIVE, native],
    [SIGNED, signed],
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

function compareEvidence(
  installed: Readonly<Record<string, string>>,
  evidence: string,
  sha256: string
) {
  // Pin the bytes before unzip opens the ZIP by name. Never extract a member
  // to a path from the archive. Only read the three bounded records.
  const bytes = readPinnedArchive(resolve(evidence), sha256);
  const scratch = mkdtempSync(join(tmpdir(), "hack-vmm-proof-"));
  try {
    const zip = join(scratch, "evidence.zip");
    writeFileSync(zip, bytes, { mode: 0o600, flag: "wx" });
    const read = (name: string) =>
      execFileSync("/usr/bin/unzip", ["-p", zip, name], {
        env: { PATH: "/usr/bin:/bin" },
        maxBuffer: 64 * 1024,
        timeout: 10_000,
      });
    checkVmmEvidence({
      installed,
      nativeChecksums: read("SHA256SUMS"),
      signingChecksums: read(SIGNING_MANIFEST),
      receipt: read(RECEIPT),
    });
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

function verifyDeveloperId(directory: string) {
  verifySignatures(directory, "darwin-arm64");
  // The first '=' separates the option. The second marks an inline requirement.
  execFileSync(
    "/usr/bin/codesign",
    [
      "--verify",
      "--strict",
      "--test-requirement==anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists",
      ...SIGNED.map((name) => join(directory, flat(name))),
    ],
    { timeout: 30_000 }
  );
  const limits = { maxBuffer: 64 * 1024, timeout: 10_000 };
  const plist = execFileSync(
    "/usr/bin/codesign",
    ["--display", "--entitlements", "-", "--xml", join(directory, "hack-vmm")],
    { ...limits, stdio: ["ignore", "pipe", "pipe"] }
  );
  const entitlements = parseJson(
    execFileSync(
      "/usr/bin/plutil",
      ["-convert", "json", "-o", "-", "--", "-"],
      {
        ...limits,
        input: plist,
      }
    )
  );
  requireThat(
    entitlements["com.apple.security.hypervisor"] === true,
    "Installed hack-vmm lacks the hypervisor entitlement."
  );
}

function run() {
  const { values } = parseArgs({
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
  compareEvidence(manifest, evidence, evidenceSha);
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
  run();
}
