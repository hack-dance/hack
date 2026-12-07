import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { childEnvironment } from "./child-environment.ts";
import { HackCliError } from "./cli-result.ts";
import { isRecord } from "./guards.ts";
import type { NativeComposeUnusedSeedRemoval } from "./native-compose-command-storage.ts";
import type { NativeComposeIdentity } from "./native-compose-generation.ts";
import { createNativeComposeProbe } from "./native-compose-ownership.ts";
import { assertNativeComposeStorageDockerImage } from "./native-compose-storage-witness-docker.ts";
import {
  nativeComposeStorageDockerImageReference,
  selectNativeComposeStorageDockerDependency,
} from "./native-compose-storage-witness-docker-artifact.ts";
import { findExecutableInPath } from "./shell.ts";

/**
 * Copy one adopted volume into a new Hack-owned target (HACK-2905).
 *
 * Every step runs in the pinned storage witness helper image (never pulled,
 * never another image), with no network, a read-only root filesystem and only
 * the file capabilities GNU tar needs to keep owners, modes and special files.
 * The source is always mounted read-only. One deterministic container name per
 * target fences concurrent or leftover helpers: Docker refuses a second one.
 */

const VOLUME = /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,254}$/;
const STORAGE = /^[a-z0-9][a-z0-9._-]{0,62}$/;
const HASH = /^[a-f0-9]{64}$/;
const NONCE = /^[a-f0-9]{32}$/;
const GIB = 1024 ** 3;
/** Captured helper output is a fixed-size JSON summary, never a manifest. */
const OUTPUT_LIMIT = 64 * 1024;
const SOURCE = "/hack-copy-source";
const TARGET = "/hack-copy-target";
const DEFAULT_COPY_TIMEOUT_MS = 6 * 60 * 60 * 1000;
const DEFAULT_STEP_TIMEOUT_MS = 10 * 60 * 1000;
const OWNER_LABEL = "io.hack.storage-copy.owner";
const TARGET_LABEL = "io.hack.storage-copy.target";

/**
 * The helper program. It is passed with `bun -e`, so it never touches the
 * host filesystem. Its manifest lists, for every entry: type, permission
 * bits, owner, group, size, link count, hard-link group, mtime (files and
 * directories), the sha256 of regular-file bytes or the symlink target or the
 * device number, every extended attribute (POSIX ACLs included) except the
 * target root's witness marker, and the relative path. Sockets are skipped on
 * both sides: GNU tar does not archive them and they carry no data. Only the
 * entry count and the sha256 of the sorted manifest leave the container.
 */
