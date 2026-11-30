import { createHash, randomUUID } from "node:crypto";
import { closeSync, constants, mkdtempSync, openSync, rmSync } from "node:fs";
import { readdir, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";

import type { NativeProjectRunScope } from "../backends/native-project-run.ts";

const LIMIT = 64 * 1024;

export const OWNER_STDERR_ARGUMENT = "--internal-owner-stderr-fd=5";
const OWNER_STDERR_FD = 5;

/** After IPC handoff the owner drains its own stderr until it stops. No helper process is needed. */
export function discardNativeOwnerStderr() {
  return consumeStderr(OWNER_STDERR_FD);
}

function consumeStderr(fd: number, capture?: (bytes: Uint8Array) => void) {
  const reader = Bun.file(fd).stream().getReader();
  const done = (async () => {
    while (true) {
      const { done: ended, value } = await reader.read();
      if (ended) {
        return;
      }
      capture?.(value);
    }
  })();
  // A diagnostic read error does not change runtime admission.
  const settled = done.catch(() => undefined);
  return {
    settled,
    async close() {
      await reader.cancel().catch(() => undefined);
      await settled;
    },
  };
}

/**
 * Keep a read descriptor in each process. The launcher captures startup, then
 * the owner drains after accept/disconnect even if a descendant inherited fd 2.
 * The FIFO is unlinked before spawn and never contains a regular file of output.
 */
export function captureNativeOwnerStderr() {
  const directory = mkdtempSync(join(tmpdir(), "hack-owner-"));
  const fifo = join(directory, "stderr");
  let reader: number | undefined;
  let writer: number | undefined;
  try {
    const made = Bun.spawnSync(["/usr/bin/mkfifo", "-m", "600", fifo], {
      env: {},
      stdout: "ignore",
      stderr: "ignore",
      timeout: 5000,
    });
    if (made.exitCode !== 0) {
      throw new Error("Could not open the detached owner's stderr channel.");
    }
    const readFd = openSync(fifo, constants.O_RDONLY | constants.O_NONBLOCK);
    reader = readFd;
    const writeFd = openSync(fifo, constants.O_WRONLY);
    writer = writeFd;
    let bytes = Buffer.alloc(0);
    const stream = consumeStderr(readFd, (chunk) => {
      const end = chunk.subarray(-LIMIT);
      bytes = Buffer.concat([
        bytes.subarray(Math.max(0, bytes.length + end.length - LIMIT)),
        end,
      ]);
    });
    return {
      writer: writeFd,
      reader: readFd,
      spawned() {
        closeSync(writeFd);
        writer = undefined;
      },
      settled: stream.settled,
      tail: () => bytes,
      async close() {
        if (writer !== undefined) {
          closeSync(writer);
        }
        await stream.close();
        closeSync(readFd);
      },
    };
  } catch (error) {
    if (reader !== undefined) {
      closeSync(reader);
    }
    if (writer !== undefined) {
      closeSync(writer);
    }
    throw error;
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

export type NativeOwnerDiagnosticScope = NativeProjectRunScope & {
  readonly authored?: boolean;
};

async function diagnosticPrefix(
  scope: NativeOwnerDiagnosticScope,
  create: boolean
) {
  const mapping = scope.authored
    ? await (
        await import("../backends/native-authored-project-run.ts")
      ).nativeAuthoredRunMappingPath(scope, create)
    : await (
        await import("../backends/native-project-run.ts")
      ).nativeRunMappingPath(scope, create);
  if (!mapping) {
    return;
  }
  const home = createHash("sha256").update(scope.nativeHome).digest("hex");
  return `${mapping}.${home}.`;
}

/** Snapshot previous attempts; concurrent failures always publish distinct files. */
export async function previousNativeOwnerStderr(
  scope: NativeOwnerDiagnosticScope
) {
  const prefix = await diagnosticPrefix(scope, false).catch(() => undefined);
  if (!prefix) {
    return;
  }
  const root = dirname(prefix);
  const name = basename(prefix);
  const files = (await readdir(root)).filter(
    (entry) => entry.startsWith(name) && ATTEMPT.test(entry.slice(name.length))
  );
  return async () => {
    if (files.length && (await diagnosticPrefix(scope, false)) === prefix) {
      await Promise.all(
        files.map((entry) => unlink(join(root, entry)).catch(() => undefined))
      );
    }
  };
}

const ATTEMPT = /^[a-f0-9-]{36}\.owner-stderr$/;

/** The run store is private and excluded from source control; each attempt owns its file. */
export async function saveNativeOwnerStderr(
  scope: NativeOwnerDiagnosticScope,
  bytes: Buffer
) {
  const prefix = await diagnosticPrefix(scope, true);
  if (!prefix) {
    return;
  }
  const path = `${prefix}${randomUUID()}.owner-stderr`;
  await writeFile(path, bytes.subarray(-LIMIT), { mode: 0o600, flag: "wx" });
  return path;
}
