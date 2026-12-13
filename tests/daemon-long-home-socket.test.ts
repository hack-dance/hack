import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  stat,
  symlink,
  writeFile,
} from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { checkDaemonStatus } from "../src/commands/doctor-install-checks.ts";
import { DAEMON_CLI_VERSION, requestDaemonJson } from "../src/daemon/client.ts";
import {
  daemonHomeSocketHash,
  daemonRuntimeSocketDir,
  daemonRuntimeUserDirName,
  maxUnixSocketPathBytes,
  resolveDaemonPaths,
} from "../src/daemon/paths.ts";
import {
  findDaemonSocketOwnersFromProc,
  parseLsofDaemonSocketOwners,
  proveOwnedDaemonProcess,
  readDaemonPid,
} from "../src/daemon/process.ts";
import { runDaemon } from "../src/daemon/server.ts";
import {
  diagnoseDaemonPaths,
  diagnoseDaemonSocketPathLengths,
  secureRuntimeSocketDirectory,
  writeSocketPathRecord,
} from "../src/daemon/socket-permissions.ts";
import { restoreEnv } from "./helpers/env.ts";

/**
 * HACK-3077: daemon sockets stay within OS `sockaddr_un.sun_path` limits
 * (107 bytes on Linux, 103 on macOS) even for a long HACK_HOME, preserving
 * start/status/stop and foreign-pid ownership refusal.
 */

const REPO_INDEX = resolve(import.meta.dir, "..", "index.ts");
const SAFE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin";
const UID = process.getuid?.() ?? -1;

let sandboxDir: string | null = null;
const trackedPidFiles: string[] = [];

beforeEach(async () => {
  sandboxDir = await mkdtemp("/tmp/h3077-");
  await chmod(sandboxDir, 0o755);
});

afterEach(async () => {
  for (const pidPath of trackedPidFiles.splice(0)) {
    const pid = await readDaemonPid({ pidPath }).catch(() => null);
    if (pid !== null) {
      try {
        process.kill(pid, "SIGKILL");
      } catch {
        // Already exited.
      }
    }
  }
  if (sandboxDir) {
    await rm(sandboxDir, { recursive: true, force: true });
    sandboxDir = null;
  }
});

async function makeSafeDir(path: string, mode = 0o755): Promise<string> {
  await mkdir(path, { recursive: true });
  const parts: string[] = [];
  let cur = resolve(path);
  const stop = sandboxDir ? resolve(sandboxDir) : "/";
  while (cur !== stop && cur !== dirname(cur)) {
    parts.unshift(cur);
    cur = dirname(cur);
  }
  for (const dir of parts) {
    await chmod(dir, mode);
  }
  return path;
}

async function makeLongHackHome(label: string): Promise<string> {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const deep = join(
    sandboxDir,
    label,
    "very-long-workspace-segment-alpha",
    "very-long-workspace-segment-beta",
    "very-long-workspace-segment-gamma",
    "hack-home"
  );
  await makeSafeDir(deep, 0o755);
  const directSocket = resolve(deep, "daemon", "hackd.sock");
  expect(Buffer.byteLength(directSocket)).toBeGreaterThan(120);
  return deep;
}

