import { expect, test } from "bun:test";
import { fixture, invoke } from "./helpers/native-compose-command.ts";

// HACK-3021: without --json, a native-format project on the Compose backend
// ended `up --detach`, `restart` and `down` with no line of its own.
const STARTED = /^no address {2}up in \d+(\.\d+)?(ms|s) · compose$/m;
const RESTARTED = /^no address {2}restarted in \d+(\.\d+)?(ms|s) · compose$/m;
const UNCHANGED = /nothing changed\s+\d+(\.\d+)?(ms|s)/;
const STOPPED = /services\s+stopped · (data retained · )?\d+(\.\d+)?(ms|s)/;

test("up --detach, restart and down each end with one closing line", async () => {
  const root = await fixture("", false, { noHooks: true });

  const up = await invoke(root, ["up", "--detach"]);
  expect(up.code).toBe(0);
  expect(up.stdout).toMatch(STARTED);

  const restart = await invoke(root, ["restart"]);
  expect(restart.code).toBe(0);
  expect(restart.stdout).toMatch(RESTARTED);
  expect(restart.stdout).not.toMatch(STARTED);

  const down = await invoke(root, ["down"]);
  expect(down.code).toBe(0);
  expect(down.stdout).toMatch(STOPPED);
  expect(down.stdout).not.toMatch(STARTED);

  const again = await invoke(root, ["down"]);
  expect(again.code).toBe(0);
  expect(again.stdout).toMatch(UNCHANGED);
  expect(again.stdout).not.toMatch(STOPPED);
}, 60_000);

test("--json output carries no closing line", async () => {
  const root = await fixture("", false, { noHooks: true });

  const up = await invoke(root, ["up", "--detach", "--json"]);
  expect(up.code).toBe(0);
  expect(JSON.parse(up.stdout).data.status).toBe("ready");

  const down = await invoke(root, ["down", "--json"]);
  expect(down.code).toBe(0);
  expect(JSON.parse(down.stdout).data.status).toBe("stopped");
}, 60_000);

test("a failed start prints no started line", async () => {
  const root = await fixture("", true, { noHooks: true });
  const up = await invoke(root, ["up", "--detach"]);
  expect(up.code).not.toBe(0);
  expect(up.stdout).not.toMatch(STARTED);
}, 60_000);