export const NATIVE_COMPOSE_FINISH_COPY_PROGRAM = String.raw`
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const { createHash } = require("node:crypto");
const SOURCE = "${SOURCE}";
const TARGET = "${TARGET}";
const WITNESS = "user.hack.storage.";
const op = process.argv[1];
const fail = (code) => { process.stdout.write(JSON.stringify({ ok: false, code })); process.exit(1); };
const run = (args) => {
  const r = spawnSync(args[0], args.slice(1), { encoding: "utf8", maxBuffer: 1 << 20 });
  if (r.status !== 0) fail(args[0] + "-" + String(r.status));
  return r.stdout;
};
const bytes = (text) => { const v = Number(text.trim().split(/\s+/)[0]); if (!Number.isSafeInteger(v) || v < 0) fail("parse"); return v; };
const present = (path) => { try { fs.lstatSync(path); return true; } catch { return false; } };
const empty = (path) => fs.readdirSync(path).length === 0;
let xattr = null;
const loadXattr = () => {
  if (xattr) return xattr;
  const { dlopen, FFIType } = require("bun:ffi");
  const libc = process.arch === "arm64" ? "/lib/aarch64-linux-gnu/libc.so.6" : "/lib/x86_64-linux-gnu/libc.so.6";
  xattr = dlopen(libc, {
    llistxattr: { args: [FFIType.ptr, FFIType.ptr, FFIType.u64], returns: FFIType.i64 },
    lgetxattr: { args: [FFIType.ptr, FFIType.ptr, FFIType.ptr, FFIType.u64], returns: FFIType.i64 },
  }).symbols;
  return xattr;
};
const attributes = (path) => {
  const { ptr } = require("bun:ffi");
  const x = loadXattr();
  const p = Buffer.concat([path, Buffer.from([0])]);
  const size = Number(x.llistxattr(ptr(p), null, 0n));
  if (size < 0) fail("listxattr");
  if (size === 0) return "";
  const list = Buffer.alloc(size);
  const read = Number(x.llistxattr(ptr(p), ptr(list), BigInt(size)));
  if (read < 0) fail("listxattr");
  const names = list.subarray(0, read).toString("latin1").split("\0").filter((n) => n !== "" && !n.startsWith(WITNESS)).sort();
  return names.map((name) => {
    const n = Buffer.from(name + "\0", "latin1");
    const length = Number(x.lgetxattr(ptr(p), ptr(n), null, 0n));
    if (length < 0) fail("getxattr");
    if (length === 0) return Buffer.from(name, "latin1").toString("hex") + "=";
    const value = Buffer.alloc(length);
    const got = Number(x.lgetxattr(ptr(p), ptr(n), ptr(value), BigInt(length)));
    if (got < 0) fail("getxattr");
    return Buffer.from(name, "latin1").toString("hex") + "=" + value.subarray(0, got).toString("hex");
  }).join(",");
};
const digest = (path) => {
  const hash = createHash("sha256");
  const fd = fs.openSync(path, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW);
  try {
    const chunk = Buffer.alloc(1 << 20);
    for (;;) { const n = fs.readSync(fd, chunk, 0, chunk.length, null); if (n === 0) break; hash.update(chunk.subarray(0, n)); }
  } finally { fs.closeSync(fd); }
  return hash.digest("hex");
};
const manifest = (root) => {
  const base = Buffer.from(root);
  const entries = [];
  const stack = [Buffer.alloc(0)];
  while (stack.length > 0) {
    const relative = stack.pop();
    const path = relative.length === 0 ? base : Buffer.concat([base, Buffer.from("/"), relative]);
    const info = fs.lstatSync(path, { bigint: true });
    if (info.isSocket()) continue;
    entries.push({ relative, path, info });
    if (info.isDirectory()) {
      for (const name of fs.readdirSync(path, { encoding: "buffer" })) {
        stack.push(relative.length === 0 ? name : Buffer.concat([relative, Buffer.from("/"), name]));
      }
    }
  }
  entries.sort((a, b) => Buffer.compare(a.relative, b.relative));
  const groups = new Map();
  const hash = createHash("sha256");
  for (const { relative, path, info } of entries) {
    let type, content = "", group = "";
    if (info.isDirectory()) type = "d";
    else if (info.isSymbolicLink()) { type = "l"; content = fs.readlinkSync(path, { encoding: "buffer" }).toString("hex"); }
    else if (info.isFile()) {
      type = "f";
      if (info.nlink > 1n) {
        const key = info.dev + ":" + info.ino;
        if (!groups.has(key)) groups.set(key, relative.toString("hex"));
        group = groups.get(key);
      }
      content = digest(path);
    } else if (info.isFIFO()) type = "p";
    else if (info.isCharacterDevice()) { type = "c"; content = String(info.rdev); }
    else if (info.isBlockDevice()) { type = "b"; content = String(info.rdev); }
    else fail("type");
    const line = [
      type,
      (Number(info.mode) & 0o7777).toString(8),
      String(info.uid),
      String(info.gid),
      type === "f" ? String(info.size) : "",
      type === "d" ? "" : String(info.nlink),
      group,
      type === "f" || type === "d" ? String(info.mtimeNs) : "",
      content,
      attributes(path),
      relative.length === 0 ? "." : relative.toString("hex"),
    ].join("\t");
    hash.update(line + "\n");
  }
  return { count: entries.length, sha256: hash.digest("hex") };
};
if (op === "measure") {
  const free = present(TARGET) ? TARGET : SOURCE;
  const avail = run(["df", "-B1", "--output=avail", free]).trim().split("\n").at(-1);
  process.stdout.write(JSON.stringify({ ok: true,
    allocated: bytes(run(["du", "-sB1", "--one-file-system", SOURCE])),
    apparent: bytes(run(["du", "-sb", "--apparent-size", "--one-file-system", SOURCE])),
    free: bytes(avail ?? "") }));
} else if (op === "empty") {
  run(["find", TARGET, "-xdev", "-mindepth", "1", "-delete"]);
  if (!empty(TARGET)) fail("not-empty");
  process.stdout.write(JSON.stringify({ ok: true }));
} else if (op === "copy") {
  if (!empty(TARGET)) fail("not-empty");
  const flags = "--xattrs --xattrs-include='*' --xattrs-exclude='" + WITNESS + "*' --acls --numeric-owner";
  run(["bash", "-o", "pipefail", "-c",
    "tar -C " + SOURCE + " --format=posix " + flags + " --sparse --one-file-system -cpf - . | tar -C " + TARGET + " " + flags + " --same-owner --same-permissions -xpf -"]);
  process.stdout.write(JSON.stringify({ ok: true }));
} else if (op === "manifest") {
  process.stdout.write(JSON.stringify({ ok: true, source: manifest(SOURCE), target: manifest(TARGET) }));
} else {
  fail("operation");
}
`;

