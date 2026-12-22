import { test as boundedTest, expect } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  link,
  lstat,
  readFile,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { join } from "node:path";
import { configAdoptCommand } from "../src/commands/config-adopt.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import { tryLegacyComposeAdoptedCommand } from "../src/lib/native-compose-adoption-command.ts";
import { LegacyComposeAdoptedGenerationError } from "../src/lib/native-compose-adoption-generation.ts";
import { restoreEnv } from "./helpers/env.ts";
import { createAdoptionGenerationFixture } from "./helpers/native-compose-adoption-generation-fixture.ts";

/**
 * HACK-2905: the published `.hack/hack.project.json` is pinned by content, not
 * by inode. An identical rename-over save is re-pinned; changed bytes refuse
 * every operation except rollback, which archives them and restores the
 * legacy originals. Every other pinned file keeps its exact identity.
 */
const context = createAdoptionGenerationFixture();
const {
  retainedOperationCaseTimeout,
  test,
  CANARY,
  compiler,
  prepared,
  artifactPath,
  refusal,
  readReceipt,
  writeReceipt,
  originalSnapshots,
  expectOriginals,
  adoptCli,
} = context;

const EDITED_MESSAGE =
  "This project was converted with hack config adopt and its file changed. Run hack config adopt --rollback to go back; it keeps your edited file in Hack's adoption archive and prints its path.";

function activePath() {
  return join(context.projectRoot, ".hack/hack.project.json");
}

/** An editor-style save: write a sibling temporary file, then rename it over. */
async function renameOverSave(text: string, mode = 0o600) {
  const temporary = join(context.projectRoot, ".hack/.hack.project.json.swp");
  await writeFile(temporary, text, { mode });
  // Create the requested mode even under a private umask so the widened
  // fixture reaches the adoption check.
  await chmod(temporary, mode);
  await rename(temporary, activePath());
}

async function withCompiler<T>(binary: string, run: () => Promise<T>) {
  const prior = process.env.HACK_CONFIG_COMPILER_BINARY;
  process.env.HACK_CONFIG_COMPILER_BINARY = binary;
  try {
    return await run();
  } finally {
    restoreEnv("HACK_CONFIG_COMPILER_BINARY", prior);
  }
}

boundedTest(
  "an identical rename-over save is re-pinned so up, down and rollback still succeed",
  async () => {
    const original = await originalSnapshots();
    const { store, generation } = await prepared();
    try {
      const binary = await compiler();
      await store.publish({ generation, binary });
      const published = await readFile(activePath(), "utf8");
      const pinned = (await readReceipt()).publication.native;
      await renameOverSave(published);
      const saved = await lstat(activePath());
      expect(saved.ino).not.toBe(pinned.ino);
      // Lock-free reads accept the drift without writing the journal.
      expect((await store.loadActive())?.report.status).toBe("active");
      expect((await readReceipt()).publication.native).toEqual(pinned);
      await withCompiler(binary, async () => {
        expect(
          await tryLegacyComposeAdoptedCommand({
            cwd: context.projectRoot,
            operation: "up",
            detach: true,
          })
        ).toBe(0);
        // The first locked operation re-pinned the new identity, hash kept.
        expect((await readReceipt()).publication.native).toEqual({
          dev: saved.dev,
          ino: saved.ino,
          hash: pinned.hash,
        });
        expect(
          await tryLegacyComposeAdoptedCommand({
            cwd: context.projectRoot,
            operation: "down",
          })
        ).toBe(0);
      });
      // A second identical save before rollback takes the same path.
      await renameOverSave(published);
      const again = await lstat(activePath());
      expect(await store.rollback()).toEqual({ archivedEdit: null });
      expect((await readReceipt()).publication).toMatchObject({
        phase: "rolled-back",
        native: { dev: again.dev, ino: again.ino, hash: pinned.hash },
      });
      await expectOriginals(original);
      const held = await artifactPath("originals/native.rollback");
      expect(await readFile(held, "utf8")).toBe(published);
      expect((await lstat(held)).ino).toBe(again.ino);
      expect(
        await Bun.file(await artifactPath("originals/native.edited")).exists()
      ).toBe(false);
    } finally {
      await store.close();
    }
  },
  retainedOperationCaseTimeout(2)
);

