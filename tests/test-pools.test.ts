import { describe, expect, test } from "bun:test";
import { resolve } from "node:path";
import {
  alignTestPoolTable,
  checkTestPoolTable,
  describeCodePlace,
  scannedPoolPart,
  scanTestPoolSignals,
  type TestPoolSignals,
} from "../scripts/test-pool-scan.ts";
import {
  EMPTY_TEST_POOL_TABLE,
  formatTestPoolTable,
  macosPoolTableFiles,
  parseTestPoolTable,
  readTestPoolTable,
  TEST_POOL_TABLE_PARTS,
  TEST_POOL_TABLE_PATH,
  type TestPoolTable,
  testPoolTablePaths,
} from "../scripts/test-pools.ts";
import {
  BOTH_POOL_FILES,
  classifyTestPools,
  listGitTestFiles,
} from "../scripts/test-shard-plan.ts";

const repoRoot = resolve(import.meta.dir, "..");
const FIXTURE_ROOT = "/fixture";

/** Source text with one row a line, so a row's index + 1 is its line. */
function lines(...rows: string[]): string {
  return `${rows.join("\n")}\n`;
}

function emptyTable(parts: Partial<TestPoolTable> = {}): TestPoolTable {
  return { ...EMPTY_TEST_POOL_TABLE, ...parts };
}

function testFiles(sources: Readonly<Record<string, string>>): string[] {
  return Object.keys(sources)
    .filter((path) => path.endsWith(".test.ts"))
    .sort();
}

function scan(
  sources: Readonly<Record<string, string>>
): Map<string, TestPoolSignals> {
  return scanTestPoolSignals({
    repoRoot: FIXTURE_ROOT,
    files: testFiles(sources),
    sources,
  });
}

/** The table part the code of each test file of `sources` asks for. */
function parts(
  sources: Readonly<Record<string, string>>
): Record<string, string | null> {
  const signals = scan(sources);
  return Object.fromEntries(
    testFiles(sources).map((file) => [file, scannedPoolPart(signals.get(file))])
  );
}

function check(opts: {
  readonly sources: Readonly<Record<string, string>>;
  readonly table?: Partial<TestPoolTable>;
  readonly bothFiles?: Readonly<Record<string, string>>;
}): string[] {
  return checkTestPoolTable({
    table: emptyTable(opts.table),
    files: testFiles(opts.sources),
    signals: scan(opts.sources),
    bothFiles: opts.bothFiles ?? {},
  });
}

// Every word the retired pattern matched (HACK-3043), as a comment and as a
// string. Neither is code.
const OLD_PATTERN_WORDS = lines(
  "// process.platform platform() darwin macOS launchctl osascript",
  "/* sandbox-exec keychain /private/tmp /private/var lsof pgrep sysctl */",
  "// kqueue fsevents",
  'export const words = "process.platform darwin macOS lsof pgrep keychain";',
  "export const more = `platform() /private/tmp sysctl kqueue fsevents`;"
);

const HOST_HELPER = lines(
  'export function macOnly() { return process.platform === "darwin"; }',
  "export function plain() { return 1; }",
  "export function viaLocal() { return macOnly(); }"
);

const CLI_HELPER = lines(
  'import { join } from "node:path";',
  'const entry = join(import.meta.dir, "..", "..", "index.ts");',
  "export function run(args: string[]) {",
  '  return Bun.spawn(["bun", entry, ...args]);',
  "}",
  "export const unrelated = 1;"
);

