import { afterEach, beforeEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runDesktopCommand } from "../src/commands/desktop.ts";
import {
  DESKTOP_SUMS_ASSET,
  detectDesktopInstall,
  downloadAndInstallDesktop,
  macMenuBarPathForApp,
  parseDesktopSums,
  parseXmlPlistString,
  resolveDesktopReleaseSpec,
} from "../src/lib/desktop-install.ts";
import type { ReleaseFetch } from "../src/lib/release-transfer.ts";

let root: string;

beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), "hack-desktop-test-"));
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function createFakeMacApp(opts: {
  readonly appDir: string;
  readonly version: string;
  readonly withMenuBar: boolean;
}): Promise<void> {
  const macosDir = join(opts.appDir, "Contents", "MacOS");
  await mkdir(macosDir, { recursive: true });
  await writeFile(join(macosDir, "hack-desktop"), "#!/bin/sh\nexit 0\n");
  await chmod(join(macosDir, "hack-desktop"), 0o755);
  await writeFile(
    join(opts.appDir, "Contents", "Info.plist"),
    `<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleShortVersionString</key><string>${opts.version.split("-")[0]}</string>
  <key>HackReleaseVersion</key><string>${opts.version}</string>
</dict></plist>\n`
  );
  if (opts.withMenuBar) {
    const mbDir = join(macMenuBarPathForApp(opts.appDir), "Contents", "MacOS");
    await mkdir(mbDir, { recursive: true });
    await writeFile(join(mbDir, "hack-menubar"), "#!/bin/sh\nexit 0\n");
    await chmod(join(mbDir, "hack-menubar"), 0o755);
  }
}

function sha256Hex(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

function makeResponse(bytes: Uint8Array): Response {
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(bytes);
      controller.close();
    },
  });
  return new Response(body, {
    status: 200,
    headers: { "content-length": String(bytes.byteLength) },
  });
}

test("detectDesktopInstall finds macOS Hack Desktop bundle, version, and embedded menu bar helper", async () => {
  const appPath = join(root, "Applications", "Hack Desktop.app");
  await createFakeMacApp({
    appDir: appPath,
    version: "5.0.0-next.35",
    withMenuBar: true,
  });

  const info = await detectDesktopInstall({
    platform: "darwin",
    arch: "arm64",
    home: root,
    searchPaths: [appPath],
  });

  expect(info).toEqual({
    installed: true,
    version: "5.0.0-next.35",
    path: appPath,
    platform: "darwin",
    arch: "arm64",
    menubar: {
      supported: true,
      installed: true,
      path: macMenuBarPathForApp(appPath),
    },
  });
});

test("detectDesktopInstall reports menubar missing on older macOS bundles", async () => {
  const appPath = join(root, "Applications", "Hack Desktop.app");
  await createFakeMacApp({
    appDir: appPath,
    version: "5.0.0-next.30",
    withMenuBar: false,
  });

  const info = await detectDesktopInstall({
    platform: "darwin",
    arch: "arm64",
    home: root,
    searchPaths: [appPath],
  });

  expect(info.installed).toBe(true);
  expect(info.version).toBe("5.0.0-next.30");
  expect(info.menubar).toEqual({
    supported: true,
    installed: false,
    path: null,
  });
});

test("detectDesktopInstall prefers newer or menubar-equipped user bundle over stale system bundle", async () => {
  const systemApp = join(root, "SystemApplications", "Hack Desktop.app");
  const userApp = join(root, "Applications", "Hack Desktop.app");

  await createFakeMacApp({
    appDir: systemApp,
    version: "5.0.0-next.30",
    withMenuBar: false,
  });
  await createFakeMacApp({
    appDir: userApp,
    version: "5.0.0-next.35",
    withMenuBar: true,
  });

  const infoNewerUser = await detectDesktopInstall({
    platform: "darwin",
    arch: "arm64",
    home: root,
    searchPaths: [systemApp, userApp],
  });
  expect(infoNewerUser.path).toBe(userApp);
  expect(infoNewerUser.version).toBe("5.0.0-next.35");
  expect(infoNewerUser.menubar.installed).toBe(true);
  expect(infoNewerUser.menubar.path).toBe(macMenuBarPathForApp(userApp));

  // Same version, only user bundle includes embedded menu bar helper.
  await createFakeMacApp({
    appDir: systemApp,
    version: "5.0.0-next.35",
    withMenuBar: false,
  });
  const infoEqualVersion = await detectDesktopInstall({
    platform: "darwin",
    arch: "arm64",
    home: root,
    searchPaths: [systemApp, userApp],
  });
  expect(infoEqualVersion.path).toBe(userApp);
  expect(infoEqualVersion.menubar.installed).toBe(true);

  // Newer system bundle wins over older user bundle.
  await createFakeMacApp({
    appDir: systemApp,
    version: "5.0.0",
    withMenuBar: true,
  });
  const infoNewerSystem = await detectDesktopInstall({
    platform: "darwin",
    arch: "arm64",
    home: root,
    searchPaths: [userApp, systemApp],
  });
  expect(infoNewerSystem.path).toBe(systemApp);
  expect(infoNewerSystem.version).toBe("5.0.0");
});

