import { test as boundedTest, expect } from "bun:test";
import {
  link,
  lstat,
  readFile,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { join } from "node:path";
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
  "This project was converted with hack config adopt and its file changed. Run hack config adopt --rollback to go back, or hack config adopt --finish to make it an ordinary native-format project.";

function activePath() {
  return join(context.projectRoot, ".hack/hack.project.json");
}

/** An editor-style save: write a sibling temporary file, then rename it over. */
async function renameOverSave(text: string, mode = 0o600) {
  const temporary = join(context.projectRoot, ".hack/.hack.project.json.swp");
  await writeFile(temporary, text, { mode });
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

test("an interrupted edited rollback resumes from the archive with --recover --rollback", async () => {
  const original = await originalSnapshots();
  const { store, generation } = await prepared();
  try {
    const binary = await compiler();
    await store.publish({ generation, binary });
    await writeFile(activePath(), CANARY);
    // Crash after the journal and the archive rename, before any restore.
    const receipt = await readReceipt();
    receipt.publication.phase = "rolling-back";
    await writeReceipt(receipt);
    const archive = await artifactPath("originals/native.edited");
    await rename(activePath(), archive);
    expect(
      await store.repairPublication({ action: "rollback", binary })
    ).toEqual({ archivedEdit: archive });
    expect(await readFile(archive, "utf8")).toBe(CANARY);
    await expectOriginals(original);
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