boundedTest(
  "changed candidate bytes refuse up with the closed way-out sentence and change nothing",
  async () => {
    const { store, generation } = await prepared();
    try {
      const binary = await compiler();
      await store.publish({ generation, binary });
      const claim = await store.loadActive();
      if (!claim) {
        throw new Error("missing active claim");
      }
      await renameOverSave(`${CANARY}\n`);
      const edited = await lstat(activePath());
      const before = await readReceipt();
      await refusal(store.loadActive(), "E_LEGACY_ADOPTION_EDITED");
      let ran = false;
      await refusal(
        store.withMutation({
          generation: claim,
          binary,
          operation: "start",
          services: [],
          run: () => {
            ran = true;
            return Promise.resolve(0);
          },
        }),
        "E_LEGACY_ADOPTION_EDITED"
      );
      expect(ran).toBe(false);
      await withCompiler(binary, async () => {
        const error = await tryLegacyComposeAdoptedCommand({
          cwd: context.projectRoot,
          operation: "up",
          detach: true,
        }).then(
          () => null,
          (caught: unknown) => caught
        );
        expect(error).toBeInstanceOf(HackCliError);
        expect(error).toMatchObject({
          code: "E_CONFIG_INVALID",
          message: EDITED_MESSAGE,
        });
        expect(String(error)).not.toContain(CANARY);
      });
      expect(
        new LegacyComposeAdoptedGenerationError("E_LEGACY_ADOPTION_EDITED")
          .message
      ).toBe(EDITED_MESSAGE);
      expect(await readReceipt()).toEqual(before);
      expect(context.fixture.running).toBeFalsy();
      expect(await readFile(activePath(), "utf8")).toBe(`${CANARY}\n`);
      const after = await lstat(activePath());
      expect([after.dev, after.ino, after.mtimeMs]).toEqual([
        edited.dev,
        edited.ino,
        edited.mtimeMs,
      ]);
    } finally {
      await store.close();
    }
  },
  retainedOperationCaseTimeout(2)
);

for (const how of ["in-place", "rename-over"] as const) {
  test(`rollback archives the ${how} edited candidate and restores the originals byte-identically`, async () => {
    const original = await originalSnapshots();
    const { store, generation } = await prepared();
    try {
      const binary = await compiler();
      await store.publish({ generation, binary });
      if (how === "in-place") {
        await writeFile(activePath(), CANARY);
      } else {
        // An editor may also widen the mode; the archived bytes are still kept.
        await renameOverSave(CANARY, 0o644);
      }
      const edited = await lstat(activePath());
      const result = await store.rollback();
      const archive = await artifactPath("originals/native.edited");
      expect(result).toEqual({ archivedEdit: archive });
      expect(await readFile(archive, "utf8")).toBe(CANARY);
      expect((await lstat(archive)).ino).toBe(edited.ino);
      expect(
        await Bun.file(await artifactPath("originals/native.rollback")).exists()
      ).toBe(false);
      expect((await readReceipt()).publication.phase).toBe("rolled-back");
      await expectOriginals(original);
      expect(await store.loadActive()).toBeNull();
    } finally {
      await store.close();
    }
  });
}

// HACK-2905: the refusal must name only options `hack config adopt` has.
test("the edited-candidate refusal names only existing hack config adopt options", async () => {
  const message = new LegacyComposeAdoptedGenerationError(
    "E_LEGACY_ADOPTION_EDITED"
  ).message;
  expect(message).toBe(EDITED_MESSAGE);
  const named = [...message.matchAll(/hack config adopt((?: --[a-z-]+)+)/g)]
    .flatMap((match) => (match[1] ?? "").trim().split(" "))
    .filter((flag) => flag.length > 0);
  expect(named).toContain("--rollback");
  const known = new Set<string>(
    configAdoptCommand.options.map((option) => option.long)
  );
  for (const flag of named) {
    expect(known.has(flag)).toBe(true);
  }
});