export type NativeComposeFinishCopyMeasure = {
  /** Allocated bytes (`du -sB1`); holes in sparse files do not count. */
  readonly allocated: number;
  /** Apparent bytes (`du -sb --apparent-size`). */
  readonly apparent: number;
  /** Free bytes on the Docker data root (`df --output=avail`). */
  readonly free: number;
};

export type NativeComposeFinishCopyResult = NativeComposeFinishCopyMeasure & {
  readonly count: number;
  readonly sha256: string;
  readonly copyMs: number;
  readonly verifyMs: number;
};

/** Free space a copy needs: its allocated size plus max(10 %, 1 GiB). */
export function nativeComposeFinishCopyRequiredBytes(
  allocated: number
): number {
  return allocated + Math.max(Math.ceil(allocated / 10), GIB);
}

function formatGib(value: number): string {
  return `${(value / GIB).toFixed(1)} GiB`;
}

/** Refuse before any effect unless free ≥ allocated + max(10 %, 1 GiB). The
 * sentence carries the storage name and both numbers, rounded and exact. */
export function assertNativeComposeFinishCopySpace(opts: {
  readonly storage: string;
  readonly measure: NativeComposeFinishCopyMeasure;
}): void {
  const needed = nativeComposeFinishCopyRequiredBytes(opts.measure.allocated);
  if (opts.measure.free >= needed) {
    return;
  }
  throw new HackCliError({
    code: "E_NO_SPACE",
    message: `Not enough free disk to copy storage ${opts.storage}: needs ${formatGib(needed)} (${needed} bytes), ${formatGib(opts.measure.free)} free (${opts.measure.free} bytes). Free disk space, then run it again.`,
  });
}

function refuse(): never {
  throw new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message:
      "Storage copy refused: the source, target or helper is not in the expected state. The target is not used. Values omitted.",
  });
}

function measureValid(value: unknown): value is NativeComposeFinishCopyMeasure {
  return (
    isRecord(value) &&
    [value.allocated, value.apparent, value.free].every(
      (item) =>
        typeof item === "number" && Number.isSafeInteger(item) && item >= 0
    )
  );
}
function summaryValid(
  value: unknown
): value is { readonly count: number; readonly sha256: string } {
  return (
    isRecord(value) &&
    typeof value.count === "number" &&
    Number.isSafeInteger(value.count) &&
    value.count > 0 &&
    typeof value.sha256 === "string" &&
    HASH.test(value.sha256)
  );
}

/** Pure decision: a verified copy has equal entry counts and manifest hashes. */
export function nativeComposeFinishCopyManifestsMatch(value: unknown): {
  readonly count: number;
  readonly sha256: string;
} {
  if (
    !(
      isRecord(value) &&
      value.ok === true &&
      summaryValid(value.source) &&
      summaryValid(value.target) &&
      value.source.count === value.target.count &&
      value.source.sha256 === value.target.sha256
    )
  ) {
    throw new HackCliError({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message:
        "The copied storage does not match its source. The target is not used; the original is unchanged. Values omitted.",
    });
  }
  return { count: value.source.count, sha256: value.source.sha256 };
}

type Run = (opts: {
  readonly args: readonly string[];
  readonly timeoutMs: number;
  readonly signal: AbortSignal;
}) => Promise<{ readonly exitCode: number; readonly stdout: string }>;

