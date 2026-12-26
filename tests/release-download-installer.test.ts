import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  copyFile,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  readlink,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import {
  renderCodexSlimInstallScript,
  renderInstallScript,
  stageNativeRelease,
} from "../scripts/build-release.ts";
import {
  renderDownloadCodexSlimInstallScript,
  renderDownloadInstallScript,
  STABLE_ARCHIVE_TARGETS,
  stableArchiveName,
  stableChecksumAssetName,
  writeStableDownloadInstallers,
} from "../scripts/installer/stable-download.ts";

const version = "0.0.0-fixture";
const payload = "synthetic release payload\n";
const archiveProgram = `
import io, sys, tarfile
with tarfile.open(sys.argv[1], "w:gz", format=tarfile.USTAR_FORMAT) as archive:
    for name, text, mode in [
        ("hack", sys.argv[2], 0o755),
        ("install.sh", sys.argv[3], 0o755),
        ("install-codex-slim.sh", sys.argv[4], 0o755),
    ]:
        data = text.encode()
        entry = tarfile.TarInfo("hack-0.0.0-fixture-release/" + name)
        entry.uid = entry.gid = int(sys.argv[5])
        entry.mode, entry.size = mode, len(data)
        archive.addfile(entry, io.BytesIO(data))
`;

async function sha256(path: string): Promise<string> {
  return createHash("sha256")
    .update(await readFile(path))
    .digest("hex");
}

function fixtureInstaller(kind: string): string {
  return [
    "#!/usr/bin/env bash",
    "set -euo pipefail",
    'root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"',
    // This asserts extraction ownership before cp could hide it.
    'test -O "$root/hack"',
    'test -x "$root/hack"',
    'mkdir -p "$HACK_INSTALL_BIN"',
    'cp "$root/hack" "$HACK_INSTALL_BIN/hack"',
    `printf '%s\\n' '${kind}' > "$HACK_INSTALL_BIN/installer-kind"`,
    "",
  ].join("\n");
}

