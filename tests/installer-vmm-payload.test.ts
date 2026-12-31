import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  checkInstalledPrereleaseVmm,
  checkVmmEvidence,
  compareEvidence,
  verifyDeveloperId,
} from "../scripts/check-installed-prerelease-vmm.ts";
import {
  extractArchive,
  verifySignatures,
} from "../scripts/installer/bundle.ts";
import { Channel } from "../scripts/installer/channel.ts";
import {
  digest,
  hash,
  inventory,
  jsonBytes,
  payloadMode,
} from "../scripts/installer/integrity.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const VMM_FILES = [
  "hack-vmm",
  "hack-image-store",
  "hack-vm-agent",
  "libkrun.dylib",
  "libkrunfw.5.dylib",
  "storage-template.ext4.zst",
  "overlay-template.ext4.zst",
  "agent-rootfs.tar.gz",
] as const;

const VMM_EXECUTABLES = new Set([
  "hack-vmm",
  "hack-image-store",
  "hack-vm-agent",
]);

const REVISION = "a".repeat(40);
const NOOP_HOOKS = { signatures: () => {}, quiescence: () => {} };

function releaseEvidence(
  receipt = jsonBytes({ id: "submission", status: "Accepted" }),
  replaceSigning?: (raw: Buffer) => Buffer,
  legacy = false
) {
  const cli = [
    "hack-cli",
    ...(legacy ? [] : ["hack-cli-compat"]),
    "hack-native",
    "hack-config-compiler",
    "hack-lifecycle-supervisor",
  ];
  const installed = Object.fromEntries(
    [...cli, ...VMM_FILES].map((name) => [name, hash(Buffer.from(name))])
  );
  const native = VMM_FILES.map(
    (name) => `${installed[name]}  assets/native/${name}`
  );
  const signed = [
    ...cli.map((name) => `${installed[name]}  ${name}`),
    ...native.filter((line) =>
      /\/(hack-vmm|hack-image-store|.*\.dylib)$/.test(line)
    ),
  ];
  const raw = Buffer.from(`${signed.join("\n")}\n`);
  const signingChecksums = replaceSigning?.(raw) ?? raw;
  const nativeChecksums = Buffer.from(
    [
      ...native,
      `${hash(receipt)}  notarization.json`,
      `${hash(signingChecksums)}  notarized-binaries.sha256`,
      "",
    ].join("\n")
  );
  return {
    version: "5.0.0-next.41",
    installed,
    nativeChecksums,
    signingChecksums,
    receipt,
  };
}