boundedTest(
  "rollback of a running conversion names down and succeeds after it stops",
  async () => {
    const original = await originalSnapshots();
    const binary = await compiler();
    const { store, generation } = await prepared(binary);
    try {
      await store.publish({ generation, binary });
    } finally {
      await store.close();
    }
    context.fixture.running = true;
    await context.save();
    const before = await readReceipt();
    const published = await readFile(activePath(), "utf8");
    // The new inode would normally be pinned when an adopted command runs.
    await renameOverSave(published);
    expect((await lstat(activePath())).ino).not.toEqual(
      before.publication.native.ino
    );
    const result = await adoptCli(["--rollback"], binary);
    expect(result.code).not.toBe(0);
    expect(await readReceipt()).toEqual(before);
    expect(await context.mutationCommands()).toEqual([]);
    expect(result.output).toContain("still running");
    expect(result.output).toContain("hack down");
    expect(result.output).toContain("hack config adopt --rollback");
    expect(result.output).not.toContain(CANARY);
    expect(result.output).not.toContain(context.projectRoot);

    await withCompiler(binary, async () => {
      expect(
        await tryLegacyComposeAdoptedCommand({
          cwd: context.projectRoot,
          operation: "down",
        })
      ).toBe(0);
    });
    expect((await adoptCli(["--rollback"], binary)).code).toBe(0);
    await expectOriginals(original);
  },
  retainedOperationCaseTimeout(1)
);

test("running rollback preserves an edit and avoids a refused down", async () => {
  const original = await originalSnapshots();
  const binary = await compiler();
  const { store, generation } = await prepared(binary);
  try {
    await store.publish({ generation, binary });
  } finally {
    await store.close();
  }
  context.fixture.running = true;
  await context.save();
  await renameOverSave(CANARY);
  const before = await readReceipt();
  const result = await adoptCli(["--rollback", "--json"], binary);
  expect(result.code).not.toBe(0);
  const report = JSON.parse(result.stdout);
  expect(report).toEqual({
    ok: false,
    error: { code: "E_CONFIG_INVALID", message: expect.any(String) },
  });
  expect(result.output).not.toContain(context.projectRoot);
  expect(result.output).toContain("still running");
  expect(result.output).toContain("without removing them");
  expect(result.output).not.toContain("hack down");
  expect(result.output).not.toContain(CANARY);
  expect(await readFile(activePath(), "utf8")).toBe(CANARY);
  expect(await readReceipt()).toEqual(before);
  expect(await context.mutationCommands()).toEqual([]);

  // Simulate stopping just the retained containers outside Hack.
  context.fixture.running = false;
  await context.save();
  const archive = await artifactPath("originals/native.edited");
  expect((await adoptCli(["--rollback"], binary)).code).toBe(0);
  expect(await readFile(archive, "utf8")).toBe(CANARY);
  await expectOriginals(original);
});

test("rollback keeps the generic refusal for other container states and recovery", async () => {
  const binary = await compiler();
  const { store, generation } = await prepared(binary);
  try {
    await store.publish({ generation, binary });
  } finally {
    await store.close();
  }
  const generic = new LegacyComposeAdoptedGenerationError(
    "E_LEGACY_ADOPTION_UNSUPPORTED"
  ).message;
  const before = await readReceipt();
  for (const mode of ["paused", "restarting", "dead"]) {
    context.fixture.running = mode !== "dead";
    context.fixture.mode = mode;
    await context.save();
    const result = await adoptCli(["--rollback", "--json"], binary);
    expect(result.code).not.toBe(0);
    expect(JSON.parse(result.stdout).error.message).toBe(generic);
    expect(await readReceipt()).toEqual(before);
  }
  Reflect.deleteProperty(context.fixture, "mode");
  context.fixture.running = true;
  await context.save();
  const pending = await journalRollingBack();
  const recovery = await adoptCli(
    ["--recover", "--rollback", "--json"],
    binary
  );
  expect(recovery.code).not.toBe(0);
  expect(JSON.parse(recovery.stdout).error.message).toBe(generic);
  expect(recovery.output).not.toContain("hack down");
  expect(await readReceipt()).toEqual(pending);
  expect(await context.mutationCommands()).toEqual([]);
});

test("CLI rollback of an edited candidate names the archive path, never its contents", async () => {
  const original = await originalSnapshots();
  const binary = await compiler();
  const { store, generation } = await prepared(binary);
  try {
    await store.publish({ generation, binary });
  } finally {
    await store.close();
  }
  await writeFile(activePath(), CANARY);
  const archive = await artifactPath("originals/native.edited");
  const result = await adoptCli(["--rollback"], binary);
  expect(result.code).toBe(0);
  expect(result.stdout).toContain(
    `Your edited .hack/hack.project.json was kept at ${archive}`
  );
  expect(result.output).not.toContain(CANARY);
  expect(await readFile(archive, "utf8")).toBe(CANARY);
  await expectOriginals(original);
});

