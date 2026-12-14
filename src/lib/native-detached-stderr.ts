import { closeSync, constants, mkdtempSync, openSync, rmSync } from "node:fs";
import { mkdir, readdir, rmdir, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

import type { NativeProjectRunScope } from "../backends/native-project-run.ts";

import {
  hasCode,
  holdDirectory,
  recheckDirectories,
} from "./native-compose-private-state.ts";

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

// A failed owner may exit before it publishes a run mapping. Give that launch
// its own state directory. UUIDv7 orders overlapping attempts across instances.
const FAILED_RUN =
  /^failed-start-[a-f0-9]{8}-[a-f0-9]{4}-7[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/;
const LEGACY_TAIL =
  /^[a-f0-9]{64}\.json\.[a-f0-9]{64}\.[a-f0-9-]{36}\.owner-stderr$/;
const MAX_FAILED_RUNS = 3;
const STDERR_FILE = "owner.stderr";

/**
 * Whether a run-store entry is only a failed launch's saved stderr (a
 * `failed-start-*` directory or a legacy `*.owner-stderr` file): diagnostics,
 * not native project state.
 */
export function isNativeOwnerStderrEntry(name: string): boolean {
  return FAILED_RUN.test(name) || LEGACY_TAIL.test(name);
}

async function runStore(scope: NativeOwnerDiagnosticScope, create: boolean) {
  const mapping = scope.authored
    ? await (
        await import("../backends/native-authored-project-run.ts")
      ).nativeAuthoredRunMappingPath(scope, create)
    : await (
        await import("../backends/native-project-run.ts")
      ).nativeRunMappingPath(scope, create);
  return mapping && dirname(mapping);
}

async function removeFailedRun(path: string, removeEmpty: boolean) {
  const run = await holdDirectory(path, true);
  try {
    try {
      await unlink(join(path, STDERR_FILE));
    } catch (error) {
      if (!hasCode(error, "ENOENT")) {
        throw error;
      }
      // A concurrent failure can still be opening its file. Its own trim
      // will count it once written. Up and down also retire abandoned directories.
      if (!removeEmpty) {
        return;
      }
    }
    await recheckDirectories([run]);
    await rmdir(path);
  } finally {
    await run.file.close();
  }
}

/** Count the project's failed launches across branches, native homes and input formats. */
async function trimFailedRuns(scope: NativeOwnerDiagnosticScope, keep: number) {
  const runs: { readonly name: string; readonly path: string }[] = [];
  for (const authored of [true, false]) {
    const root = await runStore({ ...scope, authored }, false).catch(
      () => undefined
    );
    if (!root) {
      continue;
    }
    const entries = await readdir(root, { withFileTypes: true }).catch(
      () => []
    );
    for (const entry of entries) {
      const path = join(root, entry.name);
      if (entry.isDirectory() && FAILED_RUN.test(entry.name)) {
        runs.push({ name: entry.name, path });
      } else if (entry.isFile() && LEGACY_TAIL.test(entry.name)) {
        await unlink(path).catch(() => undefined);
      }
    }
  }
  runs.sort((a, b) => b.name.localeCompare(a.name));
  for (const run of runs.slice(keep)) {
    // Another up or down can retire the same attempt.
    await removeFailedRun(run.path, keep === 0).catch(() => undefined);
  }
}

/** Retire evidence before the next command, including a down with no live run. */
export function retireNativeOwnerStderr(scope: NativeOwnerDiagnosticScope) {
  return trimFailedRuns(scope, 0).catch(() => undefined);
}

export async function saveNativeOwnerStderr(
  scope: NativeOwnerDiagnosticScope,
  bytes: Buffer
) {
  // A failed owner may never have reached admission. Only a supported authored
  // host should create its run store for that failure.
  const root = await runStore(
    scope,
    !scope.authored || process.platform === "darwin"
  );
  if (!root) {
    return;
  }
  const path = join(root, `failed-start-${Bun.randomUUIDv7()}`);
  await mkdir(path, { mode: 0o700 });
  const file = join(path, STDERR_FILE);
  try {
    await writeFile(file, bytes.subarray(-LIMIT), { mode: 0o600, flag: "wx" });
  } catch (error) {
    await removeFailedRun(path, true).catch(() => undefined);
    throw error;
  }
  await trimFailedRuns(scope, MAX_FAILED_RUNS);
  // Three newer failures may already have superseded this one.
  return (await Bun.file(file).exists()) ? file : undefined;
}