describe("installed VMM release evidence", () => {
  test("checks both notice records while accepting legacy VMM manifests", () => {
    const proof = releaseEvidence();
    checkVmmEvidence(proof);
    for (const version of ["5.0.0-next.42", "5.0.1-next.1", "5.1.0-next.1"]) {
      expect(() => checkVmmEvidence({ ...proof, version })).toThrow();
    }
    const files = new Map([
      ["LICENSE", Buffer.from("license")],
      ["THIRD-PARTY-NOTICES.txt", Buffer.alloc(290_000, 65)],
    ]);
    const lines = [...files].map(([name, data]) => `${hash(data)}  ${name}\n`);
    const check = (entries: string[]) =>
      checkVmmEvidence({
        ...proof,
        version: "5.0.0-next.42",
        nativeChecksums: Buffer.from(
          proof.nativeChecksums.toString() + entries.join("")
        ),
        readRecord: (name) => files.get(name) ?? Buffer.alloc(0),
      });
    check(lines);
    for (const line of lines) {
      expect(() => check([line])).toThrow();
    }
    files.set("LICENSE", Buffer.from("changed"));
    expect(() => check(lines)).toThrow("changed VMM evidence: LICENSE");
  });

  test("the companion is required in signing evidence only when installed", () => {
    const old = releaseEvidence(undefined, undefined, true);
    expect(() => checkVmmEvidence(old)).not.toThrow();
    const installed = releaseEvidence().installed;
    expect(() => checkVmmEvidence({ ...old, installed })).toThrow();
  });

  test("requires the complete VMM group even for a valid legacy install", () => {
    const proof = releaseEvidence();
    expect(() => checkVmmEvidence(proof)).not.toThrow();
    const legacy = Object.fromEntries(
      Object.entries(proof.installed).filter(
        ([name]) => !VMM_FILES.some((member) => member === name)
      )
    );
    expect(() => checkVmmEvidence({ ...proof, installed: legacy })).toThrow(
      "Missing installed VMM payload: hack-vmm"
    );
  });

  test("rejects mismatches in signed helpers, guest data or native libraries", () => {
    const proof = releaseEvidence();
    for (const name of Object.keys(proof.installed)) {
      const installed = { ...proof.installed, [name]: "f".repeat(64) };
      expect(() => checkVmmEvidence({ ...proof, installed })).toThrow(
        `Installed bytes differ from release evidence: ${name}`
      );
    }
  });

  test("binds the signing manifest and notarization record to the artifact", () => {
    const proof = releaseEvidence();
    for (const key of ["signingChecksums", "receipt"]) {
      expect(() =>
        checkVmmEvidence({ ...proof, [key]: Buffer.from("edited") })
      ).toThrow("Notarization evidence differs");
    }
    const duplicate = releaseEvidence(undefined, (raw) =>
      Buffer.concat([raw, raw])
    );
    expect(() => checkVmmEvidence(duplicate)).toThrow("duplicate");
    const wrong = releaseEvidence(undefined, (raw) =>
      Buffer.from(raw.toString().replace(/^[a-f0-9]{64}/, "0".repeat(64)))
    );
    expect(() => checkVmmEvidence(wrong)).toThrow("hack-cli");
  });

  test("refuses non-accepted or ambiguous receipts even with matching checksums", () => {
    for (const receipt of [
      jsonBytes({ id: "submission", status: "Rejected" }),
      jsonBytes({ id: " ", status: "Accepted" }),
      Buffer.from('{"id":"x","status":"Rejected","status":"Accepted"}'),
      Buffer.from("{"),
    ]) {
      expect(() => checkVmmEvidence(releaseEvidence(receipt))).toThrow();
    }
  });

  test("rejects revision and archive substitutions before reading signing evidence", () => {
    const root = scratch();
    const version = "5.0.0-next.38";
    const original = buildArchive({
      root,
      name: "first",
      version,
      includeVmm: true,
    });
    const legacy = buildArchive({ root, name: "prior", version });
    const check = (revision: string, archive: typeof original) =>
      checkInstalledPrereleaseVmm([
        "--version",
        version,
        "--bundle",
        join(root, "bundle-first"),
        "--archive",
        archive.path,
        "--sha256",
        archive.sha256,
        "--revision",
        revision,
        "--evidence",
        join(root, "unused.zip"),
        "--evidence-sha256",
        "f".repeat(64),
      ]);
    expect(() => check("b".repeat(40), original)).toThrow(
      "Installed revision differs"
    );
    expect(() => check(REVISION, legacy)).toThrow(
      "Installed inventory differs"
    );
    expect(() =>
      check(REVISION, { ...original, sha256: legacy.sha256 })
    ).toThrow("Archive checksum");
    expect(() => checkInstalledPrereleaseVmm([])).toThrow("Expected --archive");
  });

  test.skipIf(process.platform !== "darwin")(
    "reads pinned ZIP records and rejects a substituted or incomplete artifact",
    () => {
      const proof = releaseEvidence();
      const root = scratch();
      const license = Buffer.from("license");
      const notices = Buffer.alloc(290_000, 65);
      const records = Object.entries({
        SHA256SUMS: Buffer.from(
          `${proof.nativeChecksums}${hash(license)}  LICENSE\n${hash(notices)}  THIRD-PARTY-NOTICES.txt\n`
        ),
        LICENSE: license,
        "THIRD-PARTY-NOTICES.txt": notices,
        "notarized-binaries.sha256": proof.signingChecksums,
        "notarization.json": proof.receipt,
      }).map(([name, content]) => {
        const path = join(root, name);
        writeFileSync(path, content);
        return path;
      });
      const pack = (name: string, files: string[]) => {
        const zip = join(root, name);
        const result = spawnSyncBounded(
          ["/usr/bin/zip", "-jq", zip, ...files],
          {
            stdin: "ignore",
            stdout: "pipe",
            stderr: "pipe",
          }
        );
        expect(result.exitCode).toBe(0);
        return zip;
      };
      const full = pack("full.zip", records);
      const partial = pack(
        "partial.zip",
        records.filter((path) => !path.endsWith("THIRD-PARTY-NOTICES.txt"))
      );
      expect(() =>
        compareEvidence(proof.installed, full, digest(full), "5.0.0-next.42")
      ).not.toThrow();
      expect(() =>
        compareEvidence(proof.installed, full, digest(partial), "5.0.0-next.42")
      ).toThrow("Archive checksum");
      expect(() =>
        compareEvidence(
          proof.installed,
          partial,
          digest(partial),
          "5.0.0-next.42"
        )
      ).toThrow();
    }
  );
});

