import { expect } from "bun:test";
import { mkdir, mkdtemp, readFile, realpath } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { captureNativeAuthoredProcessIncarnation } from "../src/backends/native-authored-process-incarnation.ts";
import {
  withNativeAuthoredProjectAdmission,
  withNativeAuthoredProjectRecoveryStorage,
} from "../src/backends/native-authored-project-run.ts";
import type { NativeEnvironmentPlan } from "../src/lib/native-env-plan-protocol.ts";
import {
  prepareNativeFiniteHookPhase,
  selectNativeFiniteHooks,
} from "../src/lib/native-host-hook-runner.ts";
import { createNativeFixtureCases } from "./helpers/native-fixture-cases.ts";
import { mkdirOwnedFixture } from "./helpers/owned-fixture.ts";

// HACK-2780: once a hook project's frontend is lost, plain `hack down` takes
// over its stop. It writes the lost frontend's own hook journal through a
// successor writer that keeps every phase rule of the frontend's journal, so
// the recovery that follows retires it like the frontend's own records.
const cases = createNativeFixtureCases({
  label: "Hook takeover fixture",
  defaultTimeoutMs: 30_000,
  settlementBudgetMs: 5000,
});
const test = cases.test;
const RUN = "a".repeat(32);
async function fixture() {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-hook-takeover-"))
  );
  cases.current().root(root);
  const projectDir = join(root, ".hack");
  const nativeHome = join(root, "candidate");
  await mkdirOwnedFixture(projectDir);
  await mkdir(nativeHome, { mode: 0o700 });
  return { projectRoot: root, projectDir, nativeHome, branch: null };
}
function report(names: readonly string[]): NativeEnvironmentPlan {
  return {
    plan_version: 1,
    overlay: null,
    overlay_exists: false,
    complete: true,
    workloads: {},
    warnings: [],
    diagnostics: [],
    host: Object.fromEntries(
      names.map((name) => [
        name,
        { env_target: { kind: "host" }, bindings: {} },
      ])
    ),
  };
}
/** One hook per phase that appends its phase to `order`, or exits `code`. */
function hooks(codes: Partial<Record<string, number>> = {}) {
  return selectNativeFiniteHooks({
    host: Object.fromEntries(
      ["up", "down"].map((phase) => [
        phase,
        Object.fromEntries(
          ["before", "after"].map((order) => [
            order,
            [
              {
                name: `${phase}-${order}`,
                env_target: { kind: "host" },
                command: {
                  exec: [
                    process.execPath,
                    "-e",
                    'const {appendFile}=await import("node:fs/promises"); await appendFile("order",process.argv[1]+"\\n"); process.exit(Number(process.argv[2]));',
                    `${phase}.${order}`,
                    String(codes[`${phase}.${order}`] ?? 0),
                  ],
                },
              },
            ],
          ])
        ),
      ])
    ),
  });
}
type Scope = Awaited<ReturnType<typeof fixture>>;
const prepare =
  (
    scope: Scope,
    selected: ReturnType<typeof hooks>,
    phase: "up.before" | "up.after" | "down.before" | "down.after"
  ) =>
  (onSpawn: (group: number) => Promise<void>) =>
    prepareNativeFiniteHookPhase({
      hooks: selected[phase],
      report: report([phase.replace(".", "-")]),
      projectRoot: scope.projectRoot,
      signal: new AbortController().signal,
      remaining: () => 3000,
      assertFresh: async () => undefined,
      resolveHostValues: async () => ({}),
      beforeSpawn: () => undefined,
      onSpawn,
    });

/** A frontend that ran up.before and up.after, then went away. */
async function lostFrontend(
  scope: Scope,
  selected: ReturnType<typeof hooks>,
  original?: "capture"
) {
  let graph: ReturnType<typeof Bun.spawn> | undefined;
  await withNativeAuthoredProjectAdmission(scope, async (admission) => {
    const owner = await admission.createHooks({
      run: RUN,
      selectionHash: "b".repeat(64),
    });
    for (const phase of ["up.before", "up.after"] as const) {
      if (phase === "up.after") {
        await owner.graphEntered();
        graph = Bun.spawn(["/bin/sleep", "30"], {
          detached: true,
          stdout: "ignore",
          stderr: "ignore",
        });
        await owner.graphChild(
          graph.pid,
          original === "capture"
            ? await captureNativeAuthoredProcessIncarnation({
                pid: graph.pid,
                selected: "/bin/sleep",
                remaining: () => 30_000,
              })
            : undefined
        );
      }
      await owner.phase({
        phase,
        assertFresh: admission.assertHeld,
        beforeSpawn: () => undefined,
        prepare: () => prepare(scope, selected, phase)(owner.child),
      });
    }
  });
  return graph ?? Bun.spawn(["true"]);
}