describe("test pool scan (HACK-3043)", () => {
  test("reads the host platform in code, in every form the tests use", () => {
    const sources = {
      "tests/property.test.ts": lines(
        'import { test } from "bun:test";',
        'test.skipIf(process.platform !== "darwin")("x", () => {});'
      ),
      "tests/element.test.ts": 'const host = process["platform"];\n',
      "tests/global.test.ts": "const host = globalThis.process.platform;\n",
      "tests/os-default.test.ts": lines(
        'import os from "node:os";',
        "const host = os.platform();"
      ),
      "tests/os-namespace.test.ts": lines(
        'import * as os from "os";',
        "const host = os.platform();"
      ),
      "tests/os-named.test.ts": lines(
        'import { platform } from "node:os";',
        'const mac = platform() === "darwin";'
      ),
      "tests/os-renamed.test.ts": lines(
        'import { platform as host } from "node:os";',
        "const value = host();"
      ),
      "tests/destructured.test.ts": "const { platform } = process;\n",
    };
    const signals = scan(sources);
    for (const file of testFiles(sources)) {
      const found = signals.get(file);
      expect(found?.platform?.file, file).toBe(file);
      expect(found?.platform?.through, file).toEqual([]);
      expect(scannedPoolPart(found), file).toBe("macos_platform");
    }
    expect(signals.get("tests/property.test.ts")?.platform?.line).toBe(2);
    expect(signals.get("tests/element.test.ts")?.platform?.line).toBe(1);
    expect(signals.get("tests/os-named.test.ts")?.platform?.line).toBe(2);
  });

  test("a word in a comment, a string, a type or another object's property is not a platform read", () => {
    const sources = {
      "tests/words.test.ts": OLD_PATTERN_WORDS,
      "tests/own-function.test.ts": lines(
        'const platform = () => "fixture";',
        "const value = platform();"
      ),
      "tests/other-object.test.ts": lines(
        'const config = { platform: "linux" };',
        "const value = config.platform;",
        "const os = { platform: () => 1 };",
        "os.platform();"
      ),
      "tests/type-only.test.ts": lines(
        'import type { platform } from "node:os";',
        "type Host = typeof process.platform;",
        "interface Uses { host: typeof process.platform }",
        "const value = 1 as unknown as Host;"
      ),
    };
    expect(scan(sources).size).toBe(0);
  });

  test("adding or removing comments and strings in a shared helper changes no signal", () => {
    const tests = {
      "tests/a.test.ts": lines(
        'import { plain } from "./helpers/host";',
        "plain();"
      ),
      "tests/b.test.ts": lines(
        'import { macOnly } from "./helpers/host";',
        "macOnly();"
      ),
      "tests/c.test.ts": 'import "./helpers/host";\n',
    };
    const before = scan({ ...tests, "tests/helpers/host.ts": HOST_HELPER });
    const after = scan({
      ...tests,
      // The words go after the code, so the code keeps its lines.
      "tests/helpers/host.ts": `${HOST_HELPER}${OLD_PATTERN_WORDS}`,
    });
    expect([...after]).toEqual([...before]);
    expect([...before.keys()]).toEqual(["tests/b.test.ts"]);
  });

  test("follows imports by name: one gated helper function gates only the tests that reach it", () => {
    const sources = {
      "tests/helpers/host.ts": HOST_HELPER,
      "tests/helpers/outer.ts": lines(
        'import { macOnly } from "./host";',
        "export const wrapped = () => macOnly();",
        "export const other = 2;"
      ),
      "tests/helpers/barrel.ts": lines(
        'export * from "./host";',
        'export { plain as renamed } from "./host";'
      ),
      "tests/plain.test.ts": 'import { plain } from "./helpers/host";\n',
      "tests/gated.test.ts": 'import { macOnly } from "./helpers/host.ts";\n',
      "tests/local.test.ts": 'import { viaLocal } from "./helpers/host";\n',
      "tests/chain.test.ts": 'import { wrapped } from "./helpers/outer";\n',
      "tests/chain-other.test.ts": 'import { other } from "./helpers/outer";\n',
      "tests/barrel-gated.test.ts":
        'import { macOnly } from "./helpers/barrel";\n',
      "tests/barrel-plain.test.ts":
        'import { renamed } from "./helpers/barrel";\n',
      "tests/namespace.test.ts": lines(
        'import * as host from "./helpers/host";',
        "host.plain();"
      ),
      "tests/dynamic.test.ts": 'const host = await import("./helpers/host");\n',
      "tests/type-import.test.ts": lines(
        'import type { macOnly } from "./helpers/host";',
        'import { type viaLocal, plain } from "./helpers/host";'
      ),
    };
    expect(parts(sources)).toEqual({
      "tests/barrel-gated.test.ts": "macos_platform",
      "tests/barrel-plain.test.ts": null,
      "tests/chain-other.test.ts": null,
      "tests/chain.test.ts": "macos_platform",
      "tests/dynamic.test.ts": "macos_platform",
      "tests/gated.test.ts": "macos_platform",
      "tests/local.test.ts": "macos_platform",
      "tests/namespace.test.ts": "macos_platform",
      "tests/plain.test.ts": null,
      "tests/type-import.test.ts": null,
    });
    const signals = scan(sources);
    const place = (file: string) => {
      const found = signals.get(file)?.platform;
      return found ? describeCodePlace(found) : null;
    };
    expect(place("tests/gated.test.ts")).toBe(
      "tests/helpers/host.ts:1, reached through macOnly (tests/helpers/host.ts)"
    );
    expect(place("tests/local.test.ts")).toBe(
      "tests/helpers/host.ts:1, reached through viaLocal (tests/helpers/host.ts)"
    );
    expect(place("tests/chain.test.ts")).toBe(
      "tests/helpers/host.ts:1, reached through wrapped (tests/helpers/outer.ts) -> macOnly (tests/helpers/host.ts)"
    );
    expect(place("tests/barrel-gated.test.ts")).toBe(
      "tests/helpers/host.ts:1, reached through macOnly (tests/helpers/barrel.ts) -> macOnly (tests/helpers/host.ts)"
    );
  });

  test("a top-level statement of an imported module counts for every importer; product code is not followed", () => {
    const sources = {
      "tests/helpers/boot.ts": lines(
        "export const fine = 1;",
        'if (process.platform === "darwin") {',
        "  globalThis.setup?.();",
        "}"
      ),
      "tests/helpers/through.ts": lines(
        'import "./boot";',
        "export const also = 2;"
      ),
      "src/host.ts": "export const host = process.platform;\n",
      "tests/direct.test.ts": 'import { fine } from "./helpers/boot";\n',
      "tests/indirect.test.ts": 'import { also } from "./helpers/through";\n',
      "tests/product.test.ts": 'import { host } from "../src/host.ts";\n',
    };
    expect(parts(sources)).toEqual({
      "tests/direct.test.ts": "macos_platform",
      "tests/indirect.test.ts": "macos_platform",
      "tests/product.test.ts": null,
    });
    const found = scan(sources).get("tests/indirect.test.ts")?.platform;
    expect(found).toEqual({
      file: "tests/helpers/boot.ts",
      line: 2,
      through: [],
    });
  });

  test("a named statement's initializer runs on import: it counts for an importer of another name, a function body does not", () => {
    const sources = {
      "tests/helpers/setup.ts": lines(
        "function configure(value: string) { return value; }",
        "const setup = configure(process.platform);",
        "export const plain = 1;"
      ),
      "tests/helpers/called.ts": lines(
        'function pick() { return process.platform === "darwin"; }',
        "export const picked = pick();",
        "export const other = 2;"
      ),
      "tests/helpers/lazy.ts": lines(
        "export const later = () => process.platform;",
        "export class Host { name = process.platform; get os() { return process.platform; } }",
        "export const unrelated = 3;"
      ),
      "tests/helpers/static.ts": lines(
        "export class Boot { static os = process.platform; }",
        "export const unrelated = 4;"
      ),
      "tests/setup.test.ts": 'import { plain } from "./helpers/setup";\n',
      "tests/called.test.ts": 'import { other } from "./helpers/called";\n',
      "tests/lazy.test.ts": 'import { unrelated } from "./helpers/lazy";\n',
      "tests/static.test.ts": 'import { unrelated } from "./helpers/static";\n',
    };
    expect(parts(sources)).toEqual({
      "tests/called.test.ts": "macos_platform",
      "tests/lazy.test.ts": null,
      "tests/setup.test.ts": "macos_platform",
      "tests/static.test.ts": "macos_platform",
    });
    expect(scan(sources).get("tests/setup.test.ts")?.platform).toEqual({
      file: "tests/helpers/setup.ts",
      line: 2,
      through: [],
    });
  });

  test("an import cycle between helpers terminates", () => {
    const sources = {
      "tests/a.test.ts": 'import { a } from "./helpers/a";\n',
      "tests/helpers/a.ts": lines(
        'import { b } from "./b";',
        "export const a = () => b();"
      ),
      "tests/helpers/b.ts": lines(
        'import { a } from "./a";',
        "export const b = () => a();"
      ),
    };
    expect(scan(sources).size).toBe(0);
  });

  test("keep rule: a file that starts the CLI and asserts on a link, a mode or a path", () => {
    const sources = {
      "tests/helpers/cli.ts": CLI_HELPER,
      "tests/cli-link.test.ts": lines(
        'import { lstat } from "node:fs/promises";',
        'import { expect, test } from "bun:test";',
        'import { run } from "./helpers/cli";',
        'test("x", async () => {',
        '  await run(["up"]).exited;',
        '  expect((await lstat("out")).isFile()).toBe(true);',
        "});"
      ),
      "tests/cli-mode.test.ts": lines(
        'import { chmod } from "node:fs/promises";',
        'import { run } from "./helpers/cli";',
        'await chmod("hook", 0o755);',
        'await run(["up"]).exited;'
      ),
      "tests/cli-mode-value.test.ts": lines(
        'import { stat } from "node:fs/promises";',
        'import { expect } from "bun:test";',
        'import { run } from "./helpers/cli";',
        'await run(["up"]).exited;',
        'const info = await stat("key");',
        "expect(info.mode & 0o777).toBe(0o600);"
      ),
      "tests/cli-path.test.ts": lines(
        'import { join } from "node:path";',
        'import { expect } from "bun:test";',
        'import { run } from "./helpers/cli";',
        'const root = "fixture";',
        'const output = await new Response(run(["status"]).stdout).text();',
        'expect(output).toContain(join(root, "state"));'
      ),
      "tests/cli-path-name.test.ts": lines(
        'import { tmpdir } from "node:os";',
        'import { expect } from "bun:test";',
        'import { run } from "./helpers/cli";',
        "const home = tmpdir();",
        'const state = home + "/state";',
        'const output = await new Response(run(["status"]).stdout).text();',
        "expect(output).toContain(state);"
      ),
      "tests/cli-plain.test.ts": lines(
        'import { expect } from "bun:test";',
        'import { run } from "./helpers/cli";',
        'expect(await run(["version"]).exited).toBe(0);'
      ),
      "tests/paths-only.test.ts": lines(
        'import { lstat } from "node:fs/promises";',
        'import { expect } from "bun:test";',
        'expect((await lstat("out")).isFile()).toBe(true);'
      ),
      "tests/cli-unreached.test.ts": lines(
        'import { lstat } from "node:fs/promises";',
        'import { unrelated } from "./helpers/cli";',
        'await lstat("out");'
      ),
      "tests/cli-own-entry.test.ts": lines(
        'import { symlink } from "node:fs/promises";',
        'const child = Bun.spawn(["bun", "index.ts", "up"]);',
        'await symlink("a", "b");'
      ),
      "tests/cli-and-platform.test.ts": lines(
        'import { lstat } from "node:fs/promises";',
        'import { run } from "./helpers/cli";',
        'if (process.platform === "darwin") {',
        '  await run(["up"]).exited;',
        '  await lstat("out");',
        "}"
      ),
    };
    expect(parts(sources)).toEqual({
      "tests/cli-and-platform.test.ts": "macos_platform",
      "tests/cli-link.test.ts": "macos_cli_paths",
      "tests/cli-mode-value.test.ts": "macos_cli_paths",
      "tests/cli-mode.test.ts": "macos_cli_paths",
      "tests/cli-own-entry.test.ts": "macos_cli_paths",
      "tests/cli-path-name.test.ts": "macos_cli_paths",
      "tests/cli-path.test.ts": "macos_cli_paths",
      "tests/cli-plain.test.ts": null,
      "tests/cli-unreached.test.ts": null,
      "tests/paths-only.test.ts": null,
    });
    const signals = scan(sources);
    expect(signals.get("tests/cli-link.test.ts")).toEqual({
      platform: null,
      cli: {
        file: "tests/helpers/cli.ts",
        line: 2,
        through: ["run (tests/helpers/cli.ts)"],
      },
      assertion: { kind: "link", name: "lstat", line: 6 },
    });
    expect(signals.get("tests/cli-mode.test.ts")?.assertion).toEqual({
      kind: "mode",
      name: "chmod",
      line: 3,
    });
    expect(signals.get("tests/cli-mode-value.test.ts")?.assertion).toEqual({
      kind: "mode",
      name: "mode",
      line: 6,
    });
    expect(signals.get("tests/cli-path.test.ts")?.assertion).toEqual({
      kind: "path",
      name: "toContain",
      line: 6,
    });
    expect(signals.get("tests/cli-path-name.test.ts")?.assertion).toEqual({
      kind: "path",
      name: "toContain",
      line: 7,
    });
    // Half a reason is recorded but keeps nothing on macOS.
    expect(signals.get("tests/cli-plain.test.ts")).toEqual({
      platform: null,
      cli: {
        file: "tests/helpers/cli.ts",
        line: 2,
        through: ["run (tests/helpers/cli.ts)"],
      },
      assertion: null,
    });
    expect(signals.get("tests/paths-only.test.ts")?.cli).toBeNull();
  });
});

