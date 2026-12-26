import { dlopen, FFIType, ptr } from "bun:ffi";
import { closeSync, readdirSync } from "node:fs";
import { closeOnExec, inheritable } from "../../src/lib/descriptor-flags.ts";

const LEASE = "HACK_CANDIDATE_LEASE_FD";

// Match the original spawn boundary. For example, a shell's fd 9 can
// hold a lock that must not reach the CLI or survive in a detached service.
function preserveStandardStreamsOnly() {
  const directory = process.platform === "darwin" ? "/dev/fd" : "/proc/self/fd";
  for (const name of readdirSync(directory)) {
    const fd = Number(name);
    if (fd >= 3 && inheritable(fd) && !closeOnExec(fd)) {
      throw new Error("Could not isolate candidate file descriptors.");
    }
  }
}

// execve needs a null-terminated array of pointers to null-terminated strings.
// Keep the buffers live until the call returns (only possible on failure).
function vector(values: string[], storage: Buffer[]) {
  const pointers = new BigUint64Array(values.length + 1);
  for (const [index, value] of values.entries()) {
    if (value.includes("\0")) {
      throw new Error("Invalid candidate launch argument.");
    }
    const bytes = Buffer.from(`${value}\0`);
    storage.push(bytes);
    pointers[index] = BigInt(ptr(bytes));
  }
  return pointers;
}

/**
 * A foreground manager and its child both get the terminal's Ctrl-C. Forwarding
 * it again can turn a graceful Compose stop into a forced exit. Replace the
 * manager so the original PID owns signals and the terminal for the whole run.
 *
 * Bun 1.4.4 process.execve closes even non-CLOEXEC descriptors. Use POSIX execve
 * so dup carries the shared lifetime lock without unlocking between processes.
 * The selection lock and the manager's other descriptors close at exec.
 */
export function execCandidate(options: {
  readonly executable: string;
  readonly args: string[];
  readonly env: NodeJS.ProcessEnv;
  readonly lease: number;
}): never {
  preserveStandardStreamsOnly();
  const library = dlopen(
    process.platform === "darwin" ? "/usr/lib/libSystem.B.dylib" : "libc.so.6",
    {
      dup: { args: [FFIType.i32], returns: FFIType.i32 },
      execve: {
        args: [FFIType.ptr, FFIType.ptr, FFIType.ptr],
        returns: FFIType.i32,
      },
    }
  );
  const storage: Buffer[] = [];
  // ptr() returns a number. Keep the arrays themselves reachable through
  // the FFI call, just like the buffers containing their strings.
  let argv: BigUint64Array | undefined;
  let envp: BigUint64Array | undefined;
  const fd = library.symbols.dup(options.lease);
  try {
    if (fd < 3) {
      throw new Error("Could not retain the candidate launch lock.");
    }
    argv = vector([options.executable, ...options.args], storage);
    const environment = { ...options.env, [LEASE]: String(fd) };
    envp = vector(
      Object.entries(environment).flatMap(([key, value]) =>
        value === undefined ? [] : [`${key}=${value}`]
      ),
      storage
    );
    const [program] = storage;
    if (program) {
      library.symbols.execve(ptr(program), ptr(argv), ptr(envp));
    }
    throw new Error("Could not start the verified candidate.");
  } finally {
    argv?.fill(0n);
    envp?.fill(0n);
    for (const bytes of storage) {
      bytes.fill(0);
    }
    if (fd >= 0) {
      closeSync(fd);
    }
    library.close();
  }
}
