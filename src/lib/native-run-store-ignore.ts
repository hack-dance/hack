import { lstat } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import { isRecord } from "./guards.ts";
import {
  ProjectsRegistryLockTimeoutError,
  withProjectsRegistryLock,
} from "./projects-registry-lock.ts";

async function present(path: string) {
  try {
    await lstat(path);
    return true;
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return false;
    }
    throw error;
  }
}

/**
 * A first writer must finish the exclusive create before another command
 * validates the marker. Warm stores take no lock. A read-only observation
 * waits only for an initializer already in flight and never creates state.
 */
export async function nativeRunStoreIgnore<T>(opts: {
  readonly path: string;
  readonly create: boolean;
  readonly read: () => Promise<T>;
  readonly initialize: () => Promise<T>;
}): Promise<T> {
  const lockPath = `${opts.path}.init.lock`;
  try {
    return await opts.read();
  } catch {
    if (!opts.create) {
      const deadline = performance.now() + 10_000;
      while (await present(lockPath)) {
        if (performance.now() >= deadline) {
          throw new ProjectsRegistryLockTimeoutError(
            "Timed out waiting for native run store initialization lock"
          );
        }
        await delay(25);
      }
      return await opts.read();
    }
  }
  return await withProjectsRegistryLock({
    lockPath,
    label: "native run store initialization",
    run: opts.initialize,
  });
}
