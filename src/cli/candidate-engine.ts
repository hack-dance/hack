import { AsyncLocalStorage } from "node:async_hooks";
import { isAbsolute } from "node:path";
import { HackCliError } from "../lib/cli-result.ts";
import type { RuntimeEngine } from "../lib/runtime-engine.ts";

type Candidate = {
  readonly binary: string;
  readonly cliHome?: string;
  readonly nativeHome?: string;
  readonly override?: string;
};

export const candidateScope = new AsyncLocalStorage<Candidate>();

/** Consume the launch envelope before discovery can spawn git or Docker.
 * The CLI is one process per invocation. The home switch is one way, before
 * dispatch, and intentional Hack re-execs inherit the committed backend.
 */
export function takeCandidate(): Candidate | undefined {
  const env = process.env;
  const pending = env.HACK_CANDIDATE_DEFAULT;
  const cliHome = env.HACK_CANDIDATE_CLI_HOME;
  const nativeHome = env.HACK_CANDIDATE_NATIVE_HOME;
  for (const key of [
    "HACK_CANDIDATE_DEFAULT",
    "HACK_CANDIDATE_CLI_HOME",
    "HACK_CANDIDATE_NATIVE_HOME",
  ]) {
    Reflect.deleteProperty(env, key);
  }
  if (
    pending !== "native" ||
    (env.HACK_RUNTIME_BACKEND && env.HACK_RUNTIME_BACKEND !== "native") ||
    !env.HACK_CANDIDATE_ENTRYPOINT
  ) {
    return;
  }
  const binary = env.HACK_NATIVE_BINARY;
  const override = env.HACK_NATIVE_HOME?.trim();
  Reflect.deleteProperty(env, "HACK_NATIVE_HOME");
  Reflect.deleteProperty(env, "HACK_NATIVE_BINARY");
  if (
    !(binary && isAbsolute(binary)) ||
    ((cliHome !== undefined || nativeHome !== undefined) &&
      !(cliHome && nativeHome && isAbsolute(cliHome) && isAbsolute(nativeHome)))
  ) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: "Invalid candidate home selection.",
    });
  }
  return { binary, cliHome, nativeHome, override };
}

export async function activateCandidate(
  candidate: Candidate,
  engine: RuntimeEngine
) {
  if (engine === "native") {
    if (
      candidate.nativeHome &&
      candidate.override &&
      candidate.override !== candidate.nativeHome
    ) {
      throw new HackCliError({
        code: "E_CONFIG_INVALID",
        message:
          "hack-next requires its receipt-owned native home. Use the bundle launcher for a custom HACK_NATIVE_HOME.",
      });
    }
    const home =
      candidate.nativeHome ??
      (await import("../backends/native-runtime-client.ts")).resolveNativeHome({
        ...process.env,
        HACK_NATIVE_HOME: candidate.override,
      });
    if (candidate.cliHome) {
      process.env.HACK_HOME = candidate.cliHome;
      Reflect.deleteProperty(process.env, "HACK_GLOBAL_CONFIG_PATH");
    }
    process.env.HACK_NATIVE_BINARY = candidate.binary;
    process.env.HACK_NATIVE_HOME = home;
  }
  process.env.HACK_RUNTIME_BACKEND = engine;
}
