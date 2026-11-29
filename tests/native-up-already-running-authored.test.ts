import { afterEach, expect, spyOn, test } from "bun:test";
import {
  mkdir,
  mkdtemp,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { NativeAuthoredProjectStatus } from "../src/backends/native-authored-project-observe.ts";
import {
  answerNativeAlreadyRunning,
  nativeAuthoredProjectName,
  refuseAuthoredTargetedUp,
  savedAuthoredSelection,
  selectNativeAuthoredUp,
} from "../src/commands/native-up-already-running.ts";
import {
  createNativeEnvFingerprintEntry,
  type NativeEnvSelection,
  saveNativeEnvFingerprint,
} from "../src/lib/native-env-fingerprint-state.ts";

/**
 * HACK-2620. `hack up -d` on an authored (`.hack/hack.project.json`) project
 * that is already running exited 1 with `E_STARTUP_INCOMPLETE`: the launcher
 * asked only the Compose-file run store, launched a child that refused the
 * live generation, and heard no ready. It now answers from the authored
 * read-only status, in the Compose-file path's shape.
 */

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function authoredProject(manifest: string): Promise<string> {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-up-authored-"))
  );
  roots.push(root);
  const projectDir = join(root, ".hack");
  await mkdir(projectDir);
  await writeFile(join(projectDir, "hack.project.json"), manifest);
  return root;
}

function status(
  phase: string,
  items: NativeAuthoredProjectStatus["items"]
): NativeAuthoredProjectStatus {
  return {
    backend: "native",
    status: "observed",
    run: "a".repeat(32),
    phase,
    items,
  };
}

const web = {
  service: "web",
  container: "2".repeat(64),
  state: "running",
  health: "healthy",
  exitCode: null,
  readiness: "healthy",
} as const;

async function answer(opts: {
  readonly json: boolean;
  readonly result: NativeAuthoredProjectStatus | Error;
  readonly branch?: string | null;
  readonly env?: string | null;
  readonly profiles?: readonly string[];
  /** The selectors the run started with; omitted: none recorded. */
  readonly saved?: NativeEnvSelection | null;
}) {
  const projectRoot = await authoredProject(
    JSON.stringify({ name: "authored-fixture" })
  );
  const stdout: string[] = [];
  const write = spyOn(process.stdout, "write").mockImplementation(
    (chunk: string | Uint8Array) => {
      stdout.push(String(chunk));
      return true;
    }
  );
  const observed: unknown[] = [];
  const selections: unknown[] = [];
  try {
    const code = await answerNativeAlreadyRunning({
      native: {
        binary: "/must-not-run",
        home: join(projectRoot, "home"),
      },
      json: opts.json,
      // As handleUpUnlocked passes them: the shared selection drops an empty
      // --profile, the authored selection keeps it.
      selection: {
        path: projectRoot,
        env: opts.env,
        profiles: opts.profiles?.length ? opts.profiles : undefined,
      },
      resolveAuthored: async () => ({
        projectRoot,
        branch: opts.branch ?? null,
        ...(opts.profiles === undefined ? {} : { profiles: opts.profiles }),
      }),
      // The Compose-file resolution refuses authored projects; it must not run.
      resolveProject: () => Promise.reject(new Error("not a Compose project")),
      resolveBranch: () => Promise.reject(new Error("not a Compose project")),
      authoredPs: async (input) => {
        observed.push(input.scope);
        if (opts.result instanceof Error) {
          throw opts.result;
        }
        return opts.result;
      },
      authoredSelection: async (scope) => {
        selections.push(scope);
        return opts.saved ?? null;
      },
    });
    return { code, stdout: stdout.join(""), observed, selections };
  } finally {
    write.mockRestore();
  }
}

test("a ready authored project answers up -d as already running, in the Compose-file JSON shape", async () => {
  const result = await answer({
    json: true,
    result: status("ready-observed", [web]),
  });
  expect(result.code).toBe(0);
  expect(result.observed).toHaveLength(1);
  const reply = JSON.parse(result.stdout);
  expect(reply).toMatchObject({
    ok: true,
    data: {
      action: "up",
      alreadyRunning: true,
      project: "authored-fixture",
      branch: null,
      composeProject: "authored-fixture",
      services: {
        started: ["web"],
        completed: [],
        warming: [],
        stopped: [],
        failed: [],
      },
      readiness: "ready",
    },
  });
  expect(typeof reply.data.durationMs).toBe("number");
});

test("text output says the authored project is already running and names a scoped restart", async () => {
  const result = await answer({
    json: false,
    branch: "feature",
    result: status("ready-observed", [web]),
  });
  expect(result.code).toBe(0);
  expect(result.stdout).toContain("Project is already running.");
  expect(result.stdout).toContain("hack restart --path");
  expect(result.stdout).toContain("--branch feature");
});

test("a branch instance reports its branch compose project name", async () => {
  const result = await answer({
    json: true,
    branch: "feature",
    result: status("ready-observed", [web]),
  });
  expect(JSON.parse(result.stdout).data).toMatchObject({
    branch: "feature",
    composeProject: "authored-fixture--feature",
  });
});

test("an authored project that is not running, or whose status is unconfirmed, launches as before", async () => {
  for (const result of [
    {
      backend: "native",
      status: "not_started",
      run: null,
      phase: null,
      items: [],
    },
    { backend: "native", status: "pending", run: null, phase: null, items: [] },
    status("starting", [web]),
    new Error("Native authored status is unconfirmed; values omitted."),
  ] as const) {
    const answered = await answer({ json: true, result });
    expect(answered.code).toBeNull();
    expect(answered.stdout).toBe("");
  }
});

