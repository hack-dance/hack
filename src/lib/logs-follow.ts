import { isExplicitlyNonInteractive } from "./interactivity.ts";

/**
 * Whether `hack logs` follows (HACK-2938).
 *
 * `--follow` always follows and `--no-follow` never does. Without either, logs
 * follow only in a terminal: with no TTY on stdout, or with `--no-interactive`
 * / `HACK_NO_INTERACTIVE`, they print what exists and exit, so an agent or a
 * script that runs `hack logs` gets its output back instead of a command that
 * never ends. The same rule applies on the Compose and native engines.
 */
export function resolveLogsFollow(opts: {
  readonly follow?: boolean;
  readonly noFollow?: boolean;
  /** Default: `process.stdout.isTTY === true`. */
  readonly stdoutIsTTY?: boolean;
  /** Default: {@link isExplicitlyNonInteractive}. */
  readonly explicitlyNonInteractive?: boolean;
}): boolean {
  if (opts.follow === true) {
    return true;
  }
  if (opts.noFollow === true) {
    return false;
  }
  const tty = opts.stdoutIsTTY ?? process.stdout.isTTY === true;
  const nonInteractive =
    opts.explicitlyNonInteractive ?? isExplicitlyNonInteractive();
  return tty && !nonInteractive;
}