test("detectDesktopInstall finds Linux binary and sidecar version with menubar unsupported", async () => {
  const binPath = join(root, ".local", "bin", "hack-desktop");
  const metaDir = join(root, ".local", "share", "hack-desktop");
  await mkdir(join(root, ".local", "bin"), { recursive: true });
  await mkdir(metaDir, { recursive: true });
  await writeFile(binPath, "#!/bin/sh\nexit 0\n");
  await chmod(binPath, 0o755);
  await writeFile(join(metaDir, "version"), "5.0.0\n");

  const info = await detectDesktopInstall({
    platform: "linux",
    arch: "x64",
    home: root,
    searchPaths: [binPath],
  });

  expect(info).toEqual({
    installed: true,
    version: "5.0.0",
    path: binPath,
    platform: "linux",
    arch: "x86_64",
    menubar: {
      supported: false,
      installed: false,
      path: null,
    },
  });
});

test("parseDesktopSums validates manifest lines and rejects malformed or duplicate entries", () => {
  const goodDigest = "a".repeat(64);
  const parsed = parseDesktopSums(
    `${goodDigest}  hack-desktop-5.0.0-darwin-arm64.zip\n`
  );
  expect(parsed.get("hack-desktop-5.0.0-darwin-arm64.zip")).toBe(goodDigest);

  expect(() => parseDesktopSums("not-a-valid-line\n")).toThrow(
    /Malformed entry/
  );
  expect(() =>
    parseDesktopSums(
      `${goodDigest}  hack-desktop-5.0.0-darwin-arm64.zip\n${goodDigest}  hack-desktop-5.0.0-darwin-arm64.zip\n`
    )
  ).toThrow(/Duplicate entry/);
});

test("resolveDesktopReleaseSpec and parseXmlPlistString match release asset naming", () => {
  const macSpec = resolveDesktopReleaseSpec({
    version: "5.0.0-next.35",
    platform: "darwin",
    arch: "arm64",
  });
  expect(macSpec?.assetName).toBe(
    "hack-desktop-5.0.0-next.35-darwin-arm64.zip"
  );
  expect(macSpec?.sumsUrl).toBe(
    `https://github.com/hack-dance/hack/releases/download/v5.0.0-next.35/${DESKTOP_SUMS_ASSET}`
  );

  const linuxSpec = resolveDesktopReleaseSpec({
    version: "5.0.0",
    platform: "linux",
    arch: "x64",
  });
  expect(linuxSpec?.assetName).toBe("hack-desktop-5.0.0-linux-x86_64.tar.gz");

  expect(
    parseXmlPlistString(
      "<key>HackReleaseVersion</key><string>5.0.0-next.35</string>",
      "HackReleaseVersion"
    )
  ).toBe("5.0.0-next.35");
});