const roots: string[] = [];
afterEach(() => {
  for (const root of roots.splice(0)) {
    rmSync(root, { recursive: true, force: true });
  }
});

function scratch(): string {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "hack-vmm-mgr-")));
  roots.push(root);
  return root;
}

function buildArchive(opts: {
  readonly root: string;
  readonly name: string;
  readonly version: string;
  readonly includeVmm?: boolean;
  readonly omitVmm?: readonly string[];
  readonly extra?: Readonly<Record<string, Uint8Array>>;
}): { readonly path: string; readonly sha256: string } {
  const bundle = join(opts.root, `bundle-${opts.name}`);
  mkdirSync(bundle, { mode: 0o700 });
  const files: Record<string, Uint8Array> = {
    "hack-native": Buffer.from("fixture-native"),
    "hack-relay-guest": Buffer.from("fixture-guest"),
    "hack-cli": Buffer.from("fixture-cli"),
    "hack-cli-compat": Buffer.from("fixture-compat"),
    "hack-v5": Buffer.from("fixture-launcher"),
    "provider-pins.json": Buffer.from("{}\n"),
    "README.md": Buffer.from("fixture\n"),
    "prerelease.json": jsonBytes({
      schema: "hack.prerelease/v1",
      version: opts.version,
      tag: `v${opts.version}`,
      source_revision: REVISION,
      platform: "darwin-arm64",
    }),
    "hack-lifecycle-supervisor": Buffer.from("fixture-supervisor"),
    "hack-config-compiler": Buffer.from("fixture-compiler"),
    "hack.project.schema.json": Buffer.from("{}\n"),
    "hack.local.schema.json": Buffer.from("{}\n"),
  };
  if (opts.includeVmm) {
    const omitted = new Set(opts.omitVmm ?? []);
    for (const file of VMM_FILES) {
      if (!omitted.has(file)) {
        files[file] = Buffer.from(`fixture-${file}`);
      }
    }
  }
  if (opts.extra) {
    Object.assign(files, opts.extra);
  }
  const names = Object.keys(files);
  for (const name of names) {
    const filePath = join(bundle, name);
    writeFileSync(filePath, files[name] as Uint8Array, {
      mode: payloadMode(name),
    });
    chmodSync(filePath, payloadMode(name));
  }
  const sums = `${names
    .map((name) => `${hash(files[name] as Uint8Array)}  ${name}`)
    .join("\n")}\n`;
  writeFileSync(join(bundle, "SHA256SUMS"), sums, { mode: 0o600 });

  const archivePath = join(opts.root, `${opts.name}.tar.gz`);
  const tar = spawnSyncBounded(
    [
      "/usr/bin/tar",
      "--format=ustar",
      "-czf",
      archivePath,
      "-C",
      bundle,
      ...names,
      "SHA256SUMS",
    ],
    {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env, COPYFILE_DISABLE: "1" },
    }
  );
  if (tar.exitCode !== 0) {
    throw new Error(`tar failed: ${tar.stderr.toString("utf8")}`);
  }
  return { path: archivePath, sha256: digest(archivePath) };
}