/** Bounded docker client run; the caller owns the container it names. */
async function runDocker(opts: {
  readonly args: readonly string[];
  readonly timeoutMs: number;
  readonly signal: AbortSignal;
}): Promise<{ readonly exitCode: number; readonly stdout: string }> {
  const docker = findExecutableInPath("docker") ?? refuse();
  if (opts.signal.aborted) {
    return refuse();
  }
  const child = Bun.spawn([docker, ...opts.args], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "ignore",
    env: childEnvironment(),
  });
  const stop = () => child.kill("SIGKILL");
  const timer = setTimeout(stop, opts.timeoutMs);
  opts.signal.addEventListener("abort", stop, { once: true });
  try {
    const chunks: Uint8Array[] = [];
    let size = 0;
    const reader = child.stdout.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      size += value.byteLength;
      if (size > OUTPUT_LIMIT) {
        stop();
        await reader.cancel();
        break;
      }
      chunks.push(value);
    }
    const exitCode = await child.exited;
    if (size > OUTPUT_LIMIT || child.signalCode !== null) {
      return refuse();
    }
    return { exitCode, stdout: Buffer.concat(chunks).toString("utf8") };
  } finally {
    clearTimeout(timer);
    opts.signal.removeEventListener("abort", stop);
  }
}

/** The one helper container name a target may have at a time. */
export function nativeComposeFinishCopyContainerName(target: string): string {
  return `hack-storage-copy-${createHash("sha256").update(target).digest("hex").slice(0, 32)}`;
}

/** Docker argv for one helper step; exported for the policy test. */
export function nativeComposeFinishCopyArgs(opts: {
  readonly image: string;
  readonly platform: string;
  readonly ownerToken: string;
  readonly operation: "measure" | "empty" | "copy" | "manifest";
  readonly source: string | null;
  readonly target: string | null;
}): readonly string[] {
  const { operation, source, target } = opts;
  if (
    (source !== null && !VOLUME.test(source)) ||
    (target !== null && !VOLUME.test(target)) ||
    source === target ||
    (operation !== "measure" && target === null) ||
    (operation !== "empty" && source === null) ||
    (operation === "empty" && source !== null)
  ) {
    return refuse();
  }
  const fence = target ?? source ?? refuse();
  return [
    "run",
    "--rm",
    "--name",
    nativeComposeFinishCopyContainerName(fence),
    "--pull",
    "never",
    "--platform",
    opts.platform,
    "--user",
    "0:0",
    "--read-only",
    "--network",
    "none",
    "--cap-drop",
    "ALL",
    // Root keeps numeric owners and modes only with these file capabilities.
    ...[
      "CHOWN",
      "DAC_OVERRIDE",
      "DAC_READ_SEARCH",
      "FOWNER",
      "FSETID",
      "MKNOD",
      "SETFCAP",
    ].flatMap((capability) => ["--cap-add", capability]),
    "--security-opt",
    "no-new-privileges:true",
    "--pids-limit",
    "64",
    "--restart",
    "no",
    "--log-driver",
    "none",
    "--label",
    `${OWNER_LABEL}=${opts.ownerToken}`,
    "--label",
    `${TARGET_LABEL}=${fence}`,
    ...(source === null
      ? []
      : [
          "--mount",
          `type=volume,src=${source},dst=${SOURCE},readonly,volume-nocopy`,
        ]),
    ...(target === null
      ? []
      : ["--mount", `type=volume,src=${target},dst=${TARGET},volume-nocopy`]),
    "--entrypoint",
    "/usr/local/bin/bun",
    opts.image,
    "--no-env-file",
    "-e",
    NATIVE_COMPOSE_FINISH_COPY_PROGRAM,
    operation,
  ];
}

export type NativeComposeFinishCopy = {
  measure(opts: {
    readonly source: string;
    readonly target?: string;
  }): Promise<NativeComposeFinishCopyMeasure>;
  /** Remove every entry below the target root; the root and its xattrs stay. */
  empty(opts: { readonly target: string }): Promise<void>;
  /** Space check, copy into an empty target, then manifest compare. */
  copy(opts: {
    readonly storage: string;
    readonly source: string;
    readonly target: string;
  }): Promise<NativeComposeFinishCopyResult>;
  /** Manifest compare only; throws when the target differs from its source. */
  verify(opts: {
    readonly source: string;
    readonly target: string;
  }): Promise<{ readonly count: number; readonly sha256: string }>;
};

