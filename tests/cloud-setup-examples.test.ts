import { expect, test } from "bun:test";
import { readdir } from "node:fs/promises";
import { join, relative } from "node:path";
import {
  docIncludeIssues,
  parseDocIncludes,
  readRepoInclude,
} from "../scripts/lib/doc-includes.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

/**
 * The cloud environment pages (docs/versions/v5/guides/cloud-*.md) show the
 * checked-in setup files under examples/cloud in full. These checks keep the
 * pages and the files the same, keep every file shown somewhere, and keep the
 * scripts on one pinned v5 prerelease until 5.0 is stable.
 */

const REPO_ROOT = join(import.meta.dir, "..");
const GUIDES = join(REPO_ROOT, "docs/versions/v5/guides");
const EXAMPLES = join(REPO_ROOT, "examples/cloud");
/** The prerelease the pages install; change it with the pages and scripts. */
const PINNED = "5.0.0-next.41";

async function cloudPages(): Promise<string[]> {
  return (await readdir(GUIDES))
    .filter((name) => name.startsWith("cloud-") && name.endsWith(".md"))
    .map((name) => join(GUIDES, name));
}

async function exampleFiles(): Promise<string[]> {
  const files: string[] = [];
  const glob = new Bun.Glob("**/*");
  for await (const path of glob.scan({ cwd: EXAMPLES, dot: true })) {
    files.push(relative(REPO_ROOT, join(EXAMPLES, path)));
  }
  return files.sort();
}

const readInclude = (path: string) =>
  readRepoInclude({ repoRoot: REPO_ROOT, path });

test("every include block on a cloud page equals its example file", async () => {
  for (const page of await cloudPages()) {
    expect(
      await docIncludeIssues({
        markdown: await Bun.file(page).text(),
        readFile: readInclude,
      }),
      page
    ).toEqual([]);
  }
});

test("every cloud setup file except the README is shown on a page", async () => {
  const shown = new Set<string>();
  for (const page of await cloudPages()) {
    for (const include of parseDocIncludes(await Bun.file(page).text())) {
      shown.add(include.path);
    }
  }
  const files = (await exampleFiles()).filter(
    (path) => path !== "examples/cloud/README.md"
  );
  expect(files.length).toBeGreaterThan(0);
  expect(files.filter((path) => !shown.has(path))).toEqual([]);
});

test("the setup scripts parse and pin the v5 prerelease, never latest", async () => {
  const scripts = (await exampleFiles()).filter((path) => path.endsWith(".sh"));
  expect(scripts.length).toBeGreaterThan(0);
  for (const path of scripts) {
    const parse = spawnSyncBounded(["sh", "-n", join(REPO_ROOT, path)]);
    expect(parse.exitCode, path).toBe(0);
    const text = await Bun.file(join(REPO_ROOT, path)).text();
    expect(text, path).toStartWith("#!/bin/sh\n");
    expect(text, path).not.toContain("releases/latest");
    for (const version of text.match(/5\.0\.0-next\.\d+/g) ?? []) {
      expect(version, path).toBe(PINNED);
    }
  }
  for (const page of await cloudPages()) {
    const text = await Bun.file(page).text();
    expect(text, page).not.toContain(
      "releases/latest/download/hack-install.sh |"
    );
    // Status lines may name other releases; installer URLs name the pin.
    for (const [, version] of text.matchAll(
      /releases\/download\/v(5\.0\.0-next\.\d+)\//g
    )) {
      expect(version, page).toBe(PINNED);
    }
  }
});

test("the Cursor Dockerfile copies every Hack executable from the runtime image", async () => {
  const runtime = await Bun.file(
    join(REPO_ROOT, "docker/runtime/Dockerfile")
  ).text();
  const binaries = runtime
    .split("\n")
    .filter((line) => line.startsWith("COPY --from="))
    .map((line) => line.split(/\s+/).at(-1) ?? "")
    .filter((path) => path.startsWith("/usr/local/bin/hack"));
  expect(binaries).toContain("/usr/local/bin/hack");

  const guide = await Bun.file(join(GUIDES, "cloud-cursor.md")).text();
  const copy = guide
    .split("\n")
    .find((line) => line.startsWith("COPY --from=hack "))
    ?.split(/\s+/);
  expect(copy?.at(-1)).toBe("/usr/local/bin/");
  expect(copy?.slice(2, -1).sort()).toEqual(binaries.sort());
});