/** The journal record a rollback writes before archiving an edit. */
async function editedRecordOf(path: string) {
  const info = await lstat(path);
  return {
    dev: info.dev,
    ino: info.ino,
    hash: createHash("sha256")
      .update(await readFile(path))
      .digest("hex"),
    mode: info.mode,
    nlink: 1,
  };
}

/** Journal `rolling-back`, optionally with the edit record, as a crash leaves it. */
async function journalRollingBack(
  edited?: Awaited<ReturnType<typeof editedRecordOf>>
) {
  const receipt = await readReceipt();
  receipt.publication.phase = "rolling-back";
  if (edited) {
    receipt.publication.edited = edited;
  }
  await writeReceipt(receipt);
  return receipt;
}

for (const boundary of ["recorded", "archived"] as const) {
  test(`an interrupted edited rollback resumes through its journal record (${boundary})`, async () => {
    const original = await originalSnapshots();
    const { store, generation } = await prepared();
    try {
      const binary = await compiler();
      await store.publish({ generation, binary });
      await writeFile(activePath(), CANARY);
      // Crash after the record was journaled, before or after the rename.
      const record = await editedRecordOf(activePath());
      await journalRollingBack(record);
      const archive = await artifactPath("originals/native.edited");
      if (boundary === "archived") {
        await rename(activePath(), archive);
      }
      expect(
        await store.repairPublication({ action: "rollback", binary })
      ).toEqual({ archivedEdit: archive });
      expect(await readFile(archive, "utf8")).toBe(CANARY);
      expect((await readReceipt()).publication).toMatchObject({
        phase: "rolled-back",
        edited: record,
      });
      await expectOriginals(original);
    } finally {
      await store.close();
    }
  });
}

test("a rollback journals the exact edit before archiving it", async () => {
  const { store, generation } = await prepared();
  try {
    await store.publish({ generation, binary: await compiler() });
    await writeFile(activePath(), CANARY);
    const record = await editedRecordOf(activePath());
    await store.rollback();
    expect((await readReceipt()).publication.edited).toEqual(record);
  } finally {
    await store.close();
  }
});

test("an unrelated native.edited is never accepted as the preserved edit", async () => {
  const { store, generation } = await prepared();
  try {
    const binary = await compiler();
    await store.publish({ generation, binary });
    // No record: rolling-back journaled, archival never ran, an unrelated
    // archive file exists and the active candidate vanished.
    const before = await journalRollingBack();
    const archive = await artifactPath("originals/native.edited");
    await writeFile(archive, CANARY, { mode: 0o600 });
    await rm(activePath());
    await refusal(store.repairPublication({ action: "rollback", binary }));
    expect(await readReceipt()).toEqual(before);
    expect(await readFile(archive, "utf8")).toBe(CANARY);
    for (const name of ["hack.config.json", "docker-compose.yml"]) {
      expect(
        await Bun.file(join(context.projectRoot, ".hack", name)).exists()
      ).toBe(false);
    }
  } finally {
    await store.close();
  }
});

for (const change of ["bytes", "inode"] as const) {
  test(`an archive replaced after an interrupted archival refuses recovery (${change})`, async () => {
    const { store, generation } = await prepared();
    try {
      const binary = await compiler();
      await store.publish({ generation, binary });
      await writeFile(activePath(), CANARY);
      const before = await journalRollingBack(
        await editedRecordOf(activePath())
      );
      const archive = await artifactPath("originals/native.edited");
      await rename(activePath(), archive);
      if (change === "bytes") {
        await writeFile(archive, `${CANARY}-replaced`);
      } else {
        const swap = `${archive}.swap`;
        await writeFile(swap, CANARY, { mode: 0o600 });
        await rename(swap, archive);
      }
      await refusal(
        store.repairPublication({ action: "rollback", binary }),
        "E_LEGACY_ADOPTION_CHANGED"
      );
      expect(await readReceipt()).toEqual(before);
      expect(
        await Bun.file(
          join(context.projectRoot, ".hack/hack.config.json")
        ).exists()
      ).toBe(false);
    } finally {
      await store.close();
    }
  });
}

test("an edit record outside a rollback is an invalid receipt", async () => {
  const { store, generation } = await prepared();
  try {
    await store.publish({ generation, binary: await compiler() });
    const receipt = await readReceipt();
    receipt.publication.edited = await editedRecordOf(activePath());
    await writeReceipt(receipt);
    await refusal(store.loadActive());
  } finally {
    await store.close();
  }
});