describe("test pool table check (HACK-3043)", () => {
  const sources = {
    "tests/helpers/host.ts": HOST_HELPER,
    "tests/helpers/cli.ts": CLI_HELPER,
    "tests/gated.test.ts": lines(
      'import { macOnly } from "./helpers/host";',
      "macOnly();"
    ),
    "tests/cli-link.test.ts": lines(
      'import { readlink } from "node:fs/promises";',
      'import { run } from "./helpers/cli";',
      'await run(["up"]).exited;',
      'await readlink("current");'
    ),
    "tests/plain.test.ts": 'import { plain } from "./helpers/host";\n',
  };

  test("a table that names what the code keeps on macOS passes; Linux parts and both-pool files stand in for an entry", () => {
    expect(
      check({
        sources,
        table: {
          macos_platform: ["tests/gated.test.ts"],
          macos_cli_paths: ["tests/cli-link.test.ts"],
        },
      })
    ).toEqual([]);
    expect(
      check({
        sources,
        table: {
          linux_stated: { "tests/gated.test.ts": "fixture reason" },
          linux_unreviewed: ["tests/cli-link.test.ts"],
          macos_stated: { "tests/plain.test.ts": "fixture reason" },
        },
      })
    ).toEqual([]);
    expect(
      check({
        sources,
        bothFiles: {
          "tests/gated.test.ts": "fixture reason",
          "tests/cli-link.test.ts": "fixture reason",
        },
      })
    ).toEqual([]);
    expect(
      check({
        sources: { "tests/plain.test.ts": sources["tests/plain.test.ts"] },
      })
    ).toEqual([]);
  });

  test("a new file with a platform gate, or a new CLI test that asserts on paths, fails until it is listed, with the line to add", () => {
    expect(check({ sources })).toEqual([
      [
        "tests/cli-link.test.ts starts the CLI (tests/helpers/cli.ts:2, reached through run (tests/helpers/cli.ts)) and uses readlink (line 4); CLI tests that assert on paths, links or modes have found Mac-only failures. It is in no pool list, and without an entry it would run on Linux only.",
        '  Add this line to "macos_cli_paths" in scripts/test-pools.json:',
        '    "tests/cli-link.test.ts",',
        '  If Linux is enough for it, add this line instead to "linux_stated" in scripts/test-pools.json:',
        '    "tests/cli-link.test.ts": "<why it does not need macOS>",',
      ].join("\n"),
      [
        "tests/gated.test.ts reads the host platform (tests/helpers/host.ts:1, reached through macOnly (tests/helpers/host.ts)). It is in no pool list, and without an entry it would run on Linux only.",
        '  Add this line to "macos_platform" in scripts/test-pools.json:',
        '    "tests/gated.test.ts",',
        '  If Linux is enough for it, add this line instead to "linux_stated" in scripts/test-pools.json:',
        '    "tests/gated.test.ts": "<why it does not need macOS>",',
      ].join("\n"),
    ]);
  });

  test("an entry the code no longer backs, or in the wrong part, fails with the lines to remove and add", () => {
    expect(
      check({
        sources,
        table: {
          macos_platform: ["tests/plain.test.ts", "tests/cli-link.test.ts"],
          macos_cli_paths: ["tests/gated.test.ts"],
        },
      })
    ).toEqual([
      [
        'tests/cli-link.test.ts is in "macos_platform", but it starts the CLI (tests/helpers/cli.ts:2, reached through run (tests/helpers/cli.ts)) and uses readlink (line 4); CLI tests that assert on paths, links or modes have found Mac-only failures. Such a file is listed in "macos_cli_paths".',
        '  Remove this line from "macos_platform" in scripts/test-pools.json:',
        '    "tests/cli-link.test.ts",',
        '  Add this line to "macos_cli_paths" in scripts/test-pools.json:',
        '    "tests/cli-link.test.ts",',
      ].join("\n"),
      [
        'tests/gated.test.ts is in "macos_cli_paths", but it reads the host platform (tests/helpers/host.ts:1, reached through macOnly (tests/helpers/host.ts)). Such a file is listed in "macos_platform".',
        '  Remove this line from "macos_cli_paths" in scripts/test-pools.json:',
        '    "tests/gated.test.ts",',
        '  Add this line to "macos_platform" in scripts/test-pools.json:',
        '    "tests/gated.test.ts",',
      ].join("\n"),
      [
        'tests/plain.test.ts is in "macos_platform", but no code it runs reads the host platform.',
        '  Remove this line from "macos_platform" in scripts/test-pools.json; the file then runs in the Linux pool:',
        '    "tests/plain.test.ts",',
        '  If it still needs macOS, add this line instead to "macos_stated" in scripts/test-pools.json:',
        '    "tests/plain.test.ts": "<why it needs macOS>",',
      ].join("\n"),
    ]);
    // A file with a reason of its own that gains a platform read moves to the
    // scanned part; so does one from the unreviewed list.
    const moved = check({
      sources,
      table: {
        macos_stated: { "tests/gated.test.ts": "fixture reason" },
        macos_unreviewed: ["tests/cli-link.test.ts"],
      },
    });
    expect(moved).toHaveLength(2);
    expect(moved[1]).toContain(
      [
        '  Remove this line from "macos_stated" in scripts/test-pools.json:',
        '    "tests/gated.test.ts": "fixture reason",',
        '  Add this line to "macos_platform" in scripts/test-pools.json:',
        '    "tests/gated.test.ts",',
      ].join("\n")
    );
    expect(moved[0]).toContain(
      '  Remove this line from "macos_unreviewed" in scripts/test-pools.json:\n    "tests/cli-link.test.ts",'
    );
  });

  test("a Linux entry without a reason in code, a path that is no test file and a both-pool file are refused", () => {
    expect(
      check({
        sources,
        table: {
          macos_platform: ["tests/gated.test.ts", "tests/gone.test.ts"],
          macos_cli_paths: ["tests/cli-link.test.ts"],
          linux_stated: { "tests/plain.test.ts": "fixture reason" },
        },
      })
    ).toEqual([
      [
        'tests/gone.test.ts is in "macos_platform" but is not a test file of this tree.',
        '  Remove this line from "macos_platform" in scripts/test-pools.json:',
        '    "tests/gone.test.ts",',
      ].join("\n"),
      [
        'tests/plain.test.ts is in "linux_stated", but nothing in its code would keep it on macOS. Such a file runs in the Linux pool without an entry.',
        '  Remove this line from "linux_stated" in scripts/test-pools.json:',
        '    "tests/plain.test.ts": "fixture reason",',
      ].join("\n"),
    ]);
    expect(
      check({
        sources,
        table: {
          macos_platform: ["tests/gated.test.ts"],
          macos_cli_paths: ["tests/cli-link.test.ts"],
        },
        bothFiles: { "tests/gated.test.ts": "fixture reason" },
      })
    ).toEqual([
      [
        'tests/gated.test.ts is in "macos_platform" and in BOTH_POOL_FILES (scripts/test-shard-plan.ts), which already runs it on both hosts.',
        '  Remove this line from "macos_platform" in scripts/test-pools.json:',
        '    "tests/gated.test.ts",',
      ].join("\n"),
    ]);
  });

  test("aligning a table gives one the check accepts and keeps reasons and unreviewed files", () => {
    const table = emptyTable({
      macos_platform: ["tests/plain.test.ts", "tests/gone.test.ts"],
      macos_stated: { "tests/gated.test.ts": "fixture reason" },
      linux_stated: { "tests/cli-link.test.ts": "fixture reason" },
      macos_unreviewed: ["tests/other.test.ts"],
    });
    const all = { ...sources, "tests/other.test.ts": "" };
    const inputs = {
      files: testFiles(all),
      signals: scan(all),
      bothFiles: {},
    };
    const aligned = alignTestPoolTable({ table, ...inputs });
    expect(aligned).toEqual(
      emptyTable({
        macos_platform: ["tests/gated.test.ts"],
        linux_stated: { "tests/cli-link.test.ts": "fixture reason" },
        macos_unreviewed: ["tests/other.test.ts"],
      })
    );
    expect(checkTestPoolTable({ table: aligned, ...inputs })).toEqual([]);
  });
});

