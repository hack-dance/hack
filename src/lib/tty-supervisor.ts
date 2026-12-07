import {
  childEnvironment,
  hackReexecEnvironment,
} from "./child-environment.ts";
import { readSubprocessResourceUsage } from "./process-resource-usage.ts";
import { openTerminalControl } from "./tty-process-group.ts";

export const TTY_SUPERVISOR_ARGUMENT = "--internal-tty-supervisor";

/**
 * The version of the messages the wrapper and the supervisor exchange. The
 * supervisor is started from a path on disk, so an update between the two
 * launches can pair different versions of Hack. The supervisor states this
 * number when it is ready, and the wrapper starts nothing unless it matches.
 *
 * 2: the start message carries the command's whole environment, which the
 *    supervisor applies to the command only.
 */
export const TTY_SUPERVISOR_PROTOCOL = 2;

/** Whether a supervisor's `ready` message is from this version's protocol. */
export function isCurrentSupervisorReady(message: unknown): boolean {
  return (
    typeof message === "object" &&
    message !== null &&
    "kind" in message &&
    message.kind === "ready" &&
    "protocol" in message &&
    message.protocol === TTY_SUPERVISOR_PROTOCOL
  );
}

/**
 * Fixed text for a start that could not be confirmed: the request could not
 * be sent, or the supervisor did not answer it in time. The command may have
 * started before Hack stopped it, so this never says that nothing ran.
 */
export const TTY_SUPERVISOR_START_UNCONFIRMED =
  "Hack could not confirm that the command started, and has stopped it. It may have run for a moment. Check what it did before you run it again.";

/**
 * Fixed text for a start that certainly did not happen: the other side is
 * another version of Hack, or the start request was one this supervisor
 * cannot act on.
 */
export const TTY_SUPERVISOR_START_REFUSED =
  "Hack could not start the command: the start request did not match this version of Hack. If Hack was being updated, run the command again. Nothing was started.";

type StartMessage = {
  readonly kind: "start";
  readonly command: string[];
  /**
   * The whole environment of the command. The supervisor itself runs with
   * Hack's own environment and never applies these to its own process.
   */
  readonly env: Record<string, string>;
  readonly hackReexec?: boolean;
};
function isStartMessage(value: unknown): value is StartMessage {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    value.kind === "start" &&
    "command" in value &&
    Array.isArray(value.command) &&
    value.command.length > 0 &&
    value.command.every((part: unknown) => typeof part === "string") &&
    "env" in value &&
    typeof value.env === "object" &&
    value.env !== null &&
    !Array.isArray(value.env) &&
    Object.values(value.env).every((entry) => typeof entry === "string")
  );
}

/** Remain the group leader until the wrapper acknowledges completion. */
export async function runTtySupervisor(): Promise<number> {
  if (!process.send) {
    return 1;
  }
  const terminal = openTerminalControl();
  if (!terminal.createGroup()) {
    throw new Error("Unable to create the command process group");
  }
  let cancelled = false;
  let completed: number | null = null;
  let started = false;
  const result = Promise.withResolvers<number>();
  for (const signal of ["SIGINT", "SIGTERM"] as const) {
    process.on(signal, () => {
      cancelled = true;
      process.send?.({ kind: "cancel", signal });
    });
  }
  for (const signal of ["SIGTSTP", "SIGTTIN", "SIGTTOU"] as const) {
    process.on(signal, () => process.send?.({ kind: "stop" }));
  }
  process.on("disconnect", () => {
    // Losing the wrapper must not leave the command running unattended.
    process.kill(-process.pid, "SIGKILL");
  });
  process.on("message", (message: unknown) => {
    if (message === "ack" && completed !== null && !cancelled) {
      result.resolve(completed);
    }
    if (
      !started &&
      typeof message === "object" &&
      message !== null &&
      "kind" in message &&
      message.kind === "start" &&
      !isStartMessage(message)
    ) {
      // A start request from another version of Hack, for example one with
      // no environment. Say so and end, instead of waiting for ever.
      started = true;
      process.stderr.write(`${TTY_SUPERVISOR_START_REFUSED}\n`);
      result.resolve(1);
      return;
    }
    if (!started && isStartMessage(message)) {
      started = true;
      try {
        const child = Bun.spawn(message.command, {
          stdin: "inherit",
          stdout: "inherit",
          stderr: "inherit",
          env:
            message.hackReexec === true
              ? hackReexecEnvironment(message.env)
              : childEnvironment(message.env),
        });
        process.send?.({ kind: "spawn", pid: child.pid });
        child.exited.then((code) => {
          completed = code;
          process.send?.({
            kind: "done",
            finishedAt: new Date().toISOString(),
            ...readSubprocessResourceUsage(child),
          });
        });
      } catch (error) {
        process.stderr.write(
          `${error instanceof Error ? error.message : String(error)}\n`
        );
        completed = 1;
        process.send?.({ kind: "done" });
      }
    }
  });
  process.send({ kind: "ready", protocol: TTY_SUPERVISOR_PROTOCOL });
  const code = await result.promise;
  terminal.close();
  return code;
}
