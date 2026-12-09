import { constants as fsConstants } from "node:fs";
import {
  access,
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rename,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { type ReleaseFetch, transferRelease } from "./release-transfer.ts";

export const DESKTOP_RELEASE_REPO = "hack-dance/hack";
export const DESKTOP_SUMS_ASSET = "SHA256SUMS-desktop";

const VERSION_PATTERN = /^\d+\.\d+\.\d+(?:-next\.\d+)?$/;
const SUMS_LINE_PATTERN = /^([a-f0-9]{64}) {2}([^\s/]+)$/;
const LINE_SPLIT_PATTERN = /\r?\n/;
const REGEX_ESCAPE_PATTERN = /[.*+?^${}()|[\]\\]/g;

export type DesktopPlatform = "darwin" | "linux" | "unsupported";
export type DesktopArch = "arm64" | "x86_64" | "unsupported";

export type DesktopMenuBarInfo = {
  readonly supported: boolean;
  readonly installed: boolean;
  readonly path: string | null;
};

export type DesktopInstallInfo = {
  readonly installed: boolean;
  readonly version: string | null;
  readonly path: string | null;
  readonly platform: string;
  readonly arch: string;
  readonly menubar: DesktopMenuBarInfo;
};

export type DesktopReleaseSpec = {
  readonly version: string;
  readonly tag: string;
  readonly platform: "darwin" | "linux";
  readonly arch: "arm64" | "x86_64";
  readonly assetName: string;
  readonly assetUrl: string;
  readonly sumsAssetName: string;
  readonly sumsUrl: string;
  readonly releasePageUrl: string;
};

export type DetectDesktopOptions = {
  readonly platform?: NodeJS.Platform;
  readonly arch?: string;
  readonly home?: string;
  readonly pathEnv?: string;
  readonly searchPaths?: readonly string[];
};

export type InstallDesktopResult = {
  readonly path: string;
  readonly version: string;
  readonly sha256: string;
  readonly assetName: string;
  readonly menubarPath: string | null;
};

export type LaunchResult =
  | { readonly ok: true; readonly path: string }
  | { readonly ok: false; readonly message: string };

export function normalizeDesktopPlatform(
  platform: NodeJS.Platform = process.platform
): DesktopPlatform {
  if (platform === "darwin") {
    return "darwin";
  }
  if (platform === "linux") {
    return "linux";
  }
  return "unsupported";
}

export function normalizeDesktopArch(arch: string = process.arch): DesktopArch {
  if (arch === "arm64") {
    return "arm64";
  }
  if (arch === "x64" || arch === "x86_64") {
    return "x86_64";
  }
  return "unsupported";
}

export function resolveDesktopReleaseSpec(opts: {
  readonly version: string;
  readonly platform?: NodeJS.Platform;
  readonly arch?: string;
}): DesktopReleaseSpec | null {
  if (!VERSION_PATTERN.test(opts.version)) {
    return null;
  }
  const platform = normalizeDesktopPlatform(opts.platform);
  const arch = normalizeDesktopArch(opts.arch);
  if (platform === "unsupported" || arch === "unsupported") {
    return null;
  }
  const tag = `v${opts.version}`;
  const ext = platform === "darwin" ? "zip" : "tar.gz";
  const assetName = `hack-desktop-${opts.version}-${platform}-${arch}.${ext}`;
  const baseUrl = `https://github.com/${DESKTOP_RELEASE_REPO}/releases/download/${tag}`;
  return {
    version: opts.version,
    tag,
    platform,
    arch,
    assetName,
    assetUrl: `${baseUrl}/${assetName}`,
    sumsAssetName: DESKTOP_SUMS_ASSET,
    sumsUrl: `${baseUrl}/${DESKTOP_SUMS_ASSET}`,
    releasePageUrl: `https://github.com/${DESKTOP_RELEASE_REPO}/releases/tag/${tag}`,
  };
}

/**
 * Parse a `SHA256SUMS-desktop` manifest (`<64-hex>  <filename>` per line).
 * Rejects malformed lines and duplicate asset entries.
 */
export function parseDesktopSums(text: string): ReadonlyMap<string, string> {
  const sums = new Map<string, string>();
  const lines = text.split(LINE_SPLIT_PATTERN);
  for (const rawLine of lines) {
    if (rawLine.trim().length === 0) {
      continue;
    }
    const match = SUMS_LINE_PATTERN.exec(rawLine);
    if (!match) {
      throw new Error(
        `Malformed entry in ${DESKTOP_SUMS_ASSET}; refusing to install.`
      );
    }
    const digest = match[1];
    const filename = match[2];
    if (!(digest && filename)) {
      throw new Error(
        `Malformed entry in ${DESKTOP_SUMS_ASSET}; refusing to install.`
      );
    }
    if (sums.has(filename)) {
      throw new Error(
        `Duplicate entry for ${filename} in ${DESKTOP_SUMS_ASSET}; refusing to install.`
      );
    }
    sums.set(filename, digest);
  }
  return sums;
}

/**
 * Extract a string value for `key` from an XML Info.plist without spawning a subprocess.
 */
export function parseXmlPlistString(
  plistText: string,
  key: string
): string | null {
  const escapedKey = key.replace(REGEX_ESCAPE_PATTERN, "\\$&");
  const pattern = new RegExp(
    `<key>\\s*${escapedKey}\\s*</key>\\s*<string>([^<]*)</string>`
  );
  const match = pattern.exec(plistText);
  const value = match?.[1]?.trim();
  return value && value.length > 0 ? value : null;
}

async function pathExists(targetPath: string): Promise<boolean> {
  try {
    await access(targetPath);
    return true;
  } catch {
    return false;
  }
}

async function isExecutableFile(targetPath: string): Promise<boolean> {
  try {
    await access(targetPath, fsConstants.X_OK);
    const stat = await lstat(targetPath);
    return stat.isFile() || stat.isSymbolicLink();
  } catch {
    return false;
  }
}

async function readMacAppVersion(appPath: string): Promise<string | null> {
  const plistPath = join(appPath, "Contents", "Info.plist");
  try {
    const raw = await readFile(plistPath);
    // XML plist fast-path (works cross-platform and avoids spawning plutil).
    if (!raw.subarray(0, 6).equals(Buffer.from("bplist"))) {
      const text = raw.toString("utf8");
      return (
        parseXmlPlistString(text, "HackReleaseVersion") ??
        parseXmlPlistString(text, "CFBundleShortVersionString")
      );
    }
    if (process.platform === "darwin") {
      for (const key of ["HackReleaseVersion", "CFBundleShortVersionString"]) {
        const proc = Bun.spawnSync(
          ["plutil", "-extract", key, "raw", plistPath],
          { stdout: "pipe", stderr: "ignore" }
        );
        if (proc.exitCode === 0) {
          const out = proc.stdout.toString().trim();
          if (out.length > 0) {
            return out;
          }
        }
      }
    }
  } catch {
    // Missing or unreadable plist.
  }
  return null;
}

async function readLinuxInstalledVersion(opts: {
  readonly home: string;
  readonly binaryPath: string;
}): Promise<string | null> {
  const versionFile = join(
    opts.home,
    ".local",
    "share",
    "hack-desktop",
    "version"
  );
  try {
    const content = (await readFile(versionFile, "utf8")).trim();
    if (content.length > 0) {
      return content;
    }
  } catch {
    // No sidecar version file.
  }

  // If installed via the Debian package under /usr/bin/hack-desktop, check dpkg status cleanly without spawning.
  if (opts.binaryPath === "/usr/bin/hack-desktop") {
    try {
      const status = await readFile("/var/lib/dpkg/status", "utf8");
      const block = status
        .split("\n\n")
        .find((entry) => entry.includes("Package: hack-desktop\n"));
      const versionLine = block
        ?.split("\n")
        .find((line) => line.startsWith("Version:"));
      const value = versionLine?.slice("Version:".length).trim();
      if (value && value.length > 0) {
        return value;
      }
    } catch {
      // Not a dpkg-managed system.
    }
  }
  return null;
}

export function macMenuBarPathForApp(appPath: string): string {
  return join(appPath, "Contents", "Library", "LoginItems", "HackMenuBar.app");
}

async function detectDarwinInstall(opts: {
  readonly rawPlatform: NodeJS.Platform;
  readonly arch: DesktopArch;
  readonly home: string;
  readonly searchPaths?: readonly string[];
}): Promise<DesktopInstallInfo> {
  const candidates =
    opts.searchPaths ??
    [
      "/Applications/Hack Desktop.app",
      opts.home ? join(opts.home, "Applications", "Hack Desktop.app") : "",
    ].filter((p) => p.length > 0);

  for (const appPath of candidates) {
    const execPath = join(appPath, "Contents", "MacOS", "hack-desktop");
    const plistPath = join(appPath, "Contents", "Info.plist");
    if ((await pathExists(execPath)) || (await pathExists(plistPath))) {
      const version = await readMacAppVersion(appPath);
      const menuBarApp = macMenuBarPathForApp(appPath);
      const menuBarExec = join(menuBarApp, "Contents", "MacOS", "hack-menubar");
      const menuBarInstalled = await pathExists(menuBarExec);
      return {
        installed: true,
        version,
        path: appPath,
        platform: opts.rawPlatform,
        arch: opts.arch,
        menubar: {
          supported: true,
          installed: menuBarInstalled,
          path: menuBarInstalled ? menuBarApp : null,
        },
      };
    }
  }

  return {
    installed: false,
    version: null,
    path: null,
    platform: opts.rawPlatform,
    arch: opts.arch,
    menubar: { supported: true, installed: false, path: null },
  };
}

async function detectLinuxInstall(opts: {
  readonly rawPlatform: NodeJS.Platform;
  readonly arch: DesktopArch;
  readonly home: string;
  readonly pathEnv?: string;
  readonly searchPaths?: readonly string[];
}): Promise<DesktopInstallInfo> {
  const pathDirs = (opts.pathEnv ?? process.env.PATH ?? "")
    .split(":")
    .filter((dir) => dir.startsWith("/"));
  const candidates =
    opts.searchPaths ??
    Array.from(
      new Set(
        [
          opts.home ? join(opts.home, ".local", "bin", "hack-desktop") : "",
          "/usr/local/bin/hack-desktop",
          "/usr/bin/hack-desktop",
          ...pathDirs.map((dir) => join(dir, "hack-desktop")),
        ].filter((p) => p.length > 0)
      )
    );

  for (const candidate of candidates) {
    if (await isExecutableFile(candidate)) {
      const version = await readLinuxInstalledVersion({
        home: opts.home,
        binaryPath: candidate,
      });
      return {
        installed: true,
        version,
        path: candidate,
        platform: opts.rawPlatform,
        arch: opts.arch,
        menubar: { supported: false, installed: false, path: null },
      };
    }
  }

  return {
    installed: false,
    version: null,
    path: null,
    platform: opts.rawPlatform,
    arch: opts.arch,
    menubar: { supported: false, installed: false, path: null },
  };
}

export async function detectDesktopInstall(
  opts: DetectDesktopOptions = {}
): Promise<DesktopInstallInfo> {
  const rawPlatform = opts.platform ?? process.platform;
  const rawArch = opts.arch ?? process.arch;
  const platform = normalizeDesktopPlatform(rawPlatform);
  const arch = normalizeDesktopArch(rawArch);
  const home = opts.home ?? process.env.HOME ?? "";

  if (platform === "darwin") {
    return await detectDarwinInstall({
      rawPlatform,
      arch,
      home,
      searchPaths: opts.searchPaths,
    });
  }
  if (platform === "linux") {
    return await detectLinuxInstall({
      rawPlatform,
      arch,
      home,
      pathEnv: opts.pathEnv,
      searchPaths: opts.searchPaths,
    });
  }
  return {
    installed: false,
    version: null,
    path: null,
    platform: rawPlatform,
    arch,
    menubar: { supported: false, installed: false, path: null },
  };
}

async function isDirectoryWritable(dir: string): Promise<boolean> {
  try {
    await access(dir, fsConstants.W_OK);
    return true;
  } catch {
    return false;
  }
}

async function findFileRecursive(
  dir: string,
  targetName: string,
  maxDepth = 4
): Promise<string | null> {
  if (maxDepth < 0) {
    return null;
  }
  const entries = await readdir(dir, { withFileTypes: true });
  for (const entry of entries) {
    const fullPath = join(dir, entry.name);
    if (entry.isFile() && entry.name === targetName) {
      return fullPath;
    }
    if (entry.isDirectory()) {
      const nested = await findFileRecursive(
        fullPath,
        targetName,
        maxDepth - 1
      );
      if (nested) {
        return nested;
      }
    }
  }
  return null;
}

async function installDarwinArchive(opts: {
  readonly spec: DesktopReleaseSpec;
  readonly archivePath: string;
  readonly extractDir: string;
  readonly expectedSha256: string;
  readonly home: string;
  readonly installDir?: string;
  readonly onProgress?: (message: string) => void;
}): Promise<InstallDesktopResult> {
  opts.onProgress?.("Extracting verified Hack Desktop bundle...");
  const extractProc = Bun.spawnSync(
    ["ditto", "-x", "-k", opts.archivePath, opts.extractDir],
    { stdout: "pipe", stderr: "pipe" }
  );
  if (extractProc.exitCode !== 0) {
    const stderr = extractProc.stderr.toString().trim();
    throw new Error(
      `Failed to extract ${opts.spec.assetName}: ${stderr || `exit ${extractProc.exitCode}`}`
    );
  }

  const extractedApp = join(opts.extractDir, "Hack Desktop.app");
  const extractedExec = join(extractedApp, "Contents", "MacOS", "hack-desktop");
  if (!(await pathExists(extractedExec))) {
    throw new Error(
      `Downloaded archive ${opts.spec.assetName} did not contain Hack Desktop.app; installation unchanged.`
    );
  }

  const targetDir =
    opts.installDir ??
    ((await isDirectoryWritable("/Applications"))
      ? "/Applications"
      : join(opts.home, "Applications"));
  await mkdir(targetDir, { recursive: true });
  const destApp = join(targetDir, "Hack Desktop.app");
  const stamp = Date.now();
  const stagingApp = join(targetDir, `.Hack Desktop.app.staging-${stamp}`);
  const backupApp = join(targetDir, `.Hack Desktop.app.backup-${stamp}`);

  const copyProc = Bun.spawnSync(["ditto", extractedApp, stagingApp], {
    stdout: "pipe",
    stderr: "pipe",
  });
  if (copyProc.exitCode !== 0) {
    await rm(stagingApp, { recursive: true, force: true });
    throw new Error(
      `Failed to stage Hack Desktop.app into ${targetDir}: ${copyProc.stderr.toString().trim()}`
    );
  }

  const hadExisting = await pathExists(destApp);
  try {
    if (hadExisting) {
      await rename(destApp, backupApp);
    }
    await rename(stagingApp, destApp);
    if (hadExisting) {
      await rm(backupApp, { recursive: true, force: true });
    }
  } catch (error) {
    await rm(stagingApp, { recursive: true, force: true });
    if (
      hadExisting &&
      (await pathExists(backupApp)) &&
      !(await pathExists(destApp))
    ) {
      await rename(backupApp, destApp).catch(() => undefined);
    }
    throw error;
  }

  const menuBarApp = macMenuBarPathForApp(destApp);
  const hasMenuBar = await pathExists(
    join(menuBarApp, "Contents", "MacOS", "hack-menubar")
  );
  return {
    path: destApp,
    version: opts.spec.version,
    sha256: opts.expectedSha256,
    assetName: opts.spec.assetName,
    menubarPath: hasMenuBar ? menuBarApp : null,
  };
}

async function installLinuxArchive(opts: {
  readonly spec: DesktopReleaseSpec;
  readonly archivePath: string;
  readonly extractDir: string;
  readonly expectedSha256: string;
  readonly home: string;
  readonly installDir?: string;
  readonly onProgress?: (message: string) => void;
}): Promise<InstallDesktopResult> {
  opts.onProgress?.("Extracting verified Hack Desktop archive...");
  const tarProc = Bun.spawnSync(
    ["tar", "-xzf", opts.archivePath, "-C", opts.extractDir, "--no-same-owner"],
    { stdout: "pipe", stderr: "pipe" }
  );
  if (tarProc.exitCode !== 0) {
    const stderr = tarProc.stderr.toString().trim();
    throw new Error(
      `Failed to extract ${opts.spec.assetName}: ${stderr || `exit ${tarProc.exitCode}`}`
    );
  }

  const extractedBin = await findFileRecursive(opts.extractDir, "hack-desktop");
  if (!extractedBin) {
    throw new Error(
      `Downloaded archive ${opts.spec.assetName} did not contain hack-desktop; installation unchanged.`
    );
  }

  const binDir = opts.installDir ?? join(opts.home, ".local", "bin");
  await mkdir(binDir, { recursive: true });
  const destBin = join(binDir, "hack-desktop");
  const stagingBin = join(binDir, `.hack-desktop.staging-${Date.now()}`);
  const content = await readFile(extractedBin);
  await writeFile(stagingBin, content, { mode: 0o755 });
  await chmod(stagingBin, 0o755);
  await rename(stagingBin, destBin);

  if (opts.home) {
    const metaDir = join(opts.home, ".local", "share", "hack-desktop");
    await mkdir(metaDir, { recursive: true });
    await writeFile(join(metaDir, "version"), `${opts.spec.version}\n`, "utf8");
  }

  return {
    path: destBin,
    version: opts.spec.version,
    sha256: opts.expectedSha256,
    assetName: opts.spec.assetName,
    menubarPath: null,
  };
}

/**
 * Download the Hack Desktop release matching `version`, strictly verify its SHA-256
 * against `SHA256SUMS-desktop`, and install it to the platform's standard location.
 * Callers MUST obtain explicit user confirmation before invoking this function.
 */
export async function downloadAndInstallDesktop(opts: {
  readonly version: string;
  readonly platform?: NodeJS.Platform;
  readonly arch?: string;
  readonly home?: string;
  readonly installDir?: string;
  readonly request?: ReleaseFetch;
  readonly onProgress?: (message: string) => void;
}): Promise<InstallDesktopResult> {
  const spec = resolveDesktopReleaseSpec({
    version: opts.version,
    platform: opts.platform,
    arch: opts.arch,
  });
  if (!spec) {
    throw new Error(
      `No Hack Desktop release available for version ${opts.version} on ${opts.platform ?? process.platform}/${opts.arch ?? process.arch}.`
    );
  }

  const workDir = await mkdtemp(join(tmpdir(), "hack-desktop-install-"));
  await chmod(workDir, 0o700);
  try {
    const sumsPath = join(workDir, spec.sumsAssetName);
    opts.onProgress?.(`Downloading ${spec.sumsAssetName} (${spec.tag})...`);
    await transferRelease({
      url: spec.sumsUrl,
      path: sumsPath,
      maxBytes: 256 * 1024,
      request: opts.request,
    });

    const sumsText = await readFile(sumsPath, "utf8");
    const sums = parseDesktopSums(sumsText);
    const expectedSha256 = sums.get(spec.assetName);
    if (!expectedSha256) {
      throw new Error(
        `No SHA-256 entry for ${spec.assetName} in ${spec.sumsAssetName}; installation unchanged.`
      );
    }

    const archivePath = join(workDir, spec.assetName);
    opts.onProgress?.(`Downloading ${spec.assetName}...`);
    await transferRelease({
      url: spec.assetUrl,
      path: archivePath,
      sha256: expectedSha256,
      maxBytes: 512 * 1024 * 1024,
      request: opts.request,
    });

    const extractDir = join(workDir, "extract");
    await mkdir(extractDir, { recursive: true, mode: 0o700 });
    const home = opts.home ?? process.env.HOME ?? "";

    if (spec.platform === "darwin") {
      return await installDarwinArchive({
        spec,
        archivePath,
        extractDir,
        expectedSha256,
        home,
        installDir: opts.installDir,
        onProgress: opts.onProgress,
      });
    }
    return await installLinuxArchive({
      spec,
      archivePath,
      extractDir,
      expectedSha256,
      home,
      installDir: opts.installDir,
      onProgress: opts.onProgress,
    });
  } finally {
    await rm(workDir, { recursive: true, force: true });
  }
}

export function launchDesktopApp(opts: {
  readonly path: string;
  readonly platform?: NodeJS.Platform;
}): LaunchResult {
  const platform = normalizeDesktopPlatform(opts.platform);
  const resolved = resolve(opts.path);

  if (platform === "darwin") {
    const proc = Bun.spawnSync(["open", "-a", resolved], {
      stdout: "pipe",
      stderr: "pipe",
    });
    if (proc.exitCode !== 0) {
      const err = proc.stderr.toString().trim();
      return {
        ok: false,
        message: `Could not open ${basename(resolved)}: ${err || `exit ${proc.exitCode}`}`,
      };
    }
    return { ok: true, path: resolved };
  }

  if (platform === "linux") {
    try {
      const child = Bun.spawn([resolved], {
        cwd: dirname(resolved),
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
      });
      child.unref();
      return { ok: true, path: resolved };
    } catch (error) {
      return {
        ok: false,
        message: `Could not launch ${resolved}: ${error instanceof Error ? error.message : String(error)}`,
      };
    }
  }

  return {
    ok: false,
    message: `Hack Desktop is not supported on ${opts.platform ?? process.platform}.`,
  };
}

export function launchMenuBarApp(opts: {
  readonly path: string;
  readonly platform?: NodeJS.Platform;
}): LaunchResult {
  const platform = normalizeDesktopPlatform(opts.platform);
  if (platform !== "darwin") {
    return {
      ok: false,
      message:
        "The Hack menu bar app is macOS-only. Run `hack desktop` to open Hack Desktop on Linux.",
    };
  }
  const resolved = resolve(opts.path);
  const proc = Bun.spawnSync(["open", "-a", resolved], {
    stdout: "pipe",
    stderr: "pipe",
  });
  if (proc.exitCode !== 0) {
    const err = proc.stderr.toString().trim();
    return {
      ok: false,
      message: `Could not start Hack Menu Bar: ${err || `exit ${proc.exitCode}`}`,
    };
  }
  return { ok: true, path: resolved };
}
