import { lstat } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import { HackCliError } from "./cli-result.ts";
import { isRecord } from "./guards.ts";
import {
  ProjectsRegistryLockTimeoutError,
  withProjectsRegistryLock,
} from "./projects-registry-lock.ts";

export class NativeRunStoreLockTimeoutError extends HackCliError {
  constructor(recoveryBusy: boolean) {
    super({
      code: "E_LOCKED",
      message: recoveryBusy
        ? "Native run store initialization was interrupted during lock recovery. Inspect the run store before retrying."
        : "Timed out waiting for native run store initialization. Retry when the other command finishes. If the lock persists, inspect the run store.",
    });
  }
}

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
          throw new NativeRunStoreLockTimeoutError(false);
        }
        await delay(25);
      }
      return await opts.read();
    }
  }
  try {
    return await withProjectsRegistryLock({
      lockPath,
      label: "native run store initialization",
      run: opts.initialize,
    });
  } catch (error) {
    if (error instanceof ProjectsRegistryLockTimeoutError) {
      throw new NativeRunStoreLockTimeoutError(error.recoveryBusy);
    }
    throw error;
  }
}
