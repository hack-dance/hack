import { lstat } from "node:fs/promises";
import { join } from "node:path";
import { writeTextFileAtomicIfChanged } from "./fs.ts";
import { HACK_VERSION } from "./hack-version.ts";

const VERSION_FILE = ".global-install-version";
const VERSION = /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?$/;

/** Successful global setup records which CLI last configured this home. Older homes can be unmarked. */
export function recordGlobalInstallVersion(
  home: string,
  version = HACK_VERSION
) {
  return writeTextFileAtomicIfChanged(
    join(home, VERSION_FILE),
    `${version}\n`,
    { noFollowTarget: true, createMode: 0o600 }
  );
}

export async function globalInstallVersion(
  home: string
): Promise<string | null> {
  const path = join(home, VERSION_FILE);
  const info = await lstat(path).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") {
      return null;
    }
    throw error;
  });
  if (!info) {
    return null;
  }
  if (!info.isFile() || info.size > 128) {
    throw new Error("Invalid global setup version record.");
  }
  const version = (await Bun.file(path).slice(0, 129).text()).trim();
  if (!VERSION.test(version)) {
    throw new Error("Invalid global setup version record.");
  }
  return version;
}
