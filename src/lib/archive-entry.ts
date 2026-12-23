import {
  closeSync,
  constants,
  fstatSync,
  lstatSync,
  openSync,
  readSync,
} from "node:fs";
import { basename, dirname, join } from "node:path";

const MAX_INVENTORY = 16 * 1024 * 1024;
const RUST_ENTRY = /^[a-f0-9]{64} {2}hack-rust$/m;

// A local-bin symlink leaves the archive intact. Its compiled "hack" is
// the companion, even if "hack-rust" is now missing. This only prevents
// replacing the wrong file. It never authorizes executing a sibling.
function inventoryNamesEntry(file: string): boolean {
  const initial = lstatSync(file, { throwIfNoEntry: false });
  if (!initial) {
    return false;
  }
  if (!initial.isFile()) {
    return true;
  }
  const fd = openSync(
    file,
    constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK
  );
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile() || stat.size > MAX_INVENTORY) {
      return true;
    }
    const data = Buffer.alloc(stat.size);
    let offset = 0;
    while (offset < data.length) {
      const count = readSync(fd, data, offset, data.length - offset, null);
      if (count === 0) {
        return true;
      }
      offset += count;
    }
    return RUST_ENTRY.test(data.toString("utf8"));
  } finally {
    closeSync(fd);
  }
}

export function archiveEntry(executable: string): string | undefined {
  if (basename(executable) === "hack-rust") {
    return executable;
  }
  if (basename(executable) !== "hack") {
    return;
  }
  const dir = dirname(executable);
  const entry = join(dir, "hack-rust");
  try {
    if (
      lstatSync(entry, { throwIfNoEntry: false }) ||
      inventoryNamesEntry(join(dir, "SHA256SUMS"))
    ) {
      return entry;
    }
  } catch {
    // An unreadable or substituted inventory is not permission to write.
    return entry;
  }
}
