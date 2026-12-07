import { expect, test } from "bun:test";
import {
  assertNativeComposeFinishCopySpace,
  NATIVE_COMPOSE_FINISH_COPY_PROGRAM,
  nativeComposeFinishCopyArgs,
  nativeComposeFinishCopyContainerName,
  nativeComposeFinishCopyManifestsMatch,
  nativeComposeFinishCopyRequiredBytes,
} from "../src/lib/native-compose-finish-copy.ts";
import { NATIVE_STORAGE_DOCKER_ARTIFACT } from "../src/lib/native-compose-storage-witness-docker-artifact.ts";

const GIB = 1024 ** 3;

test("the copy needs its allocated size plus the larger of 10 % and 1 GiB", () => {
  expect(nativeComposeFinishCopyRequiredBytes(0)).toBe(GIB);
  expect(nativeComposeFinishCopyRequiredBytes(5 * GIB)).toBe(6 * GIB);
  expect(nativeComposeFinishCopyRequiredBytes(20 * GIB)).toBe(22 * GIB);
  expect(nativeComposeFinishCopyRequiredBytes(11)).toBe(11 + GIB);
});

test("a short disk refuses with the storage name and both numbers", () => {
  const measure = { allocated: 12 * GIB, apparent: 15 * GIB, free: 8 * GIB };
  let caught: unknown;
  try {
    assertNativeComposeFinishCopySpace({ storage: "db", measure });
  } catch (error) {
    caught = error;
  }
  expect(caught).toMatchObject({
    code: "E_NO_SPACE",
    message: `Not enough free disk to copy storage db: needs 13.2 GiB (${nativeComposeFinishCopyRequiredBytes(12 * GIB)} bytes), 8.0 GiB free (${8 * GIB} bytes). Free disk space, then run it again.`,
  });
  // Exactly enough passes; one byte short refuses.
  const needed = nativeComposeFinishCopyRequiredBytes(GIB);
  expect(() =>
    assertNativeComposeFinishCopySpace({
      storage: "db",
      measure: { allocated: GIB, apparent: GIB, free: needed },
    })
  ).not.toThrow();
  expect(() =>
    assertNativeComposeFinishCopySpace({
      storage: "db",
      measure: { allocated: GIB, apparent: GIB, free: needed - 1 },
    })
  ).toThrow("needs 2.0 GiB");
});

test("only equal counts and equal manifest hashes verify a copy", () => {
  const side = { count: 3, sha256: "a".repeat(64) };
  expect(
    nativeComposeFinishCopyManifestsMatch({
      ok: true,
      source: side,
      target: side,
    })
  ).toEqual(side);
  for (const target of [
    { ...side, count: 4 },
    { ...side, sha256: "b".repeat(64) },
    { count: 0, sha256: side.sha256 },
  ]) {
    expect(() =>
      nativeComposeFinishCopyManifestsMatch({ ok: true, source: side, target })
    ).toThrow("does not match its source");
  }
  expect(() =>
    nativeComposeFinishCopyManifestsMatch({
      ok: false,
      source: side,
      target: side,
    })
  ).toThrow("does not match its source");
});

test("the helper runs the pinned image read-only, offline, with the source read-only", () => {
  const image = `oven/bun@${NATIVE_STORAGE_DOCKER_ARTIFACT.imageId}`;
  const args = nativeComposeFinishCopyArgs({
    image,
    platform: "linux/amd64",
    ownerToken: "f".repeat(32),
    operation: "copy",
    source: "legacy_db",
    target: "hack-x-db",
  });
  const joined = args.join(" ");
  expect(args.slice(0, 2)).toEqual(["run", "--rm"]);
  expect(joined).toContain(
    `--name ${nativeComposeFinishCopyContainerName("hack-x-db")}`
  );
  expect(joined).toContain("--pull never");
  expect(joined).toContain("--read-only");
  expect(joined).toContain("--network none");
  expect(joined).toContain("--cap-drop ALL");
  expect(joined).toContain("no-new-privileges:true");
  expect(joined).toContain(
    "type=volume,src=legacy_db,dst=/hack-copy-source,readonly,volume-nocopy"
  );
  expect(joined).toContain(
    "type=volume,src=hack-x-db,dst=/hack-copy-target,volume-nocopy"
  );
  expect(args).toContain(image);
  expect(args.at(-1)).toBe("copy");
  expect(args.at(-2)).toBe(NATIVE_COMPOSE_FINISH_COPY_PROGRAM);
  // Only file capabilities; nothing that reaches the host or other mounts.
  const added = args.flatMap((value, index) =>
    args[index - 1] === "--cap-add" ? [value] : []
  );
  expect(added.sort()).toEqual([
    "CHOWN",
    "DAC_OVERRIDE",
    "DAC_READ_SEARCH",
    "FOWNER",
    "FSETID",
    "MKNOD",
    "SETFCAP",
  ]);
  // Emptying mounts only the target; every other step needs the source.
  const emptying = nativeComposeFinishCopyArgs({
    image,
    platform: "linux/amd64",
    ownerToken: "f".repeat(32),
    operation: "empty",
    source: null,
    target: "hack-x-db",
  });
  expect(
    emptying.flatMap((value, index) =>
      emptying[index - 1] === "--mount" ? [value] : []
    )
  ).toEqual(["type=volume,src=hack-x-db,dst=/hack-copy-target,volume-nocopy"]);
  for (const bad of [
    { operation: "copy" as const, source: "same", target: "same" },
    { operation: "copy" as const, source: null, target: "t" },
    { operation: "empty" as const, source: "s", target: "t" },
    { operation: "copy" as const, source: "s", target: null },
    { operation: "copy" as const, source: "../s", target: "t" },
  ]) {
    expect(() =>
      nativeComposeFinishCopyArgs({
        image,
        platform: "linux/amd64",
        ownerToken: "f".repeat(32),
        ...bad,
      })
    ).toThrow("Storage copy refused");
  }
});