for (const shape of ["symlink", "hard-link"] as const) {
  test(`a ${shape} edited candidate still refuses rollback and keeps the journal`, async () => {
    const { store, generation } = await prepared();
    try {
      await store.publish({ generation, binary: await compiler() });
      const outside = join(context.root, "outside-candidate.json");
      if (shape === "symlink") {
        await writeFile(outside, CANARY, { mode: 0o600 });
        await rm(activePath());
        await symlink(outside, activePath());
      } else {
        await writeFile(activePath(), CANARY);
        await link(activePath(), outside);
      }
      const before = await readReceipt();
      await refusal(store.rollback(), "E_LEGACY_ADOPTION_STATE");
      await refusal(store.loadActive(), "E_LEGACY_ADOPTION_STATE");
      expect(await readReceipt()).toEqual(before);
      expect((await lstat(activePath())).isSymbolicLink()).toBe(
        shape === "symlink"
      );
      expect(await readFile(outside, "utf8")).toBe(CANARY);
      expect(
        await Bun.file(await artifactPath("originals/native.edited")).exists()
      ).toBe(false);
    } finally {
      await store.close();
    }
  });
}

test("an identical candidate with a widened mode is not re-pinned", async () => {
  const { store, generation } = await prepared();
  try {
    await store.publish({ generation, binary: await compiler() });
    const before = await readReceipt();
    await renameOverSave(await readFile(activePath(), "utf8"), 0o644);
    await refusal(store.loadActive(), "E_LEGACY_ADOPTION_STATE");
    await refusal(store.rollback(), "E_LEGACY_ADOPTION_STATE");
    expect(await readReceipt()).toEqual(before);
  } finally {
    await store.close();
  }
});

test("changed bytes in other pinned files keep refusing", async () => {
  const { store, generation } = await prepared();
  try {
    const binary = await compiler();
    await store.publish({ generation, binary });
    // The private candidate snapshot keeps its exact pin.
    const snapshot = await artifactPath("candidate.json");
    const saved = await readFile(snapshot, "utf8");
    await writeFile(snapshot, CANARY);
    await refusal(store.loadActive(), "E_LEGACY_ADOPTION_STATE");
    await refusal(store.rollback(), "E_LEGACY_ADOPTION_STATE");
    await writeFile(snapshot, saved);
    // Same bytes in place still changed ctime, not dev/ino: accepted again.
    expect((await store.loadActive())?.report.status).toBe("active");
    // The held `native.rollback` of an interrupted rollback keeps its pin.
    const receipt = await readReceipt();
    receipt.publication.phase = "rolling-back";
    await writeReceipt(receipt);
    const held = await artifactPath("originals/native.rollback");
    await rename(activePath(), held);
    await writeFile(held, CANARY);
    await refusal(store.repairPublication({ action: "rollback", binary }));
    expect(await readFile(held, "utf8")).toBe(CANARY);
    expect(
      await Bun.file(await artifactPath("originals/native.edited")).exists()
    ).toBe(false);
    expect((await readReceipt()).publication.phase).toBe("rolling-back");
  } finally {
    await store.close();
  }
});

test("changed bytes in a staged native.publish pair keep refusing repair rollback", async () => {
  const { store } = await prepared();
  try {
    const receipt = await readReceipt(),
      originals = await artifactPath("originals");
    receipt.publication = {
      generation: receipt.prepared,
      phase: "switching",
      native: null,
    };
    await writeReceipt(receipt);
    await rename(
      join(context.projectRoot, ".hack/hack.config.json"),
      join(originals, "legacy-config.original")
    );
    await rename(
      join(context.projectRoot, ".hack/docker-compose.yml"),
      join(originals, "legacy-compose.original")
    );
    const staged = join(originals, "native.publish");
    await writeFile(staged, CANARY, { mode: 0o600 });
    await link(staged, activePath());
    await refusal(
      store.repairPublication({ action: "rollback", binary: await compiler() })
    );
    expect(await readFile(activePath(), "utf8")).toBe(CANARY);
    expect((await lstat(staged)).nlink).toBe(2);
    expect(await Bun.file(join(originals, "native.edited")).exists()).toBe(
      false
    );
  } finally {
    await store.close();
  }
});