describe("test pool table file (HACK-3043)", () => {
  test("round-trips sorted, and refuses a malformed table closed", () => {
    const table = emptyTable({
      macos_platform: ["tests/b.test.ts", "tests/a.test.ts"],
      macos_stated: { "tests/d.test.ts": "second", "tests/c.test.ts": "first" },
    });
    const text = formatTestPoolTable(table);
    expect(text.endsWith("\n")).toBe(true);
    expect(parseTestPoolTable(text)).toEqual(
      emptyTable({
        macos_platform: ["tests/a.test.ts", "tests/b.test.ts"],
        macos_stated: {
          "tests/c.test.ts": "first",
          "tests/d.test.ts": "second",
        },
      })
    );
    expect(formatTestPoolTable(parseTestPoolTable(text))).toBe(text);
    expect(Object.keys(JSON.parse(text))).toEqual([
      "schema",
      ...TEST_POOL_TABLE_PARTS,
    ]);
    const valid = JSON.parse(text) as Record<string, unknown>;
    const refused = (change: Record<string, unknown>, message: string) =>
      expect(() =>
        parseTestPoolTable(JSON.stringify({ ...valid, ...change }))
      ).toThrow(`test shard: scripts/test-pools.json ${message}`);
    expect(() => parseTestPoolTable("not json")).toThrow(
      "test shard: scripts/test-pools.json is not JSON."
    );
    refused({ schema: "other" }, "must carry the schema hack.test-pools.v1.");
    refused(
      { macos_platform: "tests/a.test.ts" },
      '"macos_platform" must be a list of file paths.'
    );
    refused(
      { linux_unreviewed: [""] },
      '"linux_unreviewed" must be a list of file paths.'
    );
    refused(
      { macos_stated: ["tests/a.test.ts"] },
      '"macos_stated" must map file paths to a reason.'
    );
    refused(
      { linux_stated: { "tests/z.test.ts": " " } },
      '"linux_stated" must map file paths to a reason.'
    );
    refused(
      { linux_stated: { "tests/a.test.ts": "also here" } },
      "names tests/a.test.ts more than once."
    );
  });

  test("the planner looks files up in the table of a source snapshot and refuses a snapshot without one", async () => {
    const table = emptyTable({
      macos_platform: ["tests/a.test.ts"],
      linux_stated: { "tests/b.test.ts": "fixture reason" },
    });
    const files = ["tests/a.test.ts", "tests/b.test.ts", "tests/c.test.ts"];
    const classify = (sources: Record<string, string>) =>
      classifyTestPools({
        repoRoot: "/snapshot",
        files,
        sources,
        bothFiles: {},
      });
    const pools = await classify({
      [TEST_POOL_TABLE_PATH]: formatTestPoolTable(table),
    });
    expect(pools).toEqual({
      macos: ["tests/a.test.ts"],
      linux: ["tests/b.test.ts", "tests/c.test.ts"],
      both: [],
    });
    // The snapshot holds no test source at all: none is read.
    expect(
      await classify({
        [TEST_POOL_TABLE_PATH]: formatTestPoolTable(table),
        "tests/c.test.ts": OLD_PATTERN_WORDS,
        "tests/b.test.ts": "const host = process.platform;\n",
      })
    ).toEqual(pools);
    await expect(classify({})).rejects.toThrow(
      "test shard: source snapshot is incomplete."
    );
    expect(
      await classifyTestPools({
        repoRoot: "/snapshot",
        files,
        sources: {},
        bothFiles: {},
        pools: emptyTable({ macos_unreviewed: ["tests/c.test.ts"] }),
      })
    ).toEqual({
      macos: ["tests/c.test.ts"],
      linux: ["tests/a.test.ts", "tests/b.test.ts"],
      both: [],
    });
  });
});