test("downloadAndInstallDesktop verifies SHA256SUMS-desktop and installs Linux tarball", async () => {
  const stageDir = join(root, "stage");
  const binStageDir = join(stageDir, "bin");
  await mkdir(binStageDir, { recursive: true });
  await writeFile(join(binStageDir, "hack-desktop"), "#!/bin/sh\necho ok\n");
  await chmod(join(binStageDir, "hack-desktop"), 0o755);

  const tarballPath = join(root, "hack-desktop-5.0.0-linux-arm64.tar.gz");
  const tarProc = Bun.spawnSync(
    ["tar", "-czf", tarballPath, "-C", stageDir, "bin"],
    { stdout: "pipe", stderr: "pipe", timeout: 30_000 }
  );
  expect(tarProc.exitCode).toBe(0);

  const tarballBytes = new Uint8Array(await readFile(tarballPath));
  const digest = sha256Hex(tarballBytes);
  const sumsBytes = new TextEncoder().encode(
    `${digest}  hack-desktop-5.0.0-linux-arm64.tar.gz\n`
  );

  const fakeFetch: ReleaseFetch = async (url) => {
    if (url.endsWith(`/${DESKTOP_SUMS_ASSET}`)) {
      return makeResponse(sumsBytes);
    }
    if (url.endsWith("/hack-desktop-5.0.0-linux-arm64.tar.gz")) {
      return makeResponse(tarballBytes);
    }
    return new Response("not found", { status: 404 });
  };

  const installDir = join(root, "installed-bin");
  const result = await downloadAndInstallDesktop({
    version: "5.0.0",
    platform: "linux",
    arch: "arm64",
    home: root,
    installDir,
    request: fakeFetch,
  });

  expect(result.path).toBe(join(installDir, "hack-desktop"));
  expect(result.sha256).toBe(digest);
  expect(result.version).toBe("5.0.0");
  expect(await readFile(result.path, "utf8")).toBe("#!/bin/sh\necho ok\n");
  expect(
    (
      await readFile(
        join(root, ".local", "share", "hack-desktop", "version"),
        "utf8"
      )
    ).trim()
  ).toBe("5.0.0");
});

test("downloadAndInstallDesktop rejects unsafe Linux tarball layouts and relative HOME", async () => {
  const stageDir = join(root, "bad-stage");
  await mkdir(stageDir, { recursive: true });
  await writeFile(join(stageDir, "hack-desktop"), "#!/bin/sh\necho bad\n");
  await chmod(join(stageDir, "hack-desktop"), 0o755);

  // Unexpected top-level file outside bin/ and share/ must be rejected before extraction.
  const badTarballPath = join(root, "hack-desktop-5.0.0-linux-arm64.tar.gz");
  const tarProc = Bun.spawnSync(
    ["tar", "-czf", badTarballPath, "-C", stageDir, "hack-desktop"],
    { stdout: "pipe", stderr: "pipe", timeout: 30_000 }
  );
  expect(tarProc.exitCode).toBe(0);

  const badBytes = new Uint8Array(await readFile(badTarballPath));
  const badDigest = sha256Hex(badBytes);
  const badSums = new TextEncoder().encode(
    `${badDigest}  hack-desktop-5.0.0-linux-arm64.tar.gz\n`
  );

  const badFetch: ReleaseFetch = async (url) =>
    url.endsWith(`/${DESKTOP_SUMS_ASSET}`)
      ? makeResponse(badSums)
      : makeResponse(badBytes);

  await expect(
    downloadAndInstallDesktop({
      version: "5.0.0",
      platform: "linux",
      arch: "arm64",
      home: root,
      installDir: join(root, "never-installed"),
      request: badFetch,
    })
  ).rejects.toThrow(/Unsafe release archive layout/);

  // Empty HOME without explicit installDir must fail rather than installing relative to cwd.
  const goodStage = join(root, "good-stage");
  await mkdir(join(goodStage, "bin"), { recursive: true });
  await writeFile(
    join(goodStage, "bin", "hack-desktop"),
    "#!/bin/sh\necho ok\n"
  );
  const goodTarballPath = join(root, "good.tar.gz");
  expect(
    Bun.spawnSync(["tar", "-czf", goodTarballPath, "-C", goodStage, "bin"], {
      stdout: "pipe",
      stderr: "pipe",
      timeout: 30_000,
    }).exitCode
  ).toBe(0);
  const goodBytes = new Uint8Array(await readFile(goodTarballPath));
  const goodSums = new TextEncoder().encode(
    `${sha256Hex(goodBytes)}  hack-desktop-5.0.0-linux-arm64.tar.gz\n`
  );
  const goodFetch: ReleaseFetch = async (url) =>
    url.endsWith(`/${DESKTOP_SUMS_ASSET}`)
      ? makeResponse(goodSums)
      : makeResponse(goodBytes);

  await expect(
    downloadAndInstallDesktop({
      version: "5.0.0",
      platform: "linux",
      arch: "arm64",
      home: "",
      request: goodFetch,
    })
  ).rejects.toThrow(/HOME must be set to an absolute path/);
});

