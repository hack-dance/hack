import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rename,
  rm,
  stat,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import {
  renderInstallScript,
  writeReleaseArchive,
} from "../scripts/build-release.ts";
import { runCli } from "../src/cli/run.ts";
import { CLI_SPEC } from "../src/cli/spec.ts";
import {
  formatCompanionRepairGuidance,
  inspectInstallCompanions,
  isTrustedCompanionOwner,
} from "../src/lib/install-companions.ts";
import {
  LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT,
  LIFECYCLE_SUPERVISOR_VERSION,
} from "../src/lib/lifecycle-supervisor-handshake.ts";
import { publishRelease } from "../src/lib/release-install.ts";
import {
  makeOwnedTreeWritable,
  RELEASE_BACKUP_SCHEMA,
  reclaimReleaseBackups,
  recoverDisplacedReleaseAssets,
} from "../src/lib/release-staging.ts";
import { DEV_WRAPPER_MARKER } from "../src/lib/self-update.ts";
import { runUpgradeCheck } from "../src/lib/upgrade-check.ts";
import type { UpgradeCheckProbes } from "../src/lib/upgrade-check-probes.ts";
import { restoreEnv } from "./helpers/env.ts";

const ENV_KEYS = [
  "HOME",
  "PATH",
  "HACK_HOME",
  "HACK_ASSETS_DIR",
  "HACK_MUTAGEN_PATH",
  "HACK_RUNTIME_BACKEND",
  "HACK_CANDIDATE_ENTRYPOINT",
  "HACK_DAEMON_AUTOSTART_DISABLE",
  "HACK_NO_INTERACTIVE",
] as const;

const COMPILER_PROTOCOL_REPLY =
  '{"transport_version":1,"authored_version":1,"plan_version":1}';

let root = "";
let originalEnv = new Map<string, string | undefined>();

