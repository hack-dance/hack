import type { HackErrorCode } from "../lib/cli-result.ts";
import { canPrompt } from "../lib/interactivity.ts";
import {
  isHumanActionLifecycleExitCode,
  type LifecycleHookFailureInfo,
} from "../lib/lifecycle-hook-failure.ts";
import { isColorDisabledByEnv } from "./terminal.ts";
import { createTextOutput } from "./text-output.ts";

export type StartBlocker = Omit<
  Parameters<ReturnType<typeof createTextOutput>["blocker"]>[0],
  "prompt"
>;

const setupBlocker: StartBlocker = {
  thing: "native runtime",
  problem: "setup required",
  needs: "this start needs the native runtime",
  command: "hack native setup --accept-downloads",
};

const blockers: Partial<Record<HackErrorCode, StartBlocker>> = {
  E_NATIVE_SETUP_REQUIRED: setupBlocker,
  E_PROJECT_NOT_FOUND: {
    thing: "project",
    problem: "not found",
    needs: "this start needs a configured project",
    command: "hack init --auto",
  },
  E_DOCKER_UNAVAILABLE: {
    thing: "docker",
    problem: "engine unavailable · start docker or select a running engine",
  },
  E_INTERACTIVE_REQUIRED: {
    thing: "terminal",
    problem: "interaction required",
    needs: "this start needs confirmation from an interactive terminal",
    command: "hack up",
  },
  E_LIFECYCLE_FAILED: {
    thing: "lifecycle",
    problem: "hook failed",
    needs: "fix the failing hook and retry this start",
    command: "hack up",
  },
  E_LIFECYCLE_HUMAN_REQUIRED: {
    thing: "lifecycle",
    problem: "human action required",
    needs:
      "complete the required step before retrying (do not retry automatically)",
    alwaysPrintNeeds: true,
  },
};

export function writeStartBlocker(input: StartBlocker): void {
  createTextOutput({
    color: !isColorDisabledByEnv(),
    tty: process.stderr.isTTY === true,
    write: (line) => process.stderr.write(line),
  }).blocker(input);
}

export function startRefusalBlocker(
  code: HackErrorCode
): StartBlocker | undefined {
  const blocker = blockers[code];
  if (blocker && canPrompt()) {
    if (code === "E_NATIVE_SETUP_REQUIRED") {
      return { ...blocker, command: "hack native setup" };
    }
    if (code === "E_PROJECT_NOT_FOUND") {
      return { ...blocker, command: "hack init" };
    }
  }
  return blocker;
}

export function writeUpHookBlocker(
  phase: "before" | "after",
  exitCode: number,
  name: string | undefined,
  command: string | undefined,
  reason?: string,
  failure?: LifecycleHookFailureInfo
): void {
  const humanActionRequired =
    failure?.humanActionRequired ?? isHumanActionLifecycleExitCode(exitCode);
  if (humanActionRequired) {
    writeStartBlocker({
      thing: "lifecycle",
      problem: "human action required",
      which: [phase, name ?? failure?.hookName, `exit ${exitCode}`]
        .filter(Boolean)
        .join(", "),
      needs: failure?.hint
        ? `do not retry automatically. ${failure.hint}`
        : "a person must complete the required step before retrying",
      alwaysPrintNeeds: true,
    });
  } else {
    writeStartBlocker({
      thing: "lifecycle",
      problem: reason ? "hook could not start" : "hook failed",
      which: [phase, name ?? failure?.hookName, reason ?? `exit ${exitCode}`]
        .filter(Boolean)
        .join(", "),
      needs: reason
        ? "resolve the startup refusal and retry this start"
        : "fix the failing hook and retry this start",
      command,
    });
  }
  if (failure && failure.stderrTail.length > 0) {
    process.stderr.write("  last stderr:\n");
    for (const stderrLine of failure.stderrTail) {
      process.stderr.write(`    ${stderrLine}\n`);
    }
  }
}
