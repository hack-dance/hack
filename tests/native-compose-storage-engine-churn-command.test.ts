import { expect, test } from "bun:test";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { fixture, invoke, state } from "./helpers/native-compose-command.ts";

const storage = { data: { kind: "persistent", scope: "worktree" } } as const;

async function started() {
  const root = await fixture("", false, { storage, noHooks: true });
  const up = await invoke(root, ["up", "--detach", "--json"], 30_000, 120_000);
  expect(up.code).toBe(0);
  expect((await state(root)).pending).toBe(false);
  return root;
}
const events = async (root: string) =>
  (await Bun.file(join(root, "storage-events")).text()).trim().split("\n");
const lists = async (root: string) =>
  Number(await Bun.file(join(root, "engine-churn-lists")).text());

// HACK-3025. While `exec` proves storage before and after the guest command,
// another project's container comes and goes on the same engine: it is in one
// complete container list of every five. It holds nothing of this project, so
// each holder read that it interrupts is read again and the command succeeds.
test.each([
  ["is listed, inspected and then gone", "listed"],
  ["is listed and removed before its inspect", "removed"],
] as const)(
  "saved exec succeeds and leaves nothing pending while another container %s",
  async (_, churn) => {
    const root = await started();
    const before = (await events(root)).length;
    await Bun.write(join(root, "fault-engine-churn"), churn);
    const result = await invoke(
      root,
      ["exec", "web", "--", "synthetic"],
      30_000,
      120_000
    );
    expect(`${result.stdout}\n${result.stderr}`).not.toContain(
      "Refusal boundary"
    );
    expect(result.code).toBe(0);
    // The other container was really there during the proofs.
    expect(await lists(root)).toBeGreaterThan(10);
    // The guest command ran between its opening and closing proofs.
    const after = (await events(root)).slice(before);
    expect(after).toContain("exec");
    expect(after.at(-1)).not.toBe("exec");
    expect((await state(root)).pending).toBe(false);
    // The next command needs no recovery.
    await Bun.write(join(root, "fault-engine-churn"), churn);
    const again = await invoke(
      root,
      ["exec", "web", "--", "synthetic"],
      30_000,
      120_000
    );
    expect(again.code).toBe(0);
    expect((await state(root)).pending).toBe(false);
  },
  300_000
);

// An engine that never holds still for one holder read is refused, named, and
// refused before the guest command or any helper: nothing is left pending.
test("saved exec on an engine whose containers change through every holder read refuses by name before any effect", async () => {
  const root = await started();
  const before = await events(root);
  await Bun.write(join(root, "fault-engine-churn"), "every");
  const result = await invoke(
    root,
    ["exec", "web", "--", "synthetic"],
    30_000,
    120_000
  );
  expect(result.code).toBe(1);
  expect(result.stderr).toContain(
    "(engine-inventory-changed); other containers or volumes on this Docker engine kept changing during the storage check"
  );
  expect(await events(root)).toEqual(before);
  await rm(join(root, "fault-engine-churn"));
  expect((await state(root)).pending).toBe(false);
  const quiet = await invoke(
    root,
    ["exec", "web", "--", "synthetic"],
    30_000,
    120_000
  );
  expect(quiet.code).toBe(0);
}, 300_000);