function sha256(bytes: string | Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

function hostTarget(): {
  readonly platform: "darwin" | "linux";
  readonly arch: "arm64" | "x86_64";
} {
  return {
    platform: process.platform === "darwin" ? "darwin" : "linux",
    arch: process.arch === "x64" ? "x86_64" : "arm64",
  };
}

/**
 * Reproduce v4.3.0 and v4.3.1 `installExtractedRelease` in src/lib/self-update.ts.
 * Only `hack` gets an explicit mode. Both releases copy visible entries under
 * `assets/` and `binaries/` with `Bun.write` and omit both v5 companions.
 */
async function runPublishedV430InstallExtractedRelease(opts: {
  readonly extractedReleaseDir: string;
  readonly binaryPath: string;
  readonly assetsDir: string;
}): Promise<void> {
  const srcHack = resolve(opts.extractedReleaseDir, "hack");
  const srcAssets = resolve(opts.extractedReleaseDir, "assets");
  const srcBinaries = resolve(opts.extractedReleaseDir, "binaries");

  await mkdir(dirname(opts.binaryPath), { recursive: true });
  await mkdir(opts.assetsDir, { recursive: true });

  const tmpHack = `${opts.binaryPath}.tmp.${process.pid}`;
  await Bun.write(tmpHack, Bun.file(srcHack));
  await chmod(tmpHack, 0o755);
  await rename(tmpHack, opts.binaryPath);

  const copyDirContents = async (srcDir: string, destDir: string) => {
    for (const entry of await readdir(srcDir)) {
      if (entry.startsWith(".")) {
        continue;
      }
      const srcPath = resolve(srcDir, entry);
      const destPath = resolve(destDir, entry);
      const info = await stat(srcPath);
      if (info.isDirectory()) {
        await mkdir(destPath, { recursive: true });
        await copyDirContents(srcPath, destPath);
      } else if (info.isFile()) {
        await mkdir(dirname(destPath), { recursive: true });
        await rm(destPath, { force: true });
        // Bun can clone the source file on macOS or create a new file on Linux.
        await Bun.write(destPath, Bun.file(srcPath));
      }
    }
  };

  if (await lstat(srcAssets).catch(() => null)) {
    await copyDirContents(srcAssets, opts.assetsDir);
  }
  if (await lstat(srcBinaries).catch(() => null)) {
    const destBinaries = resolve(opts.assetsDir, "binaries");
    await mkdir(destBinaries, { recursive: true });
    await copyDirContents(srcBinaries, destBinaries);
  }
}

async function createV5ReleaseFixture(opts: {
  readonly dir: string;
  readonly version: string;
  readonly nativeAgentMode?: 0o700 | 0o755;
}) {
  const releaseDir = join(opts.dir, `hack-${opts.version}-release`);
  await mkdir(join(releaseDir, "assets", "schemas"), { recursive: true });
  await mkdir(join(releaseDir, "binaries", "gum"), { recursive: true });

  await writeFile(
    join(releaseDir, "hack"),
    [
      "#!/bin/sh",
      `if [ "$1" = '${LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT}' ]; then`,
      `  printf '%s\\n' '${LIFECYCLE_SUPERVISOR_VERSION}'`,
      "  exit 0",
      "fi",
      // The bundled installer asks the newly installed CLI which setup to offer.
      'if [ "$#" = 4 ] && [ "$*" = "config get --global runtime.engine" ]; then',
      "  echo native",
      "  exit 0",
      "fi",
      'if [ "$*" = "global install" ]; then echo "unexpected proxy setup" >&2; exit 1; fi',
      `printf '%s\\n' 'hack v${opts.version}'`,
    ].join("\n"),
    { mode: 0o755 }
  );
  // A published v4 updater copies only hack. Current installation promotes
  // hack-rust and preserves that repair-capable CLI as its sibling.
  await writeFile(
    join(releaseDir, "hack-rust"),
    (await readFile(join(releaseDir, "hack"), "utf8")).replace(
      "#!/bin/sh",
      "#!/bin/sh\n# rust frontend"
    ),
    { mode: 0o755 }
  );
  await writeFile(
    join(releaseDir, "hack-config-compiler"),
    `#!/bin/sh\n[ "$1" = --protocol ] && printf '%s\\n' '${COMPILER_PROTOCOL_REPLY}'\n`,
    { mode: 0o755 }
  );
  await writeFile(
    join(releaseDir, "hack-lifecycle-supervisor"),
    `#!/bin/sh\n[ "$1" = --version ] && printf '%s\\n' '${LIFECYCLE_SUPERVISOR_VERSION}'\n`,
    { mode: 0o755 }
  );
  await writeFile(
    join(releaseDir, "assets", "schemas", "hack.project.schema.json"),
    '{"schema_version":1}\n',
    { mode: 0o644 }
  );
  await writeFile(
    join(releaseDir, "binaries", "gum", "gum"),
    "#!/bin/sh\nexit 0\n",
    { mode: 0o755 }
  );

  if (opts.nativeAgentMode !== undefined) {
    const nativeDir = join(releaseDir, "assets", "native");
    await mkdir(nativeDir, { mode: 0o700 });
    await writeFile(join(nativeDir, "hack-native"), "#!/bin/sh\nexit 0\n", {
      mode: 0o755,
    });
    await writeFile(join(nativeDir, "hack-vm-agent"), "new guest agent\n", {
      mode: opts.nativeAgentMode,
    });
    await writeFile(
      join(nativeDir, "hack-storage-root-witness"),
      "#!/bin/sh\nexit 0\n",
      { mode: 0o500 }
    );
    await writeFile(
      join(nativeDir, "native-storage-tool.json"),
      '{"version":1}\n',
      { mode: 0o644 }
    );
    await chmod(nativeDir, 0o700);
  }

  const target = hostTarget();
  const archivePath = await writeReleaseArchive({
    releaseRoot: opts.dir,
    version: opts.version,
    target,
  });
  const archiveBytes = new Uint8Array(await readFile(archivePath));
  const archiveName = `hack-${opts.version}-${target.platform}-${target.arch}.tar.gz`;
  return {
    releaseDir,
    archivePath,
    archiveName,
    archiveBytes,
    archiveSha256: sha256(archiveBytes),
  };
}

async function capturedRun(args: readonly string[]) {
  let stdout = "";
  let stderr = "";
  const out = spyOn(process.stdout, "write").mockImplementation((chunk) => {
    stdout += typeof chunk === "string" ? chunk : Buffer.from(chunk).toString();
    return true;
  });
  const err = spyOn(process.stderr, "write").mockImplementation((chunk) => {
    stderr += typeof chunk === "string" ? chunk : Buffer.from(chunk).toString();
    return true;
  });
  try {
    return { exitCode: await runCli(args), stdout, stderr };
  } finally {
    out.mockRestore();
    err.mockRestore();
  }
}

function makeCleanProbes(
  overrides: Partial<UpgradeCheckProbes> = {}
): UpgradeCheckProbes {
  return {
    pathHack: async () => ({
      path: join(root, "home", ".hack", "bin", "hack"),
      install: "standalone",
      version: CLI_SPEC.version,
    }),
    daemon: async () => ({
      manager: null,
      registered: false,
      enabled: null,
      running: false,
      managed: false,
      summary: "none",
      severity: "ok",
      nextStep: null,
    }),
    docker: async () => "reachable",
    globalInfra: async () => ({ installed: true, running: true }),
    linuxDns: async () => null,
    proxyPorts: async () => ({
      name: "proxy ports",
      status: "ok",
      message: "ok",
      verified: true,
      reachable: true,
    }),
    nativePreflight: async () => null,
    ...overrides,
  };
}

beforeEach(async () => {
  originalEnv = new Map(ENV_KEYS.map((key) => [key, process.env[key]]));
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-v4-updater-")));
  const home = join(root, "home");
  await mkdir(join(home, ".hack", "bin"), { recursive: true });
  await mkdir(join(home, ".hack", "assets"), { recursive: true });
  const mutagen = join(root, "mutagen-stub");
  await writeFile(mutagen, "#!/bin/sh\nexit 0\n", { mode: 0o755 });

  process.env.HOME = home;
  process.env.HACK_HOME = join(home, ".hack");
  process.env.HACK_ASSETS_DIR = join(home, ".hack", "assets");
  process.env.HACK_MUTAGEN_PATH = mutagen;
  process.env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  process.env.HACK_NO_INTERACTIVE = "1";
  Reflect.deleteProperty(process.env, "HACK_RUNTIME_BACKEND");
  Reflect.deleteProperty(process.env, "HACK_CANDIDATE_ENTRYPOINT");
});

afterEach(async () => {
  mock.restore();
  for (const key of ENV_KEYS) {
    restoreEnv(key, originalEnv.get(key));
  }
  if (root) {
    await makeOwnedTreeWritable(root).catch(() => undefined);
    await rm(root, { recursive: true, force: true });
  }
});

test("published v4.3.0/.1 updater layout omits companions, refuses PATH decoys, and repairs cleanly via hack update --repair", async () => {
  const version = CLI_SPEC.version;
  const fixtureDir = join(root, "release-build");
  await mkdir(fixtureDir);
  const release = await createV5ReleaseFixture({
    dir: fixtureDir,
    version,
    // Exercise the mode seen after extracting with umask 077.
    nativeAgentMode: 0o700,
  });

  const binDir = join(root, "home", ".hack", "bin");
  const binaryPath = join(binDir, "hack");
  const assetsDir = join(root, "home", ".hack", "assets");
  await writeFile(binaryPath, "v4.3.0 binary\n", { mode: 0o755 });
  await writeFile(join(assetsDir, "mutagen"), "user-managed-mutagen\n", {
    mode: 0o755,
  });

  // Exercise the exact published v4.3.0/.1 updater behavior against the v5 archive.
  await runPublishedV430InstallExtractedRelease({
    extractedReleaseDir: release.releaseDir,
    binaryPath,
    assetsDir,
  });

  // v4.3.0/.1 copied hack, assets/ and binaries/ but omitted the companions.
  expect(
    await lstat(join(binDir, "hack-config-compiler")).catch(() => null)
  ).toBeNull();
  expect(
    await lstat(join(binDir, "hack-lifecycle-supervisor")).catch(() => null)
  ).toBeNull();
  expect(await readFile(join(assetsDir, "mutagen"), "utf8")).toBe(
    "user-managed-mutagen\n"
  );
  // v4 uses a plain mkdir. With umask 077 this already gives 0700, even
  // though the guest agent inside still needs its executable mode repaired.
  const mask = process.umask();
  const native = join(assetsDir, "native");
  const agent = join(native, "hack-vm-agent");
  expect((await stat(native)).mode & 0o777).toBe(0o777 & ~mask);
  expect((await stat(agent)).mode & 0o7777).not.toBe(0o755);

  // Place decoys on PATH: companion inspection must never search PATH or run them.
  const decoyDir = join(root, "path-decoys");
  const decoyTripwire = join(root, "decoy-ran");
  await mkdir(decoyDir);
  for (const name of ["hack-config-compiler", "hack-lifecycle-supervisor"]) {
    await writeFile(
      join(decoyDir, name),
      `#!/bin/sh\necho ran > '${decoyTripwire}'\nexit 0\n`,
      { mode: 0o755 }
    );
  }
  process.env.PATH = `${decoyDir}:${process.env.PATH ?? "/usr/bin:/bin"}`;

  const brokenReport = await inspectInstallCompanions({ binaryPath });
  expect(brokenReport.ok).toBe(false);
  expect(brokenReport.problems.map((entry) => entry.name)).toEqual([
    "hack-config-compiler",
    "hack-lifecycle-supervisor",
  ]);
  expect(await lstat(decoyTripwire).catch(() => null)).toBeNull();

  // Mock official GitHub release API + archive bytes (with out-of-archive digest).
  const downloadUrl = `https://github.com/hack-dance/hack/releases/download/v${version}/${release.archiveName}`;
  spyOn(Bun, "which").mockReturnValue(binaryPath);
  const fetchSpy = spyOn(globalThis, "fetch").mockImplementation(
    Object.assign(
      async (input: string | URL | Request) => {
        const url = String(input);
        if (url.startsWith("https://api.github.com/repos/hack-dance/hack/")) {
          return Response.json({
            tag_name: `v${version}`,
            assets: [
              {
                name: release.archiveName,
                browser_download_url: downloadUrl,
                digest: `sha256:${release.archiveSha256}`,
              },
            ],
          });
        }
        if (url === downloadUrl) {
          return new Response(release.archiveBytes, {
            headers: {
              "content-length": String(release.archiveBytes.byteLength),
            },
          });
        }
        throw new Error(`Unexpected URL in fixture: ${url}`);
      },
      {
        preconnect: () => {
          throw new Error("unexpected preconnect");
        },
      }
    )
  );

  // 1. `hack update --check --json` reports repairNeeded instead of lying up-to-date.
  const check = await capturedRun(["update", "--check", "--json"]);
  expect(check.exitCode).toBe(0);
  expect(JSON.parse(check.stdout)).toMatchObject({
    ok: true,
    updateAvailable: false,
    installed: false,
    repairNeeded: true,
    missingCompanions: ["hack-config-compiler", "hack-lifecycle-supervisor"],
  });

  // 2. Plain `hack update --yes --json` refuses to claim up-to-date and points to --repair.
  const plain = await capturedRun(["update", "--yes", "--json"]);
  expect(plain.exitCode).toBe(1);
  const plainParsed = JSON.parse(plain.stdout) as {
    ok: boolean;
    error: string;
  };
  expect(plainParsed.ok).toBe(false);
  expect(plainParsed.error).toContain("hack update --repair");

  // 3. `hack upgrade check` surfaces missing companions as a blocker with `--repair`.
  const upgradeCheck = await runUpgradeCheck({
    cliVersion: version,
    homeDir: join(root, "home"),
    probes: makeCleanProbes({
      companions: async () => brokenReport,
    }),
  });
  expect(upgradeCheck.ready).toBe(false);
  expect(
    upgradeCheck.blockers.some((entry) => entry.id === "install-companions")
  ).toBe(true);
  expect(
    upgradeCheck.plan.some((step) => step.id === "install-companions")
  ).toBe(true);
  const companionStep = upgradeCheck.plan.find(
    (step) => step.id === "install-companions"
  );
  expect(companionStep?.args).toEqual(["update", "--repair"]);

  // 4. Explicit `hack update --repair --yes --json` verifies archive & installs helpers + modes.
  const repair = await capturedRun(["update", "--repair", "--yes", "--json"]);
  expect(repair.exitCode, repair.stdout + repair.stderr).toBe(0);
  const repairParsed = JSON.parse(repair.stdout) as {
    ok: boolean;
    installed: boolean;
    repaired: boolean;
    backupManifest: string;
  };
  expect(repairParsed.ok).toBe(true);
  expect(repairParsed.installed).toBe(true);
  expect(repairParsed.repaired).toBe(true);
  expect(fetchSpy).toHaveBeenCalled();

  // Verify repaired companion handshakes, native asset modes, user asset preservation, and manifest.
  const healthyReport = await inspectInstallCompanions({ binaryPath });
  expect(healthyReport.ok).toBe(true);
  expect(await readFile(join(assetsDir, "mutagen"), "utf8")).toBe(
    "user-managed-mutagen\n"
  );
  expect((await stat(native)).mode & 0o777).toBe(0o700);
  expect((await stat(agent)).mode & 0o7777).toBe(0o755);
  expect(await readFile(agent, "utf8")).toBe("new guest agent\n");
  // The updater restores the guest agent's required 0755 above. The other
  // assets retain their extracted modes, including any restrictions from tar.
  expect((await stat(join(native, "hack-native"))).mode & 0o777).toBe(
    0o755 & ~mask
  );
  expect(
    (await stat(join(native, "hack-storage-root-witness"))).mode & 0o777
  ).toBe(0o500);
  expect(
    (await stat(join(native, "native-storage-tool.json"))).mode & 0o777
  ).toBe(0o644 & ~mask);
  const manifest = JSON.parse(
    await readFile(repairParsed.backupManifest, "utf8")
  ) as Record<string, unknown>;
  expect(manifest.status).toBe("complete");
  expect(manifest.version).toBe(version);
  expect(typeof manifest.createdAt).toBe("string");
  expect(typeof manifest.completedAt).toBe("string");
  expect(manifest.installedCompilerSha256).toBe(
    sha256(await readFile(join(binDir, "hack-config-compiler")))
  );
  expect(manifest.installedCompatSha256).toBe(
    sha256(await readFile(join(binDir, "hack-cli-compat")))
  );
  expect(await readFile(join(binDir, "hack"), "utf8")).toContain(
    "# rust frontend"
  );
  expect(manifest.installedSupervisorSha256).toBe(
    sha256(await readFile(join(binDir, "hack-lifecycle-supervisor")))
  );

  // 5. Repeating `--repair` over an existing 0500 witness must succeed (no EACCES).
  const secondRepair = await capturedRun([
    "update",
    "--repair",
    "--yes",
    "--json",
  ]);
  expect(secondRepair.exitCode, secondRepair.stdout + secondRepair.stderr).toBe(
    0
  );

  // 6. After repair, plain `hack update --check --json` reports healthy and up-to-date.
  const checkAfter = await capturedRun(["update", "--check", "--json"]);
  expect(checkAfter.exitCode).toBe(0);
  expect(JSON.parse(checkAfter.stdout)).toMatchObject({
    ok: true,
    updateAvailable: false,
    installed: false,
    repairNeeded: false,
  });
  expect(await lstat(decoyTripwire).catch(() => null)).toBeNull();
});

test("companion inspection refuses symlinked and group/world-writable binaries without executing them", async () => {
  const binDir = join(root, "untrusted-bin");
  await mkdir(binDir);
  const binaryPath = join(binDir, "hack");
  await writeFile(binaryPath, "standalone", { mode: 0o755 });

  const tripwire = join(root, "untrusted-executed");
  const targetScript = join(root, "symlink-target.sh");
  await writeFile(
    targetScript,
    `#!/bin/sh\necho ran > '${tripwire}'\nprintf '%s\\n' '${COMPILER_PROTOCOL_REPLY}'\n`,
    { mode: 0o755 }
  );
  await symlink(targetScript, join(binDir, "hack-config-compiler"));

  const writableSupervisor = join(binDir, "hack-lifecycle-supervisor");
  await writeFile(
    writableSupervisor,
    `#!/bin/sh\necho ran > '${tripwire}'\nprintf '%s\\n' '${LIFECYCLE_SUPERVISOR_VERSION}'\n`,
    { mode: 0o755 }
  );
  await chmod(writableSupervisor, 0o777);

  const report = await inspectInstallCompanions({ binaryPath });
  expect(report.ok).toBe(false);
  expect(report.companions).toEqual([
    expect.objectContaining({
      name: "hack-config-compiler",
      status: "untrusted",
    }),
    expect.objectContaining({
      name: "hack-lifecycle-supervisor",
      status: "untrusted",
    }),
  ]);
  expect(await lstat(tripwire).catch(() => null)).toBeNull();

  // Guidance for untrusted companions must tell the user to fix/remove the untrusted
  // path first rather than looping straight into `hack update --repair`.
  const untrustedGuidance = formatCompanionRepairGuidance({
    installKind: "standalone",
    problems: report.problems,
  });
  expect(untrustedGuidance).toContain("Remove or fix the untrusted path(s)");
  expect(untrustedGuidance).toContain(join(binDir, "hack-config-compiler"));

  // `hack upgrade check` treats untrusted companions as a manual blocker, not an
  // automated `--repair` step that `publishRelease` would refuse.
  const untrustedUpgrade = await runUpgradeCheck({
    cliVersion: CLI_SPEC.version,
    homeDir: join(root, "home"),
    probes: makeCleanProbes({ companions: async () => report }),
  });
  const untrustedStep = untrustedUpgrade.plan.find(
    (step) => step.id === "install-companions"
  );
  expect(untrustedStep?.args).toBeNull();
  expect(untrustedStep?.action).toContain(
    "Remove or fix the untrusted path(s)"
  );

  // Ownership policy admits current user, root (devcontainers), and binaryPath owner
  // (shared Linuxbrew), while refusing unrelated foreign UIDs.
  expect(
    isTrustedCompanionOwner({
      companionUid: 1000,
      currentUid: 1000,
      binaryOwnerUid: 1000,
    })
  ).toBe(true);
  expect(
    isTrustedCompanionOwner({
      companionUid: 0,
      currentUid: 1000,
      binaryOwnerUid: 0,
    })
  ).toBe(true);
  expect(
    isTrustedCompanionOwner({
      companionUid: 999,
      currentUid: 1000,
      binaryOwnerUid: 999,
    })
  ).toBe(true);
  expect(
    isTrustedCompanionOwner({
      companionUid: 2000,
      currentUid: 1000,
      binaryOwnerUid: 1000,
    })
  ).toBe(false);
});

test("an update without a native bundle preserves the existing guest agent mode", async () => {
  const version = "5.0.0";
  const release = await createV5ReleaseFixture({ dir: root, version });
  const home = join(root, "home", ".hack");
  const assetsDir = join(home, "assets");
  const native = join(assetsDir, "native");
  await mkdir(native, { mode: 0o700 });
  const agent = join(native, "hack-vm-agent");
  await writeFile(agent, "prior guest agent\n", { mode: 0o700 });
  await publishRelease({
    version,
    extractedReleaseDir: release.releaseDir,
    binaryPath: join(home, "bin", "hack"),
    assetsDir,
  });
  expect((await stat(agent)).mode & 0o7777).toBe(0o700);
  expect(await readFile(agent, "utf8")).toBe("prior guest agent\n");
});

test("fresh v5 installation (publishRelease and bundled install.sh) yields verified companions and complete backup metadata", async () => {
  const version = "5.0.0";
  const fixtureDir = join(root, "fresh-release");
  await mkdir(fixtureDir);
  const release = await createV5ReleaseFixture({
    dir: fixtureDir,
    version,
    nativeAgentMode: 0o755,
  });

  // 1. Fresh `publishRelease` into empty bin + absent assets directory.
  const publishBin = join(root, "fresh-publish", "bin", "hack");
  const publishAssets = join(root, "fresh-publish", "assets");
  const published = await publishRelease({
    version,
    extractedReleaseDir: release.releaseDir,
    binaryPath: publishBin,
    assetsDir: publishAssets,
    now: () => new Date("2026-12-12T12:00:00.000Z"),
  });
  expect((await inspectInstallCompanions({ binaryPath: publishBin })).ok).toBe(
    true
  );
  expect((await stat(join(publishAssets, "native"))).mode & 0o777).toBe(0o700);
  expect(
    (await stat(join(publishAssets, "native", "hack-vm-agent"))).mode & 0o7777
  ).toBe(0o755);
  expect(
    (await stat(join(publishAssets, "native", "hack-storage-root-witness")))
      .mode & 0o777
  ).toBe(0o500);
  const manifest = JSON.parse(
    await readFile(published.backupManifest, "utf8")
  ) as Record<string, unknown>;
  expect(manifest.status).toBe("complete");
  expect(manifest.previousBinary).toBeNull();
  expect(manifest.previousAssets).toBeNull();
  expect(manifest.createdAt).toBe("2026-12-12T12:00:00.000Z");
  expect(manifest.completedAt).toBe("2026-12-12T12:00:00.000Z");

  // 2. Fresh bundled `install.sh` into an empty prefix.
  const installScript = join(release.releaseDir, "install.sh");
  await writeFile(installScript, renderInstallScript({ nativeBundle: true }), {
    mode: 0o755,
  });
  const scriptBin = join(root, "fresh-script", "bin");
  const scriptAssets = join(root, "fresh-script", "assets");
  const child = Bun.spawn(["bash", installScript], {
    cwd: root,
    env: {
      PATH: `${scriptBin}:/usr/bin:/bin`,
      HOME: join(root, "home"),
      HACK_INSTALL_BIN: scriptBin,
      HACK_INSTALL_ASSETS: scriptAssets,
      HACK_INSTALL_NONINTERACTIVE: "1",
    },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: 15_000,
  });
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  expect({ code, stderr }).toEqual({ code: 0, stderr: "" });
  expect(stdout).toContain("Next: hack native setup");
  expect(stdout).not.toContain("Next: hack global install");
  expect(
    (await inspectInstallCompanions({ binaryPath: join(scriptBin, "hack") })).ok
  ).toBe(true);
  expect(
    (await stat(join(scriptAssets, "native", "hack-vm-agent"))).mode & 0o7777
  ).toBe(0o755);
});

test("update refusal guidance covers Homebrew, symlink, dev-wrapper, non-writable dir, downgrade, missing asset, and --observe --repair", async () => {
  const fetchSpy = spyOn(globalThis, "fetch").mockImplementation(
    Object.assign(
      async () => {
        throw new Error("unexpected network call during local refusal");
      },
      {
        preconnect: () => {
          throw new Error("unexpected preconnect");
        },
      }
    )
  );

  // Homebrew --repair guidance recommends `brew reinstall`.
  const brewDir = join(
    root,
    "opt",
    "homebrew",
    "Cellar",
    "hack",
    "5.0.0",
    "bin"
  );
  await mkdir(brewDir, { recursive: true });
  const brewHack = join(brewDir, "hack");
  await writeFile(brewHack, "brew hack", { mode: 0o755 });
  spyOn(Bun, "which").mockReturnValue(brewHack);
  const brewRes = await capturedRun(["update", "--repair", "--yes", "--json"]);
  expect(brewRes.exitCode).toBe(1);
  expect(JSON.parse(brewRes.stdout).error).toContain(
    "brew reinstall hack-dance/tap/hack"
  );

  // Upgrade check on Homebrew also points to `brew reinstall`, not `hack update --repair`.
  const brewUpgrade = await runUpgradeCheck({
    cliVersion: CLI_SPEC.version,
    homeDir: join(root, "home"),
    probes: makeCleanProbes({
      pathHack: async () => ({
        path: brewHack,
        install: "homebrew",
        version: CLI_SPEC.version,
      }),
      companions: async () => ({
        binaryPath: brewHack,
        ok: false,
        companions: [
          {
            name: "hack-config-compiler",
            path: join(brewDir, "hack-config-compiler"),
            status: "missing",
            reason: "missing beside hack",
          },
        ],
        problems: [
          {
            name: "hack-config-compiler",
            path: join(brewDir, "hack-config-compiler"),
            status: "missing",
            reason: "missing beside hack",
          },
        ],
      }),
    }),
  });
  const brewStep = brewUpgrade.plan.find(
    (step) => step.id === "install-companions"
  );
  expect(brewStep?.args).toBeNull();
  expect(brewStep?.action).toContain("brew reinstall hack-dance/tap/hack");

  // Symlink install refuses cleanly.
  const linkTarget = join(root, "real-hack");
  await writeFile(linkTarget, "real", { mode: 0o755 });
  const linkPath = join(root, "linked-hack");
  await symlink(linkTarget, linkPath);
  spyOn(Bun, "which").mockReturnValue(linkPath);
  const linkRes = await capturedRun(["update", "--repair", "--yes", "--json"]);
  expect(linkRes.exitCode).toBe(1);
  expect(JSON.parse(linkRes.stdout).error).toContain("installed as a symlink");
  expect(JSON.parse(linkRes.stdout).error).toContain("hack-install.sh");

  // Dev-wrapper --repair mentions local helper builds.
  const devPath = join(root, "dev-hack");
  await writeFile(devPath, `#!/bin/sh\n# ${DEV_WRAPPER_MARKER}\nexit 0\n`, {
    mode: 0o755,
  });
  spyOn(Bun, "which").mockReturnValue(devPath);
  const devRes = await capturedRun(["update", "--repair", "--yes", "--json"]);
  expect(devRes.exitCode).toBe(1);
  expect(JSON.parse(devRes.stdout).error).toContain("build:config-compiler");

  // Non-writable parent directory refuses before network (skip for root).
  if (process.getuid?.() !== 0) {
    const roDir = join(root, "ro-bin");
    await mkdir(roDir, { mode: 0o755 });
    const roHack = join(roDir, "hack");
    await writeFile(roHack, "standalone", { mode: 0o755 });
    await chmod(roDir, 0o555);
    try {
      spyOn(Bun, "which").mockReturnValue(roHack);
      const roRes = await capturedRun([
        "update",
        "--repair",
        "--yes",
        "--json",
      ]);
      expect(roRes.exitCode).toBe(1);
      expect(JSON.parse(roRes.stdout).error).toContain("not writable");
    } finally {
      await chmod(roDir, 0o755);
    }
  }

  expect(fetchSpy).not.toHaveBeenCalled();

  // `--observe --repair` is refused as a usage error.
  const observeRes = await capturedRun([
    "update",
    "--check",
    "--json",
    "--observe",
    "--repair",
  ]);
  expect(observeRes.exitCode).toBe(1);
  expect(observeRes.stdout + observeRes.stderr).toContain(
    "--observe cannot use --repair"
  );

  // Downgrade via `--repair --tag v4.3.0` and missing platform asset both refuse cleanly.
  const standaloneHack = join(root, "home", ".hack", "bin", "hack");
  await writeFile(standaloneHack, "standalone", { mode: 0o755 });
  spyOn(Bun, "which").mockReturnValue(standaloneHack);

  fetchSpy.mockImplementation(
    Object.assign(
      async (input: string | URL | Request) => {
        const url = String(input);
        if (url.endsWith("/tags/v4.3.0")) {
          return Response.json({ tag_name: "v4.3.0", assets: [] });
        }
        return Response.json({
          tag_name: `v${CLI_SPEC.version}`,
          assets: [
            {
              name: `hack-${CLI_SPEC.version}-other-arch.tar.gz`,
              browser_download_url:
                "https://github.com/hack-dance/hack/releases/download/v5.0.0/other.tar.gz",
              digest: `sha256:${"a".repeat(64)}`,
            },
          ],
        });
      },
      {
        preconnect: () => {
          throw new Error("unexpected preconnect");
        },
      }
    )
  );

  const downgrade = await capturedRun([
    "update",
    "--repair",
    "--tag",
    "v4.3.0",
    "--yes",
    "--json",
  ]);
  expect(downgrade.exitCode).toBe(1);
  expect(JSON.parse(downgrade.stdout).error).toContain("Refusing to downgrade");

  const missingAsset = await capturedRun([
    "update",
    "--repair",
    "--yes",
    "--json",
  ]);
  expect(missingAsset.exitCode).toBe(1);
  expect(JSON.parse(missingAsset.stdout).error).toContain(
    "Release assets incomplete"
  );

  expect(
    formatCompanionRepairGuidance({
      installKind: "standalone",
      problems: [
        {
          name: "hack-config-compiler",
          path: "/bin/hack-config-compiler",
          status: "missing",
          reason: "missing beside hack",
        },
      ],
    })
  ).toContain("v4.3.0/v4.3.1");
});

test("reclaimReleaseBackups enforces safe completion, age, retention count, and ownership boundaries", async () => {
  const parent = join(root, "backup-retention");
  await mkdir(parent, { recursive: true });
  const binaryPath = join(parent, "bin", "hack");
  const assetsDir = join(parent, "assets");
  await mkdir(assetsDir, { recursive: true });
  const uid = process.getuid?.();

  const makeBackup = async (opts: {
    readonly name: string;
    readonly status?: string;
    readonly createdAt?: string;
    readonly completedAt?: string | null;
    readonly withDisplacedAssets?: boolean;
    readonly withReadOnlyNative?: boolean;
    readonly withExtraFile?: boolean;
    readonly dirMode?: number;
    readonly legacy?: boolean;
  }) => {
    const dir = join(parent, opts.name);
    await mkdir(dir, { mode: 0o700 });
    await chmod(dir, 0o700);
    const info = await lstat(dir);
    await writeFile(join(dir, "hack"), "old hack", { mode: 0o755 });
    if (opts.withDisplacedAssets) {
      await mkdir(join(dir, "assets"), { mode: 0o700 });
      await writeFile(join(dir, "assets", "mutagen"), "keep me");
    }
    if (opts.withReadOnlyNative) {
      await mkdir(join(dir, "new-assets", "native"), {
        recursive: true,
        mode: 0o700,
      });
      await writeFile(
        join(dir, "new-assets", "native", "hack-storage-root-witness"),
        "witness",
        { mode: 0o500 }
      );
    }
    if (opts.withExtraFile) {
      await writeFile(join(dir, "unrecognized.txt"), "do not delete");
    }
    const manifest = opts.legacy
      ? {
          schema: RELEASE_BACKUP_SCHEMA,
          binary: binaryPath,
          assets: assetsDir,
        }
      : {
          schema: RELEASE_BACKUP_SCHEMA,
          status: opts.status ?? "complete",
          createdAt: opts.createdAt ?? "2026-11-01T00:00:00.000Z",
          completedAt:
            opts.completedAt === undefined
              ? "2026-11-01T00:00:10.000Z"
              : opts.completedAt,
          uid,
          device: Number(info.dev),
          inode: Number(info.ino),
          binary: binaryPath,
          assets: assetsDir,
        };
    await writeFile(join(dir, "manifest.json"), JSON.stringify(manifest), {
      mode: 0o600,
    });
    if (opts.dirMode !== undefined) {
      await chmod(dir, opts.dirMode);
    }
    return dir;
  };

  // Two old completed backups (> 7 days) + three young completed backups (< 7 days):
  // keepComplete=2 keeps the newest 2, AND maxCompleteAgeMs=7d keeps the 3rd young one;
  // only the two old completed backups beyond keepComplete are reclaimed (even with 0500).
  const oldComplete1 = await makeBackup({
    name: ".hack-update-backup-CMP001",
    completedAt: "2026-11-01T00:00:00.000Z",
    withReadOnlyNative: true,
  });
  const oldComplete2 = await makeBackup({
    name: ".hack-update-backup-CMP002",
    completedAt: "2026-11-10T00:00:00.000Z",
  });
  const youngComplete1 = await makeBackup({
    name: ".hack-update-backup-CMP003",
    completedAt: "2026-12-08T00:00:00.000Z",
  });
  const youngComplete2 = await makeBackup({
    name: ".hack-update-backup-CMP004",
    completedAt: "2026-12-10T00:00:00.000Z",
  });
  const youngComplete3 = await makeBackup({
    name: ".hack-update-backup-CMP005",
    completedAt: "2026-12-11T00:00:00.000Z",
  });
  // Old staging backup without displaced assets (> 24h): reclaimed.
  const oldStaging = await makeBackup({
    name: ".hack-update-backup-INC001",
    status: "staging",
    createdAt: "2026-12-01T00:00:00.000Z",
    completedAt: null,
  });
  // Old assets-published backup (killed after asset swap, holding old assets/ copy) > 24h: reclaimed.
  const oldAssetsPublished = await makeBackup({
    name: ".hack-update-backup-PUB001",
    status: "assets-published",
    createdAt: "2026-12-01T00:00:00.000Z",
    completedAt: null,
    withDisplacedAssets: true,
  });
  // Fresh staging (< 24h): kept.
  const freshStaging = await makeBackup({
    name: ".hack-update-backup-INC002",
    status: "staging",
    createdAt: "2026-12-12T10:00:00.000Z",
    completedAt: null,
  });
  // Old assets-displaced WITH displaced assets: NEVER reclaimed.
  const displacedIncomplete = await makeBackup({
    name: ".hack-update-backup-INC003",
    status: "assets-displaced",
    createdAt: "2026-11-01T00:00:00.000Z",
    completedAt: null,
    withDisplacedAssets: true,
  });
  // Rollback-uncertain: NEVER reclaimed.
  const uncertain = await makeBackup({
    name: ".hack-update-backup-UNC001",
    status: "rollback-uncertain",
    createdAt: "2026-11-01T00:00:00.000Z",
    completedAt: null,
  });
  // Legacy backup (no status/device/inode): NEVER reclaimed.
  const legacy = await makeBackup({
    name: ".hack-update-backup-LEG001",
    legacy: true,
  });
  // Extra unrecognized file & non-private dir mode: NEVER reclaimed.
  const extra = await makeBackup({
    name: ".hack-update-backup-EXT001",
    completedAt: "2026-10-01T00:00:00.000Z",
    withExtraFile: true,
  });
  const looseMode = await makeBackup({
    name: ".hack-update-backup-MOD001",
    completedAt: "2026-10-01T00:00:00.000Z",
    dirMode: 0o755,
  });

  // Simulate an EBUSY failure on oldComplete2: reclamation must skip it without
  // throwing or blocking cleanup of the other eligible backups.
  const { reclaimed, skipped } = await reclaimReleaseBackups({
    binaryPath,
    assetsDir,
    now: () => new Date("2026-12-12T12:00:00.000Z"),
    keepComplete: 2,
    removeDir: async (dir) => {
      if (dir === oldComplete2) {
        throw new Error("EBUSY: fixture locked backup");
      }
      await rm(dir, { recursive: true });
    },
  });

  expect([...reclaimed].sort()).toEqual(
    [oldComplete1, oldStaging, oldAssetsPublished].sort()
  );
  expect(skipped).toEqual([
    { dir: oldComplete2, reason: "EBUSY: fixture locked backup" },
  ]);

  for (const kept of [
    oldComplete2,
    youngComplete1,
    youngComplete2,
    youngComplete3,
    freshStaging,
    displacedIncomplete,
    uncertain,
    legacy,
    extra,
    looseMode,
  ]) {
    expect(await lstat(kept).catch(() => null)).not.toBeNull();
  }

  // Defense-in-depth: if `assetsDir` is absent, even an aged `assets-published`
  // backup holding `assets/` is never reclaimed.
  await rm(assetsDir, { recursive: true });
  const protectedAssetsPublished = await makeBackup({
    name: ".hack-update-backup-PUB002",
    status: "assets-published",
    createdAt: "2026-11-01T00:00:00.000Z",
    completedAt: null,
    withDisplacedAssets: true,
  });
  const missingAssetsRun = await reclaimReleaseBackups({
    binaryPath,
    assetsDir,
    now: () => new Date("2026-12-12T12:00:00.000Z"),
    keepComplete: 2,
  });
  expect(missingAssetsRun.reclaimed).not.toContain(protectedAssetsPublished);
  expect(
    await lstat(protectedAssetsPublished).catch(() => null)
  ).not.toBeNull();

  // An operator may point the missing directory at the only remaining copy.
  // Refusing that link must not first reclaim the backup it points to.
  const savedAssets = join(protectedAssetsPublished, "assets");
  await symlink(savedAssets, assetsDir);
  const extractedReleaseDir = join(root, "release");
  await mkdir(extractedReleaseDir);
  const retry = {
    binaryPath,
    assetsDir,
    extractedReleaseDir,
    version: "5.0.0",
    now: () => new Date("2026-12-12T12:00:00.000Z"),
  };
  await expect(publishRelease(retry)).rejects.toThrow();
  expect(await readFile(join(savedAssets, "mutagen"), "utf8")).toBe("keep me");
  await reclaimReleaseBackups(retry);
  expect(await readFile(join(savedAssets, "mutagen"), "utf8")).toBe("keep me");

  // A real root can still contain a link to the same copy.
  await rm(assetsDir);
  await mkdir(assetsDir);
  await symlink(savedAssets, join(assetsDir, "custom"));
  await expect(publishRelease(retry)).rejects.toThrow("link or special file");
  expect(await readFile(join(savedAssets, "mutagen"), "utf8")).toBe("keep me");
});

test("recoverDisplacedReleaseAssets restores a single displaced assets dir and refuses ambiguous multiples", async () => {
  const parent = join(root, "displaced-recovery");
  await mkdir(parent, { recursive: true });
  const binaryPath = join(parent, "bin", "hack");
  const assetsDir = join(parent, "assets");
  const uid = process.getuid?.();

  const writeDisplaced = async (
    name: string,
    marker: string,
    status: "assets-displaced" | "assets-published" = "assets-displaced"
  ) => {
    const dir = join(parent, name);
    await mkdir(join(dir, "assets"), { recursive: true, mode: 0o700 });
    await chmod(dir, 0o700);
    await writeFile(join(dir, "assets", "mutagen"), marker);
    const info = await lstat(dir);
    await writeFile(
      join(dir, "manifest.json"),
      JSON.stringify({
        schema: RELEASE_BACKUP_SCHEMA,
        status,
        createdAt: "2026-12-12T12:00:00.000Z",
        completedAt: null,
        uid,
        device: Number(info.dev),
        inode: Number(info.ino),
        binary: binaryPath,
        assets: assetsDir,
      }),
      { mode: 0o600 }
    );
    return dir;
  };

  // A backup already past `assets-published` must never resurrect stale assets
  // if the user later deletes `assetsDir`.
  await writeDisplaced(
    ".hack-update-backup-PUB999",
    "stale-old-assets",
    "assets-published"
  );
  expect(
    await recoverDisplacedReleaseAssets({ binaryPath, assetsDir })
  ).toEqual({ recovered: false, backupDir: null });
  expect(await lstat(assetsDir).catch(() => null)).toBeNull();

  // Single `assets-displaced` backup restores user assets when assetsDir is absent.
  const single = await writeDisplaced(
    ".hack-update-backup-REC001",
    "recovered-mutagen"
  );
  const first = await recoverDisplacedReleaseAssets({ binaryPath, assetsDir });
  expect(first).toEqual({ recovered: true, backupDir: single });
  expect(await readFile(join(assetsDir, "mutagen"), "utf8")).toBe(
    "recovered-mutagen"
  );

  // Two displaced backups while assetsDir is absent fail closed.
  await rm(assetsDir, { recursive: true });
  await writeDisplaced(".hack-update-backup-AMB001", "one");
  await writeDisplaced(".hack-update-backup-AMB002", "two");
  await expect(
    recoverDisplacedReleaseAssets({ binaryPath, assetsDir })
  ).rejects.toThrow(
    "Multiple interrupted update backups hold displaced assets"
  );
  expect(await lstat(assetsDir).catch(() => null)).toBeNull();
});

test("hack update --help states backup location, retention count/age, safety limits, and refusals", async () => {
  const help = await capturedRun(["update", "--help"]);
  expect(help.exitCode).toBe(0);
  const text = help.stdout;
  expect(text).toContain(".hack-update-backup-*");
  expect(text).toContain("~/.hack/");
  expect(text).toContain("HACK_ASSETS_DIR");
  expect(text).toContain("2 newest completed backups");
  expect(text).toContain("7 days");
  expect(text).toContain("24 hours");
  expect(text).toContain("legacy backups");
  expect(text).toContain("rollback-uncertain");
  expect(text).toContain("assets-displaced");
  expect(text).toContain("Homebrew");
  expect(text).toContain("symlinks");
  expect(text).toContain("local-dev wrappers");
  expect(text).toContain("hack-next");
  expect(text).toContain("Refuses downgrades via");
  expect(text).toContain("--tag");
  expect(text).toContain("SHA-256 digests");
  expect(text).toContain("non-regular installation targets");
  expect(text).toContain("symlinks and special files");
  expect(text).toContain("parent must be writable for backups");
});
