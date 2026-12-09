/**
 * The messages between the terminal wrapper and its supervisor.
 *
 * The supervisor is started from a path on disk, so an update between the
 * two launches can pair different versions of Hack. Neither side may wait
 * for ever on, or act on, a message from another version.
 */
import { afterEach, expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  isCurrentSupervisorReady,
  TTY_SUPERVISOR_PROTOCOL,
  TTY_SUPERVISOR_START_REFUSED,
} from "../src/lib/tty-supervisor.ts";

const RELAY = resolve(import.meta.dir, "helpers", "tty-supervisor-relay.ts");

const homes: string[] = [];

afterEach(async () => {
  for (const home of homes.splice(0)) {
    await rm(home, { recursive: true, force: true });
  }
});

test("the wrapper accepts only a ready message of its own protocol", () => {
  expect(
    isCurrentSupervisorReady({
      kind: "ready",
      protocol: TTY_SUPERVISOR_PROTOCOL,
    })
  ).toBe(true);
  for (const other of [
    // A supervisor from before the protocol had a number.
    { kind: "ready" },
    { kind: "ready", protocol: TTY_SUPERVISOR_PROTOCOL - 1 },
    { kind: "ready", protocol: TTY_SUPERVISOR_PROTOCOL + 1 },
    { kind: "ready", protocol: String(TTY_SUPERVISOR_PROTOCOL) },
    { kind: "start", protocol: TTY_SUPERVISOR_PROTOCOL },
    "ready",
    null,
  ]) {
    expect(isCurrentSupervisorReady(other)).toBe(false);
  }
});

const RELAY_LINE = /RELAY (\{.*\})/;

/**
 * Start the real supervisor the way the wrapper does, under a
 * pseudo-terminal, send it one start request, and report what it said.
 */
async function sendToSupervisor(request: unknown): Promise<{
  readonly ready: unknown;
  readonly kinds: readonly string[];
  readonly exitCode: number;
  readonly output: string;
}> {
  let output = "";
  const home = await mkdtemp(join(tmpdir(), "hack-tty-supervisor-"));
  homes.push(home);
  const child = Bun.spawn([process.execPath, RELAY, JSON.stringify(request)], {
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      // The private home the relay gives the supervisor.
      SUPERVISOR_TEST_HOME: home,
      // In the supervisor's own environment, and never in a request.
      ONLY_IN_SUPERVISOR: "supervisor-own-value",
    },
    terminal: {
      cols: 200,
      rows: 40,
      data(_terminal, data) {
        output += new TextDecoder().decode(data);
      },
    },
    timeout: 30_000,
  });
  try {
    await child.exited;
  } finally {
    child.kill("SIGKILL");
    await child.exited;
    child.terminal?.close();
  }
  const line = RELAY_LINE.exec(output)?.[1];
  if (line === undefined) {
    throw new Error("the relay did not report");
  }
  const report = JSON.parse(line) as {
    ready: unknown;
    kinds: string[];
    exitCode: number;
  };
  return { ...report, output };
}

test("the supervisor states its protocol and refuses a start request without an environment", async () => {
  const marker = "tty-supervisor-protocol-must-not-run";
  // What a wrapper from before this protocol sends: no `env`.
  const result = await sendToSupervisor({
    kind: "start",
    command: ["/bin/sh", "-c", `echo ${marker}`],
  });
  expect(result.ready).toEqual({
    kind: "ready",
    protocol: TTY_SUPERVISOR_PROTOCOL,
  });
  // It ends by itself with a failure instead of waiting, and runs nothing.
  expect(result.exitCode).toBe(1);
  expect(result.output).toContain(TTY_SUPERVISOR_START_REFUSED);
  expect(result.output).not.toContain(marker);
  expect(result.kinds).not.toContain("spawn");
});

test("the supervisor gives the command the environment from the start request and not its own", async () => {
  const result = await sendToSupervisor({
    kind: "start",
    command: [
      "/bin/sh",
      "-c",
      'printf "request=%s own=%s\\n" "$FROM_REQUEST" "${ONLY_IN_SUPERVISOR:-unset}"',
    ],
    env: { PATH: "/usr/bin:/bin", FROM_REQUEST: "yes" },
  });
  expect(result.output).toContain("request=yes own=unset");
  expect(result.kinds).toContain("spawn");
  expect(result.exitCode).toBe(0);
});