test("HACK-2780: a successor runs down.before then down.after once each, in the frontend's journal, which recovery then retires", async () => {
  const scope = await fixture();
  const selected = hooks();
  const graph = await lostFrontend(scope, selected);
  try {
    await withNativeAuthoredProjectRecoveryStorage(scope, async (store) => {
      const lost = await store.lostHookJournal(RUN);
      expect(lost?.owner.selection).toBe("b".repeat(64));
      expect(lost?.graph).toEqual({ group: graph.pid, original: null });
      expect(lost?.phases).toEqual({
        "up.before": "ok",
        "up.after": "ok",
        "down.before": "none",
        "down.after": "none",
      });
      const writer = await store.successorHooks(RUN);
      // down.after needs native removal and a successful down.before first.
      await expect(
        writer.phase({
          phase: "down.after",
          assertFresh: async () => undefined,
          prepare: prepare(scope, selected, "down.after"),
        })
      ).rejects.toThrow("No hook was replayed");
      const before = await writer.phase({
        phase: "down.before",
        assertFresh: async () => undefined,
        prepare: prepare(scope, selected, "down.before"),
      });
      expect(before.exitCode).toBe(0);
      // A phase runs at most once.
      await expect(
        writer.phase({
          phase: "down.before",
          assertFresh: async () => undefined,
          prepare: prepare(scope, selected, "down.before"),
        })
      ).rejects.toThrow("No hook was replayed");
      await writer.graphRemoved();
      const after = await writer.phase({
        phase: "down.after",
        assertFresh: async () => undefined,
        prepare: prepare(scope, selected, "down.after"),
      });
      expect(after.exitCode).toBe(0);
      expect((await store.lostHookJournal(RUN))?.phases).toEqual({
        "up.before": "ok",
        "up.after": "ok",
        "down.before": "ok",
        "down.after": "ok",
      });
      // The recovery retires the successor's records like the frontend's
      // own, once the graph owner's group is gone.
      graph.kill("SIGKILL");
      await graph.exited;
      await store.retireHooks(RUN);
      expect(await store.lostHookJournal(RUN)).toBeNull();
    });
    expect(await readFile(join(scope.projectRoot, "order"), "utf8")).toBe(
      "up.before\nup.after\ndown.before\ndown.after\n"
    );
  } finally {
    graph.kill("SIGKILL");
    await graph.exited;
  }
});

test("HACK-2780: a failed down.before is journaled failed, never runs again, and allows no down.after", async () => {
  const scope = await fixture();
  const selected = hooks({ "down.before": 3 });
  const graph = await lostFrontend(scope, selected);
  try {
    await withNativeAuthoredProjectRecoveryStorage(scope, async (store) => {
      const writer = await store.successorHooks(RUN);
      const before = await writer.phase({
        phase: "down.before",
        assertFresh: async () => undefined,
        prepare: prepare(scope, selected, "down.before"),
      });
      expect(before).toEqual({
        outcome: "complete",
        exitCode: 3,
        timedOut: false,
        canceled: false,
      });
      expect((await store.lostHookJournal(RUN))?.phases["down.before"]).toBe(
        "failed"
      );
      const again = await store.successorHooks(RUN);
      await expect(
        again.phase({
          phase: "down.before",
          assertFresh: async () => undefined,
          prepare: prepare(scope, selected, "down.before"),
        })
      ).rejects.toThrow("No hook was replayed");
      await again.graphRemoved();
      await expect(
        again.phase({
          phase: "down.after",
          assertFresh: async () => undefined,
          prepare: prepare(scope, selected, "down.after"),
        })
      ).rejects.toThrow("No hook was replayed");
    });
    expect(await readFile(join(scope.projectRoot, "order"), "utf8")).toBe(
      "up.before\nup.after\ndown.before\n"
    );
  } finally {
    graph.kill("SIGKILL");
    await graph.exited;
  }
});

test("HACK-2780: a version 2 graph-child record names the exact owner; a version 1 record only its group", async () => {
  const scope = await fixture();
  const graph = await lostFrontend(scope, hooks(), "capture");
  try {
    await withNativeAuthoredProjectRecoveryStorage(scope, async (store) => {
      const lost = await store.lostHookJournal(RUN);
      expect(lost?.graph?.group).toBe(graph.pid);
      expect(lost?.graph?.original?.pid).toBe(graph.pid);
      expect(lost?.graph?.original?.group).toBe(graph.pid);
      expect(lost?.graph?.original?.parent).toBe(process.pid);
    });
  } finally {
    graph.kill("SIGKILL");
    await graph.exited;
  }
});

test("HACK-2780: the frontend's graph child refuses an incarnation that is not that group's exact leader", async () => {
  const scope = await fixture();
  const other = Bun.spawn(["/bin/sleep", "30"], {
    detached: true,
    stdout: "ignore",
    stderr: "ignore",
  });
  const leader = Bun.spawn(["/bin/sleep", "30"], {
    detached: true,
    stdout: "ignore",
    stderr: "ignore",
  });
  try {
    const original = await captureNativeAuthoredProcessIncarnation({
      pid: other.pid,
      selected: "/bin/sleep",
      remaining: () => 30_000,
    });
    await withNativeAuthoredProjectAdmission(scope, async (admission) => {
      const owner = await admission.createHooks({
        run: RUN,
        selectionHash: "b".repeat(64),
      });
      const selected = hooks();
      await owner.phase({
        phase: "up.before",
        assertFresh: admission.assertHeld,
        beforeSpawn: () => undefined,
        prepare: () => prepare(scope, selected, "up.before")(owner.child),
      });
      await owner.graphEntered();
      await expect(owner.graphChild(leader.pid, original)).rejects.toThrow(
        "No hook was replayed"
      );
      await expect(
        owner.graphChild(leader.pid, { ...original })
      ).rejects.toThrow("No hook was replayed");
    });
  } finally {
    for (const child of [other, leader]) {
      child.kill("SIGKILL");
      await child.exited;
    }
  }
});
