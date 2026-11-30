import { afterAll } from "bun:test";
import { mkdtempSync } from "node:fs";
import { rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

/** Reuse transpiled source across this file's CLI children. Keep the cache
 * outside every project and private HOME so no-write assertions see only
 * the files the command itself wrote. */
export function sourceCliTranspilerCache(): () => string {
  let directory: string | undefined;
  afterAll(async () => {
    if (directory) {
      await rm(directory, { recursive: true, force: true });
    }
  });
  return () =>
    (directory ??= mkdtempSync(join(tmpdir(), "hack-test-transpiler-")));
}