describe("prerelease manager VMM payload group support", () => {
  test("accepts a next.36-shaped archive without VMM files and upgrades to a full VMM archive", async () => {
    const root = scratch();
    const channelRoot = join(root, "channel");
    const managerPath = join(root, "manager");
    writeFileSync(managerPath, Buffer.from("fixture-manager"), { mode: 0o700 });

    const next36 = buildArchive({
      root,
      name: "next36",
      version: "5.0.0-next.36",
      includeVmm: false,
    });
    const next38 = buildArchive({
      root,
      name: "next38-vmm",
      version: "5.0.0-next.38",
      includeVmm: true,
    });

    const channel = new Channel(channelRoot, managerPath, NOOP_HOOKS);
    channel.initialize();
    await channel.install("5.0.0-next.36", next36.path, next36.sha256);
    expect(channel.state.selected).toBe("5.0.0-next.36");

    // Normal `upgrade` installs the complete VMM file group beside hack-native with exact modes.
    await channel.install("5.0.0-next.38", next38.path, next38.sha256, true);
    expect(channel.state.selected).toBe("5.0.0-next.38");
    expect(channel.state.previous).toBe("5.0.0-next.36");

    const vmmBundleDir = join(
      channelRoot,
      "versions",
      "5.0.0-next.38",
      "bundle"
    );
    for (const file of VMM_FILES) {
      const mode = lstatSync(join(vmmBundleDir, file)).mode & 0o777;
      expect(mode).toBe(VMM_EXECUTABLES.has(file) ? 0o755 : 0o600);
    }

    // Switching back to the pre-VMM next.36 bundle stays supported.
    channel.select("5.0.0-next.36");
    expect(channel.state.selected).toBe("5.0.0-next.36");
  });

  test("refuses every partial VMM payload set (missing any single file or single file only)", () => {
    const root = scratch();

    for (const omitted of VMM_FILES) {
      const partial = buildArchive({
        root,
        name: `missing-${omitted}`,
        version: "5.0.0-next.38",
        includeVmm: true,
        omitVmm: [omitted],
      });
      expect(() =>
        extractArchive({
          archive: partial.path,
          checksum: partial.sha256,
          destination: join(root, `out-missing-${omitted}`),
          version: "5.0.0-next.38",
          signatures: () => {},
        })
      ).toThrow("Incomplete VMM payload.");
    }

    const singleOnly = buildArchive({
      root,
      name: "only-hack-vmm",
      version: "5.0.0-next.38",
      includeVmm: false,
      extra: { "hack-vmm": Buffer.from("fixture-hack-vmm") },
    });
    expect(() =>
      extractArchive({
        archive: singleOnly.path,
        checksum: singleOnly.sha256,
        destination: join(root, "out-single-only"),
        version: "5.0.0-next.38",
        signatures: () => {},
      })
    ).toThrow("Incomplete VMM payload.");
  });

  test("refuses VMM files in Compose-only Linux bundles", () => {
    const linuxBase = [
      "hack-cli",
      "hack-cli-compat",
      "hack-v5",
      "README.md",
      "prerelease.json",
      "hack-lifecycle-supervisor",
      "hack-config-compiler",
      "hack.project.schema.json",
      "hack.local.schema.json",
      "SHA256SUMS",
    ];
    for (const payload of [
      linuxBase,
      linuxBase.filter((name) => name !== "hack-cli-compat"),
    ]) {
      expect(inventory(payload, "linux-x86_64")).toEqual(
        payload.filter((name) => name !== "SHA256SUMS")
      );
    }
    expect(() =>
      inventory([...linuxBase, ...VMM_FILES], "linux-x86_64")
    ).toThrow("Incomplete or foreign Compose candidate bundle.");
    expect(() => inventory([...linuxBase, "hack-vmm"], "linux-x86_64")).toThrow(
      "Incomplete or foreign Compose candidate bundle."
    );
  });

  test("verifySignatures checks Mach-O VMM binaries and dylibs on macOS and rejects unsigned copies", () => {
    if (process.platform !== "darwin") {
      return;
    }
    const root = scratch();
    const bundle = join(root, "signed-bundle");
    mkdirSync(bundle, { mode: 0o700 });

    // Use a real system Mach-O binary copied and ad-hoc signed so codesign --verify --strict runs for real.
    const sampleBin = "/usr/bin/true";
    const machoNames = [
      "hack-native",
      "hack-cli",
      "hack-cli-compat",
      "hack-lifecycle-supervisor",
      "hack-config-compiler",
      "hack-vmm",
      "hack-image-store",
      "libkrun.dylib",
      "libkrunfw.5.dylib",
    ];
    for (const name of machoNames) {
      const target = join(bundle, name);
      copyFileSync(sampleBin, target);
      chmodSync(target, payloadMode(name));
      const sign = spawnSyncBounded(
        ["/usr/bin/codesign", "--force", "--sign", "-", target],
        {
          stdin: "ignore",
          stdout: "pipe",
          stderr: "pipe",
        }
      );
      expect(sign.exitCode).toBe(0);
    }
    const dataNames = [
      "hack-relay-guest",
      "hack-v5",
      "provider-pins.json",
      "README.md",
      "prerelease.json",
      "hack.project.schema.json",
      "hack.local.schema.json",
      "hack-vm-agent",
      "storage-template.ext4.zst",
      "overlay-template.ext4.zst",
      "agent-rootfs.tar.gz",
      "SHA256SUMS",
    ];
    for (const name of dataNames) {
      writeFileSync(join(bundle, name), Buffer.from(`data-${name}`), {
        mode: payloadMode(name),
      });
    }

    // Complete ad-hoc signed bundle passes strict codesign verification (including hack-vm-agent as Linux ELF).
    expect(() => verifySignatures(bundle)).not.toThrow();
    // A structurally valid ad-hoc signature must fail release qualification.
    expect(() => verifyDeveloperId(bundle)).toThrow();

    // Tampering with libkrunfw.5.dylib breaks its signature and must fail verifySignatures.
    writeFileSync(join(bundle, "libkrunfw.5.dylib"), Buffer.from("tampered"), {
      mode: 0o600,
    });
    expect(() => verifySignatures(bundle)).toThrow(
      "Candidate code signature failed or verification unavailable."
    );
  });

  test("scripts/install-prerelease.py stays in parity for 0-or-8 VMM payload and signature list", () => {
    const script = `
import importlib.util, pathlib, sys
spec = importlib.util.spec_from_file_location("install_prerelease", "scripts/install-prerelease.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

base = set(mod.BUNDLE_FILES | mod.COMPILER_PAYLOAD | mod.HELPER_PAYLOAD)
assert len(mod.payload_inventory(base)) == len(base) - 1

with_vmm = set(base | mod.VMM_PAYLOAD)
assert len(mod.payload_inventory(with_vmm)) == len(with_vmm) - 1

for member in sorted(mod.VMM_PAYLOAD):
    partial = set(with_vmm) - {member}
    try:
        mod.payload_inventory(partial)
        raise AssertionError(f"partial set missing {member} was accepted")
    except Exception as exc:
        assert "Incomplete VMM payload." in str(exc), str(exc)

assert set(mod.VMM_SIGNED) == {"hack-vmm", "hack-image-store", "libkrun.dylib", "libkrunfw.5.dylib"}
assert {"hack-vmm", "hack-image-store", "hack-vm-agent"}.issubset(mod.EXECUTABLES)
print("OK")
`;
    const res = spawnSyncBounded(["python3", "-I", "-B", "-c", script], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    expect(res.stderr.toString("utf8")).toBe("");
    expect(res.exitCode).toBe(0);
    expect(res.stdout.toString("utf8").trim()).toBe("OK");
  });
});