/**
 * Bind the helper to the pinned image cataloged for this daemon. The target
 * must carry this instance's owner labels: a copy never writes into a volume
 * the native owner did not provision.
 */
export async function createNativeComposeFinishCopy(opts: {
  readonly identity: Pick<
    NativeComposeIdentity,
    "composeProject" | "ownerToken"
  >;
  readonly signal: AbortSignal;
  readonly copyTimeoutMs?: number;
  readonly run?: Run;
}): Promise<NativeComposeFinishCopy> {
  const { identity, signal } = opts;
  const run = opts.run ?? runDocker;
  const probe = createNativeComposeProbe({ signal });
  const daemon: unknown = JSON.parse(
    await probe([
      "info",
      "--format",
      '{"id":{{json .ID}},"os":{{json .OSType}},"arch":{{json .Architecture}}}',
    ])
  );
  if (!(isRecord(daemon) && typeof daemon.id === "string")) {
    return refuse();
  }
  const dependency = selectNativeComposeStorageDockerDependency({
    daemon,
    engineId: daemon.id,
  });
  await assertNativeComposeStorageDockerImage(probe, dependency);
  const image = nativeComposeStorageDockerImageReference(dependency.artifact);
  const assertTarget = async (target: string) => {
    const text = await createNativeComposeProbe({ signal })([
      "volume",
      "inspect",
      "--format",
      '{"project":{{json (index .Labels "com.docker.compose.project")}},"instance":{{json (index .Labels "io.hack.native-config.instance")}},"owner":{{json (index .Labels "io.hack.native-config.owner")}},"driver":{{json .Driver}}}',
      target,
    ]);
    const value: unknown = JSON.parse(text);
    if (
      !(
        isRecord(value) &&
        value.project === identity.composeProject &&
        value.instance === identity.composeProject &&
        value.owner === identity.ownerToken &&
        value.driver === "local"
      )
    ) {
      return refuse();
    }
  };
  const removeOwnHelper = async (name: string) => {
    const cleanup = new AbortController().signal;
    const labels = await runDocker({
      args: [
        "container",
        "inspect",
        "--format",
        `{{json (index .Config.Labels "${OWNER_LABEL}")}}`,
        name,
      ],
      timeoutMs: 60_000,
      signal: cleanup,
    });
    if (
      labels.exitCode === 0 &&
      labels.stdout.trim() === JSON.stringify(identity.ownerToken)
    ) {
      await runDocker({
        args: ["container", "rm", "-f", name],
        timeoutMs: 60_000,
        signal: cleanup,
      });
    }
  };
  const step = async (input: {
    readonly operation: "measure" | "empty" | "copy" | "manifest";
    readonly source: string | null;
    readonly target: string | null;
    readonly timeoutMs: number;
  }): Promise<Record<string, unknown>> => {
    if (input.target !== null) {
      await assertTarget(input.target);
    }
    const args = nativeComposeFinishCopyArgs({
      image,
      platform: dependency.artifact.platform,
      ownerToken: identity.ownerToken,
      operation: input.operation,
      source: input.source,
      target: input.target,
    });
    let result: { readonly exitCode: number; readonly stdout: string };
    try {
      result = await run({ args, timeoutMs: input.timeoutMs, signal });
    } catch (error) {
      // A killed client leaves its container running: stop only our own
      // deterministic, labelled helper; the target stays unusable.
      await removeOwnHelper(
        nativeComposeFinishCopyContainerName(
          input.target ?? input.source ?? refuse()
        )
      ).catch(() => undefined);
      throw error;
    }
    let value: unknown;
    try {
      value = JSON.parse(result.stdout);
    } catch {
      return refuse();
    }
    if (!(isRecord(value) && value.ok === true && result.exitCode === 0)) {
      return refuse();
    }
    return value;
  };
  const measure = async (input: {
    readonly source: string;
    readonly target?: string;
  }) => {
    const value = await step({
      operation: "measure",
      source: input.source,
      target: input.target ?? null,
      timeoutMs: DEFAULT_STEP_TIMEOUT_MS,
    });
    if (!measureValid(value)) {
      return refuse();
    }
    return Object.freeze({
      allocated: value.allocated,
      apparent: value.apparent,
      free: value.free,
    });
  };
  const verify = async (input: {
    readonly source: string;
    readonly target: string;
  }) =>
    nativeComposeFinishCopyManifestsMatch(
      await step({
        operation: "manifest",
        source: input.source,
        target: input.target,
        timeoutMs: opts.copyTimeoutMs ?? DEFAULT_COPY_TIMEOUT_MS,
      })
    );
  return Object.freeze({
    measure,
    async empty(input: { readonly target: string }) {
      await step({
        operation: "empty",
        source: null,
        target: input.target,
        timeoutMs: DEFAULT_STEP_TIMEOUT_MS,
      });
    },
    async copy(input: {
      readonly storage: string;
      readonly source: string;
      readonly target: string;
    }) {
      if (!STORAGE.test(input.storage)) {
        return refuse();
      }
      // Re-measured per volume: earlier copies consumed free space.
      const measured = await measure(input);
      assertNativeComposeFinishCopySpace({
        storage: input.storage,
        measure: measured,
      });
      const started = performance.now();
      await step({
        operation: "copy",
        source: input.source,
        target: input.target,
        timeoutMs: opts.copyTimeoutMs ?? DEFAULT_COPY_TIMEOUT_MS,
      });
      const copied = performance.now();
      const summary = await verify(input);
      return Object.freeze({
        ...measured,
        ...summary,
        copyMs: Math.round(copied - started),
        verifyMs: Math.round(performance.now() - copied),
      });
    },
    verify,
  });
}

