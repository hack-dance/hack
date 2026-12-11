import { randomUUID } from "node:crypto";
import {
  closeSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";

/** Exclusively allocated state. A caller-supplied directory is only a parent. */
export function createRunRoot(parent: string) {
  const canonicalParent = realpathSync(parent);
  const path = mkdtempSync(join(canonicalParent, "hnp-"));
  const identity = lstatSync(path);
  // Leave room for the longest fixture socket, including its NUL byte.
  if (
    Buffer.byteLength(join(path, "wp/u/.local/state/hack/daemon.sock")) >= 100
  ) {
    rmSync(path, { recursive: true });
    throw new Error("work-root parent is too long for isolated sockets");
  }
  return {
    path,
    remove() {
      const current = lstatSync(path);
      if (
        current.isSymbolicLink() ||
        current.dev !== identity.dev ||
        current.ino !== identity.ino
      ) {
        throw new Error("run root ownership changed; retained for recovery");
      }
      rmSync(path, { recursive: true });
    },
  };
}

/** Hold the exact created file open until all work and teardown have settled. */
export function acquireRunLock(path: string) {
  mkdirSync(dirname(path), { recursive: true });
  let fd: number;
  try {
    fd = openSync(path, "wx", 0o600);
  } catch (error) {
    throw new Error(
      "benchmark lock unavailable; inspect retained state before recovery",
      { cause: error }
    );
  }
  const identity = fstatSync(fd);
  const token = `${randomUUID()}\npid: ${process.pid}\n`;
  writeFileSync(fd, token);
  let closed = false;
  return {
    release() {
      try {
        const current = lstatSync(path);
        if (
          current.isSymbolicLink() ||
          current.dev !== identity.dev ||
          current.ino !== identity.ino ||
          readFileSync(path, "utf8") !== token
        ) {
          throw new Error("lock ownership changed; retained for recovery");
        }
        rmSync(path);
      } finally {
        if (!closed) {
          closeSync(fd);
        }
        closed = true;
      }
    },
  };
}

/** Attempt every teardown, retain state on any failure, release only after success. */
export async function settleRun(opts: {
  readonly teardowns: readonly (() => Promise<void>)[];
  readonly removeState: () => void;
  readonly releaseLock: () => void;
}) {
  const failures: unknown[] = [];
  for (const teardown of opts.teardowns) {
    try {
      await teardown();
    } catch (error) {
      failures.push(error);
    }
  }
  if (failures.length > 0) {
    throw new AggregateError(
      failures,
      "teardown uncertain; state and lock retained for recovery"
    );
  }
  opts.removeState();
  opts.releaseLock();
}
