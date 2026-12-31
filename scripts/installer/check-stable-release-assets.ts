/**
 * Check the folder the stable release publishes its CLI downloads from, after
 * `stable-download.ts` rendered the installers into it.
 *
 * The publish job and the `stable-dry-run` job both run this on the same
 * folder layout. It needs no package dependencies and no network.
 */
import { createHash } from "node:crypto";
import {
  copyFile,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import {
  SOURCE_ASSET,
  verifyNativeSources,
} from "../native-release-sources.ts";
import {
  STABLE_ARCHIVE_TARGETS,
  type StableArchiveTarget,
  stableArchiveName,
  stableChecksumAssetName,
} from "./stable-download.ts";

const INSTALLERS = (version: string) => [
  `hack-${version}-install.sh`,
  "hack-install.sh",
  `hack-${version}-codex-install.sh`,
  "hack-codex-install.sh",
];

function requireThat(condition: boolean, message: string): asserts condition {
  if (!condition) {
    throw new Error(`Stable release assets: ${message}`);
  }
}

async function sha256(path: string): Promise<string> {
  return createHash("sha256")
    .update(await readFile(path))
    .digest("hex");
}

function hostTarget(): StableArchiveTarget | null {
  const arch = process.arch === "x64" ? "x86_64" : process.arch;
  const target = `${process.platform}-${arch}`;
  return (
    STABLE_ARCHIVE_TARGETS.find((candidate) => candidate === target) ?? null
  );
}

/** One changed byte in the host archive: the rendered installer must refuse. */
async function checkTamperRefusal(opts: {
  readonly dir: string;
  readonly version: string;
  readonly target: StableArchiveTarget;
}): Promise<void> {
  const root = await mkdtemp(join(tmpdir(), "hack-release-assets-"));
  try {
    const name = stableArchiveName(opts.version, opts.target);
    const release = join(root, "mirror", `v${opts.version}`);
    const home = join(root, "home");
    const installed = join(root, "installed");
    await mkdir(release, { recursive: true });
    await mkdir(home);
    await copyFile(join(opts.dir, name), join(release, name));
    const bytes = await readFile(join(release, name));
    const index = Math.floor(bytes.length / 2);
    bytes[index] = (bytes[index] ?? 0) ^ 0x01;
    await writeFile(join(release, name), bytes);
    const child = Bun.spawn(["bash", join(opts.dir, "hack-install.sh")], {
      cwd: root,
      env: {
        PATH: process.env.PATH ?? "/usr/bin:/bin",
        HOME: home,
        TMPDIR: root,
        HACK_INSTALL_TAG: `v${opts.version}`,
        HACK_RELEASE_BASE_URL: pathToFileURL(join(root, "mirror")).href,
        HACK_INSTALL_BIN: installed,
        HACK_INSTALL_ASSETS: join(root, "assets"),
      },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: 60_000,
    });
    const [code, , stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    requireThat(
      code === 1 && stderr.includes(`Checksum mismatch for ${name}`),
      `the installer did not refuse a changed ${name} (exit ${code})`
    );
    // TMPDIR is this root, so the installer's own scratch would show up here.
    const left = (await readdir(root)).sort();
    requireThat(
      left.length === 2 &&
        left[0] === "home" &&
        left[1] === "mirror" &&
        (await readdir(home)).length === 0,
      "a refused install left files behind"
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

/**
 * The folder holds exactly the four archives, the four installers and the
 * native source asset and checksum file; the checksum file and every installer carry each archive's
 * real digest; and the installer refuses a changed archive for this host.
 */
export async function checkStableReleaseAssets(opts: {
  readonly dir: string;
  readonly version: string;
  readonly pins?: Parameters<typeof verifyNativeSources>[0]["pins"];
}): Promise<{ readonly files: readonly string[]; readonly tamper: boolean }> {
  const archives = STABLE_ARCHIVE_TARGETS.map((target) =>
    stableArchiveName(opts.version, target)
  );
  const sums = stableChecksumAssetName(opts.version);
  const expected = [
    ...archives,
    ...INSTALLERS(opts.version),
    SOURCE_ASSET,
    sums,
  ].sort();
  const found = (await readdir(opts.dir)).sort();
  const missing = expected.filter((name) => !found.includes(name));
  const extra = found.filter((name) => !expected.includes(name));
  requireThat(missing.length === 0, `missing ${missing.join(", ")}`);
  requireThat(extra.length === 0, `unexpected ${extra.join(", ")}`);

  verifyNativeSources({
    source: join(opts.dir, SOURCE_ASSET),
    bundle: join(opts.dir, stableArchiveName(opts.version, "darwin-arm64")),
    stableVersion: opts.version,
    pins: opts.pins,
  });
  const lines: string[] = [];
  const digests = new Map<string, string>();
  for (const name of archives) {
    const digest = await sha256(join(opts.dir, name));
    digests.set(name, digest);
    lines.push(`${digest}  ${name}\n`);
  }
  requireThat(
    (await readFile(join(opts.dir, sums), "utf8")) === lines.join(""),
    `${sums} does not list the digest of each archive`
  );
  for (const installer of INSTALLERS(opts.version)) {
    const path = join(opts.dir, installer);
    const text = await readFile(path, "utf8");
    requireThat(
      ((await stat(path)).mode & 0o111) !== 0,
      `${installer} is not executable`
    );
    for (const [name, digest] of digests) {
      requireThat(
        text.includes(`    ${name}) printf '%s' '${digest}' ;;`),
        `${installer} does not pin ${name}`
      );
    }
  }
  const target = hostTarget();
  if (target) {
    await checkTamperRefusal({ ...opts, target });
  }
  return { files: found, tamper: target !== null };
}

if (import.meta.main) {
  const [dir, version] = Bun.argv.slice(2);
  if (!(dir && version) || Bun.argv.length !== 4) {
    process.stderr.write(
      "Usage: bun scripts/installer/check-stable-release-assets.ts <dir> <version>\n"
    );
    process.exit(1);
  }
  const result = await checkStableReleaseAssets({ dir, version });
  process.stdout.write(
    `Stable release assets: ${result.files.length} files, every archive digest pinned in the installers and ${stableChecksumAssetName(version)}${result.tamper ? ", changed archive refused" : ""}.\n`
  );
}