test("a live authored project with a service down is refused with the partial-run reason", async () => {
  await expect(
    answer({
      json: true,
      result: status("ready-observed", [
        web,
        {
          ...web,
          service: "worker",
          state: "exited",
          exitCode: 1,
          readiness: "started",
        },
      ]),
    })
  ).rejects.toMatchObject({ code: "E_STARTUP_INCOMPLETE" });
});

test("authored up -d without an env or profile selection does not read the saved selection", async () => {
  const result = await answer({
    json: true,
    result: status("ready-observed", [web]),
  });
  expect(result.code).toBe(0);
  expect(result.selections).toHaveLength(0);
});

test("the env and profile selection the authored run started with is answered as already running", async () => {
  for (const requested of [
    { env: "staging" },
    { profiles: ["b", "a"] },
    { env: "staging", profiles: ["a", "b"] },
  ]) {
    const result = await answer({
      json: true,
      ...requested,
      saved: { overlay: "staging", profiles: ["a", "b"] },
      result: status("ready-observed", [web]),
    });
    expect(result.code).toBe(0);
    expect(result.selections).toEqual([
      expect.objectContaining({ run: "a".repeat(32), branch: null }),
    ]);
    expect(JSON.parse(result.stdout).data.alreadyRunning).toBe(true);
  }
});

test("a different or unknown env or profile selection on a running authored project is refused, not launched", async () => {
  for (const [requested, saved] of [
    [{ env: "staging" }, { overlay: "preview", profiles: [] }],
    [{ env: "staging" }, { profiles: [] }],
    [{ env: null }, { overlay: "staging" }],
    [{ profiles: ["a"] }, { profiles: ["a", "b"] }],
    [{ profiles: ["a"] }, {}],
    // `--profile ""` selects no profiles; a run with profiles is another selection.
    [{ profiles: [] }, { profiles: ["debug"] }],
    [{ env: "staging" }, null],
  ] as const) {
    const refused = answer({
      json: true,
      ...requested,
      saved,
      result: status("ready-observed", [web]),
    });
    await expect(refused).rejects.toMatchObject({
      code: "E_STARTUP_INCOMPLETE",
      message: expect.stringContaining(
        "different or unknown environment/profile selection"
      ),
    });
  }
});

test("an authored project that is not running launches as before whatever its selection", async () => {
  const result = await answer({
    json: true,
    env: "staging",
    result: {
      backend: "native",
      status: "not_started",
      run: null,
      phase: null,
      items: [],
    },
  });
  expect(result.code).toBeNull();
  expect(result.selections).toHaveLength(0);
});

test("the saved authored selection is the env record of the same run only", async () => {
  const projectRoot = await authoredProject(JSON.stringify({ name: "x" }));
  const projectDir = join(projectRoot, ".hack");
  const run = "b".repeat(32);
  expect(
    await savedAuthoredSelection({ projectDir, branch: null, run })
  ).toBeNull();
  await saveNativeEnvFingerprint(
    { projectDir, owner: "authored", branch: null },
    createNativeEnvFingerprintEntry({
      owner: "authored",
      run,
      fingerprint: { version: 1, salt: "c".repeat(32), services: {} },
      selection: { overlay: "staging", profiles: ["a"] },
    })
  );
  expect(
    await savedAuthoredSelection({ projectDir, branch: null, run })
  ).toEqual({ overlay: "staging", profiles: ["a"] });
  expect(
    await savedAuthoredSelection({
      projectDir,
      branch: null,
      run: "d".repeat(32),
    })
  ).toBeNull();
  expect(
    await savedAuthoredSelection({ projectDir, branch: "feature", run })
  ).toBeNull();
});

test("a symlinked --path selects the authored project by its real root", async () => {
  const projectRoot = await authoredProject(JSON.stringify({ name: "x" }));
  const links = await realpath(
    await mkdtemp(join(tmpdir(), "native-up-authored-link-"))
  );
  roots.push(links);
  const link = join(links, "project");
  await symlink(projectRoot, link);
  expect(
    await selectNativeAuthoredUp({ cwd: links, path: link, branch: "feature" })
  ).toEqual({ projectRoot, branch: "feature" });
});

test("the authored name is the manifest's name; a missing or unreadable name is not authored", async () => {
  expect(
    await nativeAuthoredProjectName(
      await authoredProject(JSON.stringify({ name: "named" }))
    )
  ).toBe("named");
  for (const manifest of [
    "not json",
    JSON.stringify({}),
    JSON.stringify({ name: "" }),
  ]) {
    expect(
      await nativeAuthoredProjectName(await authoredProject(manifest))
    ).toBeNull();
  }
});

test("up -d SERVICE is refused for an authored project and left alone for a Compose-file project", async () => {
  const authored = await authoredProject(JSON.stringify({ name: "x" }));
  await expect(
    refuseAuthoredTargetedUp({ cwd: authored, path: authored })
  ).rejects.toMatchObject({ code: "E_NATIVE_PROJECT_UNSUPPORTED" });
  const compose = await realpath(
    await mkdtemp(join(tmpdir(), "native-up-compose-"))
  );
  roots.push(compose);
  await mkdir(join(compose, ".hack"));
  await writeFile(
    join(compose, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: busybox\n"
  );
  await expect(
    refuseAuthoredTargetedUp({ cwd: compose, path: compose })
  ).resolves.toBeUndefined();
  // An unreadable selection launches as before rather than refusing.
  await expect(
    refuseAuthoredTargetedUp({
      cwd: compose,
      select: () => Promise.reject(new Error("conflict")),
    })
  ).resolves.toBeUndefined();
});

test("an explicit empty --profile matches a run started without profiles", async () => {
  const result = await answer({
    json: true,
    profiles: [],
    saved: { profiles: [] },
    result: status("ready-observed", [web]),
  });
  expect(result.code).toBe(0);
  expect(result.selections).toHaveLength(1);
});
