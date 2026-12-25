import { fstatSync, lstatSync, realpathSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { closeOnExec } from "./descriptor-flags.ts";

// The Rust entrypoint can replace itself with this executable. Retain the
// verified channel lease here, never in a daemon or user command we start.
export function retainCandidateLease(raw: string): boolean {
  const fd = Number(raw);
  if (!Number.isSafeInteger(fd) || fd < 3 || String(fd) !== raw) {
    return false;
  }
  try {
    const bundle = dirname(realpathSync(process.execPath));
    const lock = lstatSync(resolve(bundle, "../../../.manager.lock"), {
      bigint: true,
    });
    const open = fstatSync(fd, { bigint: true });
    return (
      lock.isFile() &&
      lock.nlink === 1n &&
      lock.uid === BigInt(process.getuid?.() ?? -1) &&
      (lock.mode & 0o7777n) === 0o600n &&
      lock.dev === open.dev &&
      lock.ino === open.ino &&
      closeOnExec(fd)
    );
  } catch {
    return false;
  }
}
