import { dlopen, FFIType as T } from "bun:ffi";

const mac = process.platform === "darwin";
const F_GETFD = 1;
const F_SETFD = 2;
const FD_CLOEXEC = 1;
const stackVararg = mac && process.arch === "arm64";
const { symbols } = dlopen(mac ? "/usr/lib/libSystem.B.dylib" : "libc.so.6", {
  fcntl: {
    args: new Array<T>(stackVararg ? 9 : 3).fill(T.i32),
    returns: T.i32,
  },
});

// Apple arm64 passes the variadic argument on the stack. Fill the eight
// integer registers in the fixed FFI signature to place it there.
export function fcntl(fd: number, command: number, value = 0) {
  return stackVararg
    ? symbols.fcntl(fd, command, 0, 0, 0, 0, 0, 0, value)
    : symbols.fcntl(fd, command, value);
}

export function closeOnExec(fd: number): boolean {
  return (
    fcntl(fd, F_SETFD, FD_CLOEXEC) === 0 && fcntl(fd, F_GETFD) === FD_CLOEXEC
  );
}

export function inheritable(fd: number): boolean {
  // Reading /proc/self/fd or /dev/fd also lists the directory descriptor,
  // which is already closed by the time we inspect it.
  const flags = fcntl(fd, F_GETFD);
  return flags !== -1 && (flags & FD_CLOEXEC) === 0;
}
