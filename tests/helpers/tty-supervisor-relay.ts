/**
 * Test helper: stands where the terminal wrapper stands. Run under a
 * pseudo-terminal, it starts the real supervisor as its child with an IPC
 * channel, sends it one start request given as JSON in argv[2], and prints
 * what the supervisor said and how it ended.
 *
 * The supervisor must be a child of a process that owns the terminal, not
 * the terminal's own first process, so the test cannot start it directly.
 */
import { resolve } from "node:path";
import { TTY_SUPERVISOR_ARGUMENT } from "../../src/lib/tty-supervisor.ts";

const entrypoint = resolve(import.meta.dir, "..", "..", "index.ts");
const request: unknown = JSON.parse(Bun.argv[2] ?? "null");
const kinds: string[] = [];
let ready: unknown;

const child = Bun.spawn(
  [process.execPath, entrypoint, TTY_SUPERVISOR_ARGUMENT],
  {
    // The supervisor's own environment, named variable by variable: never
    // the runner's whole environment or its HOME. The second one exists so
    // a test can show it does not leak into the command.
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      // A private, empty home the test made for this run.
      HOME: process.env.SUPERVISOR_TEST_HOME ?? "/nonexistent",
      ONLY_IN_SUPERVISOR: process.env.ONLY_IN_SUPERVISOR ?? "",
      HACK_DAEMON_AUTOSTART_DISABLE: "1",
    },
    stdin: "inherit",
    stdout: "inherit",
    stderr: "inherit",
    ipc(message) {
      const kind =
        typeof message === "object" && message !== null && "kind" in message
          ? String(message.kind)
          : String(message);
      kinds.push(kind);
      if (kind === "ready" && ready === undefined) {
        ready = message;
        child.send(request);
      } else if (kind === "done") {
        // The wrapper acknowledges completion.
        child.send("ack");
      }
    },
  }
);
const timer = setTimeout(() => child.kill("SIGKILL"), 15_000);
const exitCode = await child.exited;
clearTimeout(timer);
process.stdout.write(`\nRELAY ${JSON.stringify({ ready, kinds, exitCode })}\n`);