test("downloadAndInstallDesktop refuses installation on SHA-256 mismatch", async () => {
  const fakeArchive = new TextEncoder().encode("tampered payload");
  const wrongDigest = "0".repeat(64);
  const sumsBytes = new TextEncoder().encode(
    `${wrongDigest}  hack-desktop-5.0.0-linux-arm64.tar.gz\n`
  );

  const fakeFetch: ReleaseFetch = async (url) => {
    if (url.endsWith(`/${DESKTOP_SUMS_ASSET}`)) {
      return makeResponse(sumsBytes);
    }
    return makeResponse(fakeArchive);
  };

  const installDir = join(root, "never-written");
  await expect(
    downloadAndInstallDesktop({
      version: "5.0.0",
      platform: "linux",
      arch: "arm64",
      home: root,
      installDir,
      request: fakeFetch,
    })
  ).rejects.toThrow(/checksum mismatch/i);
});

test("runDesktopCommand never installs silently when non-interactive or declined", async () => {
  let installCalls = 0;
  const stderrLines: string[] = [];

  const nonInteractiveExit = await runDesktopCommand({
    cliVersion: "5.0.0-next.35",
    menubar: false,
    json: false,
    deps: {
      platform: "darwin",
      arch: "arm64",
      detect: async () => ({
        installed: false,
        version: null,
        path: null,
        platform: "darwin",
        arch: "arm64",
        menubar: { supported: true, installed: false, path: null },
      }),
      canPrompt: () => false,
      downloadAndInstall: async () => {
        installCalls += 1;
        throw new Error("should not run");
      },
      stderr: (line) => stderrLines.push(line),
    },
  });

  expect(nonInteractiveExit).toBe(1);
  expect(installCalls).toBe(0);
  expect(stderrLines.join("\n")).toContain("SHA256SUMS-desktop");
  expect(stderrLines.join("\n")).toContain(
    "https://hack.foo/docs/v5/guides/install-desktop"
  );

  const declinedExit = await runDesktopCommand({
    cliVersion: "5.0.0-next.35",
    menubar: false,
    json: false,
    deps: {
      platform: "darwin",
      arch: "arm64",
      detect: async () => ({
        installed: false,
        version: null,
        path: null,
        platform: "darwin",
        arch: "arm64",
        menubar: { supported: true, installed: false, path: null },
      }),
      canPrompt: () => true,
      promptConfirm: async () => false,
      downloadAndInstall: async () => {
        installCalls += 1;
        throw new Error("should not run");
      },
      stderr: (line) => stderrLines.push(line),
    },
  });

  expect(declinedExit).toBe(1);
  expect(installCalls).toBe(0);
});

test("runDesktopCommand installs after explicit confirmation and launches requested target", async () => {
  const launched: string[] = [];
  const stdoutLines: string[] = [];
  const stderrLines: string[] = [];

  const code = await runDesktopCommand({
    cliVersion: "5.0.0-next.35",
    menubar: true,
    json: false,
    deps: {
      platform: "darwin",
      arch: "arm64",
      detect: async () => ({
        installed: false,
        version: null,
        path: null,
        platform: "darwin",
        arch: "arm64",
        menubar: { supported: true, installed: false, path: null },
      }),
      canPrompt: () => true,
      promptConfirm: async () => true,
      downloadAndInstall: async ({ version }) => ({
        path: "/Applications/Hack Desktop.app",
        version,
        sha256: "b".repeat(64),
        assetName: `hack-desktop-${version}-darwin-arm64.zip`,
        menubarPath:
          "/Applications/Hack Desktop.app/Contents/Library/LoginItems/HackMenuBar.app",
      }),
      launchMenuBar: ({ path }) => {
        launched.push(path);
        return { ok: true, path };
      },
      stdout: (line) => stdoutLines.push(line),
      stderr: (line) => stderrLines.push(line),
    },
  });

  expect(code).toBe(0);
  expect(launched).toEqual([
    "/Applications/Hack Desktop.app/Contents/Library/LoginItems/HackMenuBar.app",
  ]);
  expect(stdoutLines.join("\n")).toContain("Started Hack Menu Bar");
});

test("runDesktopCommand reports macOS-only error for --menubar on Linux", async () => {
  const stderrLines: string[] = [];
  const code = await runDesktopCommand({
    cliVersion: "5.0.0",
    menubar: true,
    json: false,
    deps: {
      platform: "linux",
      arch: "x64",
      detect: async () => ({
        installed: true,
        version: "5.0.0",
        path: "/usr/local/bin/hack-desktop",
        platform: "linux",
        arch: "x86_64",
        menubar: { supported: false, installed: false, path: null },
      }),
      stderr: (line) => stderrLines.push(line),
    },
  });

  expect(code).toBe(1);
  expect(stderrLines.join("\n")).toContain("macOS-only");
});
