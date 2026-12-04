import { expect, test } from "bun:test";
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