async function runHackCli(opts: {
  readonly args: readonly string[];
  readonly hackHome: string;
  readonly home: string;
  readonly xdgRuntimeDir?: string;
}): Promise<{
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}> {
  const env: Record<string, string> = {
    PATH: SAFE_PATH,
    HOME: opts.home,
    HACK_HOME: opts.hackHome,
    DOCKER_HOST: `unix://${join(opts.home, "docker.sock")}`,
    HACK_LAUNCHD_DISABLE: "1",
    HACK_SYSTEMD_DISABLE: "1",
    HACK_DAEMON_DISABLE_DOCKER_EVENTS: "1",
    HACK_LOGGER: "console",
  };
  if (opts.xdgRuntimeDir !== undefined) {
    env.XDG_RUNTIME_DIR = opts.xdgRuntimeDir;
  }
  const proc = Bun.spawn([process.execPath, REPO_INDEX, ...opts.args], {
    env,
    stdout: "pipe",
    stderr: "pipe",
    stdin: "ignore",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

test("short HACK_HOME keeps all daemon sockets directly under daemon root", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const shortHome = await makeSafeDir(join(sandboxDir, "s"));
  for (const platform of ["linux", "darwin"] as const) {
    const paths = resolveDaemonPaths({
      home: shortHome,
      platform,
      env: {},
    });
    expect(daemonRuntimeSocketDir(paths)).toBeNull();
    expect(paths.socketPath).toBe(join(paths.root, "hackd.sock"));
    expect(paths.daemonInternalSocketPath).toBe(
      join(paths.root, "hackd.internal.sock")
    );
    expect(paths.gatewayInternalSocketPath).toBe(
      join(paths.root, "gateway.internal.sock")
    );
    expect(diagnoseDaemonPaths({ paths, platform })).toBeNull();
  }
});

test("long HACK_HOME redirects over-limit sockets to a short per-user runtime directory on Linux and macOS", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const longHome = await makeLongHackHome("unit");
  const xdg = await makeSafeDir(join(sandboxDir, "rt"), 0o700);
  const realXdg = await realpath(xdg);

  for (const platform of ["linux", "darwin"] as const) {
    const limit = maxUnixSocketPathBytes(platform);
    const paths = resolveDaemonPaths({
      home: longHome,
      platform,
      env: { XDG_RUNTIME_DIR: xdg },
      uid: UID,
    });
    const hash = daemonHomeSocketHash({ daemonRoot: paths.root });
    const expectedDir = resolve(realXdg, daemonRuntimeUserDirName(UID), hash);

    expect(daemonRuntimeSocketDir(paths)).toBe(expectedDir);
    expect(paths.socketPath).toBe(join(expectedDir, "hackd.sock"));
    expect(paths.daemonInternalSocketPath).toBe(
      join(expectedDir, "hackd.internal.sock")
    );
    expect(paths.gatewayInternalSocketPath).toBe(
      join(expectedDir, "gateway.internal.sock")
    );
    expect(Buffer.byteLength(paths.socketPath)).toBeLessThanOrEqual(limit);
    expect(
      Buffer.byteLength(paths.daemonInternalSocketPath)
    ).toBeLessThanOrEqual(limit);
    expect(
      Buffer.byteLength(paths.gatewayInternalSocketPath)
    ).toBeLessThanOrEqual(limit);
    expect(diagnoseDaemonPaths({ paths, platform })).toBeNull();
  }
});

test("medium HACK_HOME redirects only the sockets that exceed the platform limit", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  // Construct a home where hackd.sock is 100 bytes (fits macOS 103-byte limit)
  // while hackd.internal.sock (109) and gateway.internal.sock (111) exceed it.
  const base = join(sandboxDir, "m");
  const targetHomeLen = 100 - "/.hack/daemon/hackd.sock".length;
  const padLen = Math.max(1, targetHomeLen - base.length - 1);
  const mediumHome = await makeSafeDir(join(base, "x".repeat(padLen)));
  const xdg = await makeSafeDir(join(sandboxDir, "rtm"), 0o700);

  const paths = resolveDaemonPaths({
    home: mediumHome,
    platform: "darwin",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  expect(Buffer.byteLength(join(paths.root, "hackd.sock"))).toBe(100);
  expect(paths.socketPath).toBe(join(paths.root, "hackd.sock"));
  const runtimeDir = daemonRuntimeSocketDir(paths);
  expect(runtimeDir).not.toBeNull();
  if (runtimeDir === null) {
    throw new Error("Expected runtime socket directory for internal sockets");
  }
  expect(dirname(paths.daemonInternalSocketPath)).toBe(runtimeDir);
  expect(dirname(paths.gatewayInternalSocketPath)).toBe(runtimeDir);
  expect(diagnoseDaemonPaths({ paths, platform: "darwin" })).toBeNull();
});

test("hackd.socket-path record is honored when valid and rejected when tampered", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const longHome = await makeLongHackHome("rec");
  const xdg = await makeSafeDir(join(sandboxDir, "r1"), 0o700);
  const pathsWithXdg = resolveDaemonPaths({
    home: longHome,
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  const runtimeDir = daemonRuntimeSocketDir(pathsWithXdg);
  expect(runtimeDir).not.toBeNull();
  if (!runtimeDir) {
    throw new Error("Expected runtimeDir");
  }
  await makeSafeDir(pathsWithXdg.root, 0o700);
  await secureRuntimeSocketDirectory({ socketDir: runtimeDir });
  await writeSocketPathRecord({
    recordPath: pathsWithXdg.socketPathRecordPath,
    socketPath: pathsWithXdg.socketPath,
  });

  // Valid record is honored even when XDG_RUNTIME_DIR is unset.
  const pathsWithoutXdg = resolveDaemonPaths({
    home: longHome,
    env: {},
    uid: UID,
  });
  expect(pathsWithoutXdg.socketPath).toBe(pathsWithXdg.socketPath);

  // Group-writable record file is rejected (falls back to /tmp instead).
  await chmod(pathsWithXdg.socketPathRecordPath, 0o660);
  const afterWritable = resolveDaemonPaths({
    home: longHome,
    env: {},
    uid: UID,
  });
  expect(afterWritable.socketPath).not.toBe(pathsWithXdg.socketPath);

  // Record pointing to another home's hash is rejected.
  await writeSocketPathRecord({
    recordPath: pathsWithXdg.socketPathRecordPath,
    socketPath: join(
      dirname(runtimeDir),
      "000000000000000000000000",
      "hackd.sock"
    ),
  });
  const afterWrongHash = resolveDaemonPaths({
    home: longHome,
    env: {},
    uid: UID,
  });
  expect(afterWrongHash.socketPath).not.toContain("000000000000000000000000");

  // Non-0700 runtime directory is rejected by the record reader.
  await writeSocketPathRecord({
    recordPath: pathsWithXdg.socketPathRecordPath,
    socketPath: pathsWithXdg.socketPath,
  });
  await chmod(runtimeDir, 0o755);
  const afterLooseDir = resolveDaemonPaths({
    home: longHome,
    env: {},
    uid: UID,
  });
  expect(afterLooseDir.socketPath).not.toBe(pathsWithXdg.socketPath);
});

test("early refusal names exact OS byte limit in diagnoseDaemonPaths, doctor, and runDaemon", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const longHome = await makeLongHackHome("limit");
  const overlyLongBase = await makeSafeDir(
    join(
      sandboxDir,
      "too-long-runtime-base-alpha",
      "too-long-runtime-base-beta",
      "too-long-runtime-base-gamma"
    ),
    0o700
  );

  for (const [platform, expectedLimit, expectedOs] of [
    ["linux", 107, "Linux"],
    ["darwin", 103, "macOS"],
  ] as const) {
    const paths = resolveDaemonPaths({
      home: longHome,
      platform,
      runtimeBaseDirs: [overlyLongBase],
      uid: UID,
    });
    expect(daemonRuntimeSocketDir(paths)).toBeNull();
    const lengthDiag = diagnoseDaemonSocketPathLengths({ paths, platform });
    expect(lengthDiag).not.toBeNull();
    expect(lengthDiag).toContain(`${expectedLimit}-byte ${expectedOs} limit`);

    const fullDiag = diagnoseDaemonPaths({ paths, platform });
    expect(fullDiag).toContain(`${expectedLimit}-byte ${expectedOs} limit`);

    const doctorCheck = await checkDaemonStatus({ paths, platform });
    expect(doctorCheck.status).toBe("warn");
    expect(doctorCheck.message).toContain("hackd cannot start:");
    expect(doctorCheck.message).toContain(
      `${expectedLimit}-byte ${expectedOs} limit`
    );
  }

  // runDaemon refuses early before writing hackd.pid or binding any socket.
  const currentPaths = resolveDaemonPaths({
    home: longHome,
    runtimeBaseDirs: [overlyLongBase],
    uid: UID,
  });
  const currentLimit = maxUnixSocketPathBytes();
  await expect(
    runDaemon({ paths: currentPaths, foreground: true })
  ).rejects.toThrow(`${currentLimit}-byte`);
  expect(await Bun.file(currentPaths.pidPath).exists()).toBe(false);
});

test("secureRuntimeSocketDirectory refuses symlinked dirs and planted entries", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const base = await makeSafeDir(join(sandboxDir, "sec"), 0o755);
  const victim = await makeSafeDir(join(sandboxDir, "victim"), 0o755);
  const userDir = join(base, daemonRuntimeUserDirName(UID));
  await symlink(victim, userDir);
  const socketDir = join(userDir, "abcdef0123456789abcdef01");

  await expect(secureRuntimeSocketDirectory({ socketDir })).rejects.toThrow(
    "not a plain directory"
  );
  // Target directory mode must remain untouched.
  expect((await stat(victim)).mode & 0o777).toBe(0o755);

  // Planted symlink inside the hash directory is refused.
  await rm(userDir);
  await secureRuntimeSocketDirectory({ socketDir });
  expect((await stat(userDir)).mode & 0o777).toBe(0o700);
  expect((await stat(socketDir)).mode & 0o777).toBe(0o700);
  await symlink(victim, join(socketDir, "hackd.sock"));
  await expect(secureRuntimeSocketDirectory({ socketDir })).rejects.toThrow(
    "symbolic link"
  );
});

test("Linux /proc/net/unix ownership proof accepts this long home's runtime socket and rejects foreign hashes", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const longHomeA = await makeLongHackHome("proc-a");
  const longHomeB = await makeLongHackHome("proc-b");
  const xdg = await makeSafeDir(join(sandboxDir, "prt"), 0o700);

  const pathsA = resolveDaemonPaths({
    home: longHomeA,
    platform: "linux",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  const pathsB = resolveDaemonPaths({
    home: longHomeB,
    platform: "linux",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  const runtimeDirA = daemonRuntimeSocketDir(pathsA);
  const runtimeDirB = daemonRuntimeSocketDir(pathsB);
  expect(runtimeDirA).not.toBeNull();
  expect(runtimeDirB).not.toBeNull();
  if (!(runtimeDirA && runtimeDirB)) {
    throw new Error("Expected runtime dirs");
  }
  await makeSafeDir(pathsA.root, 0o700);
  await makeSafeDir(pathsB.root, 0o700);
  await secureRuntimeSocketDirectory({ socketDir: runtimeDirA });
  await secureRuntimeSocketDirectory({ socketDir: runtimeDirB });
  await writeSocketPathRecord({
    recordPath: pathsA.socketPathRecordPath,
    socketPath: pathsA.socketPath,
  });
  // Even if homeB has a forged socket-path record pointing at homeA's socket,
  // homeB's ownership check must reject it because the hash does not match homeB.
  await writeSocketPathRecord({
    recordPath: pathsB.socketPathRecordPath,
    socketPath: pathsA.socketPath,
  });

  const procRoot = await makeSafeDir(join(sandboxDir, "proc"));
  await mkdir(join(procRoot, "net"), { recursive: true });
  await mkdir(join(procRoot, "4242", "fd"), { recursive: true });
  await symlink("socket:[987654]", join(procRoot, "4242", "fd", "7"));
  await writeFile(
    join(procRoot, "net", "unix"),
    [
      "Num       RefCount Protocol Flags    Type St Inode Path",
      `0000000000000000: 00000002 00000000 00010000 0001 01 987654 ${pathsA.socketPath}`,
    ].join("\n")
  );

  // Works for homeA even with XDG_RUNTIME_DIR unset (reads validated record).
  const ownersA = await findDaemonSocketOwnersFromProc({
    daemonRoot: pathsA.root,
    pids: [4242],
    procRoot,
    platform: "linux",
    env: {},
    uid: UID,
  });
  expect(ownersA?.has(4242)).toBe(true);

  // Refuses pid 4242 for homeB despite the copied/forged socket-path record.
  const ownersB = await findDaemonSocketOwnersFromProc({
    daemonRoot: pathsB.root,
    pids: [4242],
    procRoot,
    platform: "linux",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  expect(ownersB?.has(4242)).toBe(false);
});

test("macOS lsof ownership proof accepts this long home's runtime socket and rejects bare relative names or foreign hashes", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const longHomeA = await makeLongHackHome("lsof-a");
  const longHomeB = await makeLongHackHome("lsof-b");
  const xdg = await makeSafeDir(join(sandboxDir, "lrt"), 0o700);

  const pathsA = resolveDaemonPaths({
    home: longHomeA,
    platform: "darwin",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  const pathsB = resolveDaemonPaths({
    home: longHomeB,
    platform: "darwin",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  const runtimeDirA = daemonRuntimeSocketDir(pathsA);
  expect(runtimeDirA).not.toBeNull();
  if (!runtimeDirA) {
    throw new Error("Expected runtimeDirA");
  }
  await makeSafeDir(pathsA.root, 0o700);
  await secureRuntimeSocketDirectory({ socketDir: runtimeDirA });
  await writeSocketPathRecord({
    recordPath: pathsA.socketPathRecordPath,
    socketPath: pathsA.socketPath,
  });

  const lsofLines = ["p5151", `n${pathsA.socketPath}`];
  const ownersA = await parseLsofDaemonSocketOwners({
    daemonRoot: pathsA.root,
    lines: lsofLines,
    platform: "darwin",
    env: {},
    uid: UID,
  });
  expect(ownersA.has(5151)).toBe(true);

  const ownersB = await parseLsofDaemonSocketOwners({
    daemonRoot: pathsB.root,
    lines: lsofLines,
    platform: "darwin",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  expect(ownersB.has(5151)).toBe(false);

  // Bare relative `nhackd.sock` (the old broken fallback) must never prove ownership.
  const bareOwners = await parseLsofDaemonSocketOwners({
    daemonRoot: pathsA.root,
    lines: ["p5151", "nhackd.sock"],
    platform: "darwin",
    env: { XDG_RUNTIME_DIR: xdg },
    uid: UID,
  });
  expect(bareOwners.has(5151)).toBe(false);
});

test("real CLI start, status, and stop work for a short HACK_HOME without redirecting sockets", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const home = await makeSafeDir(join(sandboxDir, "sh"));
  const hackHome = await makeSafeDir(join(sandboxDir, "sh", ".hack"));
  const pidPath = join(hackHome, "daemon", "hackd.pid");
  trackedPidFiles.push(pidPath);

  const start = await runHackCli({
    args: ["daemon", "start"],
    hackHome,
    home,
  });
  expect(start.exitCode).toBe(0);

  const status = await runHackCli({
    args: ["daemon", "status", "--json"],
    hackHome,
    home,
  });
  expect(status.exitCode).toBe(0);
  const parsed = JSON.parse(status.stdout) as {
    status: string;
    api_ok: boolean;
    socket_path: string;
  };
  expect(parsed.status).toBe("running");
  expect(parsed.api_ok).toBe(true);
  expect(parsed.socket_path).toBe(join(hackHome, "daemon", "hackd.sock"));
  expect(
    await Bun.file(join(hackHome, "daemon", "hackd.socket-path")).exists()
  ).toBe(false);

  const stop = await runHackCli({
    args: ["daemon", "stop"],
    hackHome,
    home,
  });
  expect(stop.exitCode).toBe(0);
}, 60_000);

test("real CLI start, status, and stop work for a long HACK_HOME and foreign-pid refusal holds", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const home = await makeSafeDir(join(sandboxDir, "lh"));
  const xdg = await makeSafeDir(join(sandboxDir, "xr"), 0o700);
  const longHomeA = await makeLongHackHome("cli-a");
  const longHomeB = await makeLongHackHome("cli-b");
  const pidPathA = join(longHomeA, "daemon", "hackd.pid");
  trackedPidFiles.push(pidPathA);

  const start = await runHackCli({
    args: ["daemon", "start"],
    hackHome: longHomeA,
    home,
    xdgRuntimeDir: xdg,
  });
  expect(start.exitCode).toBe(0);

  const recordPathA = join(longHomeA, "daemon", "hackd.socket-path");
  const recordInfo = await lstat(recordPathA);
  expect(recordInfo.isFile()).toBe(true);
  expect(recordInfo.mode & 0o777).toBe(0o600);
  const recordedSocket = (await readFile(recordPathA, "utf8")).trim();
  const runtimeDirA = dirname(recordedSocket);
  const userDir = dirname(runtimeDirA);
  expect(Buffer.byteLength(recordedSocket)).toBeLessThanOrEqual(
    maxUnixSocketPathBytes()
  );
  expect((await stat(userDir)).mode & 0o777).toBe(0o700);
  expect((await stat(runtimeDirA)).mode & 0o777).toBe(0o700);

  // Status works even when XDG_RUNTIME_DIR is unset in a later shell.
  const status = await runHackCli({
    args: ["daemon", "status", "--json"],
    hackHome: longHomeA,
    home,
  });
  expect(status.exitCode).toBe(0);
  const parsed = JSON.parse(status.stdout) as {
    status: string;
    api_ok: boolean;
    pid: number;
    socket_path: string;
  };
  expect(parsed.status).toBe("running");
  expect(parsed.api_ok).toBe(true);
  expect(parsed.socket_path).toBe(recordedSocket);

  // Foreign-pid ownership refusal: point homeB's pid (and even a copy of
  // homeA's socket-path record) at homeA's live daemon. homeB must refuse
  // to stop it and leave homeA's daemon running.
  const daemonRootB = await makeSafeDir(join(longHomeB, "daemon"), 0o700);
  await writeFile(join(daemonRootB, "hackd.pid"), `${parsed.pid}\n`);
  await writeSocketPathRecord({
    recordPath: join(daemonRootB, "hackd.socket-path"),
    socketPath: recordedSocket,
  });

  const foreignStop = await runHackCli({
    args: ["daemon", "stop"],
    hackHome: longHomeB,
    home,
    xdgRuntimeDir: xdg,
  });
  expect(foreignStop.exitCode).toBe(1);
  expect(`${foreignStop.stdout}\n${foreignStop.stderr}`).toContain(
    "does not hold this HACK_HOME's daemon socket"
  );
  expect(process.kill(parsed.pid, 0)).toBe(true);

  // Real stop for homeA succeeds even with XDG_RUNTIME_DIR unset, and cleans
  // up the socket, record file, and empty runtime hash directory.
  const stop = await runHackCli({
    args: ["daemon", "stop"],
    hackHome: longHomeA,
    home,
  });
  expect(stop.exitCode).toBe(0);
  expect(await Bun.file(pidPathA).exists()).toBe(false);
  expect(await Bun.file(recordPathA).exists()).toBe(false);
  expect(await Bun.file(recordedSocket).exists()).toBe(false);
  await expect(lstat(runtimeDirA)).rejects.toThrow();
}, 60_000);

test.skipIf(process.platform !== "darwin")(
  "macOS live lsof observes full redirected socket path for a long HACK_HOME daemon",
  async () => {
    if (!sandboxDir) {
      throw new Error("sandboxDir not initialized");
    }
    const home = await makeSafeDir(join(sandboxDir, "mac"));
    const xdg = await makeSafeDir(join(sandboxDir, "mrt"), 0o700);
    const longHome = await makeLongHackHome("mac-live");
    const pidPath = join(longHome, "daemon", "hackd.pid");
    trackedPidFiles.push(pidPath);

    const start = await runHackCli({
      args: ["daemon", "start"],
      hackHome: longHome,
      home,
      xdgRuntimeDir: xdg,
    });
    expect(start.exitCode).toBe(0);

    const pid = await readDaemonPid({ pidPath });
    expect(pid).not.toBeNull();
    if (pid === null) {
      throw new Error("Expected daemon pid");
    }

    const proof = await proveOwnedDaemonProcess({
      pid,
      daemonRoot: join(longHome, "daemon"),
      expectation: { entryFiles: new Set([REPO_INDEX]) },
    });
    expect(proof.kind).toBe("owned");

    const stop = await runHackCli({
      args: ["daemon", "stop"],
      hackHome: longHome,
      home,
    });
    expect(stop.exitCode).toBe(0);
  },
  60_000
);

test("requestDaemonJson refreshes active socket path after daemon relocation on autostart and retry", async () => {
  if (!sandboxDir) {
    throw new Error("sandboxDir not initialized");
  }
  const origHackHome = process.env.HACK_HOME;
  const origXdg = process.env.XDG_RUNTIME_DIR;
  const servers: ReturnType<typeof Bun.serve>[] = [];

  try {
    const longHome = await makeLongHackHome("client-reloc");
    const daemonRoot = await makeSafeDir(join(longHome, "daemon"), 0o700);
    const hash = daemonHomeSocketHash({ daemonRoot });
    const userDirName = daemonRuntimeUserDirName(UID);

    const xdgOld = await makeSafeDir(join(sandboxDir, "xo"), 0o700);
    const xdgNew = await makeSafeDir(join(sandboxDir, "xn"), 0o700);
    const oldDir = join(xdgOld, userDirName, hash);
    const newDir = join(xdgNew, userDirName, hash);
    await secureRuntimeSocketDirectory({ socketDir: oldDir });
    await secureRuntimeSocketDirectory({ socketDir: newDir });
    const oldSocket = join(oldDir, "hackd.sock");
    const newSocket = join(newDir, "hackd.sock");
    const recordPath = join(daemonRoot, "hackd.socket-path");

    // 1. Initial autostart relocation: stale socket-path record points at xdgOld
    //    (socket missing), while the new daemon binds under xdgNew and updates
    //    hackd.socket-path.
    await writeSocketPathRecord({ recordPath, socketPath: oldSocket });
    process.env.HACK_HOME = longHome;
    process.env.XDG_RUNTIME_DIR = xdgNew;

    let autostartCalls = 0;
    const initialRes = await requestDaemonJson({
      path: "/v1/projects",
      autoStart: true,
      ensureReady: async () => {
        autostartCalls += 1;
        const srv = Bun.serve({
          unix: newSocket,
          fetch: (req) => {
            const url = new URL(req.url);
            if (url.pathname === "/v1/status") {
              return Response.json({ version: DAEMON_CLI_VERSION });
            }
            return Response.json({ relocated: "autostart" });
          },
        });
        servers.push(srv);
        await writeSocketPathRecord({ recordPath, socketPath: newSocket });
        return true;
      },
    });
    expect(autostartCalls).toBe(1);
    expect(initialRes?.ok).toBe(true);
    expect(initialRes?.json).toEqual({ relocated: "autostart" });

    // Clean up initial server before testing the retry path.
    while (servers.length > 0) {
      servers.pop()?.stop(true);
    }
    await rm(newSocket, { force: true });

    // 2. Retry relocation: initial socket under xdgOld passes the compatibility
    //    probe (/v1/status) and then goes away before /v1/projects, triggering
    //    the retry autostart which relocates the daemon to xdgNew.
    const xdgRetry = await makeSafeDir(join(sandboxDir, "x2"), 0o700);
    const retryDir = join(xdgRetry, userDirName, hash);
    await secureRuntimeSocketDirectory({ socketDir: retryDir });
    const retrySocket = join(retryDir, "hackd.sock");

    let oldServer: ReturnType<typeof Bun.serve> | null = null;
    oldServer = Bun.serve({
      unix: oldSocket,
      fetch: (req) => {
        const url = new URL(req.url);
        if (url.pathname === "/v1/status") {
          return Response.json({ version: DAEMON_CLI_VERSION });
        }
        // Simulate the old daemon crashing mid-request so requestDaemonRaw
        // fails and enters resolveDaemonJsonResponse's retry path.
        oldServer?.stop(true);
        return new Response("closing", { status: 503 });
      },
    });
    servers.push(oldServer);
    await writeSocketPathRecord({ recordPath, socketPath: oldSocket });
    process.env.XDG_RUNTIME_DIR = xdgRetry;

    let retryCalls = 0;
    const retryRes = await requestDaemonJson({
      path: "/v1/projects",
      autoStart: true,
      ensureReady: async () => {
        retryCalls += 1;
        const srv = Bun.serve({
          unix: retrySocket,
          fetch: () => Response.json({ relocated: "retry" }),
        });
        servers.push(srv);
        await writeSocketPathRecord({ recordPath, socketPath: retrySocket });
        return true;
      },
    });
    expect(retryCalls).toBe(1);
    expect(retryRes?.ok).toBe(true);
    expect(retryRes?.json).toEqual({ relocated: "retry" });
  } finally {
    while (servers.length > 0) {
      servers.pop()?.stop(true);
    }
    restoreEnv("HACK_HOME", origHackHome);
    restoreEnv("XDG_RUNTIME_DIR", origXdg);
  }
});