describe("the checked-in pool table (HACK-3043)", () => {
  test("matches the code of every test file: each file that reads the platform, or starts the CLI and asserts on paths, is listed", async () => {
    const text = await Bun.file(resolve(repoRoot, TEST_POOL_TABLE_PATH)).text();
    const table = await readTestPoolTable({ repoRoot });
    expect(formatTestPoolTable(table)).toBe(text);
    const files = listGitTestFiles({ repoRoot });
    const signals = scanTestPoolSignals({ repoRoot, files });
    // On failure this prints, for each file, the line to add or remove.
    // `bun scripts/test-pool-scan.ts --write` applies the scanned parts.
    expect(
      checkTestPoolTable({
        table,
        files,
        signals,
        bothFiles: BOTH_POOL_FILES,
      }).join("\n\n")
    ).toBe("");

    // No file whose code reads the platform runs on Linux only without a
    // stated reason.
    const onMacos = macosPoolTableFiles(table);
    const linuxParts = new Set([
      ...testPoolTablePaths({ table, part: "linux_stated" }),
      ...testPoolTablePaths({ table, part: "linux_unreviewed" }),
    ]);
    const gatedOffMacos = files.filter(
      (file) =>
        signals.get(file)?.platform &&
        !(
          onMacos.has(file) ||
          linuxParts.has(file) ||
          Object.hasOwn(BOTH_POOL_FILES, file)
        )
    );
    expect(gatedOffMacos).toEqual([]);
    expect(table.macos_platform.length).toBeGreaterThan(0);

    // The planner's pools are the table's, plus the both-pool files.
    const pools = await classifyTestPools({ repoRoot, files });
    const both = new Set(pools.both);
    expect(pools.macos.filter((file) => !both.has(file))).toEqual(
      files.filter((file) => onMacos.has(file))
    );
  }, 120_000);
});
