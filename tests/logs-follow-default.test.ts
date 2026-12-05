import { expect, test } from "bun:test";
import { assertNativeLogFlags } from "../src/backends/native-log-follow.ts";
import { isFollowLogs } from "../src/cli/run.ts";
import { resolveLogsFollow } from "../src/lib/logs-follow.ts";

test("hack logs follows only in an interactive terminal unless told otherwise", () => {
  const cases = [
    // [follow, noFollow, tty, nonInteractive, expected]
    [undefined, undefined, true, false, true],
    [undefined, undefined, false, false, false],
    [undefined, undefined, true, true, false],
    [true, undefined, false, true, true],
    [undefined, true, true, false, false],
  ] as const;
  for (const [follow, noFollow, tty, nonInteractive, expected] of cases) {
    expect(
      resolveLogsFollow({
        follow,
        noFollow,
        stdoutIsTTY: tty,
        explicitlyNonInteractive: nonInteractive,
      })
    ).toBe(expected);
  }
});

test("native logs refuse --since and --timestamps whenever the run will not follow", () => {
  // Test runs have no TTY on stdout, so plain native logs take a snapshot.
  expect(() => assertNativeLogFlags({ since: "5m" })).toThrow(
    "Native --since currently requires --follow."
  );
  expect(() => assertNativeLogFlags({ timestamps: true })).toThrow(
    "Native --timestamps currently requires --follow."
  );
  expect(() =>
    assertNativeLogFlags({ since: "5m", timestamps: true, follow: true })
  ).not.toThrow();
});

test("JSON error routing for logs follows the same decision as the command", () => {
  // No TTY here: plain `logs` is a snapshot, `--follow` is a stream.
  expect(isFollowLogs(["logs", "web", "--json"])).toBe(false);
  expect(isFollowLogs(["logs", "web", "--json", "--follow"])).toBe(true);
  expect(isFollowLogs(["logs", "web", "--json", "--no-follow"])).toBe(false);
  expect(isFollowLogs(["ps", "--json"])).toBe(false);
});