async function run(opts: {
  cmd: string[];
  cwd: string;
  env: Record<string, string>;
}) {
  const child = Bun.spawn(opts.cmd, {
    cwd: opts.cwd,
    env: opts.env,
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const timer = setTimeout(() => child.kill("SIGKILL"), 10_000);
  try {
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect({ code, stderr }).toEqual({ code: 0, stderr: "" });
    return stdout;
  } finally {
    clearTimeout(timer);
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGKILL");
    }
    await child.exited;
  }
}

test("local-bin installer links both binaries from the extracted release", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-local-bin-installer-"));
  try {
    const bundle = join(root, "extracted release");
    const bin = join(root, "bin");
    const home = join(root, "home");
    await mkdir(bundle);
    await mkdir(home);
    const files = ["hack", "hack-rust", "hack-lifecycle-supervisor"];
    for (const file of files) {
      const source = join(bundle, file);
      await Bun.write(source, `staged release bytes for ${file}\n`);
      await chmod(source, 0o755);
    }

    await run({
      cmd: [
        process.execPath,
        "--no-env-file",
        resolve(import.meta.dir, "../scripts/install-cli.ts"),
        "--mode=bin",
        `--bin-dir=${bundle}`,
        `--dir=${bin}`,
      ],
      cwd: root,
      env: {
        BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0",
        HOME: home,
        PATH: `${bin}:/usr/bin:/bin`,
      },
    });

    for (const file of ["hack-rust", "hack-lifecycle-supervisor"]) {
      const installed = join(bin, file === "hack-rust" ? "hack" : file);
      expect(await readlink(installed)).toBe(join(bundle, file));
      expect(await Bun.file(installed).text()).toBe(
        `staged release bytes for ${file}\n`
      );
    }
    expect(await readdir(home)).toEqual([]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

for (const [kind, render] of [
  ["standard", renderDownloadInstallScript],
  ["slim", renderDownloadCodexSlimInstallScript],
] as const) {
  test(`generated ${kind} installer extracts foreign-owner archives as the current user`, async () => {
    const uid = process.getuid?.();
    if (uid === undefined) {
      throw new Error(
        "Release installer ownership checks require a Unix user ID"
      );
    }
    const root = await mkdtemp(join(tmpdir(), "hack-download-installer-"));
    try {
      const temporary = join(root, "temporary");
      const home = join(root, "home");
      const releases = join(root, "releases");
      const release = join(releases, `v${version}`);
      await Promise.all(
        [temporary, home, release].map((path) =>
          mkdir(path, { recursive: true })
        )
      );
      const env = {
        PATH: process.env.PATH ?? "/usr/bin:/bin",
        HOME: home,
        TMPDIR: temporary,
        HACK_INSTALL_TAG: `v${version}`,
        HACK_RELEASE_BASE_URL: pathToFileURL(releases).href,
        HACK_INSTALL_BIN: join(root, "installed"),
      };
      const arch = process.arch === "x64" ? "x86_64" : process.arch;
      const archive = join(
        release,
        `hack-${version}-${process.platform}-${arch}.tar.gz`
      );
      await run({
        cmd: [
          "python3",
          "-I",
          "-S",
          "-c",
          archiveProgram,
          archive,
          payload,
          fixtureInstaller("standard"),
          fixtureInstaller("slim"),
          String(uid === 1001 ? 1002 : 1001),
        ],
        cwd: root,
        env,
      });
      const installer = join(root, "download.sh");
      const script = render({
        version,
        digests: { [`${process.platform}-${arch}`]: await sha256(archive) },
      });
      // Non-root tar defaults can hide regressions in root/capability-limited runners.
      expect(script).toContain('tar --no-same-owner -xzf "$tmpdir/$TARBALL"');
      // A bare `mktemp -d` ignores TMPDIR on macOS, which would make the
      // empty-TMPDIR assertion below prove nothing there.
      expect(script).toContain(
        'tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/hack-install.XXXXXX")'
      );
      await Bun.write(installer, script);
      await run({ cmd: ["bash", installer], cwd: root, env });
      const installed = join(env.HACK_INSTALL_BIN, "hack");
      expect(await Bun.file(installed).text()).toBe(payload);
      expect((await stat(installed)).uid).toBe(uid);
      expect((await stat(installed)).mode & 0o111).not.toBe(0);
      expect(
        await Bun.file(join(env.HACK_INSTALL_BIN, "installer-kind")).text()
      ).toBe(`${kind}\n`);
      expect(await readdir(temporary)).toEqual([]);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
}

/**
 * Writes a stand-in executable for upgrade-while-running tests.
 *
 * On Linux, copies system `bash` so the running ELF image triggers `ETXTBSY`
 * ("Text file busy") if an installer rewrites the path in place instead of
 * staging and renaming. On macOS, copying an Apple-signed system binary to a
 * `hack*` path fails code-signature validation with SIGKILL and leaves crash
 * reports in `~/Library/Logs/DiagnosticReports` (HACK-3245), so non-Linux
 * platforms use a `#!/bin/sh` stand-in script instead. Because `exec sleep 60`
 * replaces the script with `sleep`, the inode replacement check
 * (`before.ino !== after.ino`) is what verifies atomic rename rather than
 * in-place rewrite on macOS while Linux exercises `ETXTBSY` directly.
 */
async function writeRunningStandIn(path: string): Promise<void> {
  if (process.platform === "linux") {
    // bash keeps working under another file name. A system `sleep` may be a
    // multi-call binary that picks its applet from argv[0] and exits at once.
    const shell = Bun.which("bash", { PATH: "/usr/bin:/bin" });
    if (shell === null) {
      throw new Error("Bundled installer test needs a system bash binary");
    }
    await copyFile(shell, path);
  } else {
    await Bun.write(path, "#!/bin/sh\nexec sleep 60\n");
  }
  await chmod(path, 0o755);
}

function runningStandInArgv(opts: {
  readonly path: string;
  readonly label: string;
}): string[] {
  return process.platform === "linux"
    ? [opts.path, "-c", "while :; do sleep 1; done", opts.label]
    : [opts.path];
}

// HACK-1976: an upgrade runs while the previous `hack` is still executing as
// hackd. Writing over a running executable fails with "Text file busy" on
// Linux, after the compiler was already replaced, leaving a mixed install.
for (const [kind, render, running] of [
  ["standard", renderInstallScript, "hack"],
  ["standard", renderInstallScript, "hack-lifecycle-supervisor"],
  ["standard", renderInstallScript, "hack-cli-compat"],
  ["slim", renderCodexSlimInstallScript, "hack-real"],
  // A slim install over a standard one replaces the running `hack` with the wrapper.
  ["slim over standard", renderCodexSlimInstallScript, "hack"],
] as const) {
  test(`bundled ${kind} installer replaces running ${running}`, async () => {
    const root = await mkdtemp(join(tmpdir(), "hack-bundled-installer-"));
    let daemon: ReturnType<typeof Bun.spawn> | null = null;
    try {
      const bundle = join(root, "bundle");
      const bin = join(root, "installed", "bin");
      const assets = join(root, "installed", "assets");
      const home = join(root, "home");
      await Promise.all(
        [bundle, bin, home].map((path) => mkdir(path, { recursive: true }))
      );
      // The previous install: a running stand-in at the install path.
      const previous = join(bin, running);
      await writeRunningStandIn(previous);
      const before = await stat(previous);
      daemon = Bun.spawn(
        runningStandInArgv({ path: previous, label: "previous-hack" }),
        {
          env: { PATH: "/usr/bin:/bin" },
          stdin: "ignore",
          stdout: "ignore",
          stderr: "ignore",
        }
      );
      // Let the previous install prove it is running before the upgrade.
      await Bun.sleep(200);
      expect(daemon.exitCode).toBeNull();
      // The new release bundle.
      await Bun.write(join(bundle, "hack"), "#!/bin/sh\necho compatible\n");
      await Bun.write(join(bundle, "hack-rust"), "#!/bin/sh\necho new hack\n");
      await Bun.write(
        join(bundle, "hack-config-compiler"),
        "#!/bin/sh\necho new compiler\n"
      );
      await Bun.write(
        join(bundle, "hack-lifecycle-supervisor"),
        "synthetic supervisor\n"
      );
      const installer = join(bundle, "install.sh");
      await Bun.write(installer, render());
      const child = Bun.spawn(["bash", installer], {
        cwd: root,
        env: {
          // The install dir is on PATH, so the installer does not offer to edit a shell profile.
          PATH: `${bin}:/usr/bin:/bin`,
          HOME: home,
          HACK_INSTALL_BIN: bin,
          HACK_INSTALL_ASSETS: assets,
        },
        // Decline `hack global install`.
        stdin: new TextEncoder().encode("n\n"),
        stdout: "pipe",
        stderr: "pipe",
      });
      const [code, stderr] = await Promise.all([
        child.exited,
        new Response(child.stderr).text(),
        new Response(child.stdout).text(),
      ]);
      expect({ code, stderr }).toEqual({ code: 0, stderr: "" });

      // The running copy was not written to or stopped: it kept its old file.
      expect(daemon.exitCode).toBeNull();
      const installedReal = join(
        bin,
        kind === "standard" ? "hack" : "hack-real"
      );
      expect(await Bun.file(installedReal).text()).toBe(
        "#!/bin/sh\necho new hack\n"
      );
      expect(await Bun.file(join(bin, "hack-cli-compat")).text()).toBe(
        "#!/bin/sh\necho compatible\n"
      );
      expect(await Bun.file(join(bin, "hack-config-compiler")).text()).toBe(
        "#!/bin/sh\necho new compiler\n"
      );
      expect(
        await Bun.file(join(bin, "hack-lifecycle-supervisor")).text()
      ).toBe("synthetic supervisor\n");
      expect(
        (await stat(join(bin, "hack-lifecycle-supervisor"))).mode & 0o777
      ).toBe(0o755);
      // Replaced by rename, not rewritten in place.
      expect((await stat(previous)).ino).not.toBe(before.ino);
      for (const name of await readdir(bin)) {
        expect((await stat(join(bin, name))).mode & 0o777).toBe(0o755);
      }
      // Nothing staged is left behind.
      expect((await readdir(bin)).sort()).toEqual(
        kind === "standard"
          ? [
              "hack",
              "hack-cli-compat",
              "hack-config-compiler",
              "hack-lifecycle-supervisor",
            ]
          : [
              "hack",
              "hack-cli-compat",
              "hack-config-compiler",
              "hack-lifecycle-supervisor",
              "hack-real",
            ]
      );
      if (kind !== "standard") {
        expect(await Bun.file(join(bin, "hack")).text()).toContain(
          `exec "${join(bin, "hack-real")}" "$@"`
        );
      }
    } finally {
      daemon?.kill("SIGKILL");
      await daemon?.exited;
      await rm(root, { recursive: true, force: true });
    }
  });
}

test("the standard installer checks proxy packages only for Compose", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-proxy-packages-"));
  try {
    const bin = join(root, "bin");
    const calls = join(root, "calls");
    await mkdir(bin);
    await Bun.write(
      join(root, "install.sh"),
      renderInstallScript({ nativeBundle: true })
    );
    for (const name of ["hack-config-compiler", "hack-lifecycle-supervisor"]) {
      await Bun.write(join(root, name), "#!/bin/sh\nexit 1\n");
    }
    await Bun.write(
      join(root, "hack-rust"),
      `#!/bin/sh
echo "hack $*" >> "$HOME/calls"
case "$*" in
  "config get --global runtime.engine") echo "$MACHINE_ENGINE" ;;
  "global install") exit 0 ;;
  *) exit 1 ;;
esac
`
    );
    // Even unattended installs probe installed packages before offering them.
    await Bun.write(join(root, "hack"), "#!/bin/sh\nexit 1\n");
    await Bun.write(
      join(bin, "brew"),
      '#!/bin/sh\necho "brew $*" >> "$HOME/calls"\n'
    );
    await chmod(join(bin, "brew"), 0o755);
    for (const engine of ["native", "compose"]) {
      await Bun.write(calls, "");
      await run({
        cmd: ["bash", "install.sh"],
        cwd: root,
        env: {
          HOME: root,
          HACK_INSTALL_BIN: bin,
          HACK_INSTALL_NONINTERACTIVE: "1",
          MACHINE_ENGINE: engine,
          PATH: `${bin}:/usr/bin:/bin`,
        },
      });
      expect((await Bun.file(calls).text()).trim().split("\n")).toEqual([
        "brew list chafa",
        "hack config get --global runtime.engine",
        ...(engine === "compose"
          ? ["brew list dnsmasq", "brew list mkcert", "hack global install"]
          : []),
      ]);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

// A reinstall over an existing native install must replace the storage-root
// witness, which is installed without owner write permission, and must not
// write into a `hack-native` that is still running.
for (const [kind, render] of [
  ["standard", renderInstallScript],
  ["slim", renderCodexSlimInstallScript],
] as const) {
  test(`bundled ${kind} installer reinstalls the native assets`, async () => {
    const root = await mkdtemp(join(tmpdir(), "hack-native-reinstall-"));
    let runtime: ReturnType<typeof Bun.spawn> | null = null;
    try {
      const bundle = join(root, "bundle");
      const bin = join(root, "installed", "bin");
      const assets = join(root, "installed", "assets");
      const home = join(root, "home");
      const native = join(bundle, "assets", "native");
      await Promise.all(
        [native, join(bundle, "assets", "schemas"), bin, home].map((path) =>
          mkdir(path, { recursive: true })
        )
      );
      for (const name of [
        "hack",
        "hack-rust",
        "hack-config-compiler",
        "hack-lifecycle-supervisor",
      ]) {
        await Bun.write(join(bundle, name), `#!/bin/sh\necho ${name}\n`);
      }
      // The normal installer asks this exact CLI for its machine engine.
      // Unattended native setup must not call the Compose proxy installer.
      await Bun.write(
        join(bundle, "hack-rust"),
        `#!/bin/sh
if [ "$*" = "config get --global runtime.engine" ]; then
  echo native
  exit 0
fi
echo "unexpected installer invocation" >&2
exit 1
`
      );
      await Bun.write(join(bundle, "assets", "schemas", "a.json"), "{}\n");
      await Bun.write(join(bundle, "assets", ".marker"), "dotfile\n");
      const writeNative = async (version: string): Promise<void> => {
        const source = join(root, version);
        await mkdir(source);
        await writeRunningStandIn(join(source, "hack-native"));
        for (const name of [
          "hack-relay-guest",
          "hack-storage-root-witness",
          "native-storage-tool.json",
          "hack-vmm",
          "hack-image-store",
          "hack-vm-agent",
          "provider-pins.json",
          "libkrun.dylib",
          "libkrunfw.5.dylib",
          "storage-template.ext4.zst",
          "overlay-template.ext4.zst",
          "agent-rootfs.tar.gz",
        ]) {
          await Bun.write(join(source, name), `${name} ${version}\n`);
        }
        await rm(native, { recursive: true, force: true });
        await stageNativeRelease({ bundle: source, releaseDir: bundle });
        expect((await stat(join(native, "hack-vm-agent"))).mode & 0o7777).toBe(
          0o755
        );
        // A user extracting the archive under umask 077 gets an owner-only agent.
        await chmod(join(native, "hack-vm-agent"), 0o700);
      };
      // Stand-in runtime executable so the first install can stay running.
      await writeNative("one");
      const installer = join(bundle, "install.sh");
      await Bun.write(installer, render({ nativeBundle: true }));
      const install = async (): Promise<{ code: number; stderr: string }> => {
        const child = Bun.spawn(["bash", installer], {
          cwd: root,
          env: {
            HACK_INSTALL_NONINTERACTIVE: "1",
            PATH: `${bin}:/usr/bin:/bin`,
            HOME: home,
            HACK_INSTALL_BIN: bin,
            HACK_INSTALL_ASSETS: assets,
          },
          stdin: new TextEncoder().encode("n\n"),
          stdout: "pipe",
          stderr: "pipe",
        });
        const [code, stderr, stdout] = await Promise.all([
          child.exited,
          new Response(child.stderr).text(),
          new Response(child.stdout).text(),
        ]);
        if (kind === "standard") {
          expect(stdout).toContain("Next: hack native setup");
          expect(stdout).not.toContain("global install did not finish");
        }
        return { code, stderr };
      };

      expect(await install()).toEqual({ code: 0, stderr: "" });
      const installed = join(assets, "native");
      const agent = join(installed, "hack-vm-agent");
      const sourceAgent = join(native, "hack-vm-agent");
      expect((await stat(sourceAgent)).mode & 0o7777).toBe(0o700);
      expect((await stat(agent)).mode & 0o7777).toBe(0o755);
      expect(await Bun.file(agent).text()).toBe("hack-vm-agent one\n");
      const runningPath = join(installed, "hack-native");
      const before = await stat(runningPath);
      runtime = Bun.spawn(
        runningStandInArgv({ path: runningPath, label: "previous-native" }),
        {
          env: { PATH: "/usr/bin:/bin" },
          stdin: "ignore",
          stdout: "ignore",
          stderr: "ignore",
        }
      );
      await Bun.sleep(200);
      expect(runtime.exitCode).toBeNull();

      await writeNative("two");
      expect(await install()).toEqual({ code: 0, stderr: "" });
      expect((await stat(sourceAgent)).mode & 0o7777).toBe(0o700);
      expect((await stat(agent)).mode & 0o7777).toBe(0o755);

      expect(runtime.exitCode).toBeNull();
      // Replaced by rename, not rewritten in place.
      expect((await stat(runningPath)).ino).not.toBe(before.ino);
      expect((await stat(installed)).mode & 0o777).toBe(0o700);
      for (const [name, mode] of [
        ["hack-native", 0o755],
        ["SHA256SUMS", 0o644],
        ["hack-relay-guest", 0o755],
        ["hack-storage-root-witness", 0o500],
        ["native-storage-tool.json", 0o644],
      ] as const) {
        expect([
          name,
          (await stat(join(installed, name))).mode & 0o777,
        ]).toEqual([name, mode]);
      }
      for (const name of [
        "hack-relay-guest",
        "hack-storage-root-witness",
        "native-storage-tool.json",
      ]) {
        expect(await Bun.file(join(installed, name)).text()).toBe(
          `${name} two\n`
        );
      }
      const digest = createHash("sha256")
        .update("hack-vm-agent two\n")
        .digest("hex");
      expect(await Bun.file(join(installed, "SHA256SUMS")).text()).toBe(
        `${digest}  hack-vm-agent\n`
      );
      expect(await Bun.file(agent).text()).toBe("hack-vm-agent two\n");
      // Nothing staged is left behind, and the other assets still arrive.
      expect((await readdir(installed)).sort()).toEqual(
        (await readdir(native)).sort()
      );
      expect(await Bun.file(join(assets, "schemas", "a.json")).text()).toBe(
        "{}\n"
      );
      expect(await Bun.file(join(assets, ".marker")).text()).toBe("dotfile\n");

      const frontend = join(bin, kind === "slim" ? "hack-real" : "hack");
      const companion = join(bin, "hack-cli-compat");
      const verifyCli = () =>
        Bun.spawn(
          [
            "bash",
            resolve(
              import.meta.dir,
              "../scripts/check-installed-release-cli.sh"
            ),
            bundle,
            frontend,
          ],
          { stdout: "ignore", stderr: "ignore" }
        ).exited;
      expect(await verifyCli()).toBe(0);

      // Change only the bytes of one installed file at a time. Both files
      // must stay executable so the comparisons detect a wrong copy.
      const rust = await readFile(frontend);
      const compat = await readFile(companion);
      expect(rust.equals(compat)).toBe(false);
      await writeFile(frontend, compat);
      expect(await verifyCli()).toBe(1);
      await writeFile(frontend, rust);
      expect(await verifyCli()).toBe(0);
      await writeFile(companion, rust);
      expect(await verifyCli()).toBe(1);
    } finally {
      runtime?.kill("SIGKILL");
      await runtime?.exited;
      await rm(root, { recursive: true, force: true });
    }
  });
}

// HACK-2879: the archive is checked against a digest from outside the archive
// before anything in it is unpacked or run.
const hostArch = process.arch === "x64" ? "x86_64" : process.arch;
const hostTarget = `${process.platform}-${hostArch}`;
const officialBase = "https://github.com/hack-dance/hack/releases/download";
/** A `curl` that serves two local trees and records every URL it was asked for. */
const fakeCurl = `#!/usr/bin/env bash
set -euo pipefail
url=""; out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    --proto|--tlsv1.2|-fsSL) [ "$1" = --proto ] && shift; shift ;;
    *) url="$1"; shift ;;
  esac
done
printf '%s\n' "$url" >> "$FAKE_CURL_LOG"
case "$url" in
  ${officialBase}/*) source="$FAKE_OFFICIAL/\${url#${officialBase}/}" ;;
  https://mirror.invalid/*) source="$FAKE_MIRROR/\${url#https://mirror.invalid/}" ;;
  *) exit 22 ;;
esac
[ -f "$source" ] || exit 22
cp "$source" "$out"
`;

async function installerFixture() {
  const uid = process.getuid?.();
  if (uid === undefined) {
    throw new Error("Release installer checks require a Unix user ID");
  }
  const root = await mkdtemp(join(tmpdir(), "hack-installer-digest-"));
  const dirs = {
    temporary: join(root, "temporary"),
    home: join(root, "home"),
    tools: join(root, "tools"),
    official: join(root, "official", `v${version}`),
    mirror: join(root, "mirror", `v${version}`),
  };
  await Promise.all(
    Object.values(dirs).map((path) => mkdir(path, { recursive: true }))
  );
  await writeFile(join(dirs.tools, "curl"), fakeCurl, { mode: 0o755 });
  const log = join(root, "curl.log");
  const env = {
    PATH: `${dirs.tools}:${process.env.PATH ?? "/usr/bin:/bin"}`,
    HOME: dirs.home,
    TMPDIR: dirs.temporary,
    HACK_INSTALL_TAG: `v${version}`,
    HACK_INSTALL_BIN: join(root, "installed"),
    FAKE_CURL_LOG: log,
    FAKE_OFFICIAL: join(root, "official"),
    FAKE_MIRROR: join(root, "mirror"),
  };
  const name = `hack-${version}-${hostTarget}.tar.gz`;
  const archive = join(dirs.mirror, name);
  await run({
    cmd: [
      "python3",
      "-I",
      "-S",
      "-c",
      archiveProgram,
      archive,
      payload,
      fixtureInstaller("standard"),
      fixtureInstaller("slim"),
      String(uid),
    ],
    cwd: root,
    env,
  });
  const install = async (
    script: string,
    extra: Record<string, string>,
    args: readonly string[] = []
  ) => {
    const installer = join(root, "download.sh");
    await Bun.write(installer, script);
    const child = Bun.spawn(["bash", installer, ...args], {
      cwd: root,
      env: { ...env, ...extra },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: 10_000,
    });
    const [code, , stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    return {
      code,
      stderr,
      installed: await Bun.file(join(env.HACK_INSTALL_BIN, "hack")).exists(),
      requests: (await Bun.file(log).exists())
        ? (await readFile(log, "utf8")).trim().split("\n")
        : [],
      scratch: await readdir(dirs.temporary),
    };
  };
  return { root, dirs, name, archive, install };
}

/** Flip one bit of one byte, keeping the length. */
async function changeOneByte(path: string) {
  const bytes = await readFile(path);
  const index = Math.floor(bytes.length / 2);
  bytes[index] = (bytes[index] ?? 0) ^ 0x01;
  await writeFile(path, bytes);
}

const mirrorEnv = { HACK_RELEASE_BASE_URL: "https://mirror.invalid" };

for (const [kind, render] of [
  ["standard", renderDownloadInstallScript],
  ["slim", renderDownloadCodexSlimInstallScript],
] as const) {
  test(`generated ${kind} installer refuses an archive with one changed byte`, async () => {
    const f = await installerFixture();
    try {
      const pin = {
        version,
        digests: { [hostTarget]: await sha256(f.archive) },
      };
      await changeOneByte(f.archive);
      const result = await f.install(render(pin), mirrorEnv);
      expect(result.code).toBe(1);
      expect(result.stderr).toContain(`Checksum mismatch for ${f.name}`);
      expect(result.stderr).toContain("Nothing was unpacked or installed.");
      // The inner installer never ran and the scratch directory is gone.
      expect(result.installed).toBe(false);
      expect(result.scratch).toEqual([]);
    } finally {
      await rm(f.root, { recursive: true, force: true });
    }
  });
}

test("a mirror serves the archive while the digest comes from the official release", async () => {
  const f = await installerFixture();
  try {
    const sums = stableChecksumAssetName(version);
    const line = `${await sha256(f.archive)}  ${f.name}\n`;
    await writeFile(join(f.dirs.official, sums), line);
    // A mirror that also offers a checksum file is never asked for it.
    await changeOneByte(f.archive);
    await writeFile(
      join(f.dirs.mirror, sums),
      `${await sha256(f.archive)}  ${f.name}\n`
    );
    const refused = await f.install(renderDownloadInstallScript(), mirrorEnv);
    expect(refused.code).toBe(1);
    expect(refused.stderr).toContain("Checksum mismatch");
    expect(refused.installed).toBe(false);
    expect(refused.requests).toEqual([
      `${officialBase}/v${version}/${sums}`,
      `https://mirror.invalid/v${version}/${f.name}`,
    ]);

    await changeOneByte(f.archive);
    const accepted = await f.install(renderDownloadInstallScript(), mirrorEnv);
    expect({ code: accepted.code, stderr: accepted.stderr }).toEqual({
      code: 0,
      stderr: "",
    });
    expect(accepted.installed).toBe(true);
  } finally {
    await rm(f.root, { recursive: true, force: true });
  }
});

test("without any published digest the installer refuses before downloading the archive", async () => {
  const f = await installerFixture();
  try {
    const result = await f.install(renderDownloadInstallScript(), mirrorEnv);
    expect(result.code).toBe(1);
    expect(result.stderr).toContain("No published checksum");
    expect(result.stderr).toContain("HACK_INSTALL_SHA256");
    expect(result.installed).toBe(false);
    expect(result.requests).toEqual([
      `${officialBase}/v${version}/${stableChecksumAssetName(version)}`,
    ]);
  } finally {
    await rm(f.root, { recursive: true, force: true });
  }
});

test("HACK_INSTALL_SHA256 overrides the pin and malformed digests are refused", async () => {
  const f = await installerFixture();
  try {
    const digest = await sha256(f.archive);
    const stale = renderDownloadInstallScript({
      version,
      digests: { [hostTarget]: "0".repeat(64) },
    });
    const malformed = await f.install(stale, {
      ...mirrorEnv,
      HACK_INSTALL_SHA256: digest.toUpperCase(),
    });
    expect(malformed.code).toBe(1);
    expect(malformed.stderr).toContain("lowercase hex SHA-256");
    expect(malformed.requests).toEqual([]);
    const pinned = await f.install(stale, mirrorEnv);
    expect(pinned.code).toBe(1);
    expect(pinned.installed).toBe(false);
    const overridden = await f.install(stale, {
      ...mirrorEnv,
      HACK_INSTALL_SHA256: digest,
    });
    expect(overridden.code).toBe(0);
    expect(overridden.installed).toBe(true);
  } finally {
    await rm(f.root, { recursive: true, force: true });
  }
});

test("a published installer installs its own release, not latest, without asking the API", async () => {
  const f = await installerFixture();
  try {
    const pin = { version, digests: { [hostTarget]: await sha256(f.archive) } };
    // No HACK_INSTALL_TAG: the fake curl refuses the latest-release API call.
    const result = await f.install(renderDownloadCodexSlimInstallScript(pin), {
      ...mirrorEnv,
      HACK_INSTALL_TAG: "",
    });
    expect({ code: result.code, stderr: result.stderr }).toEqual({
      code: 0,
      stderr: "",
    });
    expect(result.installed).toBe(true);
    expect(result.requests).toEqual([
      `https://mirror.invalid/v${version}/${f.name}`,
    ]);
  } finally {
    await rm(f.root, { recursive: true, force: true });
  }
});

test("a version argument selects the release and wins over the environment", async () => {
  const f = await installerFixture();
  try {
    const sums = stableChecksumAssetName(version);
    await writeFile(
      join(f.dirs.official, sums),
      `${await sha256(f.archive)}  ${f.name}\n`
    );
    const result = await f.install(
      renderDownloadCodexSlimInstallScript(),
      { ...mirrorEnv, HACK_INSTALL_TAG: "v0.0.1" },
      [version]
    );
    expect({ code: result.code, stderr: result.stderr }).toEqual({
      code: 0,
      stderr: "",
    });
    expect(result.installed).toBe(true);
    expect(result.requests).toEqual([
      `${officialBase}/v${version}/${sums}`,
      `https://mirror.invalid/v${version}/${f.name}`,
    ]);
  } finally {
    await rm(f.root, { recursive: true, force: true });
  }
});

test("a malformed version argument is refused before any download", async () => {
  const f = await installerFixture();
  try {
    for (const args of [
      ["latest"],
      ["5.0.0/../x"],
      ["5x.0.0"],
      ["5.0.0junk"],
      ["5.0.0.."],
      [version, "extra"],
    ]) {
      const result = await f.install(
        renderDownloadCodexSlimInstallScript(),
        mirrorEnv,
        args
      );
      expect(result.code).toBe(1);
      expect(result.stderr).toContain("Nothing was installed.");
      expect(result.installed).toBe(false);
      expect(result.requests).toEqual([]);
    }
  } finally {
    await rm(f.root, { recursive: true, force: true });
  }
});

test("the publish step pins all four archives and writes the checksum asset", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-installer-publish-"));
  try {
    const expected: string[] = [];
    for (const target of STABLE_ARCHIVE_TARGETS) {
      const name = stableArchiveName(version, target);
      await writeFile(join(root, name), `archive for ${target}\n`);
      expected.push(`${await sha256(join(root, name))}  ${name}\n`);
    }
    await writeStableDownloadInstallers({
      dir: root,
      version,
      requireAll: true,
    });
    expect(
      await readFile(join(root, stableChecksumAssetName(version)), "utf8")
    ).toBe(expected.join(""));
    for (const script of ["hack-install.sh", "hack-codex-install.sh"]) {
      const text = await readFile(join(root, script), "utf8");
      for (const line of expected) {
        const [digest, name] = line.trim().split("  ");
        expect(text).toContain(`    ${name}) printf '%s' '${digest}' ;;`);
      }
      expect(await readFile(join(root, script), "utf8")).toBe(
        await readFile(
          join(root, script.replace("hack-", `hack-${version}-`)),
          "utf8"
        )
      );
      expect((await stat(join(root, script))).mode & 0o111).not.toBe(0);
    }
    await rm(join(root, stableArchiveName(version, "linux-arm64")));
    await expect(
      writeStableDownloadInstallers({ dir: root, version, requireAll: true })
    ).rejects.toThrow("Missing release archive");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
