import { expect, test } from "bun:test";

import { resolveHackInvocation } from "../src/lib/hack-cli.ts";

/**
 * HACK-2329: a compiled CLI run by its path, with no `hack` on PATH, must
 * resolve to itself. It used to fall back to a bare `hack`, so a detached
 * `hack daemon start` spawned nothing and only reported "not ready".
 */
test("a compiled CLI with no hack on PATH resolves to its own executable", async () => {
  expect(
    await resolveHackInvocation({
      env: { PATH: "/nonexistent" },
      main: "/$bunfs/root/hack",
      execPath: "/opt/tools/hack-next",
    })
  ).toEqual({ bin: "/opt/tools/hack-next", args: [] });
});

test("HACK_MCP_COMMAND still wins over the executable", async () => {
  expect(
    await resolveHackInvocation({
      env: { PATH: "/nonexistent", HACK_MCP_COMMAND: "/usr/local/bin/hack" },
      main: "/$bunfs/root/hack",
      execPath: "/opt/tools/hack-next",
    })
  ).toEqual({ bin: "/usr/local/bin/hack", args: [] });
});

/**
 * HACK-2927: `hack env apply` re-runs this same CLI for its restart. An older
 * `hack` on PATH (or an MCP override) does not read a native-format project
 * and failed with "No .hack/ found".
 */
test("self re-execution ignores a hack on PATH and HACK_MCP_COMMAND", async () => {
  const dir = await Bun.$`mktemp -d`.text();
  const bin = `${dir.trim()}/hack`;
  await Bun.write(bin, "#!/bin/sh\nexit 0\n");
  await Bun.$`chmod 700 ${bin}`;
  const env = { PATH: dir.trim(), HACK_MCP_COMMAND: "/usr/local/bin/hack" };
  try {
    expect(
      await resolveHackInvocation({
        env,
        main: "/$bunfs/root/hack",
        execPath: "/opt/tools/hack-next",
        self: true,
      })
    ).toEqual({ bin: "/opt/tools/hack-next", args: [] });
    // Without `self`, PATH lookup and the override keep their order.
    expect(
      (
        await resolveHackInvocation({
          env,
          main: "/$bunfs/root/hack",
          execPath: "/opt/tools/hack-next",
        })
      ).bin
    ).toBe("/usr/local/bin/hack");
  } finally {
    await Bun.$`rm -rf ${dir.trim()}`;
  }
});
