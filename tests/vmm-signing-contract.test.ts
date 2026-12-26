import { describe, expect, test } from "bun:test";
import { existsSync } from "node:fs";
import {
  chmod,
  link,
  mkdir,
  mkdtemp,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const repoRoot = resolve(import.meta.dir, "..");
const PLIST_BUDDY_PATH = "/usr/libexec/PlistBuddy";

type HypervisorLeakTarget =
  | "cli"
  | "native"
  | "config-compiler"
  | "lifecycle-supervisor"
  | "cli-compat"
  | "image-store";

async function writeStub(
  dir: string,
  name: string,
  body: string
): Promise<void> {
  const target = join(dir, name);
  await writeFile(target, body, "utf8");
  await chmod(target, 0o755);
}

async function createSigningFixture(opts: {
  readonly layout: "stable" | "prerelease";
  readonly withVmm?: boolean;
  readonly withImageStore?: boolean;
  readonly withDylibs?: boolean | readonly string[];
  readonly leakHypervisorOn?: HypervisorLeakTarget;
}) {
  const withVmm = opts.withVmm ?? true;
  const withImageStore = opts.withImageStore ?? true;
  const dylibNames =
    opts.withDylibs === true
      ? ["libkrun.dylib", "libkrunfw.5.dylib"]
      : Array.isArray(opts.withDylibs)
        ? opts.withDylibs
        : [];
  const root = await mkdtemp(join(tmpdir(), "hack-vmm-sign-test-"));
  const release = join(root, "release");
  const stubBin = join(root, "stub-bin");
  const logFile = join(root, "codesign.log");
  await mkdir(join(release, "assets/native"), { recursive: true });
  await mkdir(stubBin, { recursive: true });

  const cliName = opts.layout === "stable" ? "hack-rust" : "hack-cli";
  const compatName = opts.layout === "stable" ? "hack" : "hack-cli-compat";
  const nativeName =
    opts.layout === "stable" ? "assets/native/hack-native" : "hack-native";
  await writeFile(join(release, compatName), "fake-compat-bytes\n");
  await writeFile(join(release, cliName), "fake-cli-bytes\n");
  await writeFile(join(release, nativeName), "fake-native-bytes\n");
  await writeFile(
    join(release, "hack-config-compiler"),
    "fake-compiler-bytes\n"
  );
  await writeFile(
    join(release, "hack-lifecycle-supervisor"),
    "fake-supervisor-bytes\n"
  );
  if (withVmm) {
    await writeFile(
      join(release, "assets/native/hack-vmm"),
      "fake-vmm-bytes\n"
    );
  }
  if (withImageStore) {
    await writeFile(
      join(release, "assets/native/hack-image-store"),
      "fake-image-store-bytes\n"
    );
  }
  for (const dylib of dylibNames) {
    await writeFile(
      join(release, "assets/native", dylib),
      `fake-${dylib}-bytes\n`
    );
  }

  const teamId = "TEAM123456";
  const certHash = "0123456789ABCDEF0123456789ABCDEF01234567";
  const vmmEntitlements = join(repoRoot, "scripts/vmm.entitlements");
  const cliEntitlements = join(repoRoot, "scripts/cli.entitlements");

  await writeStub(
    stubBin,
    "security",
    `#!/bin/sh
if [ "$1" = "find-identity" ]; then
  printf '  1) ${certHash} "Developer ID Application: Hack Test (${teamId})"\\n'
fi
exit 0
`
  );

  await writeStub(
    stubBin,
    "codesign",
    `#!/bin/sh
printf '%s\\n' "$*" >> "${logFile}"
if [ "$1" = "--display" ]; then
  target=""
  for arg in "$@"; do
    target="$arg"
  done
  case "$target" in
    */hack-vmm)
      cat "${vmmEntitlements}"
      ;;
    */hack-rust|*/hack-cli)
      if [ "${opts.leakHypervisorOn === "cli" ? "1" : "0"}" = "1" ]; then
        cat "${vmmEntitlements}"
      else
        cat "${cliEntitlements}"
      fi
      ;;
    */hack|*/hack-cli-compat)
      if [ "${opts.leakHypervisorOn === "cli-compat" ? "1" : "0"}" = "1" ]; then
        cat "${vmmEntitlements}"
      else
        cat "${cliEntitlements}"
      fi
      ;;
    */hack-native)
      if [ "${opts.leakHypervisorOn === "native" ? "1" : "0"}" = "1" ]; then
        cat "${vmmEntitlements}"
      fi
      ;;
    */hack-config-compiler)
      if [ "${opts.leakHypervisorOn === "config-compiler" ? "1" : "0"}" = "1" ]; then
        cat "${vmmEntitlements}"
      fi
      ;;
    */hack-lifecycle-supervisor)
      if [ "${opts.leakHypervisorOn === "lifecycle-supervisor" ? "1" : "0"}" = "1" ]; then
        cat "${vmmEntitlements}"
      fi
      ;;
    */hack-image-store)
      if [ "${opts.leakHypervisorOn === "image-store" ? "1" : "0"}" = "1" ]; then
        cat "${vmmEntitlements}"
      fi
      ;;
  esac
fi
exit 0
`
  );

  await writeStub(
    stubBin,
    "ditto",
    `#!/bin/sh
out=""
for arg in "$@"; do
  out="$arg"
done
printf 'stub-zip\\n' > "$out"
exit 0
`
  );

  await writeStub(
    stubBin,
    "xcrun",
    `#!/bin/sh
printf '{"status":"Accepted","id":"stub-submission-1"}\\n'
exit 0
`
  );

  await writeStub(
    stubBin,
    "plutil",
    `#!/bin/sh
if [ "$2" = "status" ]; then
  printf 'Accepted\\n'
elif [ "$2" = "id" ]; then
  printf 'stub-submission-1\\n'
fi
exit 0
`
  );

  await writeStub(
    stubBin,
    "base64",
    `#!/bin/sh
printf 'stub-p12-bytes'
exit 0
`
  );

  return { root, release, stubBin, logFile, teamId };
}

function runSignScript(fixture: {
  readonly release: string;
  readonly stubBin: string;
  readonly teamId: string;
}) {
  return spawnSyncBounded(
    ["bash", join(repoRoot, "scripts/sign-stable-native.sh"), fixture.release],
    {
      env: {
        ...process.env,
        PATH: `${fixture.stubBin}:${process.env.PATH ?? "/usr/bin:/bin"}`,
        APPLE_CERTIFICATE_P12: "c3R1Yg==",
        APPLE_CERTIFICATE_PASSWORD: "stub-password",
        APPLE_ID: "stub@example.com",
        APPLE_ID_PASSWORD: "stub-app-password",
        APPLE_TEAM_ID: fixture.teamId,
      },
      stdout: "pipe",
      stderr: "pipe",
    }
  );
}

describe("macOS hack-vmm signing, entitlements, and candidate staging contract", () => {
  test("scripts/vmm.entitlements carries hypervisor + disable-library-validation while cli.entitlements stays hypervisor-free", async () => {
    const vmmPlist = await Bun.file(
      join(repoRoot, "scripts/vmm.entitlements")
    ).text();
    const cliPlist = await Bun.file(
      join(repoRoot, "scripts/cli.entitlements")
    ).text();

    expect(vmmPlist).toContain("<key>com.apple.security.hypervisor</key>");
    expect(vmmPlist).toContain(
      "<key>com.apple.security.cs.disable-library-validation</key>"
    );
    expect(vmmPlist).not.toContain(
      "com.apple.security.cs.allow-unsigned-executable-memory"
    );
    expect(cliPlist).not.toContain("com.apple.security.hypervisor");

    if (existsSync("/usr/bin/plutil")) {
      const lint = spawnSyncBounded(
        [
          "/usr/bin/plutil",
          "-lint",
          join(repoRoot, "scripts/vmm.entitlements"),
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(lint.exitCode).toBe(0);
    }
  });

  test("signing and candidate build scripts pass shell syntax validation", () => {
    const signSyntax = spawnSyncBounded(
      ["bash", "-n", join(repoRoot, "scripts/sign-stable-native.sh")],
      { stdout: "pipe", stderr: "pipe" }
    );
    expect(signSyntax.stderr.toString()).toBe("");
    expect(signSyntax.exitCode).toBe(0);

    const buildSyntax = spawnSyncBounded(
      ["sh", "-n", join(repoRoot, "scripts/build-native-candidate.sh")],
      { stdout: "pipe", stderr: "pipe" }
    );
    expect(buildSyntax.stderr.toString()).toBe("");
    expect(buildSyntax.exitCode).toBe(0);

    const pinnedRootfsSyntax = spawnSyncBounded(
      ["bash", "-n", join(repoRoot, "scripts/check-pinned-agent-rootfs.sh")],
      { stdout: "pipe", stderr: "pipe" }
    );
    expect(pinnedRootfsSyntax.stderr.toString()).toBe("");
    expect(pinnedRootfsSyntax.exitCode).toBe(0);

    const stableArchiveSyntax = spawnSyncBounded(
      ["bash", "-n", join(repoRoot, "scripts/check-stable-native-archive.sh")],
      { stdout: "pipe", stderr: "pipe" }
    );
    expect(stableArchiveSyntax.stderr.toString()).toBe("");
    expect(stableArchiveSyntax.exitCode).toBe(0);
  });

  test("stable qualification checks both installers on first install and reinstall", async () => {
    const script = await Bun.file(
      join(repoRoot, "scripts/check-stable-native-archive.sh")
    ).text();
    const check = 'bash scripts/check-installed-release-cli.sh "$release"';
    const calls = script
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line.startsWith(check));
    const slim = `${check} "$HACK_INSTALL_BIN/hack-real"`;
    const standard = `${check} "$HACK_INSTALL_BIN/hack"`;
    expect(calls).toEqual([slim, slim, standard, standard]);
  });

  test("build-native-candidate.sh stages hack-vmm, hack-image-store, and hack-vm-agent by default with compatible opt-out", async () => {
    const script = await Bun.file(
      join(repoRoot, "scripts/build-native-candidate.sh")
    ).text();
    expect(script).toContain("with_vmm=true");
    expect(script).toContain("--with-vmm");
    expect(script).toContain("--without-vmm");
    expect(script).toContain(
      'if [ "${HACK_CANDIDATE_WITH_VMM:-1}" = 0 ]; then'
    );
    expect(script).toContain('vmm_root="${out}.vmm"');
    expect(script).toContain('vmm_stage="$vmm_root/assets/native"');
    expect(script).toContain("packages/hack-vmm/Cargo.toml");
    expect(script).toContain("packages/hack-image-store/Cargo.toml");
    expect(script).toContain("packages/hack-vm-agent/Cargo.toml");
    expect(script).toContain(
      '/usr/bin/codesign --force --sign - --options runtime --entitlements "$repo/scripts/vmm.entitlements" "$vmm_stage/hack-vmm"'
    );
    expect(script).toContain(
      '/usr/bin/codesign --force --sign - --options runtime "$vmm_stage/hack-image-store"'
    );
    expect(script).toContain(
      "shasum -a 256 assets/native/hack-vmm assets/native/hack-image-store assets/native/hack-vm-agent > SHA256SUMS"
    );
    expect(script).not.toContain("Stage 1 --with-vmm artifacts");
  });

  test("prerelease.yml stages, signs, notarizes, and retains hack-vmm, hack-image-store, and hack-vm-agent", async () => {
    const workflowText = await Bun.file(
      join(repoRoot, ".github/workflows/prerelease.yml")
    ).text();
    expect(workflowText).toContain("bash scripts/sign-stable-native.sh");
    expect(workflowText).toContain("assets/native/hack-vmm");
    expect(workflowText).toContain("assets/native/hack-image-store");
    expect(workflowText).toContain("assets/native/hack-vm-agent");
    expect(workflowText).toContain("v5-prerelease-vmm-");
  });

  for (const scenario of [
    {
      name: "stable layout with required hack-vmm and hack-image-store",
      layout: "stable" as const,
    },
    {
      name: "prerelease layout with required hack-vmm and hack-image-store",
      layout: "prerelease" as const,
    },
  ]) {
    test(`sign-stable-native.sh signs and notarizes ${scenario.name}`, async () => {
      if (!existsSync(PLIST_BUDDY_PATH)) {
        return;
      }

      const fixture = await createSigningFixture(scenario);
      try {
        const result = runSignScript(fixture);

        expect(result.stderr.toString()).toBe("");
        expect(result.exitCode).toBe(0);

        const codesignLog = await Bun.file(fixture.logFile).text();
        const shaFile = await Bun.file(
          join(fixture.release, "notarized-binaries.sha256")
        ).text();

        const compatName =
          scenario.layout === "stable" ? "hack" : "hack-cli-compat";
        expect(codesignLog).toContain(
          `--entitlements ${join(repoRoot, "scripts/cli.entitlements")} ${join(fixture.release, compatName)}`
        );
        expect(codesignLog).toContain(
          `--entitlements ${join(repoRoot, "scripts/vmm.entitlements")} ${join(fixture.release, "assets/native/hack-vmm")}`
        );
        expect(shaFile).toContain(`  ${compatName}\n`);
        const main = join(
          fixture.release,
          scenario.layout === "stable" ? "hack-rust" : "hack-cli"
        );
        const rustSignature = codesignLog
          .split("\n")
          .filter(
            (line) => line.includes("--options runtime") && line.endsWith(main)
          );
        expect(rustSignature).toHaveLength(1);
        expect(rustSignature[0]).not.toContain("--entitlements");
        // hack-image-store receives Hardened Runtime signing WITHOUT vmm.entitlements.
        const imageStorePath = join(
          fixture.release,
          "assets/native/hack-image-store"
        );
        const imageStoreSignLines = codesignLog
          .split("\n")
          .filter(
            (line) =>
              line.includes("--options runtime") &&
              line.includes(imageStorePath)
          );
        expect(imageStoreSignLines.length).toBe(1);
        expect(imageStoreSignLines[0]).not.toContain("--entitlements");

        expect(shaFile).toContain("  assets/native/hack-vmm\n");
        expect(shaFile).toContain("  assets/native/hack-image-store\n");

        const verifySha = spawnSyncBounded(
          ["shasum", "-a", "256", "--check", "notarized-binaries.sha256"],
          { cwd: fixture.release, stdout: "pipe", stderr: "pipe" }
        );
        expect(verifySha.exitCode).toBe(0);
      } finally {
        await rm(fixture.root, { recursive: true, force: true });
      }
    }, 15_000);
  }

  test("sign-stable-native.sh signs the stable layout that stages neither VMM binary", async () => {
    if (!existsSync(PLIST_BUDDY_PATH)) {
      return;
    }

    // The stable release does not stage hack-vmm or hack-image-store yet; signing must
    // still succeed and must not notarize binaries that are not there.
    const fixture = await createSigningFixture({
      layout: "stable",
      withVmm: false,
      withImageStore: false,
    });
    try {
      const result = runSignScript(fixture);
      expect(result.stderr.toString()).toBe("");
      expect(result.exitCode).toBe(0);
      const codesignLog = await Bun.file(fixture.logFile).text();
      expect(codesignLog).not.toContain("vmm.entitlements");
      const shaFile = await Bun.file(
        join(fixture.release, "notarized-binaries.sha256")
      ).text();
      expect(shaFile).not.toContain("assets/native/hack-vmm");
      expect(shaFile).not.toContain("assets/native/hack-image-store");
    } finally {
      await rm(fixture.root, { recursive: true, force: true });
    }
  }, 15_000);

  for (const missingCase of [
    {
      label: "missing assets/native/hack-vmm",
      withVmm: false,
      withImageStore: true,
      expectedError: "Missing regular file hack-vmm binary",
    },
    {
      label: "missing assets/native/hack-image-store",
      withVmm: true,
      withImageStore: false,
      expectedError: "Missing regular file hack-image-store binary",
    },
  ]) {
    test(`sign-stable-native.sh refuses before codesign when ${missingCase.label}`, async () => {
      if (!existsSync(PLIST_BUDDY_PATH)) {
        return;
      }

      const fixture = await createSigningFixture({
        layout: "stable",
        withVmm: missingCase.withVmm,
        withImageStore: missingCase.withImageStore,
      });
      try {
        const result = runSignScript(fixture);
        expect(result.exitCode).not.toBe(0);
        expect(result.stderr.toString()).toContain(missingCase.expectedError);
        expect(existsSync(fixture.logFile)).toBe(false);
      } finally {
        await rm(fixture.root, { recursive: true, force: true });
      }
    }, 15_000);
  }

  for (const target of [
    "cli",
    "native",
    "config-compiler",
    "lifecycle-supervisor",
    "cli-compat",
    "image-store",
  ] as const) {
    test(`sign-stable-native.sh refuses if ${target} ever carries the hypervisor entitlement`, async () => {
      if (!existsSync(PLIST_BUDDY_PATH)) {
        return;
      }

      const leaked = await createSigningFixture({
        layout: "stable",
        leakHypervisorOn: target,
      });
      try {
        const result = runSignScript(leaked);
        expect(result.exitCode).not.toBe(0);
        expect(result.stderr.toString()).toContain(
          "Unexpected hypervisor entitlement"
        );
      } finally {
        await rm(leaked.root, { recursive: true, force: true });
      }
    }, 15_000);
  }

  test("sign-stable-native.sh refuses symlinked ancestor, dangling VMM/image-store symlinks, symlinked helper, hardlinked input, and symlinked receipt before signing any binary", async () => {
    if (!existsSync(PLIST_BUDDY_PATH)) {
      return;
    }

    const cases: Array<{
      readonly label: string;
      readonly expectedError: string;
      readonly mutate: (fixture: {
        readonly root: string;
        readonly release: string;
      }) => Promise<void>;
    }> = [
      {
        label: "symlinked assets ancestor",
        expectedError: "Refusing symlinked assets directory",
        mutate: async ({ root, release }) => {
          const realAssets = join(root, "real-assets");
          await mkdir(join(realAssets, "native"), { recursive: true });
          await writeFile(join(realAssets, "native/hack-native"), "native\n");
          await rm(join(release, "assets"), { recursive: true, force: true });
          await symlink(realAssets, join(release, "assets"));
        },
      },
      {
        label: "symlinked assets/native ancestor",
        expectedError: "Refusing symlinked assets/native directory",
        mutate: async ({ root, release }) => {
          const realNative = join(root, "real-native");
          await mkdir(realNative, { recursive: true });
          await writeFile(join(realNative, "hack-native"), "native\n");
          await rm(join(release, "assets/native"), {
            recursive: true,
            force: true,
          });
          await symlink(realNative, join(release, "assets/native"));
        },
      },
      {
        label: "dangling hack-vmm symlink",
        expectedError: "Refusing symlinked hack-vmm binary",
        mutate: async ({ release }) => {
          await rm(join(release, "assets/native/hack-vmm"), { force: true });
          await symlink(
            "/nonexistent/hack-vmm",
            join(release, "assets/native/hack-vmm")
          );
        },
      },
      {
        label: "dangling hack-image-store symlink",
        expectedError: "Refusing symlinked hack-image-store binary",
        mutate: async ({ release }) => {
          await rm(join(release, "assets/native/hack-image-store"), {
            force: true,
          });
          await symlink(
            "/nonexistent/hack-image-store",
            join(release, "assets/native/hack-image-store")
          );
        },
      },
      {
        label: "symlinked helper binary",
        expectedError: "Refusing symlinked helper binary hack-config-compiler",
        mutate: async ({ root, release }) => {
          const target = join(root, "real-compiler");
          await writeFile(target, "compiler\n");
          await rm(join(release, "hack-config-compiler"), { force: true });
          await symlink(target, join(release, "hack-config-compiler"));
        },
      },
      {
        label: "hardlinked input binary",
        expectedError:
          "Refusing hardlinked helper binary hack-lifecycle-supervisor",
        mutate: async ({ root, release }) => {
          await link(
            join(release, "hack-lifecycle-supervisor"),
            join(root, "extra-link")
          );
        },
      },
      {
        label: "preexisting symlinked notarization.json receipt",
        expectedError:
          "Refusing existing or symlinked output notarization receipt",
        mutate: async ({ root, release }) => {
          const outside = join(root, "outside-receipt.json");
          await symlink(outside, join(release, "notarization.json"));
        },
      },
      {
        label: "preexisting symlinked notarized-binaries.sha256",
        expectedError:
          "Refusing existing or symlinked output notarized binary checksums",
        mutate: async ({ root, release }) => {
          const outside = join(root, "outside-sha.txt");
          await symlink(outside, join(release, "notarized-binaries.sha256"));
        },
      },
    ];

    for (const tc of cases) {
      const fixture = await createSigningFixture({
        layout: "stable",
      });
      try {
        await tc.mutate(fixture);
        const result = runSignScript(fixture);
        expect(result.exitCode, tc.label).not.toBe(0);
        expect(result.stderr.toString(), tc.label).toContain(tc.expectedError);
        // Must refuse BEFORE invoking codesign on any binary.
        expect(existsSync(fixture.logFile), `${tc.label}: codesign ran`).toBe(
          false
        );
      } finally {
        await rm(fixture.root, { recursive: true, force: true });
      }
    }
  }, 15_000);

  test("sign-stable-native.sh signs and notarizes libkrun dylibs when present and refuses incomplete or symlinked dylib sets", async () => {
    if (!existsSync(PLIST_BUDDY_PATH)) {
      return;
    }

    const fullFixture = await createSigningFixture({
      layout: "stable",
      withDylibs: true,
    });
    try {
      const result = runSignScript(fullFixture);
      expect(result.stderr.toString()).toBe("");
      expect(result.exitCode).toBe(0);

      const codesignLog = await Bun.file(fullFixture.logFile).text();
      const shaFile = await Bun.file(
        join(fullFixture.release, "notarized-binaries.sha256")
      ).text();
      for (const dylib of [
        "assets/native/libkrun.dylib",
        "assets/native/libkrunfw.5.dylib",
      ]) {
        const dylibPath = join(fullFixture.release, dylib);
        const signLines = codesignLog
          .split("\n")
          .filter(
            (line) =>
              line.includes("--force --timestamp --sign") &&
              line.includes(dylibPath)
          );
        expect(signLines.length).toBe(1);
        expect(signLines[0]).not.toContain("--entitlements");
        expect(shaFile).toContain(`  ${dylib}\n`);
      }

      const verifySha = spawnSyncBounded(
        ["shasum", "-a", "256", "--check", "notarized-binaries.sha256"],
        { cwd: fullFixture.release, stdout: "pipe", stderr: "pipe" }
      );
      expect(verifySha.exitCode).toBe(0);
    } finally {
      await rm(fullFixture.root, { recursive: true, force: true });
    }

    // Missing one dylib must fail before signing any binary.
    const partial = await createSigningFixture({
      layout: "stable",
      withDylibs: ["libkrun.dylib"],
    });
    try {
      const result = runSignScript(partial);
      expect(result.exitCode).not.toBe(0);
      expect(result.stderr.toString()).toContain(
        "Missing regular file VMM dylib libkrunfw.5.dylib"
      );
      expect(existsSync(partial.logFile)).toBe(false);
    } finally {
      await rm(partial.root, { recursive: true, force: true });
    }

    // Dylibs without hack-vmm must fail before signing any binary.
    const dylibsOnly = await createSigningFixture({
      layout: "stable",
      withVmm: false,
      withImageStore: false,
      withDylibs: true,
    });
    try {
      const result = runSignScript(dylibsOnly);
      expect(result.exitCode).not.toBe(0);
      expect(result.stderr.toString()).toContain(
        "Refusing libkrun dylibs without hack-vmm"
      );
      expect(existsSync(dylibsOnly.logFile)).toBe(false);
    } finally {
      await rm(dylibsOnly.root, { recursive: true, force: true });
    }
  }, 15_000);

  test("release.yml and prerelease.yml stage libkrun dylibs, disk templates, and agent-rootfs.tar.gz automatically", async () => {
    const releaseYml = await Bun.file(
      join(repoRoot, ".github/workflows/release.yml")
    ).text();
    const prereleaseYml = await Bun.file(
      join(repoRoot, ".github/workflows/prerelease.yml")
    ).text();
    for (const asset of [
      "libkrun.dylib",
      "libkrunfw.5.dylib",
      "storage-template.ext4.zst",
      "overlay-template.ext4.zst",
      "agent-rootfs.tar.gz",
    ]) {
      expect(releaseYml).toContain(asset);
      expect(prereleaseYml).toContain(asset);
    }
    expect(releaseYml).not.toContain("libkrunfw.dylib");
    expect(prereleaseYml).not.toContain("libkrunfw.dylib");
    expect(prereleaseYml).toContain(
      "shasum -a 256 hack-vmm hack-image-store hack-vm-agent libkrun.dylib libkrunfw.5.dylib storage-template.ext4.zst overlay-template.ext4.zst agent-rootfs.tar.gz >> SHA256SUMS"
    );
    expect(releaseYml).toContain("scripts/check-pinned-agent-rootfs.sh");
    expect(prereleaseYml).toContain("scripts/check-pinned-agent-rootfs.sh");
  });

  test("check-pinned-agent-rootfs.sh verifies agent-rootfs.tar.gz against PINNED_AGENT_ROOTFS_ARCHIVE_SHA256 and rejects mismatches or symlinks", async () => {
    const root = await mkdtemp(join(tmpdir(), "hack-pinned-rootfs-check-"));
    try {
      const archive = join(root, "agent-rootfs.tar.gz");
      const contents = "synthetic-agent-rootfs-archive\n";
      await writeFile(archive, contents);
      const hasher = new Bun.CryptoHasher("sha256");
      hasher.update(contents);
      const digestHex = hasher.digest("hex");

      const artifactRs = join(root, "artifact.rs");
      await writeFile(
        artifactRs,
        `pub const PINNED_AGENT_ROOTFS_ARCHIVE_SHA256: &str =\n    "${digestHex}";\n`
      );

      const ok = spawnSyncBounded(
        [
          "bash",
          join(repoRoot, "scripts/check-pinned-agent-rootfs.sh"),
          archive,
          artifactRs,
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(ok.stderr.toString()).toBe("");
      expect(ok.exitCode).toBe(0);

      // Single-line constant format must also parse.
      await writeFile(
        artifactRs,
        `pub const PINNED_AGENT_ROOTFS_ARCHIVE_SHA256: &str = "${digestHex}";\n`
      );
      const okSingleLine = spawnSyncBounded(
        [
          "bash",
          join(repoRoot, "scripts/check-pinned-agent-rootfs.sh"),
          archive,
          artifactRs,
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(okSingleLine.stderr.toString()).toBe("");
      expect(okSingleLine.exitCode).toBe(0);

      // Digest mismatch must fail closed.
      await writeFile(archive, "tampered-agent-rootfs-archive\n");
      const mismatch = spawnSyncBounded(
        [
          "bash",
          join(repoRoot, "scripts/check-pinned-agent-rootfs.sh"),
          archive,
          artifactRs,
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(mismatch.exitCode).not.toBe(0);
      expect(mismatch.stderr.toString()).toContain(
        "agent-rootfs.tar.gz SHA-256 mismatch"
      );

      // Symlinked archive must be refused.
      const linkPath = join(root, "link-rootfs.tar.gz");
      await symlink(archive, linkPath);
      const symlinked = spawnSyncBounded(
        [
          "bash",
          join(repoRoot, "scripts/check-pinned-agent-rootfs.sh"),
          linkPath,
          artifactRs,
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(symlinked.exitCode).not.toBe(0);
      expect(symlinked.stderr.toString()).toContain("non-symlink");
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
