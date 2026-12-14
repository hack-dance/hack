import {
  afterEach,
  beforeEach,
  test as boundedTest,
  expect,
  spyOn,
} from "bun:test";
import { lstat, mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { acquireLegacyComposeAdoptionPreparationBinding } from "../src/lib/native-compose-adoption-binding.ts";
import { openLegacyComposeAdoptedGenerationStore } from "../src/lib/native-compose-adoption-generation.ts";
import { previewLegacyComposeAdoption } from "../src/lib/native-compose-adoption-preview.ts";
import * as privateState from "../src/lib/native-compose-private-state.ts";
import { buildRuntimeHostMetadataOverride } from "../src/lib/runtime-host-metadata.ts";
import { run } from "../src/lib/shell.ts";
import { assertInvalidRetainedMutationDeadlines } from "./helpers/retained-mutation-deadline.ts";
import {
  retainedSourceBindFixture,
  SOURCE_BIND_CANARY,
} from "./helpers/retained-source-bind-adoption.ts";

// Per-case budget (HACK-3053). Measured on Linux x64 with a symlinked TMPDIR,
// as CI's shard 8 runs this file: the file takes about 52 s and no case takes
// more than 9 s. The slowest cases (the expired clock, the version12
// prepare-to-rollback path, the two directory replacement cases) take 4.5-9 s,
// and at most 12.5 s with every core oversubscribed two to one. Each case gets
// 30 s; do not raise the budget for the whole file.
const test = (name: string, action: () => Promise<void>) =>
  boundedTest(name, action, 30_000);
let h: Awaited<ReturnType<typeof retainedSourceBindFixture>>;
beforeEach(async () => {
  h = await retainedSourceBindFixture();
});
afterEach(async () => {
  await h.cleanup();
});
async function red(pending: Promise<unknown>) {
  await expect(pending).rejects.toThrow("values omitted");
  try {
    await pending;
  } catch (error: unknown) {
    expect(String(error)).not.toContain(SOURCE_BIND_CANARY);
    expect(String(error)).not.toContain(h.root);
  }
}
async function prepared() {
  const store = await h.store();
  try {
    return { store, generation: await store.prepare({ binary: h.compiler }) };
  } catch (error: unknown) {
    await store.close();
    throw error;
  }
}
async function noAllocation() {
  const commands = await h.commands();
  expect(
    commands.some((args) =>
      args.some((arg) => ["build", "pull", "create", "up", "rm"].includes(arg))
    )
  ).toBe(false);
  expect(
    commands
      .filter(
        (args) =>
          args[0] === "container" && ["start", "stop"].includes(args[1] ?? "")
      )
      .every((args) => args.length === 3 && args[2] === "a".repeat(64))
  ).toBe(true);
  expect(await Bun.file(join(h.outer, "unexpected")).exists()).toBe(false);
}
test("version12 prepares, publishes, resumes originals, stops and rolls back without allocating mounts or data", async () => {
  const { store, generation } = await prepared();
  try {
    expect(generation.report.adoption_generation_version).toBe(12);
    expect((await h.receipt()).adoption_receipt_version).toBe(12);
    expect(JSON.stringify(generation)).not.toContain(SOURCE_BIND_CANARY);
    expect(JSON.stringify(generation)).not.toContain(h.root);
    await store.publish({ generation, binary: h.compiler });
    const active = await store.loadActive();
    if (!active) {
      throw new Error("Synthetic active generation missing");
    }
    await store.withLease({
      generation: active,
      run: async (input) => {
        expect(Object.keys(input)).toEqual([]);
        expect(JSON.stringify(input)).toBe("{}");
        expect(input.binding.binding_version).toBe(12);
        expect(Object.hasOwn(input.binding, "composeFiles")).toBe(false);
      },
    });
    expect(await h.operation(store, active, "start")).toBe(0);
    await writeFile(
      join(h.root, "source/marker"),
      "legitimate runtime contents"
    );
    expect(await h.operation(store, active, "stop")).toBe(0);
    await store.rollback();
    expect(
      await readFile(join(h.root, ".hack/docker-compose.yml"), "utf8")
    ).toBe(h.compose);
    expect(await readFile(join(h.root, ".hack/hack.config.json"), "utf8")).toBe(
      h.config
    );
    expect(await readFile(join(h.root, "source/marker"), "utf8")).toBe(
      "legitimate runtime contents"
    );
    expect(await h.readModel()).toMatchObject({
      row: SOURCE_BIND_CANARY,
      volumeBirth: h.model.volumeBirth,
      running: false,
    });
    await noAllocation();
  } finally {
    await store.close();
  }
});
test("read-only adoption preview remains symbolic and does not create a receipt", async () => {
  const result = await previewLegacyComposeAdoption({
    projectRoot: h.root,
    binary: h.compiler,
  });
  expect(result.complete).toBe(true);
  expect(JSON.stringify(result)).not.toContain(SOURCE_BIND_CANARY);
  expect(JSON.stringify(result)).not.toContain(h.root);
  expect(
    await Bun.file(
      join(h.root, ".hack/.internal/legacy-compose-adoption-v1/receipt.json")
    ).exists()
  ).toBe(false);
  await noAllocation();
});

test("expired mutation clock retains pending proof but permits a fresh bounded saved recovery", async () => {
  const { store, generation } = await prepared();
  try {
    await store.publish({ generation, binary: h.compiler });
    const active = await store.loadActive();
    if (!active) {
      throw new Error("Synthetic active generation missing");
    }
    // The callback is reached within about 1 s even with every core
    // oversubscribed two to one, and then waits out the deadline, so this
    // deadline is wall time the case always spends (HACK-3053).
    const deadline = Date.now() + 5000;
    let callbackReached = false;
    await red(
      store.withMutation({
        generation: active,
        operation: "start",
        services: [],
        binary: h.compiler,
        deadline,
        run: async (input) => {
          await input.assertFresh();
          callbackReached = true;
          await Bun.sleep(Math.max(1, deadline - Date.now() + 25));
          return 0;
        },
      })
    );
    expect(callbackReached).toBe(true);
    expect((await h.receipt()).pendingOperation).not.toBeNull();
    const recovery = await store.loadActive({ recoverOperation: true });
    expect(recovery).not.toBeNull();
    if (!recovery) {
      throw new Error("Synthetic recovery generation missing");
    }
    expect(await h.operation(store, recovery, "stop", true)).toBe(0);
    expect((await h.receipt()).pendingOperation).toBeNull();
    await store.rollback();
    await noAllocation();
  } finally {
    await store.close();
  }
});

test("replacement during the final preparation receipt read refuses before publishing a prepared anchor", async () => {
  const store = await h.store();
  const prior = await h.receipt();
  const read = privateState.readPrivate;
  let staged = false;
  let replaced = false;
  const capture = spyOn(privateState, "readPrivate").mockImplementation(
    async (...args) => {
      const result = await read(...args);
      if (String(args[0]).endsWith(".receipt")) {
        staged = true;
      }
      if (
        staged &&
        !replaced &&
        args[0] ===
          join(
            h.root,
            ".hack/.internal/legacy-compose-adoption-v1/receipt.json"
          )
      ) {
        replaced = true;
        await rename(join(h.root, "source"), join(h.root, "original"));
        await mkdir(join(h.root, "source"));
      }
      return result;
    }
  );
  try {
    await red(store.prepare({ binary: h.compiler }));
    expect(staged).toBe(true);
    expect(replaced).toBe(true);
    expect(await h.receipt()).toEqual(prior);
    await noAllocation();
  } finally {
    capture.mockRestore();
    await store.close();
  }
});

boundedTest.each(["mutation freshness", "lease return"])(
  "replacement during the last %s receipt await refuses at the outer boundary",
  async (kind) => {
    const { store, generation } = await prepared();
    await store.publish({ generation, binary: h.compiler });
    const active = await store.loadActive();
    if (!active) {
      throw new Error("Synthetic active generation missing");
    }
    const read = privateState.readPrivate;
    let armed = false;
    let replaced = false;
    let effects = 0;
    const capture = spyOn(privateState, "readPrivate").mockImplementation(
      async (...args) => {
        const result = await read(...args);
        if (
          armed &&
          !replaced &&
          args[0] ===
            join(
              h.root,
              ".hack/.internal/legacy-compose-adoption-v1/receipt.json"
            )
        ) {
          replaced = true;
          await rename(join(h.root, "source"), join(h.root, "original"));
          await mkdir(join(h.root, "source"));
        }
        return result;
      }
    );
    try {
      if (kind === "mutation freshness") {
        await red(
          store.withMutation({
            generation: active,
            operation: "start",
            services: [],
            binary: h.compiler,
            deadline: Date.now() + 15_000,
            run: async (input) => {
              armed = true;
              await input.assertFresh();
              effects++;
              return 0;
            },
          })
        );
        expect((await h.receipt()).pendingOperation).not.toBeNull();
      } else {
        await red(
          store.withLease({
            generation: active,
            run: async () => {
              armed = true;
            },
          })
        );
        expect((await h.receipt()).pendingOperation).toBeNull();
      }
      expect(armed).toBe(true);
      expect(replaced).toBe(true);
      expect(effects).toBe(0);
      await noAllocation();
    } finally {
      capture.mockRestore();
      await store.close();
    }
  },
  30_000
);
boundedTest.each([
  "directory",
  "engine source",
  "access",
  "volume birth",
  "config hash",
])(
  "prepared %s drift refuses publication without effects",
  async (kind) => {
    const { store, generation } = await prepared();
    try {
      if (kind === "directory") {
        await rename(join(h.root, "source"), join(h.root, "original"));
        await mkdir(join(h.root, "source"));
      }
      if (kind === "engine source") {
        h.model.source = join(h.outer, "foreign");
      }
      if (kind === "access") {
        h.model.readOnly = true;
      }
      if (kind === "volume birth") {
        h.model.volumeBirth = "2026-02-02T01:02:03Z";
      }
      if (kind === "config hash") {
        h.model.hash = "e".repeat(64);
      }
      await h.persist();
      await red(store.publish({ generation, binary: h.compiler }));
      expect((await h.receipt()).publication).toBeNull();
      expect(
        await readFile(join(h.root, ".hack/docker-compose.yml"), "utf8")
      ).toBe(h.compose);
      expect(
        (await h.commands()).filter((args) =>
          ["start", "stop"].includes(args[1] ?? "")
        )
      ).toHaveLength(0);
      await noAllocation();
    } finally {
      await store.close();
    }
  },
  30_000
);
test("directory replacement retains a partial-start journal; same original directory repair permits explicit recovery stop", async () => {
  const { store, generation } = await prepared();
  try {
    await store.publish({ generation, binary: h.compiler });
    const active = await store.loadActive();
    if (!active) {
      throw new Error("Synthetic active generation missing");
    }
    h.model.partial = true;
    await h.persist();
    expect(await h.operation(store, active, "start")).toBe(7);
    const pending = await readFile(
      join(h.root, ".hack/.internal/legacy-compose-adoption-v1/receipt.json"),
      "utf8"
    );
    await rename(join(h.root, "source"), join(h.root, "original"));
    await mkdir(join(h.root, "source"));
    await red(h.operation(store, active, "stop", true));
    expect(
      await readFile(
        join(h.root, ".hack/.internal/legacy-compose-adoption-v1/receipt.json"),
        "utf8"
      )
    ).toBe(pending);
    await rename(join(h.root, "source"), join(h.root, "replacement"));
    await rename(join(h.root, "original"), join(h.root, "source"));
    const current = await h.readModel();
    h.model.running = current.running === true;
    h.model.partial = false;
    await h.persist();
    expect(await h.operation(store, active, "stop", true)).toBe(0);
    expect((await h.receipt()).pendingOperation).toBeNull();
    await store.rollback();
    await noAllocation();
  } finally {
    await store.close();
  }
});
test("new proof owner requires a finite operation deadline before publishing pending effects", async () => {
  const { store, generation } = await prepared();
  try {
    await store.publish({ generation, binary: h.compiler });
    let called = false;
    await red(
      store.withMutation({
        generation,
        operation: "start",
        services: [],
        binary: h.compiler,
        run: async () => {
          called = true;
          return 0;
        },
      })
    );
    expect(called).toBe(false);
    expect((await h.receipt()).pendingOperation).toBeNull();
  } finally {
    await store.close();
  }
});
boundedTest.each([1, 9, 10, 11, 13])(
  "receipt version%s cannot consume a saved version12 proof",
  async (version) => {
    const { store, generation } = await prepared();
    try {
      await store.publish({ generation, binary: h.compiler });
      const state = await h.receipt();
      await writeFile(
        join(h.root, ".hack/.internal/legacy-compose-adoption-v1/receipt.json"),
        JSON.stringify({ ...state, adoption_receipt_version: version })
      );
      await red(store.loadActive());
      expect(
        (await h.commands()).filter((args) =>
          ["start", "stop"].includes(args[1] ?? "")
        )
      ).toHaveLength(0);
    } finally {
      await store.close();
    }
  },
  30_000
);

test("replaced directory after a completed original start overrides shim71 and retains exact pending recovery", async () => {
  const { store, generation } = await prepared();
  let storeClosed = false;
  let recoveryStore:
    | Awaited<ReturnType<typeof openLegacyComposeAdoptedGenerationStore>>
    | undefined;
  try {
    await store.publish({ generation, binary: h.compiler });
    const active = await store.loadActive();
    if (!active) {
      throw new Error("Synthetic active generation missing");
    }
    const original = await lstat(join(h.root, "source"));
    const childPath = join(h.outer, "replacement-owner.ts");
    const resultPath = join(h.outer, "replacement-owner-result.json");
    const generationModule = join(
      import.meta.dir,
      "../src/lib/native-compose-adoption-generation.ts"
    );
    const executionModule = join(
      import.meta.dir,
      "../src/lib/native-compose-adoption-execution.ts"
    );
    // The failed CLI's owner exits before --recover may retire its retained lock.
    // A same-process test would correctly leave a live owner and refuse BUSY.
    await writeFile(
      childPath,
      [
        'import {mkdir,rename,writeFile} from "node:fs/promises";',
        "import {openLegacyComposeAdoptedGenerationStore} from " +
          JSON.stringify(generationModule) +
          ";",
        "import {runLegacyComposeRetainedOperation} from " +
          JSON.stringify(executionModule) +
          ";",
        "const root=" +
          JSON.stringify(h.root) +
          ",binary=" +
          JSON.stringify(h.compiler) +
          ";",
        'const store=await openLegacyComposeAdoptedGenerationStore({projectRoot:root,mode:"saved"});',
        "let started=false,rejected=false;",
        'try { const generation=await store.loadActive(); if(!generation)throw Error("missing");',
        " const deadline=Date.now()+15000;",
        ' try { await store.withMutation({generation,operation:"start",services:[],binary,deadline,run:async input=>{',
        '  const code=await runLegacyComposeRetainedOperation({input,operation:"start",deadline,signal:new AbortController().signal});if(code!==0)throw Error("start");started=true;',
        '  await rename(root+"/source",root+"/original");await mkdir(root+"/source");return 71;',
        ' }}); } catch(error) {rejected=error?.code==="E_LEGACY_ADOPTION_STATE";}',
        " await writeFile(" +
          JSON.stringify(resultPath) +
          ',JSON.stringify({started,rejected}),{mode:0o600,flag:"wx"});',
        "} finally {await store.close();}",
        "process.exitCode=started&&rejected?0:1;",
      ].join("\n"),
      { flag: "wx", mode: 0o600 }
    );
    let group: number | undefined;
    let childExit:
      | {
          readonly exitCode: number;
          readonly timedOut: boolean;
          readonly cancelled: boolean;
        }
      | undefined;
    const exitCode = await run([process.execPath, "--no-env-file", childPath], {
      cwd: h.root,
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
      timeoutMs: 20_000,
      onSpawn: async (event) => {
        expect(event.ownsProcessGroup).toBe(true);
        group = event.processGroupId ?? event.pid;
      },
      onExit: async (event) => {
        childExit = event;
      },
    });
    expect(exitCode).toBe(0);
    expect(childExit).toMatchObject({
      exitCode: 0,
      timedOut: false,
      cancelled: false,
    });
    if (!group) {
      throw new Error("Synthetic child group missing");
    }
    let groupAbsent = false;
    try {
      process.kill(-group, 0);
    } catch (error) {
      expect((error as NodeJS.ErrnoException).code).toBe("ESRCH");
      groupAbsent = true;
    }
    expect(groupAbsent).toBe(true);
    expect(JSON.parse(await readFile(resultPath, "utf8"))).toEqual({
      started: true,
      rejected: true,
    });
    const pending = await h.receipt();
    expect(pending.pendingOperation).toMatchObject({
      operation: "start",
      services: ["db"],
    });
    const receiptPath = join(
      h.root,
      ".hack/.internal/legacy-compose-adoption-v1/receipt.json"
    );
    const pendingBytes = await readFile(receiptPath);
    const states = await h.readModel();
    expect(states).toMatchObject({
      running: true,
      row: SOURCE_BIND_CANARY,
      volumeBirth: h.model.volumeBirth,
    });
    let recoveryEffects = 0;
    await red(
      store.withMutation({
        generation: active,
        operation: "stop",
        services: [],
        recover: true,
        binary: h.compiler,
        deadline: Date.now() + 15_000,
        run: async () => {
          recoveryEffects++;
          return 0;
        },
      })
    );
    expect(recoveryEffects).toBe(0);
    expect(await readFile(receiptPath)).toEqual(pendingBytes);
    expect(await h.readModel()).toEqual(states);
    await rename(join(h.root, "source"), join(h.root, "refused-replacement"));
    await rename(join(h.root, "original"), join(h.root, "source"));
    expect((await lstat(join(h.root, "source"))).ino).toBe(original.ino);
    await store.close();
    storeClosed = true;
    recoveryStore = await openLegacyComposeAdoptedGenerationStore({
      projectRoot: h.root,
      mode: "saved",
    });
    await recoveryStore.recoverInterruptedLock();
    const recovery = await recoveryStore.loadActive({ recoverOperation: true });
    if (!recovery) {
      throw new Error("Synthetic recovery generation missing");
    }
    expect(await h.operation(recoveryStore, recovery, "stop", true)).toBe(0);
    expect((await h.receipt()).pendingOperation).toBeNull();
    expect(await h.readModel()).toMatchObject({
      running: false,
      row: SOURCE_BIND_CANARY,
      volumeBirth: h.model.volumeBirth,
    });
    await recoveryStore.rollback();
    await noAllocation();
  } finally {
    await recoveryStore?.close();
    if (!storeClosed) {
      await store.close();
    }
  }
});

test("branch plus source-bind preparation refuses before mounted directories or engine observations", async () => {
  const configText = JSON.stringify({
    name: "fixture",
    dev_host: "fixture.test",
    worktree: { auto_branch: false },
  });
  await writeFile(join(h.root, ".hack/hack.config.json"), configText);
  const fragment = buildRuntimeHostMetadataOverride({
    composeYamls: [h.compose],
    branch: "feature",
    devHost: "fixture.test",
    aliasHost: null,
    composeProject: "fixture--feature",
  });
  expect(fragment).toBeTruthy();
  await mkdir(join(h.root, ".hack/.branch"));
  await writeFile(
    join(h.root, ".hack/.branch/compose.feature.runtime.override.yml"),
    fragment ?? ""
  );
  const hold = spyOn(privateState, "holdDirectory");
  try {
    await red(
      acquireLegacyComposeAdoptionPreparationBinding({
        projectRoot: h.root,
        requestedBranch: "feature",
        binary: h.compiler,
      })
    );
    expect(
      hold.mock.calls.some(([path]) => path === join(h.root, "source"))
    ).toBe(false);
    expect(await Bun.file(join(h.outer, "commands")).exists()).toBe(false);
    expect(await Bun.file(join(h.outer, "unexpected")).exists()).toBe(false);
  } finally {
    hold.mockRestore();
  }
});

test("version12 saved directory proof rejects branch retargeting before observations or mutation", async () => {
  const { store, generation } = await prepared();
  try {
    await store.publish({ generation, binary: h.compiler });
    const receiptPath = join(
      h.root,
      ".hack/.internal/legacy-compose-adoption-v1/receipt.json"
    );
    const receipt = await readFile(receiptPath);
    const commands = await readFile(join(h.outer, "commands"));
    const selected = await openLegacyComposeAdoptedGenerationStore({
      projectRoot: h.root,
      mode: "saved",
      requestedBranch: "feature",
    });
    try {
      await red(selected.loadActive());
      await red(selected.loadActive({ recoverOperation: true }));
      await red(selected.rollback());
    } finally {
      await selected.close();
    }
    expect(await readFile(receiptPath)).toEqual(receipt);
    expect(await readFile(join(h.outer, "commands"))).toEqual(commands);
    await noAllocation();
  } finally {
    await store.close();
  }
});

test("HACK-1359: version12 rejects missing and non-finite mutation deadlines without effects", async () => {
  const { store, generation } = await prepared();
  try {
    await assertInvalidRetainedMutationDeadlines({
      store,
      generation,
      binary: h.compiler,
      snapshot: async () => ({
        commands: await h.commands(),
        receipt: await h.receipt(),
      }),
    });
  } finally {
    await store.close();
  }
});
