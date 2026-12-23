#!/usr/bin/env bun
import { createHash } from "node:crypto";
import {
  chmod,
  copyFile,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readlink,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { isRecord } from "../src/lib/guards.ts";
import {
  LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT,
  LIFECYCLE_SUPERVISOR_VERSION,
} from "../src/lib/lifecycle-supervisor-handshake.ts";

const name = "hack-lifecycle-supervisor";
const release = resolve(Bun.argv[2] ?? "dist/release");
const suffix = `-${process.platform}-${process.arch === "x64" ? "x86_64" : process.arch}.tar.gz`;
const archives = (await readdir(release)).filter(
  (file) => file.startsWith("hack-") && file.endsWith(suffix)
);
assert(archives.length === 1, "exactly one host archive");
const archive = archives[0];
assert(archive, "host archive");
const version = archive.slice(5, -suffix.length);
const root = await mkdtemp(join(tmpdir(), "hack-release-supervisor-"));
try {
  await run([
    "tar",
    "--no-same-owner",
    // Check the modes in the archive even under a private build umask.
    "-pxzf",
    join(release, archive),
    "-C",
    root,
  ]);
  const bundle = join(root, `hack-${version}-release`);
  for (const binary of ["hack", "hack-rust", "hack-config-compiler", name]) {
    const info = await lstat(join(bundle, binary));
    assert(
      info.isFile() && (info.mode & 0o777) === 0o755,
      `archive mode: ${binary}`
    );
  }
  const bytes = await Bun.file(join(bundle, name)).bytes();
  const hash = createHash("sha256").update(bytes).digest("hex");
  assert(
    (await Bun.file(join(bundle, "SHA256SUMS")).text())
      .split("\n")
      .includes(`${hash}  ${name}`),
    "archive checksum"
  );
  for (const kind of ["standard", "slim", "local-bin"]) {
    const fixture = join(root, kind);
    const bin = join(fixture, "bin");
    const home = join(fixture, "home");
    await mkdir(home, { recursive: true });
    const env = {
      HOME: home,
      BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0",
      HACK_DAEMON_AUTOSTART_DISABLE: "1",
      HACK_HOME: join(home, ".hack"),
      HACK_INSTALL_BIN: bin,
      HACK_INSTALL_ASSETS: join(fixture, "assets"),
      PATH: `${bin}:/usr/bin:/bin`,
    };
    if (kind === "local-bin") {
      // Release signing changes the staged binaries after the checkout build.
      // Exercise the symlink installer with the same artifact as the copy installers.
      await run(
        [
          process.execPath,
          "--no-env-file",
          join(import.meta.dir, "install-cli.ts"),
          "--mode=bin",
          `--bin-dir=${bundle}`,
          `--dir=${bin}`,
        ],
        env
      );
    } else {
      await run(
        [
          "bash",
          join(
            bundle,
            kind === "slim" ? "install-codex-slim.sh" : "install.sh"
          ),
        ],
        env,
        "n\n"
      );
    }
    const installed = join(bin, name);
    const info = await lstat(installed);
    assert(
      kind === "local-bin"
        ? info.isSymbolicLink()
        : info.isFile() &&
            !info.isSymbolicLink() &&
            info.nlink === 1 &&
            (info.mode & 0o777) === 0o755,
      "independent executable install"
    );
    if (kind === "local-bin") {
      for (const binary of ["hack", name]) {
        assert(
          (await readlink(join(bin, binary))) ===
            join(bundle, binary === "hack" ? "hack-rust" : binary),
          `${kind}: archive symlink for ${binary}`
        );
      }
    }
    assert(
      Buffer.from(await Bun.file(installed).bytes()).equals(Buffer.from(bytes)),
      `${kind}: installed bytes`
    );
    const frontend = kind === "slim" ? "hack-real" : "hack";
    const compat =
      kind === "local-bin"
        ? join(bundle, "hack")
        : join(bin, "hack-cli-compat");
    for (const [path, original] of [
      [join(bin, frontend), "hack-rust"],
      [compat, "hack"],
    ] as const) {
      const digest = async (file: string) =>
        createHash("sha256")
          .update(await Bun.file(file).bytes())
          .digest("hex");
      assert(
        (await digest(path)) === (await digest(join(bundle, original))),
        `${kind} installed ${original}`
      );
    }
    // The installed CLI must declare the same handshake its sibling answers;
    // its supervisor preflight refuses any other reply.
    assert(
      (await stdoutOf(
        [join(bin, "hack"), LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT],
        env
      )) === LIFECYCLE_SUPERVISOR_VERSION,
      "installed CLI handshake"
    );
    // A staged Rust CLI must answer without delegating to an adjacent
    // handler. Check the handler separately for the legacy archive layout.
    const standalone = join(fixture, "frontend");
    await copyFile(join(bin, frontend), standalone);
    await chmod(standalone, 0o755);
    for (const cli of [standalone, compat]) {
      assert(
        (await stdoutOf(
          [cli, LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT],
          env
        )) === LIFECYCLE_SUPERVISOR_VERSION,
        "independent CLI handshake"
      );
    }
    const relocated = join(fixture, name);
    await copyFile(installed, relocated);
    await chmod(relocated, 0o755);
    for (const binary of [installed, relocated]) {
      if (process.platform === "darwin") {
        await run(["/usr/bin/codesign", "--verify", "--strict", binary], env);
      }
      // Same empty environment as the CLI preflight; exact reply required.
      assert(
        (await stdoutOf([binary, "--version"], {})) ===
          LIFECYCLE_SUPERVISOR_VERSION,
        "installed supervisor handshake"
      );
      // Empty framed input must refuse without launching work or consulting any home.
      const child = Bun.spawn([binary, "status"], {
        env,
        cwd: home,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        timeout: 15_000,
      });
      const [code, output, diagnostic] = await Promise.all([
        child.exited,
        new Response(child.stdout).arrayBuffer(),
        new Response(child.stderr).text(),
      ]);
      const frame = Buffer.from(output);
      assert(
        code === 1 &&
          frame.length >= 4 &&
          frame.readUInt32BE(0) === frame.length - 4,
        "installed refusal frame"
      );
      const receipt: unknown = JSON.parse(frame.subarray(4).toString());
      assert(
        isRecord(receipt) &&
          receipt.version === 1 &&
          receipt.outcome === "refused",
        "installed protocol receipt"
      );
      assert(
        diagnostic ===
          "Lifecycle supervisor refused or failed; values omitted.\n",
        "value-free refusal"
      );
    }
    assert((await readdir(home)).length === 0, "no home mutation");
  }
  process.stdout.write(
    `Release supervisor acceptance (${process.platform}/${process.arch}): archive checksum, normal/slim/local-bin installs, exact bytes, modes, CLI/supervisor handshake, relocation and framed refusal passed\n`
  );
} finally {
  await rm(root, { recursive: true, force: true });
}

function assert(value: unknown, message: string): asserts value {
  if (!value) {
    throw new Error(`Release supervisor acceptance failed: ${message}`);
  }
}
async function run(
  command: string[],
  env?: Record<string, string>,
  input?: string
) {
  const child = Bun.spawn(command, {
    env: env ?? { PATH: "/usr/bin:/bin" },
    stdin: input ? new TextEncoder().encode(input) : "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: 30_000,
  });
  const [code, , stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  assert(code === 0, `installer/extraction: ${stderr}`);
}
async function stdoutOf(
  command: string[],
  env: Record<string, string>
): Promise<string> {
  const child = Bun.spawn(command, {
    env,
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: 15_000,
  });
  const [code, stdout] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  assert(code === 0, `${command.at(-1)} exit`);
  return stdout.trim();
}
