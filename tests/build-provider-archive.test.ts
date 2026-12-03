import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import pins from "../packages/runtime-core/provider-pins.json";
import {
  deterministicGzip,
  gunzip,
  readRecipe,
  readTar,
  readUpstreamPin,
  replaceChecksum,
  type TarEntry,
  writeTar,
} from "../scripts/build-provider-archive.ts";

const bytes = (text: string) => new TextEncoder().encode(text);
const longDirectory = `tree/${"d".repeat(120)}`;
const entries: TarEntry[] = [
  {
    path: "tree/lib/libfixture.dylib",
    type: "file",
    mode: 0o755,
    mtime: 5,
    linkname: "",
    data: bytes("library"),
  },
  {
    path: "tree",
    type: "directory",
    mode: 0o755,
    mtime: 9,
    linkname: "",
    data: new Uint8Array(),
  },
  {
    path: "tree/agent-rootfs/lib/libc.so",
    type: "symlink",
    mode: 0o777,
    mtime: 1,
    linkname: "ld-musl-aarch64.so.1",
    data: new Uint8Array(),
  },
  {
    path: `${longDirectory}/${"f".repeat(110)}.pub`,
    type: "file",
    mode: 0o644,
    mtime: 2,
    linkname: "",
    data: new Uint8Array(),
  },
  {
    path: "tree/lib",
    type: "directory",
    mode: 0o700,
    mtime: 3,
    linkname: "",
    data: new Uint8Array(),
  },
];

test("the archive writer is deterministic, sorted and keeps only path, type, mode, link and bytes", () => {
  const first = deterministicGzip(writeTar(entries, 1_700_000_000));
  const second = deterministicGzip(
    writeTar([...entries].reverse(), 1_700_000_000)
  );
  expect(Buffer.from(first).equals(Buffer.from(second))).toBe(true);
  // gzip header: no name, no timestamp.
  expect([...first.subarray(0, 8)]).toEqual([0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0]);
  const read = readTar(gunzip(first));
  expect(read.map((entry) => entry.path)).toEqual(
    entries.map((entry) => entry.path).sort()
  );
  for (const entry of read) {
    const source = entries.find((candidate) => candidate.path === entry.path);
    if (!source) {
      throw new Error(`unexpected entry ${entry.path}`);
    }
    expect(entry.type).toBe(source.type);
    expect(entry.mode).toBe(source.mode);
    expect(entry.linkname).toBe(source.linkname);
    expect(Buffer.from(entry.data).equals(Buffer.from(source.data))).toBe(true);
    expect(entry.mtime).toBe(1_700_000_000);
  }
  // A different mtime is a different archive.
  expect(
    Buffer.from(deterministicGzip(writeTar(entries, 1))).equals(
      Buffer.from(first)
    )
  ).toBe(false);
});

test("the system tar reads the written archive with root ownership and the long path", () => {
  const root = mkdtempSync(join(tmpdir(), "provider-archive-"));
  try {
    const archive = join(root, "fixture.tar.gz");
    writeFileSync(archive, deterministicGzip(writeTar(entries, 1_700_000_000)));
    const listing = spawnSync("tar", ["-tvzf", archive], {
      encoding: "utf8",
      timeout: 30_000,
    });
    expect(listing.status).toBe(0);
    expect(listing.stdout).toContain(`${"f".repeat(110)}.pub`);
    expect(listing.stdout).toContain("-> ld-musl-aarch64.so.1");
    for (const line of listing.stdout.trim().split("\n")) {
      expect(line).toMatch(/ root(?:\/| +)root /);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("checksums.txt keeps every line but the rebuilt library's", () => {
  const text = `${"a".repeat(64)}  smolvm\n${"b".repeat(64)}  lib/libkrun.dylib\n${"c".repeat(64)}  lib/libkrunfw.dylib\n`;
  expect(replaceChecksum(text, "lib/libkrun.dylib", "d".repeat(64))).toBe(
    `${"a".repeat(64)}  smolvm\n${"d".repeat(64)}  lib/libkrun.dylib\n${"c".repeat(64)}  lib/libkrunfw.dylib\n`
  );
  expect(() =>
    replaceChecksum(text, "lib/absent.dylib", "d".repeat(64))
  ).toThrow("0 times");
});

test("the recipe and the pins describe one build of one upstream release", () => {
  const recipe = readRecipe();
  const upstream = readUpstreamPin();
  expect(recipe.version).toBe(pins.smolvm.version);
  expect(recipe.version).toStartWith(`${upstream.version}-hack.`);
  expect(recipe.directory).toBe(pins.smolvm.directory);
  expect(recipe.directory).toBe(`smolvm-${upstream.version}-darwin-arm64`);
  // Provider releases live in a tag namespace no Hack update feed parses.
  expect(recipe.release_tag).toBe(`provider-smolvm-${recipe.version}`);
  expect(recipe.release_tag).not.toMatch(/^v\d/);
  expect(pins.smolvm.url).toBe(
    `https://github.com/hack-dance/hack/releases/download/${recipe.release_tag}/${recipe.asset}`
  );
  expect(recipe.libkrun.commit).toMatch(/^[0-9a-f]{40}$/);
  expect(recipe.replaced_files).toEqual(["lib/libkrun.dylib", "checksums.txt"]);
});