/**
 * Engine side of abandoning an unused seed. A target is removed only when its
 * labels name this instance and owner, its `storage-provision` nonce has a
 * private provision record in this checkout naming exactly that volume, an
 * enrolled target still has its enrolled birth, and no container (running or
 * stopped) references it. `docker volume rm` runs without force, so the engine
 * refuses a volume still in use as well. An absent target is already done.
 */
export const removeNativeComposeUnusedSeedVolumes: NativeComposeUnusedSeedRemoval =
  async ({ identity, targets, signal }) => {
    const probe = createNativeComposeProbe({ signal });
    for (const target of targets) {
      if (!VOLUME.test(target.name)) {
        return refuse();
      }
      const names = (
        await probe(["volume", "ls", "-q", "--filter", `name=^${target.name}$`])
      )
        .trim()
        .split("\n")
        .filter((name) => name === target.name);
      if (names.length === 0) {
        continue;
      }
      const value: unknown = JSON.parse(
        await probe([
          "volume",
          "inspect",
          "--format",
          '{"createdAt":{{json .CreatedAt}},"project":{{json (index .Labels "com.docker.compose.project")}},"instance":{{json (index .Labels "io.hack.native-config.instance")}},"owner":{{json (index .Labels "io.hack.native-config.owner")}},"storage":{{json (index .Labels "io.hack.native-config.storage")}},"provision":{{json (index .Labels "io.hack.native-config.storage-provision")}}}',
          target.name,
        ])
      );
      if (
        !(
          isRecord(value) &&
          value.project === identity.composeProject &&
          value.instance === identity.composeProject &&
          value.owner === identity.ownerToken &&
          value.storage === target.storage &&
          typeof value.provision === "string" &&
          NONCE.test(value.provision) &&
          (target.createdAt === null || value.createdAt === target.createdAt)
        )
      ) {
        return refuse();
      }
      const record: unknown = JSON.parse(
        await readFile(
          join(
            identity.checkoutRoot,
            ".hack",
            ".internal",
            "native-compose",
            identity.instanceId,
            "storage-provisions",
            value.provision,
            "intent.json"
          ),
          "utf8"
        ).catch(() => refuse())
      );
      if (
        !(
          isRecord(record) &&
          record.name === target.name &&
          record.storage === target.storage &&
          record.ownerToken === identity.ownerToken &&
          record.runtimeIdentity === identity.composeProject &&
          record.nonce === value.provision
        )
      ) {
        return refuse();
      }
      const holders = (
        await probe([
          "container",
          "ls",
          "-a",
          "-q",
          "--no-trunc",
          "--filter",
          `volume=${target.name}`,
        ])
      ).trim();
      if (holders !== "") {
        return refuse();
      }
      const removed = (await probe(["volume", "rm", target.name])).trim();
      if (removed !== target.name) {
        return refuse();
      }
    }
  };
